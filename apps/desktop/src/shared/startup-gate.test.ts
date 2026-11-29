import { describe, expect, it } from 'vitest'
import { STARTUP_GATE_SLOW_MS, startupSnapshot, type StartupFacts } from './startup-gate'

function facts(over: Partial<StartupFacts> = {}): StartupFacts {
  return { connection: null, startupFailure: null, refusal: null, ...over }
}

describe('startup snapshot', () => {
  it('stays closed on first launch before a usable credential is published', () => {
    expect(startupSnapshot(facts())).toEqual({ connected: false, startupFailure: null, refusal: null })
  })

  it('opens on first launch once that credential is published, and drops a stale failure', () => {
    const failure = { code: 'exit', error: 'stale' }
    expect(startupSnapshot(facts({ connection: { port: 60128 }, startupFailure: failure }))).toEqual({
      connected: true, startupFailure: null, refusal: null,
    })
  })

  it('stays closed for a resident daemon until enrolment publishes a token', () => {
    const refusal = { code: 'timeout', permanent: false }
    expect(startupSnapshot(facts({ refusal }))).toEqual({ connected: false, startupFailure: null, refusal })
    expect(startupSnapshot(facts({ connection: { port: 43111 }, refusal }))).toEqual({
      connected: true, startupFailure: null, refusal: null,
    })
  })

  it('keeps a refused enrolment closed', () => {
    const refusal = { code: 'identity_rejected', permanent: true }
    expect(startupSnapshot(facts({ refusal })).connected).toBe(false)
    expect(startupSnapshot(facts({ refusal })).refusal).toEqual(refusal)
  })

  it('opens an already-running daemon only after its existing credential is the connection', () => {
    expect(startupSnapshot(facts()).connected).toBe(false)
    expect(startupSnapshot(facts({ connection: { port: 8765 } })).connected).toBe(true)
  })

  it('keeps a start failure visible until a connection exists', () => {
    const failure = { code: 'start_failed', error: 'migration 34 was previously applied but is missing' }
    expect(startupSnapshot(facts({ startupFailure: failure })).startupFailure).toEqual(failure)
    expect(startupSnapshot(facts({ connection: { port: 1 }, startupFailure: failure })).startupFailure).toBeNull()
  })
})

describe('startup gate slow limit', () => {
  it('is ten seconds', () => {
    expect(STARTUP_GATE_SLOW_MS).toBe(10_000)
  })
})
