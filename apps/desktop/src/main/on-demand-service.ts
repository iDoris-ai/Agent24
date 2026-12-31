// 按需服务（COMPONENT-SPEC-v1 甲.1 形态 2、`start: on_demand`）的桌面端客户端：
// 方舟与 Open Design 共用。内核负责下载、校验、起停与端口；这里只做四件事：
//   - install：发起安装（内核立即返回 installing），按间隔查组件行直到装完或失败；
//   - ensure：让内核把服务起起来，直到就绪，取内核给的 `ui.url`；
//   - 租约：有人在用时持有并定期续期，都不用了就还回去，之后由内核按空闲停掉；
//   - 请求：ensure 走日常档，其余经 sendElevating（服务模式下需要时由内核弹确认）。
// 模块之间的差异只来自内核给的数据（组件行、ensure 的回答），这里不写任何模块细节。
import type { components } from '@agent24/api-client'
import { proxyRequest } from './backend-proxy'
import { sendElevating, type ElevatingDeps } from './elevated-request'

type Ensured = components['schemas']['ComponentEnsureResult']
type Lifecycle = components['schemas']['ComponentLifecycleResult']
export type ComponentRow = components['schemas']['ComponentList']['components'][number]
export type InstallProgress = components['schemas']['ComponentInstallProgress']

/** 运行时已装好的组件状态。 */
export const INSTALLED_STATES: readonly string[] = ['installed', 'starting', 'ready', 'stopping', 'stopped']

export interface OnDemandNames {
  /** 错误信息里的模块名，如 'Ark'。 */
  label: string
  /** 地址不合格时的说法，如 'Ark reader address'。 */
  address: string
}

export interface OnDemandTiming {
  /** 租约续期间隔；内核那边 150 秒不续就算放手。 */
  renewMs: number
  readyPollMs: number
  readyWaitMs: number
  /** 内核在后台安装，这里按此间隔查组件行。 */
  installPollMs: number
}

export const DEFAULT_ON_DEMAND_TIMING: OnDemandTiming = {
  renewMs: 60_000,
  readyPollMs: 300,
  readyWaitMs: 90_000,
  installPollMs: 500,
}

/** 退出时还租约最多等这么久。 */
export const QUIT_RELEASE_WAIT_MS = 3_000

/** 组件行的安装进度（状态、阶段与字节数）连续这么久完全不变，就不再等（不是总时长上限）。 */
export const INSTALL_STALL_MS = 10 * 60_000

/** 安装失败。`reason` 是内核的固定码；精简视图（服务模式）里拿不到，为 null。 */
export class InstallFailedError extends Error {
  constructor(message: string, readonly reason: string | null) {
    super(message)
  }
}

/** 安装进度 10 分钟没变，不再等；内核那边的安装可能仍在后台进行。 */
export class InstallStalledError extends Error {}

/** 服务地址只认内核给的 `ui.url`，且必须是本机回环上的 http 地址。 */
export function loopbackUrl(url: unknown, what: string): string {
  let parsed: URL | null = null
  try { parsed = typeof url === 'string' ? new URL(url) : null } catch { parsed = null }
  if (!parsed || parsed.protocol !== 'http:' || parsed.hostname !== '127.0.0.1' || !parsed.port || parsed.username || parsed.password) {
    throw new Error(`Invalid ${what}`)
  }
  return parsed.href
}

/** 组件行里的失败原因；精简视图没有这个字段。 */
export function rowReason(row: ComponentRow): string | null {
  return 'reason' in row && typeof row.reason === 'string' && row.reason ? row.reason : null
}

export class OnDemandService<H extends string> {
  private lease: string | null = null
  private readonly holders = new Set<H>()
  private renewTimer: ReturnType<typeof setInterval> | null = null
  private rising: Promise<string> | null = null
  /** 退出时已还过租约：之后才回来的 ensure 拿到的租约当场还掉，不再写回、不再续期。 */
  private closed = false
  private startingNow = false
  private readonly ensurePath: string

