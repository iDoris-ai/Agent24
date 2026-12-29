import type { components } from '@agent24/api-client'
import type { ArkPackView, ArkProgress, ArkState, ArkStatus } from '../../shared/ark-types'
import { proxyRequest } from '../backend-proxy'
import { sendElevating, type ElevatingDeps } from '../elevated-request'

export interface ArkComponentDeps extends ElevatingDeps {
  openWindow: (url: string) => void
}

type Catalog = components['schemas']['ComponentContentStatus']
type Ensured = components['schemas']['ComponentEnsureResult']
/** 谁在用阅读器：方舟页面开着，或阅读器窗口开着。 */
export type ArkHolder = 'page' | 'reader'
type WorkItem = { kind: 'runtime' } | { kind: 'pack'; pack: { id: string; bytes: number }; watching?: boolean }
const collection = '/api/v1/components/ark/content'
const ensurePath = '/api/v1/components/ark/ensure'
/** 租约续期间隔；内核那边 150 秒不续就算放手。 */
const RENEW_MS = 60_000
const READY_POLL_MS = 300
const READY_WAIT_MS = 90_000
/** 内核在后台安装（POST install 立即返回 installing），这里按此间隔查组件行。 */
const INSTALL_POLL_MS = 500
/** 组件行的安装进度（阶段与字节数）连续这么久完全不变，就不再等（不是总时长上限）。 */
export const INSTALL_STALL_MS = 10 * 60_000
/** 运行时已装好的组件状态。 */
const INSTALLED_STATES: readonly string[] = ['installed', 'starting', 'ready', 'stopping', 'stopped']

/** 内核的通用内容条目 → 界面用的资料包（`name` 即标题；没标语言的给空串）。 */
function packView(item: Catalog['items'][number]): ArkPackView {
  return {
    id: item.id,
    title: item.name,
    summary: item.summary,
    lang: item.lang ?? '',
    bytes: item.bytes,
    default: item.default,
    installed: item.installed,
  }
}

const lifecycle = { install: 'installed', stop: 'stopped' } as const

/** 阅读器地址只认内核给的 `ui.url`，且必须是本机回环上的 http 地址。 */
function readerUrl(url: unknown): string {
  let parsed: URL | null = null
  try { parsed = typeof url === 'string' ? new URL(url) : null } catch { parsed = null }
  if (!parsed || parsed.protocol !== 'http:' || parsed.hostname !== '127.0.0.1' || !parsed.port || parsed.username || parsed.password) {
    throw new Error('Invalid Ark reader address')
  }
  return parsed.href
}

export function unavailableArkStatus(error: string): ArkStatus {
  return {
    state: 'error',
    runtimeInstalled: false,
    packs: [],
    progress: null,
    error,
    serverUrl: null,
    starting: false,
  }
}

