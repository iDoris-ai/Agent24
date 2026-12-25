import { describe, expect, it } from 'vitest'
import type { ArkState, ArkStatus } from '../../shared/ark-types'
import { arkRuntimeVersion, mapArkReport, type ArkReport } from './ark-report'

const VERSION = '4.0.0'

function status(partial: Partial<ArkStatus> & { state: ArkState }): ArkStatus {
  return {
    runtimeInstalled: false,
    packs: [],
    progress: null,
    error: null,
    serverUrl: null,
    ...partial,
  }
}

describe('mapArkReport', () => {
  it('maps a missing reader to absent and drops the version', () => {
    expect(mapArkReport(status({ state: 'absent' }), VERSION)).toEqual({ state: 'absent' })
    expect(mapArkReport(status({ state: 'unsupported' }), VERSION)).toEqual({ state: 'absent' })
  })

  it('maps a download to installing and drops the version', () => {
    const report = mapArkReport(status({
      state: 'downloading',
      runtimeInstalled: true,
      serverUrl: 'http://127.0.0.1:1/',
      progress: { item: 'runtime', receivedBytes: 1, totalBytes: 2, index: 1, count: 1 },
    }), VERSION)
    expect(report).toEqual({ state: 'installing' })
  })

  it('maps an installed reader that is not running to installed', () => {
    expect(mapArkReport(status({ state: 'ready', runtimeInstalled: true }), VERSION)).toEqual({
      state: 'installed',
      version: VERSION,
    })
    expect(mapArkReport(status({ state: 'absent', runtimeInstalled: true }), VERSION)).toEqual({
      state: 'installed',
      version: VERSION,
    })
  })

  it('maps a running reader to ready', () => {
    expect(mapArkReport(status({
      state: 'ready',
      runtimeInstalled: true,
      serverUrl: 'http://127.0.0.1:52811/',
    }), VERSION)).toEqual({ state: 'ready', version: VERSION })
  })

  it('maps an error to failed and sanitizes the reason', () => {
    const failed: ArkReport = {
      state: 'failed',
      version: VERSION,
      reason: 'sha256 mismatch',
    }
    expect(mapArkReport(status({
      state: 'error',
      runtimeInstalled: true,
      error: 'sha256 mismatch',
    }), VERSION)).toEqual(failed)
    expect(mapArkReport(status({
      state: 'error',
      error: 'bad\u0000reason',
    }), VERSION)).toEqual({ state: 'failed', version: VERSION, reason: 'badreason' })
    expect(mapArkReport(status({ state: 'error', error: null }), VERSION)).toEqual({
      state: 'failed',
      version: VERSION,
    })
  })

  it('omits a version the daemon would reject, and omits it when none is passed', () => {
    expect(mapArkReport(status({ state: 'ready', runtimeInstalled: true }), 'has spaces')).toEqual({
      state: 'installed',
    })
    expect(mapArkReport(status({ state: 'ready', runtimeInstalled: true }))).toEqual({
      state: 'installed',
    })
  })
})

describe('arkRuntimeVersion', () => {
  it('reads the version from the runtime archive for this arch', () => {
    expect(arkRuntimeVersion('arm64')).toBe('4.0.0')
    expect(arkRuntimeVersion('x64')).toBe('4.0.0')
    expect(arkRuntimeVersion('ia32')).toBeUndefined()
  })
})
