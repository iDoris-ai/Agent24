// What the desktop may treat as "the background is connected".
//
// A live pid, a tray status of `running`, or a ready line that carried no
// credential are not enough: main publishes a usable connection only after
// one of the three real starts —
// first launch (ready line + the credential that mode asked for),
// the resident service (enrolment token),
// or an already-running daemon whose existing credential was accepted.
// `daemonConnection()` is null in every other case. This module only reads
// that fact; it does not spawn or probe.

import type { BackendRefusalResult, BackendStartupResult, DaemonStartupFailure } from './ipc-types'

/** How long the startup surface waits before it offers retry and logs. */
export const STARTUP_GATE_SLOW_MS = 10_000

export interface StartupFacts {
  /** `daemonConnection()` reduced to its port. Null when main has nothing it can call. */
  connection: { port: number } | null
  startupFailure: DaemonStartupFailure | null
  refusal: BackendRefusalResult | null
}

export function startupSnapshot(facts: StartupFacts): BackendStartupResult {
  const connected = facts.connection !== null
  return {
    connected,
    startupFailure: connected ? null : facts.startupFailure,
    refusal: connected ? null : facts.refusal,
  }
}
