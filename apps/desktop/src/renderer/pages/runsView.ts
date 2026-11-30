// How the Activity list is cut up: which runs a filter keeps, and which
// heading each run sits under.
import type { Run, RunStatus } from './agent/api'

export type RunFilter = 'all' | 'active' | 'failed' | 'completed'
export const RUN_FILTERS: readonly RunFilter[] = ['all', 'active', 'failed', 'completed']

function unfinished(status: RunStatus): boolean {
  return status === 'queued' || status === 'running' || status === 'awaiting_approval'
}

function parsedMs(iso: string | null | undefined): number | null {
  if (!iso) return null
  const n = Date.parse(iso)
  return Number.isNaN(n) ? null : n
}

function localYmd(d: Date): string {
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${y}-${m}-${day}`
}

/** `active` is every run that has not ended (queued, running, awaiting_approval). */
export function matchesFilter(status: RunStatus, filter: RunFilter): boolean {
  if (filter === 'all') return true
  if (filter === 'active') return unfinished(status)
  if (filter === 'failed') return status === 'failed'
  if (filter === 'completed') return status === 'completed'
  return false
}

export interface RunGroup {
  /** 'active', 'today', 'yesterday', or a local calendar day as YYYY-MM-DD ('unknown' if unreadable). */
  key: string
  runs: Run[]
}

/** Runs that have not ended come first under 'active'; the rest by the local day
 *  of `created_at`. Input order (newest first) is kept; no empty groups. */
export function groupRuns(runs: readonly Run[], now = new Date()): RunGroup[] {
  const today = localYmd(now)
  const yesterday = localYmd(new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1))
  const active: Run[] = []
  const restKeys: string[] = []
  const rest = new Map<string, Run[]>()

  for (const run of runs) {
    if (unfinished(run.status)) {
      active.push(run)
      continue
    }
    const created = parsedMs(run.created_at)
    let key = 'unknown'
    if (created != null) {
      const day = localYmd(new Date(created))
      key = day === today ? 'today' : day === yesterday ? 'yesterday' : day
    }
    const bucket = rest.get(key)
    if (bucket) bucket.push(run)
    else {
      rest.set(key, [run])
      restKeys.push(key)
    }
  }

  const groups: RunGroup[] = []
  if (active.length > 0) groups.push({ key: 'active', runs: active })
  for (const key of restKeys) groups.push({ key, runs: rest.get(key)! })
  return groups
}

/** Whole seconds from started_at (else created_at) to ended_at; null if not ended or unreadable. */
export function runSeconds(run: Pick<Run, 'created_at' | 'started_at' | 'ended_at'>): number | null {
  const end = parsedMs(run.ended_at)
  if (end == null) return null
  const start = parsedMs(run.started_at) ?? parsedMs(run.created_at)
  if (start == null) return null
  return Math.max(0, Math.floor((end - start) / 1000))
}
