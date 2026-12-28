import fs from 'node:fs'
import path from 'node:path'
import type { components } from '@agent24/api-client'
import type { ArkPackView, ArkProgress, ArkState, ArkStatus } from '../../shared/ark-types'
import type { DaemonConnection } from '../backend-manager'
import { proxyRequest } from '../backend-proxy'
import { ArkDownloadError, downloadVerified, type DownloadVerifiedOptions } from './ark-download'
import { ARK_PACKS, type ArkPackEntry } from './ark-manifest'

export interface ArkComponentDeps {
  root: string
  connection: () => DaemonConnection | null
  download?: (opts: DownloadVerifiedOptions) => Promise<void>
  openWindow: (url: string) => void
}

type WorkItem = { kind: 'runtime' } | { kind: 'pack'; pack: ArkPackEntry }

const lifecycle = { install: 'installed', start: 'ready', stop: 'stopped' } as const

function readerUrl(port: unknown): string {
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error('Invalid Ark reader port')
  }
  return `http://127.0.0.1:${port}/`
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

export class ArkComponent {
  private readonly root: string
  private readonly download: (opts: DownloadVerifiedOptions) => Promise<void>
  private readonly listeners = new Set<(status: ArkStatus) => void>()
  private task: AbortController | null = null
  private finished: Promise<void> = Promise.resolve()
  private progress: ArkProgress | null = null
  private lastError: string | null = null
  private runtimeInstalled = false
  private serverUrl: string | null = null
  private packsChanged = false
  private openTail: Promise<void> = Promise.resolve()

  constructor(private readonly deps: ArkComponentDeps) {
    this.root = deps.root
    this.download = deps.download ?? downloadVerified
  }

  private async request(action?: keyof typeof lifecycle): Promise<unknown> {
    const connection = this.deps.connection()
    if (!connection) throw new Error('Ark is unavailable')
    const result = action
      ? await proxyRequest(connection, { method: 'POST', path: `/api/v1/components/ark/${action}` }, { timeoutMs: 300_000 })
      : await proxyRequest(connection, { method: 'GET', path: '/api/v1/components' })
    if (!result.ok) {
      const body = result.data as components['schemas']['Error'] | null
      throw new Error(body?.error?.message ?? `Ark HTTP ${result.status}`)
    }
    return result.data
  }

  private async refresh(): Promise<void> {
    const list = await this.request() as components['schemas']['ComponentList']
    const ark = list.components.find((item) => item.id === 'ark')
    if (!ark || !('form' in ark) || ark.form !== 'resident') throw new Error('Ark is unavailable')
    this.serverUrl = ark.state === 'ready' ? readerUrl(ark.detail?.port) : null
    this.runtimeInstalled = ['installed', 'ready', 'stopped'].includes(ark.state)
  }

  private async changeRuntime(action: keyof typeof lifecycle): Promise<void> {
    const result = await this.request(action) as components['schemas']['ComponentLifecycleResult']
    if (result.id !== 'ark' || result.state !== lifecycle[action]) throw new Error('Unexpected Ark response')
    this.serverUrl = action === 'start' ? readerUrl(result.port) : null
    this.runtimeInstalled = true
  }

  onProgress(cb: (status: ArkStatus) => void): () => void {
    this.listeners.add(cb)
    return () => { this.listeners.delete(cb) }
  }

  async status(): Promise<ArkStatus> {
    if (!this.task) {
      try {
        await this.refresh()
      } catch (error) {
        return unavailableArkStatus((error as Error).message)
      }
    }
    return this.snapshot()
  }

  private snapshot(): ArkStatus {
    const runtimeInstalled = this.runtimeInstalled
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

  installDefault(): Promise<ArkStatus> {
    return this.install(ARK_PACKS.filter((pack) => pack.default))
  }

  async installPack(id: string): Promise<ArkStatus> {
    const pack = ARK_PACKS.find((item) => item.id === id)
    if (!pack) return unavailableArkStatus(`unknown ark pack: ${id}`)
    return this.install([pack])
  }

  private async install(packs: ArkPackEntry[]): Promise<ArkStatus> {
    if (this.task) return this.snapshot()
    try {
      await this.refresh()
    } catch (error) {
      return unavailableArkStatus((error as Error).message)
    }
    if (this.task) return this.snapshot()
    this.lastError = null
    const items: WorkItem[] = []
    if (!this.runtimeInstalled) items.push({ kind: 'runtime' })
    for (const pack of packs) {
      if (!this.packInstalled(pack)) items.push({ kind: 'pack', pack })
    }
    if (items.length) this.start(items)
    return this.snapshot()
  }

  async cancel(): Promise<ArkStatus> {
    this.task?.abort()
    await this.finished
    return this.snapshot()
  }

  open(): Promise<ArkStatus> {
    const run = this.openTail.then(() => this.openNow())
    this.openTail = run.then(() => undefined, () => undefined)
    return run
  }

  shutdown(): void {
    this.task?.abort()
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
          if (item.kind === 'runtime') await this.changeRuntime('install')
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
    return {
      item: item.kind === 'runtime' ? 'runtime' : item.pack.id,
      receivedBytes,
      totalBytes: item.kind === 'runtime' ? 0 : item.pack.bytes,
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

  private packInstalled(pack: ArkPackEntry): boolean {
    try {
      return fs.statSync(path.join(this.root, 'library', pack.file)).size === pack.bytes
    } catch {
      return false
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
    this.packsChanged = true
  }

  private async openNow(): Promise<ArkStatus> {
    try {
      await this.refresh()
      if (!this.runtimeInstalled || !ARK_PACKS.some((pack) => this.packInstalled(pack))) {
        throw new Error('Ark is not ready')
      }
      // Kiwix reads its list of ZIM files only at startup.
      if (this.serverUrl && this.packsChanged) await this.changeRuntime('stop')
      if (!this.serverUrl) await this.changeRuntime('start')
      this.packsChanged = false
      this.lastError = null
      this.deps.openWindow(this.serverUrl!)
    } catch (error) {
      this.lastError = (error as Error).message
    }
    this.emit()
    return this.snapshot()
  }

  private emit(): void {
    const status = this.snapshot()
    for (const cb of this.listeners) cb(status)
  }
}
