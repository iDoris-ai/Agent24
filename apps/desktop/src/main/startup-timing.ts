// Real marks for one desktop launch. The clock is monotonic (`performance.now`
// in the main process). The first time a mark is recorded wins.

export const STARTUP_MARKS = ['whenReady', 'ready-to-show', 'backend-ready'] as const

export type StartupMarkName = (typeof STARTUP_MARKS)[number]

export interface StartupMark {
  name: StartupMarkName
  at: number
}

export interface StartupTiming {
  mark(name: StartupMarkName, at?: number): void
  at(name: StartupMarkName): number | null
  /** Milliseconds from `from` to `to`. Null when either mark is missing. */
  elapsed(from: StartupMarkName, to: StartupMarkName): number | null
  marks(): StartupMark[]
}

export function createStartupTiming(now: () => number = () => performance.now()): StartupTiming {
  const recorded: StartupMark[] = []
  return {
    mark(name, at = now()) {
      if (recorded.some((mark) => mark.name === name)) return
      recorded.push({ name, at })
    },
    at(name) {
      return recorded.find((mark) => mark.name === name)?.at ?? null
    },
    elapsed(from, to) {
      const start = recorded.find((mark) => mark.name === from)
      const end = recorded.find((mark) => mark.name === to)
      if (!start || !end) return null
      return end.at - start.at
    },
    marks() {
      return recorded.map((mark) => ({ ...mark }))
    },
  }
}

export const startupTiming = createStartupTiming()

/** Show the window, then run `work` on a later turn. Synchronous startup IO
 *  in `work` must not run on the turn that shows the first frame. */
export function runAfterWindowShown(
  show: () => void,
  work: () => void,
  schedule: (fn: () => void) => void = setImmediate,
): void {
  show()
  schedule(work)
}