  constructor(
    readonly id: string,
    private readonly deps: ElevatingDeps,
    private readonly names: OnDemandNames,
    /** 「正在启动」变化时调用（界面据此刷新）。 */
    private readonly onStartingChange: () => void = () => undefined,
    private readonly timing: OnDemandTiming = DEFAULT_ON_DEMAND_TIMING,
  ) {
    this.ensurePath = `/api/v1/components/${id}/ensure`
  }

  /** 内核正在启动服务，还没就绪。 */
  get starting(): boolean {
    return this.startingNow
  }

  /** `everyday`：日常档，直接发、不弹确认；否则经 sendElevating。 */
  async request<T>(method: 'GET' | 'POST' | 'DELETE', path: string, body?: unknown, everyday = false): Promise<T> {
    const opts = method === 'GET' ? {} : { timeoutMs: 300_000 }
    let result
    if (everyday) {
      const conn = this.deps.connection()
      if (!conn) throw new Error('Backend daemon is not ready')
      const req = body === undefined ? { method, path } : { method, path, body }
      result = await (this.deps.send ?? proxyRequest)(conn, req, opts)
    } else {
      result = await sendElevating({ method, path }, opts, this.deps)
    }
    if (!result.ok) {
      const data = result.data as components['schemas']['Error'] | null
      throw new Error(data?.error?.message ?? `${this.names.label} HTTP ${result.status}`)
    }
    return result.data as T
  }

  /** 本模块的组件行。没有、或不是内核按锁托管的常驻服务，就算不可用。
   * 服务模式下的精简行不带 `form`：此时只在有服务模式凭据时接受。 */
  async row(): Promise<ComponentRow> {
    const list = await this.request<components['schemas']['ComponentList']>('GET', '/api/v1/components')
    const row = list.components.find((item) => item.id === this.id)
    if (!row || ('form' in row ? row.form !== 'resident' : !this.deps.elevation())) {
      throw new Error(`${this.names.label} is unavailable`)
    }
    return row
  }

  /** 发起安装并等到装完。`onProgress` 收到组件行里的 `progress`。 */
  async install(onProgress?: (progress: InstallProgress) => void): Promise<void> {
    const result = await this.request<Lifecycle>('POST', `/api/v1/components/${this.id}/install`)
    if (result.id !== this.id) throw new Error(`Unexpected ${this.names.label} response`)
    await this.untilInstalled(result.state, onProgress)
  }

  /** 查组件行直到不再是 installing；失败时带上内核的 reason（拿得到的话）。 */
  async untilInstalled(state: string, onProgress?: (progress: InstallProgress) => void): Promise<void> {
    let reason: string | null = null
    let seen = ''
    let changedAt = Date.now()
    for (;;) {
      if (INSTALLED_STATES.includes(state)) return
      if (state !== 'installing') throw new InstallFailedError(`${this.names.label} install failed`, reason)
      await new Promise(resolve => setTimeout(resolve, this.timing.installPollMs))
      const list = await this.request<components['schemas']['ComponentList']>('GET', '/api/v1/components')
      const row = list.components.find((item) => item.id === this.id)
      if (!row) throw new Error(`${this.names.label} is unavailable`)
      reason = row.state === 'failed' ? rowReason(row) : null
      if (reason) throw new InstallFailedError(`${this.names.label} install failed: ${reason}`, reason)
      const progress = row.progress
      const now = `${row.state}/${progress?.phase}/${progress?.received_bytes}/${progress?.total_bytes}`
      if (now !== seen) {
        seen = now
        changedAt = Date.now()
      } else if (row.state === 'installing' && Date.now() - changedAt >= INSTALL_STALL_MS) {
        throw new InstallStalledError(`${this.names.label} install made no progress for 10 minutes; it may still be running in the background. Open ${this.names.label} again later to see where it is`)
      }
      if (row.progress) onProgress?.(row.progress)
      state = row.state
    }
  }

