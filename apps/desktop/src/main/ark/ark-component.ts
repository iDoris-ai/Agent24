// 方舟主进程：按清单下载 kiwix-serve 和 ZIM，在 127.0.0.1 上拉起阅读器。
// 下载校验在 ark-download.ts；这里只编排任务、解压和进程。

import { spawn as nodeSpawn } from 'node:child_process'
import crypto from 'node:crypto'
import { once } from 'node:events'
import fs from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import readline from 'node:readline'
import type { ArkPackView, ArkProgress, ArkState, ArkStatus } from '../../shared/ark-types'
import { ArkDownloadError, downloadVerified, type DownloadVerifiedOptions } from './ark-download'
import { ARK_PACKS, ARK_RUNTIMES, type ArkPackEntry, type ArkRuntimeEntry } from './ark-manifest'

export interface ArkChild {
  kill(): boolean
  on(event: 'exit', listener: (code: number | null, signal: NodeJS.Signals | null) => void): unknown
  on(event: 'error', listener: (err: Error) => void): unknown
}

export type ArkSpawn = (command: string, args: readonly string[], options?: { stdio?: 'ignore' }) => ArkChild

export interface ArkComponentDeps {
  root: string
  arch?: 'arm64' | 'x64'
  download?: (opts: DownloadVerifiedOptions) => Promise<void>
  spawn?: ArkSpawn
  openWindow: (url: string) => void
  /** 阅读器多久没回 200 就杀掉。默认 15 秒。测试可缩短。 */
  readyTimeoutMs?: number
  fetchImpl?: typeof fetch
}

type WorkItem = { kind: 'runtime' } | { kind: 'pack'; pack: ArkPackEntry }

const READY_TIMEOUT_MS = 15_000
const POLL_MS = 100

function defaultSpawn(command: string, args: readonly string[], options?: { stdio?: 'ignore' }): ArkChild {
  return nodeSpawn(command, [...args], { stdio: options?.stdio ?? 'ignore' }) as unknown as ArkChild
}

function packView(pack: ArkPackEntry, installed: boolean): ArkPackView {
  return {
    id: pack.id,
    title: pack.title,
    summary: pack.summary,
    lang: pack.lang,
    bytes: pack.bytes,
    default: pack.default,
    installed,
  }
}

/** dataDir 不可用时给界面的状态。 */
export function unavailableArkStatus(error: string): ArkStatus {
  return {
    state: 'error',
    runtimeInstalled: false,
    packs: ARK_PACKS.map((pack) => packView(pack, false)),
    progress: null,
    error,
    serverUrl: null,
  }
}

/** 非 macOS：清单里只有 macOS 的 kiwix-serve，不显示下载入口。 */
export function unsupportedArkStatus(): ArkStatus {
  return { state: 'unsupported', runtimeInstalled: false, packs: [], progress: null, error: null, serverUrl: null }
}

/**
 * 阅读器窗口的导航判定。应用内只留本机阅读器自己的 origin；
 * 其它 http(s) 交给系统浏览器；其余协议丢掉。
 */
export function classifyArkUrl(serverUrl: string, target: string): 'in-app' | 'external' | 'drop' {
  let server: URL
  try { server = new URL(serverUrl) } catch { return 'drop' }
  let next: URL
  try { next = new URL(target) } catch { return 'drop' }
  if (next.origin === server.origin && (next.protocol === 'http:' || next.protocol === 'https:')) return 'in-app'
  if (next.protocol === 'http:' || next.protocol === 'https:') return 'external'
  return 'drop'
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address()
      const port = typeof addr === 'object' && addr ? addr.port : 0
      server.close((err) => (err ? reject(err) : resolve(port)))
    })
  })
}

/** 先看 `tar -tzf` 的名单。绝对路径或 `..` 整包拒绝，不解压。 */
async function assertSafeTarMembers(tarball: string, signal: AbortSignal): Promise<void> {
  const child = nodeSpawn('tar', ['-tzf', tarball], { stdio: ['ignore', 'pipe', 'pipe'], signal })
  const exitPromise = once(child, 'exit') as Promise<[number | null, NodeJS.Signals | null]>
  exitPromise.catch(() => {})
  const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity })
  let stderr = ''
  child.stderr.on('data', (chunk: Buffer) => { stderr = (stderr + chunk.toString()).slice(-4_000) })
  let unsafe: string | null = null
  try {
    for await (const raw of lines) {
      const line = raw.trim()
      if (!line) continue
      const name = line.endsWith('/') ? line.slice(0, -1) : line
      if (name.startsWith('/') || name.split('/').includes('..')) {
        unsafe = line
        break
      }
    }
  } finally {
    lines.close()
  }
  if (unsafe) {
    child.kill()
    throw new Error(`Ark runtime tarball contains an unsafe path entry: ${unsafe}`)
  }
  const [code] = await exitPromise
  if (code !== 0) throw new Error(`Ark runtime tarball listing failed (tar -tzf exit ${code}): ${stderr.trim()}`)
}

