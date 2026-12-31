import type { components } from '@agent24/api-client'
import type { ArkPackView, ArkProgress, ArkState, ArkStatus } from '../../shared/ark-types'
import type { ElevatingDeps } from '../elevated-request'
import { INSTALLED_STATES, OnDemandService, loopbackUrl } from '../on-demand-service'

export interface ArkComponentDeps extends ElevatingDeps {
  openWindow: (url: string) => void
}

type Catalog = components['schemas']['ComponentContentStatus']
/** 谁在用阅读器：方舟页面开着，或阅读器窗口开着。 */
export type ArkHolder = 'page' | 'reader'
type WorkItem = { kind: 'runtime' } | { kind: 'pack'; pack: { id: string; bytes: number }; watching?: boolean }
const collection = '/api/v1/components/ark/content'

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
  return loopbackUrl(url, 'Ark reader address')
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
  /** 阅读器窗口是否开着（由 openNow 打开、主进程报告关闭）。 */
  private readerWindow = false
  /** 安装、ensure、租约：与 Open Design 共用的按需服务客户端。 */
  private readonly service: OnDemandService<ArkHolder>

  constructor(private readonly deps: ArkComponentDeps) {
    this.service = new OnDemandService<ArkHolder>('ark', deps, { label: 'Ark', address: 'Ark reader address' }, () => this.emit())
  }

  private request<T>(method: 'GET' | 'POST' | 'DELETE', path: string, body?: unknown): Promise<T> {
    // 日常档：内容下载/取消。不弹确认。
    return this.service.request<T>(method, path, body, method === 'POST' && path.startsWith(collection + '/'))
  }

  private async refresh(): Promise<boolean> {
    // Service-mode component rows omit form. The reader address is the kernel's
    // `ui.url` on either kind of row; the desktop never builds it.
    const ark = await this.service.row()
    this.serverUrl = ark.state === 'ready' && ark.ui ? readerUrl(ark.ui.url) : null
    // `stopping`：内核正在停（比如空闲自动停），ensure 会排在它后面重新起。
    this.runtimeInstalled = INSTALLED_STATES.includes(ark.state)
    this.catalog = await this.request('GET', collection)
    return ark.state === 'ready'
  }

  private async changeRuntime(action: keyof typeof lifecycle): Promise<void> {
    if (action === 'install') {
      await this.service.install((progress) => {
        if (this.progress && progress.received_bytes !== undefined) {
          this.progress = { ...this.progress, receivedBytes: progress.received_bytes, totalBytes: progress.total_bytes ?? 0 }
          this.emit()
        }
      })
    } else {
      const result = await this.request<components['schemas']['ComponentLifecycleResult']>('POST', `/api/v1/components/ark/${action}`)
      if (result.id !== 'ark' || result.state !== lifecycle[action]) throw new Error('Unexpected Ark response')
    }
    this.serverUrl = null
    this.runtimeInstalled = true
  }

  /** 等阅读器就绪，返回内核给的地址。期间状态为「正在启动」。同时只有一轮在等。 */
  private async bringUp(): Promise<string> {
    this.serverUrl = readerUrl(await this.service.bringUp())
    this.emit()
    return this.serverUrl
  }

  private canRun(): boolean {
    return this.runtimeInstalled && this.catalog.items.some(pack => pack.installed)
  }

  private hold(who: ArkHolder): void {
    this.service.hold(who)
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
  leave(who: ArkHolder = 'page'): Promise<void> {
    return this.service.leave(who)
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
      starting: this.service.starting,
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

  /** 退出时：停掉进行中的下载，停续期并还租约（最多等 3 秒）。 */
  shutdown(): Promise<void> {
    this.task?.abort(this.watching ? 'detach' : 'cancel')
    return this.service.shutdownReleasing()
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