  /** 调一次 ensure：没在跑就让内核去起，立即返回；顺带取得或续期租约。 */
  async ensure(): Promise<Ensured> {
    const result = await this.request<Ensured>('POST', this.ensurePath, this.lease ? { lease: this.lease } : {}, true)
    if (result.id !== this.id) throw new Error(`Unexpected ${this.names.label} response`)
    if (this.closed) {
      // 退出时这一轮还悬着，回来时租约已还过一次：这份新的也还掉，不写回，也不再往下等。
      if (result.lease) await this.releaseLease(result.lease)
      throw new Error(`${this.names.label} is shutting down`)
    }
    this.lease = result.lease ?? null
    return result
  }

  /** 等服务就绪，返回内核给的地址。期间「正在启动」。同时只有一轮在等。 */
  bringUp(): Promise<string> {
    this.rising ??= (async () => {
      this.startingNow = true
      this.onStartingChange()
      try {
        const deadline = Date.now() + this.timing.readyWaitMs
        let starts = 0
        for (;;) {
          const result = await this.ensure()
          if (result.state === 'ready' && result.ui) return loopbackUrl(result.ui.url, this.names.address)
          if (result.state !== 'starting') throw new Error(`${this.names.label} is not ready`)
          // 第二次还要重新起，说明上一次没起来。
          if (result.started && ++starts > 1) throw new Error(`${this.names.label} failed to start`)
          if (Date.now() >= deadline) throw new Error(`${this.names.label} did not become ready in time`)
          await new Promise(resolve => setTimeout(resolve, this.timing.readyPollMs))
        }
      } finally {
        this.startingNow = false
        this.rising = null
        this.onStartingChange()
      }
    })()
    return this.rising
  }

  /** 有人在用：持有租约并定期续期。 */
  hold(who: H): void {
    if (this.closed) return
    this.holders.add(who)
    this.renewTimer ??= setInterval(() => {
      // 续期失败不打扰界面：下一轮再续，过期了内核按空闲处理。
      if (this.lease) void this.ensure().catch(() => undefined)
    }, this.timing.renewMs)
  }

  /** 现在是否有人在用。 */
  holding(): boolean {
    return this.holders.size > 0
  }

  /** 某个使用者不用了：都不在用时把租约还回去，之后由内核按空闲停掉。 */
  async leave(who: H): Promise<void> {
    this.holders.delete(who)
    if (this.holders.size) return
    if (this.renewTimer) clearInterval(this.renewTimer)
    this.renewTimer = null
    await this.rising?.catch(() => undefined)
    // 等的这一会儿里又有人用上了：租约是它的，不动。
    if (this.holders.size) return
    const lease = this.lease
    this.lease = null
    if (lease) await this.releaseLease(lease)
  }

  private releaseLease(lease: string): Promise<unknown> {
    return this.request('POST', this.ensurePath, { lease, release: true }, true).catch(() => undefined)
  }

  /** 退出时：停掉续期（租约到期后内核按空闲处理）。 */
  shutdown(): void {
    if (this.renewTimer) clearInterval(this.renewTimer)
    this.renewTimer = null
  }

  /** 退出时停掉续期并把租约还回去，最多等 `waitMs`（还不上就由内核按租约到期处理）。 */
  async shutdownReleasing(waitMs = QUIT_RELEASE_WAIT_MS): Promise<void> {
    this.closed = true
    this.shutdown()
    this.holders.clear()
    const lease = this.lease
    this.lease = null
    if (!lease) return
    let timer: ReturnType<typeof setTimeout> | undefined
    await Promise.race([
      this.releaseLease(lease),
      new Promise<void>((resolve) => { timer = setTimeout(resolve, waitMs) }),
    ])
    clearTimeout(timer)
  }
}