function extractTar(tarball: string, dest: string, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = nodeSpawn('tar', ['-xzf', tarball, '-C', dest], { stdio: 'ignore', signal })
    let settled = false
    const fail = (err: Error): void => {
      if (settled) return
      settled = true
      reject(err)
    }
    child.on('error', fail)
    child.on('exit', (code) => {
      if (settled) return
      settled = true
      if (code === 0) resolve()
      else reject(new Error(`tar extract failed (exit ${code})`))
    })
  })
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

export class ArkComponent {
  private readonly root: string
  private readonly arch: 'arm64' | 'x64'
  private readonly download: (opts: DownloadVerifiedOptions) => Promise<void>
  private readonly spawn: ArkSpawn
  private readonly openWindow: (url: string) => void
  private readonly readyTimeoutMs: number
  private readonly fetchImpl: typeof fetch
  private readonly listeners = new Set<(status: ArkStatus) => void>()

  private task: AbortController | null = null
  private finished: Promise<void> = Promise.resolve()
  private progress: ArkProgress | null = null
  private lastError: string | null = null
  private child: ArkChild | null = null
  private serverUrl: string | null = null
  private servedKey: string | null = null
  private openTail: Promise<void> = Promise.resolve()

  constructor(deps: ArkComponentDeps) {
    this.root = deps.root
    this.arch = deps.arch ?? (process.arch === 'arm64' ? 'arm64' : 'x64')
    this.download = deps.download ?? downloadVerified
    this.spawn = deps.spawn ?? defaultSpawn
    this.openWindow = deps.openWindow
    this.readyTimeoutMs = deps.readyTimeoutMs ?? READY_TIMEOUT_MS
    this.fetchImpl = deps.fetchImpl ?? fetch
  }

  onProgress(cb: (status: ArkStatus) => void): () => void {
    this.listeners.add(cb)
    return () => { this.listeners.delete(cb) }
  }

  status(): ArkStatus {
    const runtimeInstalled = this.runtimeInstalled()
    const packs = ARK_PACKS.map((pack) => packView(pack, this.packInstalled(pack)))
    let state: ArkState
    if (this.task) state = 'downloading'
    else if (this.lastError) state = 'error'
    else if (runtimeInstalled && packs.some((pack) => pack.installed)) state = 'ready'
    else state = 'absent'
    return {
      state,
      runtimeInstalled,
      packs,
      progress: this.task ? this.progress : null,
      error: this.task ? null : this.lastError,
      serverUrl: this.serverUrl,
    }
  }

  /** 阅读器（若缺）然后所有未装的 default 资料。已有任务时不另起。立即返回。 */
  installDefault(): ArkStatus {
    if (this.task) return this.status()
    const items: WorkItem[] = []
    if (!this.runtimeInstalled()) items.push({ kind: 'runtime' })
    for (const pack of ARK_PACKS) {
      if (pack.default && !this.packInstalled(pack)) items.push({ kind: 'pack', pack })
    }
    if (items.length === 0) {
      // 都装好了：界面上的「重试」走到这里，清掉上次的错误，回到可打开状态。
      if (this.lastError) {
        this.lastError = null
        this.emit()
      }
      return this.status()
    }
    this.start(items)
    return this.status()
  }

  /** 阅读器（若缺）然后这一个资料包。未知 id 记成错误，不开始下载。 */
  installPack(id: string): ArkStatus {
    if (this.task) return this.status()
    const pack = ARK_PACKS.find((item) => item.id === id)
    if (!pack) {
      this.lastError = `unknown ark pack: ${id}`
      this.emit()
      return this.status()
    }
    const items: WorkItem[] = []
    if (!this.runtimeInstalled()) items.push({ kind: 'runtime' })
    if (!this.packInstalled(pack)) items.push({ kind: 'pack', pack })
    if (items.length === 0) return this.status()
    this.start(items)
    return this.status()
  }

