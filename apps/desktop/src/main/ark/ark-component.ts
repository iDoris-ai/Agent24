import type { components } from '@agent24/api-client'
import type { ArkPackView, ArkProgress, ArkState, ArkStatus } from '../../shared/ark-types'
import { proxyRequest } from '../backend-proxy'
import { sendElevating, type ElevatingDeps } from '../elevated-request'

export interface ArkComponentDeps extends ElevatingDeps {
  openWindow: (url: string) => void
}

type Catalog = components['schemas']['ComponentContentStatus']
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

const lifecycle = { install: 'installed', start: 'ready', stop: 'stopped' } as const

function readerUrl(port: unknown): string {
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error('Invalid Ark reader port')
  }
  return `http://127.0.0.1:${port}/`
}

export function unavailableArkStatus(error: string): ArkStatus {
  return {
    state: 'error',
    runtimeInstalled: false,
    packs: [],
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

  constructor(private readonly deps: ArkComponentDeps) {}

  private async request<T>(method: 'GET' | 'POST' | 'DELETE', path: string): Promise<T> {
    const opts = method === 'GET' ? {} : { timeoutMs: 300_000 }
    let result
    if (method === 'POST' && path.startsWith(collection + '/')) {
      const conn = this.deps.connection()
      if (!conn) throw new Error('Backend daemon is not ready')
      result = await (this.deps.send ?? proxyRequest)(conn, { method, path }, opts)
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
    // Service-mode component rows omit form and port. Only a lifecycle
    // response can supply the reader port on that connection.
    if (!ark || ('form' in ark ? ark.form !== 'resident' : !this.deps.elevation())) {
      throw new Error('Ark is unavailable')
    }
    if (ark.state !== 'ready') this.serverUrl = null
    else if ('form' in ark) this.serverUrl = readerUrl(ark.detail?.port)
    this.runtimeInstalled = ['installed', 'ready', 'stopped'].includes(ark.state)
    this.catalog = await this.request('GET', collection)
    return ark.state === 'ready'
  }

  private async changeRuntime(action: keyof typeof lifecycle): Promise<void> {
    const result = await this.request<components['schemas']['ComponentLifecycleResult']>('POST', `/api/v1/components/ark/${action}`)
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
      // Kiwix reads its list of ZIM files only at startup.
      if (running && (this.catalog.needs_restart || !this.serverUrl)) await this.changeRuntime('stop')
      if (!this.serverUrl) await this.changeRuntime('start')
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
