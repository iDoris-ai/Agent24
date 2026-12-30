import { stopWithin } from './creative-quit'

/** Hard cap for a SIGTERM / SIGINT exit. Past this, app.exit runs even if a sidecar stop is stuck. */
export const SIGNAL_QUIT_BUDGET_MS = 5_000

type SignalSource = {
  on(signal: 'SIGTERM' | 'SIGINT', listener: () => void): void
  off(signal: 'SIGTERM' | 'SIGINT', listener: () => void): void
}

/**
 * SIGTERM / SIGINT exit the desktop process itself. They do not run 「完全退出」:
 * a LaunchAgent service daemon stays under launchd. Only a daemon child this
 * process spawned is reaped (`serviceMode()` is false).
 */
export function createSignalQuit(deps: {
  /** Set before app.quit() so the window close handler does not hide-and-veto. */
  markQuitting: () => void
  /** Sync teardown shared with a normal quit (views, presence). Must not stop the service daemon. */
  prepare: () => void
  /** Sidecars this process hosts. Given up after SIGNAL_QUIT_BUDGET_MS. */
  stopHosted: () => Promise<void>
  /** Daemon child this process spawned. Not called when `serviceMode()` is true. */
  stopOwnedDaemon: () => void
  serviceMode: () => boolean
  /** Timers and bridges. Not the service daemon. */
  releaseResources: () => void
  quit: () => void
  exit: (code: number) => void
}) {
  let exiting = false
  let finished = false
  const exitOnce = (): void => {
    if (finished) return
    finished = true
    try { deps.releaseResources() } catch (error) { console.error('[main] signal quit cleanup failed', error) }
    deps.exit(0)
  }
  const onSignal = (): void => {
    if (exiting) return
    exiting = true
    try { deps.markQuitting() } catch (error) { console.error('[main] signal quit mark failed', error) }
    // A failed mode check must not kill a daemon we might not own.
    let service = true
    try { service = deps.serviceMode() } catch (error) { console.error('[main] signal quit mode check failed', error) }
    if (!service) {
      try { deps.stopOwnedDaemon() } catch (error) { console.error('[main] signal quit failed to reap the owned daemon', error) }
    }
    try { deps.prepare() } catch (error) { console.error('[main] signal quit preparation failed', error) }
    const timer = setTimeout(exitOnce, SIGNAL_QUIT_BUDGET_MS)
    void stopWithin({ stop: deps.stopHosted }, SIGNAL_QUIT_BUDGET_MS).finally(() => {
      clearTimeout(timer)
      exitOnce()
    })
    try { deps.quit() } catch (error) { console.error('[main] signal quit failed to call app.quit', error) }
  }
  return {
    exiting: (): boolean => exiting,
    install(source: SignalSource): () => void {
      source.on('SIGTERM', onSignal)
      source.on('SIGINT', onSignal)
      return () => {
        source.off('SIGTERM', onSignal)
        source.off('SIGINT', onSignal)
      }
    },
  }
}