  /** 中止当前下载。中止不是失败；.part 留给下载原语，这里不删。 */
  async cancel(): Promise<ArkStatus> {
    this.task?.abort()
    await this.finished
    return this.status()
  }

  /** 没在跑，或已装资料变了，就重启 kiwix-serve，然后打开窗口。 */
  open(): Promise<ArkStatus> {
    const run = this.openTail.then(() => this.openNow())
    this.openTail = run.then(() => undefined, () => undefined)
    return run
  }

  /** 中止下载，并只杀掉我们自己拉起的阅读器进程。 */
  shutdown(): void {
    this.task?.abort()
    this.stopChild()
  }

  private start(items: WorkItem[]): void {
    const ctrl = new AbortController()
    this.task = ctrl
    this.lastError = null
    this.progress = this.progressFor(items[0], 1, items.length, 0)
    this.emit()
    this.finished = this.execute(items, ctrl)
  }

  private async execute(items: WorkItem[], ctrl: AbortController): Promise<void> {
    try {
      for (let i = 0; i < items.length; i++) {
        if (ctrl.signal.aborted) return
        const item = items[i]
        this.progress = this.progressFor(item, i + 1, items.length, 0)
        this.emit()
        try {
          if (item.kind === 'runtime') await this.installRuntime(ctrl.signal)
          else await this.installPackFile(item.pack, ctrl.signal)
        } catch (err) {
          this.noteFailure(err, ctrl.signal)
          return
        }
      }
    } finally {
      if (this.task === ctrl) this.task = null
      this.progress = null
      this.emit()
    }
  }

  private progressFor(item: WorkItem, index: number, count: number, receivedBytes: number): ArkProgress {
    const entry = item.kind === 'runtime' ? this.runtimeEntry() : item.pack
    return {
      item: item.kind === 'runtime' ? 'runtime' : item.pack.id,
      receivedBytes,
      totalBytes: entry?.bytes ?? 0,
      index,
      count,
    }
  }

  private noteProgress(receivedBytes: number, totalBytes: number): void {
    if (!this.progress) return
    this.progress = { ...this.progress, receivedBytes, totalBytes }
    this.emit()
  }

  private noteFailure(err: unknown, signal: AbortSignal): void {
    if (signal.aborted) return
    if (err instanceof ArkDownloadError && err.code === 'aborted') return
    this.lastError = err instanceof Error ? err.message : 'Ark download failed'
  }

  private runtimeEntry(): ArkRuntimeEntry | undefined {
    return ARK_RUNTIMES.find((entry) => entry.arch === this.arch)
  }

  private runtimeInstalled(): boolean {
    const entry = this.runtimeEntry()
    if (!entry) return false
    try {
      const marker = JSON.parse(fs.readFileSync(path.join(this.root, 'runtime', '.installed.json'), 'utf8')) as { sha256?: unknown }
      if (marker.sha256 !== entry.sha256) return false
      return fs.statSync(path.join(this.root, 'runtime', entry.serveBinary)).isFile()
    } catch {
      return false
    }
  }

  private packInstalled(pack: ArkPackEntry): boolean {
    try {
      return fs.statSync(path.join(this.root, 'library', pack.file)).size === pack.bytes
    } catch {
      return false
    }
  }

  private currentKey(): string | null {
    const entry = this.runtimeEntry()
    if (!entry || !this.runtimeInstalled()) return null
    const ids = ARK_PACKS.filter((pack) => this.packInstalled(pack)).map((pack) => pack.id)
    if (ids.length === 0) return null
    return `${entry.sha256}:${ids.join(',')}`
  }

