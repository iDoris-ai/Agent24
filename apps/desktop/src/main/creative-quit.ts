// Electron converts SIGTERM / SIGINT / SIGHUP into app.quit(); hook only before-quit and will-quit.
/** before-quit waits at most this long for the sidecars main still hosts (WeKnora Lite) to stop. */
export const CREATIVE_QUIT_STOP_BUDGET_MS = 22_000

/**
 * Wait for `service.stop()` for at most `budgetMs`; never rejects. Resolves `true` when the stop
 * finished inside the budget. before-quit uses this so a stuck tree cannot hold the app open.
 */
export async function stopWithin(service: { stop: () => Promise<unknown> }, budgetMs: number): Promise<boolean> {
  let timer: NodeJS.Timeout | undefined
  try {
    return await Promise.race([
      service.stop().then(() => true, () => false),
      new Promise<boolean>((resolve) => { timer = setTimeout(() => resolve(false), budgetMs) }),
    ])
  } finally {
    if (timer) clearTimeout(timer)
  }
}


export function createCreativeShutdown(deps: {
  prepare: () => void
  stop: () => Promise<void>
  cleanup: () => void
  quit: () => void
}) {
  let shutdown: Promise<void> | undefined
  let done = false
  const run = (): Promise<void> => {
    shutdown ??= Promise.resolve().then(async () => {
      try {
        // A failing teardown step must not skip stopping the hosted sidecars.
        try { deps.prepare() } catch (error) { console.error('[main] quit preparation failed', error) }
        if (!await stopWithin({ stop: deps.stop }, CREATIVE_QUIT_STOP_BUDGET_MS)) {
          console.warn(`[main] hosted sidecars did not stop cleanly within ${CREATIVE_QUIT_STOP_BUDGET_MS} ms`)
        }
      } finally {
        try { deps.cleanup() } finally { done = true }
      }
    })
    return shutdown
  }
  const quit = (event: { preventDefault: () => void }): void => {
    if (done) return
    event.preventDefault()
    const started = shutdown !== undefined
    const stopping = run()
    if (!started) void stopping.finally(() => deps.quit()).catch(() => {})
  }
  return {
    beforeQuit: quit,
    willQuit: quit,
  }
}
