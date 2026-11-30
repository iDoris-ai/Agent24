import { describe, expect, it } from 'vitest'
import type { Run } from './agent/api'
import { groupRuns, matchesFilter, runSeconds } from './runsView'

const run = (id: string, status: Run['status'], created: Date | string): Run => ({
  id, session_id: null, status, input: { prompt: id }, usage: { total_tokens: 1 },
  created_at: typeof created === 'string' ? created : created.toISOString(),
})

describe('runsView', () => {
  it('filters by status', () => {
    for (const s of ['queued', 'running', 'awaiting_approval'] as const) {
      expect(matchesFilter(s, 'active')).toBe(true)
      expect(matchesFilter(s, 'completed')).toBe(false)
    }
    expect(matchesFilter('cancelled', 'all')).toBe(true)
    expect(matchesFilter('cancelled', 'failed')).toBe(false)
    expect(matchesFilter('failed', 'failed')).toBe(true)
    expect(matchesFilter('completed', 'completed')).toBe(true)
  })

  it('puts unfinished runs first, then local days in the given order', () => {
    const now = new Date(2026, 10, 1, 9)
    const groups = groupRuns([
      run('a', 'completed', new Date(2026, 10, 1, 8)),
      run('b', 'running', new Date(2026, 9, 20, 8)),
      run('c', 'failed', new Date(2026, 9, 31, 23)),
      run('d', 'completed', new Date(2026, 9, 5, 1)),
      run('e', 'completed', 'nonsense'),
    ], now)
    expect(groups.map((g) => [g.key, g.runs.map((r) => r.id)])).toEqual([
      ['active', ['b']], ['today', ['a']], ['yesterday', ['c']], ['2026-10-05', ['d']], ['unknown', ['e']],
    ])
    expect(groupRuns([], now)).toEqual([])
  })

  it('measures how long a run took', () => {
    const created_at = '2026-07-24T10:00:00Z'
    expect(runSeconds({ created_at, started_at: '2026-07-24T10:00:05Z', ended_at: '2026-07-24T10:01:00Z' })).toBe(55)
    expect(runSeconds({ created_at, ended_at: '2026-07-24T10:01:00Z' })).toBe(60)
    expect(runSeconds({ created_at })).toBeNull()
    expect(runSeconds({ created_at, ended_at: 'x' })).toBeNull()
  })
})