/** 非 macOS：清单里只有 macOS 的 kiwix-serve，不显示下载入口。 */
export function unsupportedArkStatus(): ArkStatus {
  return { state: 'unsupported', runtimeInstalled: false, packs: [], progress: null, error: null, serverUrl: null, starting: false }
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
  private catalog: Catalog = { items: [], needs_restart: false }
  private readonly listeners = new Set<(status: ArkStatus) => void>()
  private task: AbortController | null = null
  private finished: Promise<void> = Promise.resolve()
  private progress: ArkProgress | null = null
  private lastError: string | null = null
  private runtimeInstalled = false
  private serverUrl: string | null = null
  private watching = false
  private openTail: Promise<void> = Promise.resolve()
  private readonly holders = new Set<ArkHolder>()
  private lease: string | null = null
  private renewTimer: ReturnType<typeof setInterval> | null = null
  private rising: Promise<string> | null = null
  /** 阅读器窗口是否开着（由 openNow 打开、主进程报告关闭）。 */
  private readerWindow = false
  private starting = false

  constructor(private readonly deps: ArkComponentDeps) {}

  private async request<T>(method: 'GET' | 'POST' | 'DELETE', path: string, body?: unknown): Promise<T> {
    const opts = method === 'GET' ? {} : { timeoutMs: 300_000 }
    let result
    // 日常档：内容下载/取消、ensure。不弹确认。
    if (method === 'POST' && (path.startsWith(collection + '/') || path === ensurePath)) {
      const conn = this.deps.connection()
      if (!conn) throw new Error('Backend daemon is not ready')
      const req = body === undefined ? { method, path } : { method, path, body }
      result = await (this.deps.send ?? proxyRequest)(conn, req, opts)
    } else {
      result = await sendElevating({ method, path }, opts, this.deps)
    }
    if (!result.ok) {
      const body = result.data as components['schemas']['Error'] | null
      throw new Error(body?.error?.message ?? `Ark HTTP ${result.status}`)
    }
    return result.data as T
  }

  private async refresh(): Promise<boolean> {
    const list = await this.request<components['schemas']['ComponentList']>('GET', '/api/v1/components')
    const ark = list.components.find((item) => item.id === 'ark')
    // Service-mode component rows omit form. The reader address is the kernel's
    // `ui.url` on either kind of row; the desktop never builds it.
    if (!ark || ('form' in ark ? ark.form !== 'resident' : !this.deps.elevation())) {
      throw new Error('Ark is unavailable')
    }
    this.serverUrl = ark.state === 'ready' && ark.ui ? readerUrl(ark.ui.url) : null
    // `stopping`：内核正在停（比如空闲自动停），ensure 会排在它后面重新起。
    this.runtimeInstalled = INSTALLED_STATES.includes(ark.state)
    this.catalog = await this.request('GET', collection)
    return ark.state === 'ready'
  }

  private async changeRuntime(action: keyof typeof lifecycle): Promise<void> {
    const result = await this.request<components['schemas']['ComponentLifecycleResult']>('POST', `/api/v1/components/ark/${action}`)
    if (result.id !== 'ark') throw new Error('Unexpected Ark response')
    if (action === 'install') await this.untilInstalled(result.state)
    else if (result.state !== lifecycle[action]) throw new Error('Unexpected Ark response')
    this.serverUrl = null
    this.runtimeInstalled = true
  }

  /** 安装在内核后台进行：查组件行直到不再是 installing；失败时带上内核的 reason。 */
  private async untilInstalled(state: string): Promise<void> {
    let seen = ''
    let changedAt = Date.now()
    for (;;) {
      if (INSTALLED_STATES.includes(state)) return
      if (state !== 'installing') throw new Error('Ark install failed')
      await new Promise(resolve => setTimeout(resolve, INSTALL_POLL_MS))
      const list = await this.request<components['schemas']['ComponentList']>('GET', '/api/v1/components')
      const ark = list.components.find((item) => item.id === 'ark')
      if (!ark) throw new Error('Ark is unavailable')
      if (ark.state === 'failed' && 'reason' in ark && ark.reason) throw new Error(`Ark install failed: ${ark.reason}`)
      const progress = ark.progress
      const now = `${ark.state}/${progress?.phase}/${progress?.received_bytes}/${progress?.total_bytes}`
      if (now !== seen) {
        seen = now
        changedAt = Date.now()
      } else if (ark.state === 'installing' && Date.now() - changedAt >= INSTALL_STALL_MS) {
        throw new Error('Ark install made no progress for 10 minutes; it may still be running in the background. Open Ark again later to see where it is')
      }
      if (this.progress && progress?.received_bytes !== undefined) {
        this.progress = { ...this.progress, receivedBytes: progress.received_bytes, totalBytes: progress.total_bytes ?? 0 }
        this.emit()
      }
      state = ark.state
    }
  }

  /** 调一次 ensure：没在跑就让内核去起，立即返回；顺带取得或续期租约。 */
  private async ensure(): Promise<Ensured> {
    const result = await this.request<Ensured>('POST', ensurePath, this.lease ? { lease: this.lease } : {})
    if (result.id !== 'ark') throw new Error('Unexpected Ark response')
    this.lease = result.lease ?? null
    return result
  }

  /** 等阅读器就绪，返回内核给的地址。期间状态为「正在启动」。同时只有一轮在等。 */
  private bringUp(): Promise<string> {
    this.rising ??= (async () => {
      this.starting = true
      this.emit()
      try {
        const deadline = Date.now() + READY_WAIT_MS
        let starts = 0
        for (;;) {
          const result = await this.ensure()
          if (result.state === 'ready' && result.ui) {
            this.serverUrl = readerUrl(result.ui.url)
            return this.serverUrl
          }
          if (result.state !== 'starting') throw new Error('Ark is not ready')
          // 第二次还要重新起，说明上一次没起来。
          if (result.started && ++starts > 1) throw new Error('Ark failed to start')
          if (Date.now() >= deadline) throw new Error('Ark did not become ready in time')
          await new Promise(resolve => setTimeout(resolve, READY_POLL_MS))
        }
      } finally {
        this.starting = false
        this.rising = null
        this.emit()
      }
    })()
    return this.rising
  }

  private canRun(): boolean {
    return this.runtimeInstalled && this.catalog.items.some(pack => pack.installed)
  }

  private hold(who: ArkHolder): void {
    this.holders.add(who)
    this.renewTimer ??= setInterval(() => {
      // 续期失败不打扰界面：下一轮再续，过期了内核按空闲处理。
      if (this.lease) void this.ensure().catch(() => undefined)
    }, RENEW_MS)
  }

  /** 方舟页面打开：有可读的资料就让内核把阅读器起起来，并在页面开着期间持有租约。 */
  async enter(who: ArkHolder = 'page'): Promise<ArkStatus> {
    this.hold(who)
    try {
      if (!this.task) await this.refresh()
      if (this.canRun() && !this.catalog.needs_restart) {
        void this.bringUp().catch((error: unknown) => {
          this.lastError = (error as Error).message
          this.emit()
        })
      }
    } catch (error) {
      return unavailableArkStatus((error as Error).message)
    }
    return this.snapshot()
  }

  /** 页面或阅读器窗口关闭：都不在用了就把租约还回去，之后由内核按空闲停掉。 */
  async leave(who: ArkHolder = 'page'): Promise<void> {
    this.holders.delete(who)
    if (this.holders.size) return
    if (this.renewTimer) clearInterval(this.renewTimer)
    this.renewTimer = null
    await this.rising?.catch(() => undefined)
    // 等的这一会儿里又有人用上了（比如阅读器窗口打开）：租约是它的，不动。
    if (this.holders.size) return
    const lease = this.lease
    this.lease = null
    if (lease) {
      await this.request('POST', ensurePath, { lease, release: true }).catch(() => undefined)
    }
  }

  /** 主进程报告阅读器窗口关了。只有当前那个窗口关闭才算数。 */
  async readerClosed(): Promise<void> {
    this.readerWindow = false
    await this.leave('reader')
  }

  onProgress(cb: (status: ArkStatus) => void): () => void {
    this.listeners.add(cb)
    return () => { this.listeners.delete(cb) }
  }

  async status(): Promise<ArkStatus> {
    if (!this.task) {
      try {
        await this.refresh()
        const active = this.catalog.items.find(p => p.id === this.catalog.download?.item)
        if (active && !this.task) this.start([{ kind: 'pack', pack: active, watching: true }])
      } catch (error) {
        return unavailableArkStatus((error as Error).message)
      }
    }
    return this.snapshot()
  }

  private snapshot(): ArkStatus {
    const runtimeInstalled = this.runtimeInstalled
    const packs = this.catalog.items.map(packView)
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
      starting: this.starting,
    }
  }

  installDefault(): Promise<ArkStatus> {
    return this.install()
  }

  installPack(id: string): Promise<ArkStatus> {
    return this.install(id)
  }

  async removePack(id: string): Promise<ArkStatus> {
    if (this.task) return this.snapshot()
    try {
      await this.refresh()
      if (!this.catalog.items.some(pack => pack.id === id)) throw new Error(`unknown ark pack: ${id}`)
      this.catalog = await this.request('DELETE', `${collection}/${id}`)
      this.lastError = null
    } catch (error) {
      this.lastError = (error as Error).message
    }
    this.emit()
    return this.snapshot()
  }

  private async install(id?: string): Promise<ArkStatus> {
    const current = await this.status()
    if (this.task || !current.packs.length) return current
    const packs = current.packs.filter(pack => id === undefined ? pack.default : pack.id === id)
    if (!packs.length) return unavailableArkStatus(`unknown ark pack: ${id}`)
    this.lastError = null
    const items: WorkItem[] = []
    if (!this.runtimeInstalled) items.push({ kind: 'runtime' })
    for (const pack of packs) {
      if (!pack.installed) items.push({ kind: 'pack', pack })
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
    this.task?.abort(this.watching ? 'detach' : 'cancel')
    if (this.renewTimer) clearInterval(this.renewTimer)
    this.renewTimer = null
  }

  private start(items: WorkItem[]): void {
    const ctrl = new AbortController()
    this.task = ctrl
    this.watching = items[0].kind === 'pack' && !!items[0].watching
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
          else if (!await this.followPack(item.pack.id, ctrl.signal)) return
        } catch (err) {
          this.lastError = err instanceof Error ? err.message : 'Ark download failed'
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

  private async followPack(id: string, signal: AbortSignal): Promise<boolean> {
    if (!this.watching) this.catalog = await this.request('POST', `${collection}/${id}/download`)
    let cancellationSent = false
    while (this.catalog.download?.item === id) {
      const { received_bytes, total_bytes } = this.catalog.download
      if (this.progress) {
        this.progress = { ...this.progress, receivedBytes: received_bytes, totalBytes: total_bytes }
        this.emit()
      }
      if (signal.aborted && signal.reason === 'detach') return false
      if (signal.aborted && !cancellationSent) {
        this.catalog = await this.request('POST', `${collection}/${id}/cancel`)
        cancellationSent = true
      } else {
        await new Promise(resolve => setTimeout(resolve, 300))
        this.catalog = await this.request('GET', collection)
      }
    }
    if (this.catalog.last_error?.item === id) throw new Error(this.catalog.last_error.message)
    return this.catalog.items.some(pack => pack.id === id && pack.installed)
  }

  private async openNow(): Promise<ArkStatus> {
    try {
      const running = await this.refresh()
      if (!this.runtimeInstalled || !this.catalog.items.some(pack => pack.installed)) {
        throw new Error('Ark is not ready')
      }
      // The reader reads its list of content files only at startup.
      if (running && this.catalog.needs_restart) await this.changeRuntime('stop')
      // The reader window holds the lease from here until main reports it closed.
      this.hold('reader')
      const url = await this.bringUp()
      this.lastError = null
      // 等就绪期间旧窗口可能已经关掉并放了手：要打开的窗口在这里重新持有，
      // 与打开之间没有 await。
      this.hold('reader')
      this.readerWindow = true
      this.deps.openWindow(url)
    } catch (error) {
      this.lastError = (error as Error).message
      if (!this.readerWindow) await this.leave('reader')
    }
    this.emit()
    return this.snapshot()
  }

  private emit(): void {
    const status = this.snapshot()
    for (const cb of this.listeners) cb(status)
  }
}
