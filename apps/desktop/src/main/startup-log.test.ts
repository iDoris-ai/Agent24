import path from 'node:path'
import { describe, expect, it } from 'vitest'
import { revealDaemonLog } from './startup-log'

function harness(files: Record<string, { mtimeMs: number; isFile: boolean } | null>, data: string | null = '/data') {
  const shown: string[] = []
  const ok = revealDaemonLog({
    dataDir: () => data,
    stat: (file) => files[file] ?? null,
    show: (file) => { shown.push(file) },
  })
  return { ok, shown }
}

describe('revealDaemonLog', () => {
  it('opens the newest of the app log and the resident service logs', () => {
    const logs = path.join('/data', 'logs')
    const { ok, shown } = harness({
      [path.join(logs, 'agent24d.app.log')]: { mtimeMs: 10, isFile: true },
      [path.join(logs, 'agent24d.err.log')]: { mtimeMs: 30, isFile: true },
      [path.join(logs, 'agent24d.out.log')]: { mtimeMs: 20, isFile: true },
    })
    expect(ok).toBe(true)
    expect(shown).toEqual([path.join(logs, 'agent24d.err.log')])
  })

  it('opens the logs directory when none of the known files exist yet', () => {
    const logs = path.join('/data', 'logs')
    const { ok, shown } = harness({
      [logs]: { mtimeMs: 1, isFile: false },
    })
    expect(ok).toBe(true)
    expect(shown).toEqual([logs])
  })

  it('does nothing without a data directory or a logs directory', () => {
    expect(harness({}, null).ok).toBe(false)
    expect(harness({}, '  ').ok).toBe(false)
    expect(harness({}).shown).toEqual([])
  })
})
