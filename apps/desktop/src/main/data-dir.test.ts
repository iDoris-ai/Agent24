import { afterEach, describe, expect, it } from 'vitest'
import { daemonStatePath } from './backend-manager'

describe('data-dir: consumers join literally (no `..` folding)', () => {
  const saved = { HOME: process.env['HOME'], DIR: process.env['AGENT24_DATA_DIR'] }
  afterEach(() => {
    for (const [k, v] of [['HOME', saved.HOME], ['AGENT24_DATA_DIR', saved.DIR]] as const) {
      if (v === undefined) delete process.env[k]
      else process.env[k] = v
    }
  })

  it('daemonStatePath() with HOME=/a/link/.. keeps /../ in the path', () => {
    delete process.env['AGENT24_DATA_DIR']
    process.env['HOME'] = '/a/link/..'
    expect(daemonStatePath()).toBe(['/a/link/..', '.agent24', 'daemon.json'].join('/'))
    expect(daemonStatePath()).toContain('/../')
  })

  it('daemonStatePath() with AGENT24_DATA_DIR=/a/link/../x keeps /../ in the path', () => {
    process.env['AGENT24_DATA_DIR'] = '/a/link/../x'
    expect(daemonStatePath()).toBe('/a/link/../x/daemon.json')
  })
})
