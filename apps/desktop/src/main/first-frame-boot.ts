// First paint gates the heavy startup (bundled modules, daemon, tray). The
// wait is bounded and idempotent: the first ready-to-show, a main-frame load
// failure, or the timeout releases it once. A normal show still runs startup
// on the following turn, so that work is not on the turn that paints.

import { runAfterWindowShown } from './startup-timing'

/** How long the first paint may take before deferred startup proceeds anyway. */
export const FIRST_FRAME_BOUND_MS = 10_000

export type FirstFrameReason = 'shown' | 'timeout' | 'failed'

export interface FirstFrameTimers {
  setTimer(fn: () => void, ms: number): unknown
  clearTimer(handle: unknown): void
  schedule(fn: () => void): void
}

export interface FirstFramePaint {
  /** `ready-to-show`: show now, continue startup on the next turn. */
  shown(): void
  /** Main-frame load failed: show and release startup. */
  failed(): void
}

export interface FirstFrameWait {
  /** Later binds replace the window a timeout shows. Each window shows at most once. */
  bind(show: () => void): FirstFramePaint
  /** Resolves once, whichever release lands first. */
  released: Promise<FirstFrameReason>
}

export function createFirstFrameWait(options?: {
  timeoutMs?: number
  timers?: Partial<FirstFrameTimers>
}): FirstFrameWait {
  const timeoutMs = options?.timeoutMs ?? FIRST_FRAME_BOUND_MS
  const setTimer = options?.timers?.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms))
  const clearTimer = options?.timers?.clearTimer ?? ((handle: unknown) => {
    clearTimeout(handle as ReturnType<typeof setTimeout>)
  })
  const schedule = options?.timers?.schedule ?? ((fn: () => void) => { setImmediate(fn) })

  let settled = false
  let resolve!: (reason: FirstFrameReason) => void
  const released = new Promise<FirstFrameReason>((done) => { resolve = done })
  let showLatest: () => void = () => {}

  const timer = setTimer(() => {
    if (settled) return
    settled = true
    try { showLatest() } catch { /* a show failure still releases startup */ }
    resolve('timeout')
  }, timeoutMs)

  return {
    bind(show) {
      let showed = false
      const onceShow = (): void => {
        if (showed) return
        showed = true
        try { show() } catch { /* a show failure still releases startup */ }
      }
      showLatest = onceShow
      return {
        shown() {
          if (settled) {
            onceShow()
            return
          }
          settled = true
          clearTimer(timer)
          runAfterWindowShown(onceShow, () => resolve('shown'), schedule)
        },
        failed() {
          if (settled) return
          settled = true
          clearTimer(timer)
          onceShow()
          resolve('failed')
        },
      }
    },
    released,
  }
}

/**
 * Sidebar "retry start". `restart()` before `holdStartUntil` sees an open
 * gate and would spawn a daemon that has not waited for bundled modules.
 * Retry is a no-op until `install()` runs beside that gate.
 */
export function createDaemonRetry(deps: {
  restart: () => void
  refreshTray: () => void
}): { install(): void; retry(): void } {
  let installed = false
  return {
    install() {
      installed = true
    },
    retry() {
      if (!installed) return
      deps.restart()
      deps.refreshTray()
    },
  }
}