  private async installRuntime(signal: AbortSignal): Promise<void> {
    const entry = this.runtimeEntry()
    if (!entry) throw new Error(`no Ark runtime for arch ${this.arch}`)
    const dest = path.join(this.root, '.dl', `kiwix-tools-${entry.arch}.tar.gz`)
    fs.mkdirSync(path.dirname(dest), { recursive: true })
    await this.download({
      url: entry.url,
      dest,
      sha256: entry.sha256,
      bytes: entry.bytes,
      signal,
      onProgress: (received, total) => this.noteProgress(received, total),
    })
    if (signal.aborted) throw new ArkDownloadError('aborted', 'download aborted')
    await assertSafeTarMembers(dest, signal)
    if (signal.aborted) throw new ArkDownloadError('aborted', 'download aborted')
    const tmp = path.join(this.root, `.extract-${crypto.randomBytes(4).toString('hex')}`)
    fs.mkdirSync(tmp, { recursive: true })
    try {
      await extractTar(dest, tmp, signal)
      const binary = path.join(tmp, entry.serveBinary)
      const relative = path.relative(tmp, binary)
      if (relative.startsWith('..') || path.isAbsolute(relative) || !fs.statSync(binary, { throwIfNoEntry: false })?.isFile()) {
        throw new Error('Ark runtime archive is missing kiwix-serve')
      }
      fs.chmodSync(binary, 0o755)
      const runtime = path.join(this.root, 'runtime')
      fs.rmSync(runtime, { recursive: true, force: true })
      fs.renameSync(tmp, runtime)
      fs.writeFileSync(path.join(runtime, '.installed.json'), JSON.stringify({ sha256: entry.sha256 }))
      fs.rmSync(dest, { force: true })
    } catch (err) {
      fs.rmSync(tmp, { recursive: true, force: true })
      throw err
    }
  }

  private async installPackFile(pack: ArkPackEntry, signal: AbortSignal): Promise<void> {
    const dest = path.join(this.root, '.dl', pack.file)
    fs.mkdirSync(path.dirname(dest), { recursive: true })
    await this.download({
      url: pack.url,
      dest,
      sha256: pack.sha256,
      bytes: pack.bytes,
      signal,
      onProgress: (received, total) => this.noteProgress(received, total),
    })
    if (signal.aborted) throw new ArkDownloadError('aborted', 'download aborted')
    const library = path.join(this.root, 'library')
    fs.mkdirSync(library, { recursive: true })
    fs.renameSync(dest, path.join(library, pack.file))
  }

  private async openNow(): Promise<ArkStatus> {
    try {
      const key = this.currentKey()
      if (!key) {
        this.lastError = 'Ark is not ready'
        this.emit()
        return this.status()
      }
      if (this.child && this.serverUrl && this.servedKey === key) {
        this.openWindow(this.serverUrl)
        return this.status()
      }
      this.stopChild()
      const entry = this.runtimeEntry()
      if (!entry) throw new Error(`no Ark runtime for arch ${this.arch}`)
      const port = await freePort()
      const binary = path.join(this.root, 'runtime', entry.serveBinary)
      const zims = ARK_PACKS.filter((pack) => this.packInstalled(pack)).map((pack) => path.join(this.root, 'library', pack.file))
      const child = this.spawn(binary, ['--address=127.0.0.1', `--port=${port}`, ...zims], { stdio: 'ignore' })
      this.child = child
      let exited = false
      child.on('error', () => { exited = true })
      child.on('exit', () => {
        exited = true
        if (this.child === child) {
          this.child = null
          this.serverUrl = null
          this.servedKey = null
        }
      })
      const url = `http://127.0.0.1:${port}/`
      await this.waitReady(url, () => exited)
      if (this.child !== child) throw new Error('kiwix-serve stopped before it was ready')
      this.serverUrl = url
      this.servedKey = key
      this.lastError = null
      this.openWindow(url)
      this.emit()
    } catch (err) {
      this.stopChild()
      this.lastError = err instanceof Error ? err.message : 'failed to open Ark'
      this.emit()
    }
    return this.status()
  }

  private async waitReady(url: string, exited: () => boolean): Promise<void> {
    const deadline = Date.now() + this.readyTimeoutMs
    while (Date.now() < deadline) {
      if (exited()) throw new Error('kiwix-serve exited before it was ready')
      try {
        const res = await this.fetchImpl(url, { signal: AbortSignal.timeout(1000) })
        await res.body?.cancel().catch(() => {})
        if (res.status === 200) return
      } catch {
        // 端口还没听。
      }
      if (exited()) throw new Error('kiwix-serve exited before it was ready')
      await delay(POLL_MS)
    }
    throw new Error('kiwix-serve did not respond')
  }

  private stopChild(): void {
    const child = this.child
    if (!child) return
    this.child = null
    this.serverUrl = null
    this.servedKey = null
    try { child.kill() } catch { /* 进程已经没了 */ }
  }

  private emit(): void {
    const status = this.status()
    for (const cb of this.listeners) cb(status)
  }
}
