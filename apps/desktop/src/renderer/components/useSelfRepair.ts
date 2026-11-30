// The page half of self-repair (main/self-repair.ts): a page that says it is
// broken is looked into at once, without asking the user, and reopened when
// nothing is wrong any more.

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

export type SelfRepairState<R> = { state: 'idle' } | { state: 'running' } | { state: 'done'; report: R }

/**
 * `broken`: what the page shows as wrong, or null. `run`: main's repair, null
 * when it has none. `reopen`: opens the page again, called when the report
 * asks for it and the page is still broken.
 */
export function useSelfRepair<R extends { reopen: boolean }>(
  broken: string | null,
  run: (manual: boolean) => Promise<R | null> | null,
  reopen: () => void,
): { repair: SelfRepairState<R>; retry: () => void } {
  const [repair, setRepair] = useState<SelfRepairState<R>>({ state: 'idle' })
  const latest = useRef({ broken, run, reopen })
  latest.current = { broken, run, reopen }
  const turn = useRef(0)

  const start = useCallback((manual: boolean) => {
    const mine = ++turn.current
    const work = latest.current.run(manual)
    setRepair({ state: work ? 'running' : 'idle' })
    const done = (report: R | null): void => {
      if (mine !== turn.current) return
      if (report === null) { setRepair({ state: 'idle' }); return }
      if (report.reopen && latest.current.broken !== null) {
        setRepair({ state: 'idle' })
        latest.current.reopen()
      } else {
        setRepair({ state: 'done', report })
      }
    }
    work?.then(done, () => done(null))
  }, [])

  // Before paint: the plain message must not flash ahead of the check.
  useLayoutEffect(() => {
    if (broken !== null) start(false)
  }, [broken, start])
  useEffect(() => () => { turn.current++ }, [])

  return { repair, retry: () => start(true) }
}
