import { describe, expect, it } from 'vitest'
import { SHELL_HEALTH_QUIET_MS, SHELL_HEALTH_RECOVERY_MS, shellHealthDelayMs } from './shell-status'

describe('shell health cadence', () => {
  it('waits longer after a successful health check than while the backend is down', () => {
    expect(shellHealthDelayMs(true)).toBe(SHELL_HEALTH_QUIET_MS)
    expect(shellHealthDelayMs(false)).toBe(SHELL_HEALTH_RECOVERY_MS)
    expect(SHELL_HEALTH_QUIET_MS).toBeGreaterThan(SHELL_HEALTH_RECOVERY_MS)
  })
})
