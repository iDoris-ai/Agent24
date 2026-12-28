import { EventEmitter } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { PassThrough } from 'node:stream'
import type { ChildProcess } from 'node:child_process'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  APP_DAEMON_LOG,
  BackendManager,
  getBackendEndpoint,
  getDaemonStartupFailure,
  parseDaemonFailureLine,
  stderrExitFailure,
  type ExternalDaemonSource,
} from './backend-manager'
import { dataDir } from './data-dir'

const MIGRATION = 'migration 34 was previously applied but is missing in the resolved migrations'

describe('parseDaemonFailureLine', () => {
  it('reads the daemon failed line', () => {
    expect(parseDaemonFailureLine(JSON.stringify({ type: 'failed', code: 'start_failed', error: MIGRATION }))).toEqual({
      code: 'start_failed', error: MIGRATION,
    })
  })

  it('ignores ready lines, plain logs, and broken JSON', () => {
    expect(parseDaemonFailureLine('{"type":"ready","port":1}')).toBeNull()
    expect(parseDaemonFailureLine('booting')).toBeNull()
    expect(parseDaemonFailureLine('{')).toBeNull()
    expect(parseDaemonFailureLine('{"type":"failed"}')).toEqual({ code: 'start_failed', error: '' })
  })

  it('builds the stderr fallback from the last line', () => {
    expect(stderrExitFailure('database is locked', 1)).toEqual({ code: 'exit', error: 'database is locked' })
    expect(stderrExitFailure('   ', 2)).toEqual({ code: 'exit', error: 'exit 2' })
  })
})

describe('BackendManager records why the daemon did not start', () => {
  const managers: BackendManager[] = []
  const children: ChildProcess[] = []
  afterEach(() => {
    for (const manager of managers.splice(0)) manager.stop()
    for (const child of children.splice(0)) child.emit('close')
  })

  function external(): ExternalDaemonSource {
    return {
      read: () => null,
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: vi.fn().mockResolvedValue({ ok: false, protocolVersion: null }),
      serviceInstalled: () => false,
      acceptsToken: vi.fn().mockResolvedValue(false),
      requestShutdown: vi.fn().mockResolvedValue(null),
      isAlive: () => false,
    }
  }

  function childOf(pid: number): { child: ChildProcess; stdout: PassThrough; stderr: PassThrough } {
    const stdout = new PassThrough()
    const stderr = new PassThrough()
    const child = Object.assign(new EventEmitter(), { pid, stdout, stderr, kill: vi.fn().mockReturnValue(true) }) as unknown as ChildProcess
    children.push(child)
    return { child, stdout, stderr }
  }

  async function start(spawn: () => ChildProcess): Promise<BackendManager> {
    const manager = new BackendManager({ external: external(), spawnProcess: spawn, authMode: 'legacy' })
    managers.push(manager)
    await manager.start()
    return manager
  }

  it('keeps the failed line, and a later ready line clears it', async () => {
    const first = childOf(11)
    const second = childOf(12)
    const spawned = [first, second]
    let n = 0
    const manager = await start(() => spawned[n++]!.child)
    first.stdout.write(`${JSON.stringify({ type: 'failed', code: 'start_failed', error: MIGRATION })}\n`)
    await vi.waitFor(() => expect(getDaemonStartupFailure()).toEqual({ code: 'start_failed', error: MIGRATION }))
    first.child.emit('exit', 1)
    await vi.waitFor(() => expect(getBackendEndpoint()).toBeNull())
    expect(getDaemonStartupFailure()?.code).toBe('start_failed')

    manager.restart()
    second.stdout.write(`${JSON.stringify({ type: 'ready', port: 4242, token: 't' })}\n`)
    await vi.waitFor(() => expect(getBackendEndpoint()).toEqual({ port: 4242 }))
    expect(getDaemonStartupFailure()).toBeNull()
  })

  it('falls back to the last stderr line when the process exits non-zero with no failed line', async () => {
    const root = dataDir()
    expect(path.dirname(path.dirname(root))).toBe(os.tmpdir())
    expect(path.basename(path.dirname(root))).toMatch(/^a24-vitest-/)
    const { child, stderr } = childOf(21)
    await start(() => child)
    stderr.write('noise\n')
    stderr.write('migration helper: disk full\n')
    await new Promise((r) => setImmediate(r))
    child.emit('exit', 1)
    await vi.waitFor(() => expect(getDaemonStartupFailure()).toEqual({ code: 'exit', error: 'migration helper: disk full' }))
    const log = path.join(root, 'logs', APP_DAEMON_LOG)
    await vi.waitFor(() => expect(fs.readFileSync(log, 'utf8')).toContain('noise\nmigration helper: disk full\n'))
  })

  it('a zero exit does not invent a failure from stderr', async () => {
    const { child, stderr } = childOf(22)
    await start(() => child)
    stderr.write('bye\n')
    await new Promise((r) => setImmediate(r))
    child.emit('exit', 0)
    await new Promise((r) => setImmediate(r))
    expect(getDaemonStartupFailure()).toBeNull()
  })
})
