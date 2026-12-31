// Design 页：Open Design 由内核按锁托管的按需服务（COMPONENT-SPEC-v1 乙.5）。
// 桌面不再自己下载、起进程或选端口：进入页面时问内核（ensure），没装就显示安装入口，
// 点了才 install 并跟着组件行的 progress；装好后 ensure 到就绪，打开内核给的地址。
// 离开页面时把租约还回去，之后由内核按空闲停掉。
import type { DesignProgress, DesignStatus } from '../shared/design-types'
import type { ElevatingDeps } from './elevated-request'
import {
  DEFAULT_ON_DEMAND_TIMING,
  InstallFailedError,
  InstallStalledError,
  OnDemandService,
  loopbackUrl,
  rowReason,
  type InstallProgress,
  type OnDemandTiming,
} from './on-demand-service'

const ID = 'open-design'
const NAMES = { label: 'Open Design', address: 'Open Design address' }
/** 首次启动（内核先流式复核安装树）比方舟慢，等就绪的上限放宽。 */
export const DESIGN_TIMING: OnDemandTiming = { ...DEFAULT_ON_DEMAND_TIMING, readyWaitMs: 180_000 }

function progressView(progress: InstallProgress | undefined): DesignProgress | null {
  if (!progress) return null
  return {
    phase: progress.phase,
    receivedBytes: progress.received_bytes ?? null,
    totalBytes: progress.total_bytes ?? null,
  }
}

const message = (error: unknown): string => (error instanceof Error ? error.message : String(error))

export class DesignService {
  private readonly service: OnDemandService<'page'>
  private current: DesignStatus = { state: 'checking', progress: null, failure: null, url: null, error: null }
  private readonly listeners = new Set<(status: DesignStatus) => void>()
  private installing: Promise<void> | null = null
  /** 每次从「未就绪」进入「就绪」加一：同一端口上换了实例时，界面据此重新载入。 */
  private generation = 0

  constructor(deps: ElevatingDeps, timing: OnDemandTiming = DESIGN_TIMING) {
    this.service = new OnDemandService<'page'>(ID, deps, NAMES, () => undefined, timing)
  }

  status(): DesignStatus {
    return this.current
  }

  /** 当前就绪实例的序号（未就绪时无意义）。 */
  instance(): number {
    return this.generation
  }

  onStatus(cb: (status: DesignStatus) => void): () => void {
    this.listeners.add(cb)
    return () => { this.listeners.delete(cb) }
  }

  /** Design 页打开：页面开着期间持有租约；已装就让内核起起来。 */
  async enter(): Promise<DesignStatus> {
    this.service.hold('page')
    if (!this.installing) await this.settle()
    return this.current
  }

  /** Design 页关闭：还租约，之后由内核按空闲停掉。 */
  async leave(): Promise<void> {
    await this.service.leave('page')
  }

  /** 用户点了安装（或失败后重试）。立即返回，进度经 onStatus 推送。 */
  install(): DesignStatus {
    if (this.installing || (this.current.state !== 'absent' && this.current.state !== 'failed')) return this.current
    this.set({ state: 'installing', progress: null })
    this.installing = this.runInstall()
    return this.current
  }

  /** 退出时停掉续期并还租约（最多等 3 秒）。 */
  shutdown(): Promise<void> {
    return this.service.shutdownReleasing()
  }

  private async runInstall(): Promise<void> {
    try {
      await this.service.install((progress) => this.set({ state: 'installing', progress: progressView(progress) }))
      this.installing = null
      // 装完自动打开；页面已经离开就不起，下次进入时再起。
      if (this.service.holding()) await this.settle()
      else this.set({ state: 'checking' })
    } catch (error) {
      this.installing = null
      this.installFailed(error)
    }
  }

  /** 问内核一次：没装就看组件行决定显示什么；装了就起到就绪。 */
  private async settle(): Promise<void> {
    try {
      const first = await this.service.ensure()
      if (first.state === 'not_installed') {
        const row = await this.service.row()
        const reason = rowReason(row)
        if (row.state === 'installing') {
          this.set({ state: 'installing', progress: progressView(row.progress) })
          this.installing = this.follow()
        } else if (reason === 'platform_unsupported') this.set({ state: 'unsupported' })
        else if (row.state === 'failed') this.set({ state: 'failed', failure: reason })
        else this.set({ state: 'absent' })
        return
      }
      if (first.state === 'ready' && first.ui) {
        this.ready(loopbackUrl(first.ui.url, NAMES.address))
        return
      }
      this.set({ state: 'starting' })
      this.ready(await this.service.bringUp())
    } catch (error) {
      this.set({ state: 'error', error: message(error) })
    }
  }

  /** 安装是别处（另一个窗口、CLI、上一次打开）发起的：跟着它直到结束。 */
  private async follow(): Promise<void> {
    try {
      await this.service.untilInstalled('installing', (progress) => this.set({ state: 'installing', progress: progressView(progress) }))
      this.installing = null
      if (this.service.holding()) await this.settle()
      else this.set({ state: 'checking' })
    } catch (error) {
      this.installing = null
      this.installFailed(error)
    }
  }

  private installFailed(error: unknown): void {
    // 进度 10 分钟没变：不再等，内核那边可能仍在装；用本地码 `stalled` 显示，重试会接上内核的安装。
    if (error instanceof InstallStalledError) this.set({ state: 'failed', failure: 'stalled' })
    else if (!(error instanceof InstallFailedError)) this.set({ state: 'error', error: message(error) })
    else if (error.reason === 'platform_unsupported') this.set({ state: 'unsupported' })
    else this.set({ state: 'failed', failure: error.reason })
  }

  private ready(url: string): void {
    if (this.current.state !== 'ready' || this.current.url !== url) this.generation += 1
    this.set({ state: 'ready', url })
  }

  private set(next: Partial<DesignStatus> & Pick<DesignStatus, 'state'>): void {
    this.current = {
      state: next.state,
      progress: next.state === 'installing' ? (next.progress ?? null) : null,
      failure: next.state === 'failed' ? (next.failure ?? null) : null,
      url: next.state === 'ready' ? (next.url ?? null) : null,
      error: next.state === 'error' ? (next.error ?? null) : null,
    }
    for (const cb of this.listeners) cb(this.current)
  }
}
