import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { EventEmitter } from 'node:events'
import { PassThrough } from 'node:stream'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import type { ChildProcess } from 'node:child_process'
import {
  currentLaunchAgentPlistExists,
  launchAgentPlistExists,
  deriveStatus,
  daemonStatePath,
  fetchDaemonHealth,
  daemonAcceptsToken,
  requestDaemonShutdown,
  readExternalDaemonState,
  processAlive,
  BackendManager,
  DAEMON_EXIT_WAIT_MS,
  selectedBackend,
  resolveNodeEntryFrom,
  resolveRustBinary,
  getBackendEndpoint,
  daemonCliEndpoint,
  daemonAuthMode,
  daemonConnection,
  daemonElevation,
  onDaemonReady,
  selectedAuthMode,
  type DaemonAuthMode,
  type ExternalDaemonSource,
  type ExternalDaemonState,
} from './backend-manager'
import { LEGACY_LABEL } from './legacy-service.json'
import { serviceDaemonOf } from './service-daemon'
import { CLIENT_PROTOCOL_VERSION } from './protocol-compatibility'
import { EnrolError } from './daemon-enroll'
import { refusedThisApp } from './resident-service'

describe('deriveStatus (F1b tray daemon status)', () => {
  it('a user-initiated stop pins `stopped`, even if a stale endpoint lingers', () => {
    expect(deriveStatus({ userStopped: true, hasEndpoint: false, healthy: false })).toBe('stopped')
    // must NOT read as running/starting — a manual stop is authoritative
    expect(deriveStatus({ userStopped: true, hasEndpoint: true, healthy: true })).toBe('stopped')
  })

  it('another host\'s daemon holding the data dir is `blocked`, below only a user stop', () => {
    expect(deriveStatus({ userStopped: false, hasEndpoint: false, healthy: false, foreignHost: true })).toBe('blocked')
    expect(deriveStatus({ userStopped: true, hasEndpoint: false, healthy: false, foreignHost: true })).toBe('stopped')
  })

  it('a healthy endpoint is `running`', () => {
    expect(deriveStatus({ userStopped: false, hasEndpoint: true, healthy: true })).toBe('running')
  })

  it('spawned-but-not-ready (endpoint present, not yet healthy) is `starting`', () => {
    expect(deriveStatus({ userStopped: false, hasEndpoint: true, healthy: false })).toBe('starting')
  })

  it('no endpoint yet (or briefly between respawns), not user-stopped, is `starting`', () => {
    expect(deriveStatus({ userStopped: false, hasEndpoint: false, healthy: false })).toBe('starting')
  })
})

describe('readExternalDaemonState (DEP-A5 daemon.json discovery)', () => {
  let tmpHome: string
  let originalHome: string | undefined
  let originalDataDir: string | undefined

  beforeEach(() => {
    originalHome = process.env['HOME']
    originalDataDir = process.env['AGENT24_DATA_DIR']
    tmpHome = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-daemon-state-'))
    process.env['HOME'] = tmpHome
    delete process.env['AGENT24_DATA_DIR']
  })

  afterEach(() => {
    if (originalHome === undefined) delete process.env['HOME']
    else process.env['HOME'] = originalHome
    if (originalDataDir === undefined) delete process.env['AGENT24_DATA_DIR']
    else process.env['AGENT24_DATA_DIR'] = originalDataDir
    fs.rmSync(tmpHome, { recursive: true, force: true })
  })

  it('waits for a legacy LaunchAgent but still lets the bundled CLI replace it', () => {
    const dir = path.join(tmpHome, 'Library', 'LaunchAgents')
    fs.mkdirSync(dir, { recursive: true })
    expect(launchAgentPlistExists()).toBe(false)
    const legacy = path.join(dir, `${LEGACY_LABEL}.plist`)
    fs.writeFileSync(legacy, '')
    expect(launchAgentPlistExists()).toBe(true)
    expect(currentLaunchAgentPlistExists()).toBe(false)
    fs.unlinkSync(legacy)
    fs.writeFileSync(path.join(dir, 'ai.idoris.agent24.plist'), '')
    expect(launchAgentPlistExists()).toBe(true)
    expect(currentLaunchAgentPlistExists()).toBe(true)
  })

  function writeState(json: unknown): void {
    const dir = path.join(tmpHome, '.agent24')
    fs.mkdirSync(dir, { recursive: true })
    fs.writeFileSync(path.join(dir, 'daemon.json'), JSON.stringify(json))
  }

  it('parses a well-formed daemon.json (mirrors the Rust DaemonState shape)', () => {
    writeState({ port: 4321, token: 'abc', pid: 999, version: '0.5.0', generation: 'g1', auth_mode: 'legacy_single_token' })
    expect(readExternalDaemonState()).toEqual({ port: 4321, token: 'abc', pid: 999, authMode: 'legacy' })
  })

  it('keeps protocol_version when daemon.json has it, and leaves it off when the file is old', () => {
    writeState({ port: 4321, token: 'abc', pid: 999, version: 'v', protocol_version: 1 })
    expect(readExternalDaemonState()).toEqual({ port: 4321, token: 'abc', pid: 999, authMode: 'legacy', protocolVersion: 1 })
    writeState({ port: 4321, token: 'abc', pid: 999, version: 'v' })
    expect(readExternalDaemonState()?.protocolVersion).toBeUndefined()
  })

  it('returns null when the file is absent', () => {
    expect(readExternalDaemonState()).toBeNull()
  })

  it('returns null on malformed JSON rather than throwing', () => {
    const dir = path.join(tmpHome, '.agent24')
    fs.mkdirSync(dir, { recursive: true })
    fs.writeFileSync(path.join(dir, 'daemon.json'), '{not json')
    expect(readExternalDaemonState()).toBeNull()
  })

  it('returns null when required fields are missing or mistyped', () => {
    writeState({ token: 'abc', pid: 1 }) // no port
    expect(readExternalDaemonState()).toBeNull()
  })

  it('marks a capability-mode record, which shares no token', () => {
    writeState({ port: 1, pid: 2, version: 'v', auth_mode: 'capabilities', generation: 'g1' })
    expect(readExternalDaemonState()).toEqual({ port: 1, token: '', pid: 2, authMode: 'capabilities' })
  })

  it('refuses an unknown auth_mode (no longer read as capabilities), and reads a record without one as legacy', () => {
    writeState({ port: 1, token: 'x', pid: 2, version: 'v', auth_mode: 'something_new' })
    // Refused, but still a pid and port: reported as rejected (never reusable, never a token), not as "nothing there".
    expect(readExternalDaemonState()).toEqual({ port: 1, token: '', pid: 2, authMode: 'capabilities', rejected: expect.stringContaining('auth_mode') })
    writeState({ port: 1, token: 'x', pid: 2, version: 'v' })
    expect(readExternalDaemonState()?.authMode).toBe('legacy')
  })

  // The shared daemon.json fixture (protocol/fixtures/daemon-state): data-dir, documents-accept and both bridges run the same file.
  describe('shared fixture', () => {
    const fixture = path.join(__dirname, '../../../../protocol/fixtures/daemon-state/cases.json')
    const cases = (JSON.parse(fs.readFileSync(fixture, 'utf8')) as {
      cases: Array<{ name: string; json?: unknown; text?: string; expect: { outcome: 'legacy' | 'capabilities' | 'rejected'; bearer?: string } }>
    }).cases
    for (const c of cases) {
      it(c.name, () => {
        const dir = path.join(tmpHome, '.agent24')
        fs.mkdirSync(dir, { recursive: true })
        fs.writeFileSync(path.join(dir, 'daemon.json'), c.text ?? JSON.stringify(c.json))
        const got = readExternalDaemonState()
        if (c.expect.outcome === 'rejected') {
          // Never reusable: no record, or a `rejected` one carrying no token.
          if (got !== null) expect(got).toMatchObject({ rejected: expect.any(String), token: '' })
        }
        else if (c.expect.outcome === 'capabilities') expect(got).toMatchObject({ authMode: 'capabilities', token: '' })
        else expect(got).toMatchObject({ authMode: 'legacy', token: c.expect.bearer })
      })
    }
  })

  it('returns null when HOME is unset — mirrors the Rust state_dir() contract', () => {
    delete process.env['HOME']
    expect(readExternalDaemonState()).toBeNull()
  })

  it('daemonStatePath() defaults to $HOME/.agent24/daemon.json when AGENT24_DATA_DIR is unset', () => {
    expect(daemonStatePath()).toBe(path.join(tmpHome, '.agent24', 'daemon.json'))
  })

  it('daemonStatePath() uses AGENT24_DATA_DIR as-is (no .agent24 suffix) — MAINT-03', () => {
    const dataDir = path.join(tmpHome, 'isolated')
    process.env['AGENT24_DATA_DIR'] = dataDir
    expect(daemonStatePath()).toBe(path.join(dataDir, 'daemon.json'))
    delete process.env['HOME'] // HOME is not needed once the override is set
    expect(daemonStatePath()).toBe(path.join(dataDir, 'daemon.json'))
  })

  it('daemonStatePath() ignores an empty or relative AGENT24_DATA_DIR, like the Rust side', () => {
    process.env['AGENT24_DATA_DIR'] = ''
    expect(daemonStatePath()).toBe(path.join(tmpHome, '.agent24', 'daemon.json'))
    process.env['AGENT24_DATA_DIR'] = 'relative/dir'
    expect(daemonStatePath()).toBe(path.join(tmpHome, '.agent24', 'daemon.json'))
  })

  it('reads daemon.json from AGENT24_DATA_DIR, not $HOME/.agent24, when set', () => {
    writeState({ port: 1111, token: 'home', pid: 1 })
    const dataDir = path.join(tmpHome, 'isolated')
    fs.mkdirSync(dataDir, { recursive: true })
    fs.writeFileSync(path.join(dataDir, 'daemon.json'), JSON.stringify({ port: 2222, token: 'iso', pid: 2, version: 'v' }))
    process.env['AGENT24_DATA_DIR'] = dataDir
    expect(readExternalDaemonState()).toEqual({ port: 2222, token: 'iso', pid: 2, authMode: 'legacy' })
  })
})

/** No LaunchAgent installed; a port that accepts its recorded token, so a
 * legacy-mode app reuses a healthy legacy record (a capability-mode app takes
 * it over, M5 B4a). */
function launchAgent(): Pick<ExternalDaemonSource, 'serviceInstalled' | 'acceptsToken' | 'requestShutdown' | 'isAlive'> {
  return {
    serviceInstalled: () => false,
    acceptsToken: vi.fn().mockResolvedValue(true),
    requestShutdown: vi.fn().mockResolvedValue(202),
    isAlive: () => true,
  }
}

/** A source whose reuse probe is its plain `checkHealth`, on this app's own protocol. */
function withProbe(
  src: Omit<ExternalDaemonSource, 'fetchHealth' | keyof ReturnType<typeof launchAgent>>,
): ExternalDaemonSource {
  return {
    ...launchAgent(),
    ...src,
    fetchHealth: async (endpoint) => ({
      ok: await src.checkHealth(endpoint),
      protocolVersion: CLIENT_PROTOCOL_VERSION,
    }),
  }
}

describe('BackendManager daemon reuse (DEP-A5)', () => {
  // Minimal EventEmitter-based ChildProcess double — enough for wireChild()
  // (guards on `.stdout`/`.stderr`, listens via `.on`) without touching a
  // real binary. `stdout`/`stderr` are null so wireChild() skips readline
  // wiring entirely (this test never needs to simulate a ready line).
  function fakeChild(pid: number): ChildProcess {
    const ee = new EventEmitter() as unknown as ChildProcess
    Object.assign(ee, { pid, stdout: null, stderr: null, kill: vi.fn().mockReturnValue(true) })
    return ee
  }

  it('退出发生在无 daemon 记录的启动 await 期间，不再 spawn 或启动健康轮询', async () => {
    vi.useFakeTimers()
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(false) })
    const manager = new BackendManager({ external, spawnProcess })
    try {
      const starting = manager.start()
      manager.stop()
      await starting
      await vi.advanceTimersByTimeAsync(25_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      manager.stop()
      vi.useRealTimers()
    }
  })

  // T1-1: start() waits for the bundled documents module to be installed.
  describe('start gate (T1-1)', () => {
    function gate() {
      let open!: () => void
      const promise = new Promise<void>((resolve) => { open = resolve })
      return { promise, open }
    }
    const absent = () => withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(false) })

    it('attaches to a running daemon without waiting for the install gate', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const gate = new Promise<void>(() => {})
      const external: ExternalDaemonSource = {
        ...launchAgent(),
        read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
        checkHealth: vi.fn().mockResolvedValue(true),
        fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
      }
      const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
      manager.holdStartUntil(gate)
      const started = await Promise.race([
        manager.start().then(() => 'started' as const),
        new Promise<'hung'>((resolve) => setTimeout(() => resolve('hung'), 500)),
      ])
      expect(started).toBe('started')
      expect(manager.isExternalDaemon()).toBe(true)
      expect(spawnProcess).not.toHaveBeenCalled()
      manager.stop()
    })

    it('spawns only after the gate opens', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      const g = gate()
      manager.holdStartUntil(g.promise)
      const starting = manager.start()
      await Promise.resolve()
      expect(spawnProcess).not.toHaveBeenCalled()
      g.open()
      await starting
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      manager.stop()
    })

    it('a tray stop while held keeps the daemon down', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      const g = gate()
      manager.holdStartUntil(g.promise)
      const starting = manager.start()
      manager.stopDaemon()
      g.open()
      await starting
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.status()).toBe('stopped')
      manager.startDaemon()
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      manager.stop()
    })

    it('a tray restart or start while held spawns nothing early, and once after the gate', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      const g = gate()
      manager.holdStartUntil(g.promise)
      const starting = manager.start()
      manager.stopDaemon()
      manager.restart()
      manager.startDaemon()
      expect(spawnProcess).not.toHaveBeenCalled()
      g.open()
      await starting
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      manager.stop()
    })

    it('quitting while held spawns nothing', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      const g = gate()
      manager.holdStartUntil(g.promise)
      const starting = manager.start()
      manager.stop()
      g.open()
      await starting
      expect(spawnProcess).not.toHaveBeenCalled()
    })
  })

  describe('whileStopped (T1-2)', () => {
    const absent = () => withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(false) })

    it('stops its own daemon, waits for it to exit, runs the work, then starts it again', async () => {
      const first = fakeChild(111)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      const seen: string[] = []
      const work = vi.fn(async () => { seen.push('work'); return 'done' })
      const running = manager.whileStopped(work)
      await Promise.resolve()
      expect(first.kill).toHaveBeenCalledWith('SIGTERM')
      // The lock is held until the process is gone: nothing runs before that.
      expect(work).not.toHaveBeenCalled()
      seen.push('exit')
      ;(first as unknown as EventEmitter).emit('exit', 0)
      expect(await running).toBe('done')
      expect(seen).toEqual(['exit', 'work'])
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      manager.stop()
    })

    it('remembers every daemon it spawned, not only the current one (M5 B5, Codex B5b C1)', async () => {
      const spawnProcess = vi.fn().mockReturnValueOnce(fakeChild(111)).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      manager.restart()
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      expect([manager.spawned(111), manager.spawned(222), manager.spawned(333)]).toEqual([true, true, false])
      manager.stop()
    })

    it('a daemon the user had stopped stays stopped', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      manager.stopDaemon()
      expect(await manager.whileStopped(async () => 1)).toBe(1)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.status()).toBe('stopped')
      manager.stop()
    })

    it('the work failing still brings the daemon back', async () => {
      const first = fakeChild(111)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      const running = manager.whileStopped(async () => { throw new Error('boom') })
      ;(first as unknown as EventEmitter).emit('exit', 0)
      await expect(running).rejects.toThrow('boom')
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      manager.stop()
    })

    it('a daemon that does not exit in time: the work is not run (it would hit the lock)', async () => {
      const first = fakeChild(111)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      const work = vi.fn(async () => 'late')
      await expect(manager.whileStopped(work, 20)).rejects.toThrow(/did not exit within/)
      expect(work).not.toHaveBeenCalled()
      manager.stop()
    })

    it('waits as long as the CLI waits for a stopping daemon', () => {
      expect(DAEMON_EXIT_WAIT_MS).toBeGreaterThanOrEqual(55_000)
    })

    it('a tray start or restart meanwhile spawns nothing until the work is done, then once', async () => {
      const first = fakeChild(111)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      let finish!: () => void
      const running = manager.whileStopped(() => new Promise<void>((r) => { finish = r }))
      manager.startDaemon()
      manager.restart()
      ;(first as unknown as EventEmitter).emit('exit', 0)
      await vi.waitFor(() => expect(finish).toBeDefined())
      manager.restart()
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      finish()
      await running
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      manager.stop()
    })

    it('a tray stop meanwhile is kept: not brought back afterwards', async () => {
      const first = fakeChild(111)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValue(fakeChild(222))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      let finish!: () => void
      const running = manager.whileStopped(() => new Promise<void>((r) => { finish = r }))
      ;(first as unknown as EventEmitter).emit('exit', 0)
      await vi.waitFor(() => expect(finish).toBeDefined())
      manager.stopDaemon()
      finish()
      await running
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.status()).toBe('stopped')
      manager.startDaemon()
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      manager.stop()
    })

    it('two at once run one after the other, and the daemon comes back once, after both (Codex B4b C1)', async () => {
      const first = fakeChild(111)
      const second = fakeChild(222)
      const spawnProcess = vi.fn().mockReturnValueOnce(first).mockReturnValueOnce(second).mockReturnValue(fakeChild(333))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      const seen: string[] = []
      let finishA!: () => void
      const a = manager.whileStopped(() => new Promise<string>((r) => { seen.push('a'); finishA = () => r('A') }))
      const b = manager.whileStopped(async () => { seen.push(`b spawned=${spawnProcess.mock.calls.length}`); return 'B' })
      ;(first as unknown as EventEmitter).emit('exit', 0)
      await vi.waitFor(() => expect(finishA).toBeDefined())
      await Promise.resolve()
      expect(seen).toEqual(['a'])
      finishA()
      expect(await a).toBe('A')
      // A's end brought the daemon back (222); B stops it again and waits for it.
      expect(spawnProcess).toHaveBeenCalledTimes(2)
      await vi.waitFor(() => expect(second.kill).toHaveBeenCalledWith('SIGTERM'))
      ;(second as unknown as EventEmitter).emit('exit', 0)
      expect(await b).toBe('B')
      expect(seen).toEqual(['a', 'b spawned=2'])
      expect(spawnProcess).toHaveBeenCalledTimes(3)
      manager.stop()
    })

    it('one failing does not stop the next from running', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const manager = new BackendManager({ external: absent(), spawnProcess })
      await manager.start()
      manager.stopDaemon()
      const a = manager.whileStopped(async () => { throw new Error('boom') })
      const b = manager.whileStopped(async () => 'ran')
      await expect(a).rejects.toThrow('boom')
      expect(await b).toBe('ran')
      manager.stop()
    })

    it('a reused external daemon is not stopped', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(),
        read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
        checkHealth: vi.fn().mockResolvedValue(true),
        fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
      }
      const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
      await manager.start()
      expect(await manager.whileStopped(async () => 'ran')).toBe('ran')
      expect(manager.isExternalDaemon()).toBe(true)
      expect(spawnProcess).not.toHaveBeenCalled()
      manager.stop()
    })
  })

  it('daemon.json present and healthy → reuses it, never spawns', async () => {
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })

    await manager.start()

    expect(spawnProcess).not.toHaveBeenCalled()
    expect(manager.isExternalDaemon()).toBe(true)
    expect(manager.externalDaemonPid()).toBe(4242)
    expect(getBackendEndpoint()).toEqual({ port: 5555 })
    expect(daemonConnection()).toEqual({ port: 5555, authHeaders: { Authorization: 'Bearer tok' } })
    expect(external.fetchHealth).toHaveBeenCalledWith({ port: 5555 })
    expect(manager.status()).toBe('running')

    manager.stop()
  })

  it('daemon.json present but unhealthy → falls back to spawning its own', async () => {
    const child = fakeChild(222)
    const spawnProcess = vi.fn(() => child)
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: vi.fn().mockResolvedValue({ ok: false, protocolVersion: null }),
    }
    const manager = new BackendManager({ external, spawnProcess })

    await manager.start()

    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.isExternalDaemon()).toBe(false)

    manager.stop()
  })

  it('no daemon.json at all → falls back to spawning its own', async () => {
    const spawnProcess = vi.fn(() => fakeChild(333))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => null,
      checkHealth: vi.fn(),
      fetchHealth: vi.fn(),
    }
    const manager = new BackendManager({ external, spawnProcess })

    await manager.start()

    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(external.checkHealth).not.toHaveBeenCalled()
    expect(manager.isExternalDaemon()).toBe(false)

    manager.stop()
  })

  it('stopDaemon() on a reused external daemon disconnects but never kills it', async () => {
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
    await manager.start()
    expect(getBackendEndpoint()).not.toBeNull()

    manager.stopDaemon()

    // Never spawned anything to begin with, so there is nothing our own
    // kill path could have touched — the assertion that matters is that
    // stopDaemon() didn't reach for spawnProcess/kill at all, and that the
    // manager cleanly forgot the connection instead.
    expect(spawnProcess).not.toHaveBeenCalled()
    expect(manager.isExternalDaemon()).toBe(false)
    expect(getBackendEndpoint()).toBeNull()
    expect(manager.status()).toBe('stopped')

    manager.stop()
  })

  it('stop() (app quit) on a reused external daemon disconnects but never kills it', async () => {
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
    await manager.start()

    manager.stop()

    expect(spawnProcess).not.toHaveBeenCalled()
    expect(manager.isExternalDaemon()).toBe(false)
    expect(getBackendEndpoint()).toBeNull()
  })

  it('restart() on a reused external daemon disconnects (never kills it) and spawns its own', async () => {
    const child = fakeChild(111)
    const spawnProcess = vi.fn(() => child)
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
    await manager.start()
    expect(manager.isExternalDaemon()).toBe(true)

    manager.restart()

    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.isExternalDaemon()).toBe(false)

    manager.stop()
  })

  it('does not reuse an external daemon whose /health protocol_version differs, and does not kill it', async () => {
    const fetchMock = vi.fn(async () => new Response(JSON.stringify({
      status: 'ok',
      version: '9.9.9',
      backend: 'rust',
      protocol_version: CLIENT_PROTOCOL_VERSION + 1,
      migrations: { store: 1, memory: 1 },
    }), { status: 200 }))
    vi.stubGlobal('fetch', fetchMock)
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    try {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(),
        read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
        checkHealth: vi.fn().mockResolvedValue(true),
        fetchHealth: fetchDaemonHealth,
      }
      const manager = new BackendManager({ external, spawnProcess })

      await manager.start()

      expect(fetchMock).toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(getBackendEndpoint()).toBeNull()
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.status()).toBe('error')
      expect(manager.statusDetail()).toEqual({
        kind: 'protocol_mismatch', daemonVersion: CLIENT_PROTOCOL_VERSION + 1,
        clientVersion: CLIENT_PROTOCOL_VERSION, recordedVersion: CLIENT_PROTOCOL_VERSION, pid: 4242,
      })
      const logged = warn.mock.calls.map((args) => args.join(' ')).join('\n')
      expect(logged).toContain('refusing external daemon')
      expect(logged).toContain(`"daemonVersion":${CLIENT_PROTOCOL_VERSION + 1}`)
      expect(logged).toContain(`"clientVersion":${CLIENT_PROTOCOL_VERSION}`)
      expect(logged).toContain(`"recordedVersion":${CLIENT_PROTOCOL_VERSION}`)
      expect(logged).toContain('4242')

      manager.stop()
    } finally {
      warn.mockRestore()
      vi.unstubAllGlobals()
    }
  })

  it('does not reuse a live old daemon whose /health omits protocol_version', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    try {
      const fetchHealth = vi.fn().mockResolvedValue({ ok: true, protocolVersion: null })
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(),
        read: () => ({ port: 5555, token: 'tok', pid: 4242 }),
        checkHealth: vi.fn(),
        fetchHealth,
      }
      const manager = new BackendManager({ external, spawnProcess })

      await manager.start()

      expect(fetchHealth).toHaveBeenCalledTimes(1)
      expect(manager.isExternalDaemon()).toBe(false)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.status()).toBe('error')
      expect(manager.statusDetail()).toEqual({
        kind: 'protocol_mismatch', daemonVersion: null, clientVersion: CLIENT_PROTOCOL_VERSION, pid: 4242,
      })
      const logged = warn.mock.calls.map((args) => args.join(' ')).join('\n')
      expect(logged).toContain('"daemonVersion":null')

      manager.stop()
    } finally {
      warn.mockRestore()
    }
  })

  it('old daemon.json and an unreachable port spawns exactly once', async () => {
    const fetchHealth = vi.fn().mockResolvedValue({ ok: false, protocolVersion: null })
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242 }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth,
    }
    const manager = new BackendManager({ external, spawnProcess })

    await manager.start()

    expect(fetchHealth).toHaveBeenCalledTimes(1)
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.isExternalDaemon()).toBe(false)
    expect(manager.status()).not.toBe('error')
    expect(manager.statusDetail()).toBeNull()

    manager.stop()
  })

  it('a 200 whose body is not JSON is incompatible and does not spawn', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('not-json', { status: 200 })))
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    try {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(),
        read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
        checkHealth: vi.fn(),
        fetchHealth: fetchDaemonHealth,
      }
      const manager = new BackendManager({ external, spawnProcess })

      await manager.start()

      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(getBackendEndpoint()).toBeNull()
      expect(manager.status()).toBe('error')
      expect(manager.statusDetail()).toEqual({
        kind: 'protocol_mismatch', daemonVersion: null,
        clientVersion: CLIENT_PROTOCOL_VERSION, recordedVersion: CLIENT_PROTOCOL_VERSION, pid: 4242,
      })
      const logged = warn.mock.calls.map((args) => args.join(' ')).join('\n')
      expect(logged).toContain('refusing external daemon')

      manager.stop()
    } finally {
      warn.mockRestore()
      vi.unstubAllGlobals()
    }
  })
})

describe('BackendManager takes over a CLI daemon so Knowledge works (T1-0)', () => {
  const record: ExternalDaemonState = { port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }
  const child = (): ChildProcess => Object.assign(new EventEmitter(), { pid: 111, stdout: null, stderr: null, kill: vi.fn() }) as unknown as ChildProcess
  let logged: () => string
  beforeEach(() => {
    const spies = [vi.spyOn(console, 'log').mockImplementation(() => {}), vi.spyOn(console, 'warn').mockImplementation(() => {})]
    logged = () => spies.flatMap((spy) => spy.mock.calls.flat()).join('\n')
  })
  afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers() })
  function cliDaemon(over: Partial<ExternalDaemonSource> = {}): ExternalDaemonSource {
    return {
      read: () => record,
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
      serviceInstalled: () => false,
      acceptsToken: vi.fn().mockResolvedValue(true),
      requestShutdown: vi.fn().mockResolvedValue(202),
      isAlive: vi.fn().mockReturnValueOnce(true).mockReturnValueOnce(true).mockReturnValue(false),
      ...over,
    }
  }
  async function started(external: ExternalDaemonSource, authMode: DaemonAuthMode = 'capabilities') {
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external, spawnProcess, authMode })
    await manager.start()
    const reused = manager.isExternalDaemon()
    manager.stop()
    return { spawnProcess, reused }
  }

  it('asks the CLI daemon to shut down with its token, waits for it to exit, then spawns its own once', async () => {
    const external = cliDaemon()
    const { spawnProcess, reused } = await started(external)
    expect(reused).toBe(false)
    expect(external.requestShutdown).toHaveBeenCalledWith({ port: 5555 }, 'tok')
    expect(external.isAlive).toHaveBeenCalledWith(4242)
    expect(external.acceptsToken).not.toHaveBeenCalled()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(logged()).toContain('taking over CLI daemon (pid 4242, port 5555)')
  })

  it.each([401, 404, null])('a shutdown answered %s still spawns, without waiting', async (status) => {
    const external = cliDaemon({ requestShutdown: vi.fn().mockResolvedValue(status), isAlive: vi.fn(() => true) })
    const { spawnProcess } = await started(external)
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(external.isAlive).toHaveBeenCalledTimes(1) // the stale-record check only: no wait
  })

  it('a record whose pid is gone is stale: no probe, no token sent anywhere, spawn once', async () => {
    const external = cliDaemon({ isAlive: () => false })
    const { spawnProcess } = await started(external)
    expect(external.fetchHealth).not.toHaveBeenCalled()
    expect(external.requestShutdown).not.toHaveBeenCalled()
    expect(external.acceptsToken).not.toHaveBeenCalled()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
  })

  it('a CLI daemon still alive after the wait does not block the spawn', async () => {
    vi.useFakeTimers()
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: cliDaemon({ isAlive: () => true }), spawnProcess, authMode: 'capabilities' })
    const starting = manager.start()
    await vi.advanceTimersByTimeAsync(9_000)
    expect(spawnProcess).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1_500)
    await starting
    manager.stop()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(logged()).toContain('pid 4242 still running')
  })

  // M5 B4a: a capability-mode app takes over every legacy daemon, LaunchAgent or
  // not (`with the LaunchAgent installed, a legacy daemon is taken over…`); only
  // a legacy-mode app still reuses one.
  it('a legacy-mode app reuses a legacy daemon once its port accepts the token, LaunchAgent installed or not', async () => {
    for (const [external, authMode] of [[cliDaemon({ serviceInstalled: () => true }), 'legacy'], [cliDaemon(), 'legacy']] as const) {
      const spawnProcess = vi.fn(child)
      const manager = new BackendManager({ external, spawnProcess, authMode })
      await manager.start()
      expect(manager.isExternalDaemon()).toBe(true)
      manager.stop()
      expect(external.acceptsToken).toHaveBeenCalledWith({ port: 5555 }, 'tok')
      expect(external.requestShutdown).not.toHaveBeenCalled()
      expect(spawnProcess).not.toHaveBeenCalled()
    }
  })

  it('with the LaunchAgent installed, a legacy daemon that does not go is asked to shut down once, not on every tick (Codex B4a C2)', async () => {
    vi.useFakeTimers()
    for (const requestShutdown of [vi.fn().mockResolvedValue(404), vi.fn().mockResolvedValue(202)]) {
      const external = cliDaemon({ serviceInstalled: () => true, requestShutdown, isAlive: () => true })
      const spawnProcess = vi.fn(child)
      const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
      const starting = manager.start()
      await vi.advanceTimersByTimeAsync(11_000)
      await starting
      try {
        await vi.advanceTimersByTimeAsync(60_000)
        expect(requestShutdown).toHaveBeenCalledTimes(1)
        expect(spawnProcess).not.toHaveBeenCalled()
        expect(manager.serviceWaitMs()).not.toBeNull()
      } finally {
        manager.stop()
      }
    }
  })

  it('a tray Stop while the shutdown is in flight, then Start: the legacy daemon is asked again, once (PR-Daemon B4a N2)', async () => {
    vi.useFakeTimers()
    let answer!: (status: number) => void
    const requestShutdown = vi.fn()
      .mockImplementationOnce(() => new Promise<number>((r) => { answer = r }))
      .mockResolvedValue(404)
    const external = cliDaemon({ serviceInstalled: () => true, requestShutdown, isAlive: () => true })
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    const starting = manager.start()
    await vi.advanceTimersByTimeAsync(11_000)
    try {
      expect(requestShutdown).toHaveBeenCalledTimes(1)
      manager.stopDaemon()
      answer(202)
      await vi.advanceTimersByTimeAsync(1_000)
      await starting
      manager.startDaemon()
      await vi.advanceTimersByTimeAsync(90_000)
      expect(requestShutdown).toHaveBeenCalledTimes(2)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('a tray Restart while the shutdown is in flight: that ask is superseded, so the next probe asks again, once (PR-Daemon B4a N2)', async () => {
    vi.useFakeTimers()
    let answer!: (status: number) => void
    const requestShutdown = vi.fn()
      .mockImplementationOnce(() => new Promise<number>((r) => { answer = r }))
      .mockResolvedValue(404)
    const external = cliDaemon({ serviceInstalled: () => true, requestShutdown, isAlive: () => true })
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    const starting = manager.start()
    await vi.advanceTimersByTimeAsync(11_000)
    try {
      expect(requestShutdown).toHaveBeenCalledTimes(1)
      manager.restart()
      answer(404)
      await vi.advanceTimersByTimeAsync(1_000)
      await starting
      await vi.advanceTimersByTimeAsync(90_000)
      expect(requestShutdown).toHaveBeenCalledTimes(2)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('a tray Stop then Start after a refused shutdown asks once more, not on every tick (PR-Daemon B4a N2)', async () => {
    vi.useFakeTimers()
    const requestShutdown = vi.fn().mockResolvedValue(404)
    const external = cliDaemon({ serviceInstalled: () => true, requestShutdown, isAlive: () => true })
    const manager = new BackendManager({ external, spawnProcess: vi.fn(child), authMode: 'capabilities' })
    const starting = manager.start()
    await vi.advanceTimersByTimeAsync(11_000)
    await starting
    try {
      await vi.advanceTimersByTimeAsync(30_000)
      expect(requestShutdown).toHaveBeenCalledTimes(1)
      manager.stopDaemon()
      manager.startDaemon()
      await vi.advanceTimersByTimeAsync(60_000)
      expect(requestShutdown).toHaveBeenCalledTimes(2)
    } finally {
      manager.stop()
    }
  })

  it('a capability-mode record stays foreign: never shut down, never spawned over', async () => {
    const external = cliDaemon({ read: () => ({ ...record, authMode: 'capabilities' }) })
    const { spawnProcess } = await started(external)
    expect(external.requestShutdown).not.toHaveBeenCalled()
    expect(spawnProcess).not.toHaveBeenCalled()
  })

  describe('a forged daemon.json naming a port whose /health says 200 (#1187)', () => {
    let server: http.Server
    const seen: string[] = []
    beforeEach(async () => {
      seen.length = 0
      server = http.createServer((req, res) => {
        seen.push(`${req.method} ${req.url} ${req.headers.authorization ?? '-'}`)
        if (req.url !== '/api/v1/health') return void res.writeHead(404).end()
        res.writeHead(200).end(JSON.stringify({ status: 'ok', protocol_version: CLIENT_PROTOCOL_VERSION }))
      })
      await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
    })
    afterEach(() => new Promise((resolve) => server.close(resolve)))
    const forged = (serviceInstalled: boolean): ExternalDaemonSource => ({
      read: () => ({ ...record, port: (server.address() as { port: number }).port, token: 'forged' }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: fetchDaemonHealth,
      serviceInstalled: () => serviceInstalled,
      acceptsToken: daemonAcceptsToken,
      requestShutdown: requestDaemonShutdown,
      isAlive: () => true,
    })

    it('takeover: only /health and one /shutdown reach it, then the app spawns its own', async () => {
      const { spawnProcess } = await started(forged(false))
      expect(seen).toEqual(['GET /api/v1/health -', 'POST /api/v1/shutdown Bearer forged'])
      expect(spawnProcess).toHaveBeenCalledTimes(1)
    })

    it('a legacy-mode app: the port refuses the token, so it is not reused and nothing else gets the token', async () => {
      const { spawnProcess, reused } = await started(forged(false), 'legacy')
      expect(seen).toEqual(['GET /api/v1/health -', 'GET /api/v1/os Bearer forged'])
      expect(reused).toBe(false)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(logged()).toContain('token not accepted by port')
    })

    it('LaunchAgent installed: the same takeover, one /shutdown, and then a wait instead of a spawn (M5 B4a)', async () => {
      const { spawnProcess } = await started(forged(true))
      expect(seen).toEqual(['GET /api/v1/health -', 'POST /api/v1/shutdown Bearer forged'])
      expect(spawnProcess).not.toHaveBeenCalled()
    })
  })
})

describe('fetchDaemonHealth', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('treats HTTP 200 with a non-JSON body as a live peer with no protocol version', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('not-json', {
      status: 200,
      headers: { 'content-type': 'text/plain' },
    })))
    await expect(fetchDaemonHealth({ port: 5555, token: 'tok' })).resolves.toEqual({
      ok: true,
      protocolVersion: null,
    })
  })

  it("reads /health's version when it is a string (M5 B5)", async () => {
    const body = (version: unknown) => vi.fn(async () => Response.json({ protocol_version: 1, version }))
    vi.stubGlobal('fetch', body('0.6.0'))
    await expect(fetchDaemonHealth({ port: 5555, token: 'tok' })).resolves.toEqual({ ok: true, protocolVersion: 1, version: '0.6.0' })
    vi.stubGlobal('fetch', body(6))
    await expect(fetchDaemonHealth({ port: 5555, token: 'tok' })).resolves.toEqual({ ok: true, protocolVersion: 1, version: null })
  })

  it('treats a network failure as absent', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => {
      throw new Error('connect ECONNREFUSED')
    }))
    await expect(fetchDaemonHealth({ port: 5555, token: 'tok' })).resolves.toEqual({
      ok: false,
      protocolVersion: null,
    })
  })
})

describe('BackendManager near-simultaneous startup recovery (PR #602 review, Medium finding)', () => {
  // Mirrors HEALTH_INTERVAL_MS / MAX_HEALTH_FAILURES from backend-manager.ts
  // (not exported — duplicated here deliberately so the test drives the real
  // setInterval-based health loop rather than calling a private method).
  const HEALTH_INTERVAL_MS = 5_000
  const MAX_HEALTH_FAILURES = 3

  function fakeChild(pid: number): ChildProcess {
    const ee = new EventEmitter() as unknown as ChildProcess
    Object.assign(ee, { pid, stdout: null, stderr: null, kill: vi.fn().mockReturnValue(true) })
    return ee
  }

  afterEach(() => {
    vi.useRealTimers()
  })

  it('re-detects an external daemon that only becomes visible after this app already spawned its own, instead of looping self-respawns forever', async () => {
    vi.useFakeTimers()

    // Scenario: CLI (`agent24 daemon start`) and the desktop app start at
    // nearly the same time. At desktop start(), the CLI hasn't finished
    // writing daemon.json yet, so tryReuseExternal() misses it (step 1) and
    // the desktop spawns its own child (step 1). That child loses the Rust
    // singleton lock and never binds a port, so it never reports healthy
    // (step 2) — health checks against it always resolve false. Some time
    // later the CLI's daemon.json is visible and its daemon is healthy
    // (step 3).
    let externalAvailable = false
    const children: ChildProcess[] = []
    const spawnProcess = vi.fn(() => {
      const child = fakeChild(1000 + children.length)
      children.push(child)
      return child
    })
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => (externalAvailable
        ? { port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }
        : null),
      checkHealth: vi.fn((endpoint: { port: number } | null) => {
        // The external daemon's own endpoint is only healthy once it
        // becomes available; a self-spawned child's endpoint (currentEndpoint
        // stays null here since stdout is null / no ready line ever arrives,
        // exactly like the real lost-singleton-lock failure) never is.
        if (endpoint && endpoint.port === 5555) return Promise.resolve(externalAvailable)
        return Promise.resolve(false)
      }),
      fetchHealth: vi.fn((endpoint: { port: number }) => {
        if (endpoint.port === 5555 && externalAvailable) {
          return Promise.resolve({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
        }
        return Promise.resolve({ ok: false, protocolVersion: null })
      }),
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })

    await manager.start()
    expect(spawnProcess).toHaveBeenCalledTimes(1) // step 1: missed external, spawned its own

    // Drive past MAX_HEALTH_FAILURES consecutive failed health checks on the
    // self-spawned (never-healthy) child (step 2).
    for (let i = 0; i < MAX_HEALTH_FAILURES; i++) {
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
    }
    // At the failure threshold the external daemon is still invisible, so
    // this pass falls back to spawning again — same as before the fix.
    expect(spawnProcess).toHaveBeenCalledTimes(2)

    // The CLI's daemon.json is now visible and its daemon is healthy (step 3).
    externalAvailable = true

    // Drive past the failure threshold again on the second self-spawned
    // (still never-healthy) child.
    for (let i = 0; i < MAX_HEALTH_FAILURES; i++) {
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
    }

    // step 4: should now be connected to the external daemon, not spawning a
    // third self-managed child, and the earlier self-spawned children should
    // have been killed rather than left running alongside the external one.
    expect(manager.isExternalDaemon()).toBe(true)
    expect(getBackendEndpoint()).toEqual({ port: 5555 })
    expect(spawnProcess).toHaveBeenCalledTimes(2) // no third spawn
    expect(children[0].kill).toHaveBeenCalledWith('SIGTERM')
    expect(children[1].kill).toHaveBeenCalledWith('SIGTERM')

    manager.stop()
  })

  it('a live daemon whose daemon.json the strict parser refuses (unknown auth_mode) is incompatible, never spawned over', async () => {
    vi.useFakeTimers()
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: '', pid: 4242, authMode: 'capabilities', rejected: 'unknown auth_mode' }),
      checkHealth: vi.fn().mockResolvedValue(false),
      isAlive: () => true,
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()
      expect(external.fetchHealth).toHaveBeenCalledWith({ port: 5555 })
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(getBackendEndpoint()).toBeNull()
      expect(manager.status()).toBe('error')
      expect(manager.statusDetail()).toMatchObject({ kind: 'protocol_mismatch', pid: 4242, reason: 'unknown auth_mode' })
      for (let i = 0; i < MAX_HEALTH_FAILURES + 2; i++) await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
      warn.mockRestore()
      vi.useRealTimers()
    }
  })

  it('a refused record whose pid is alive stays incompatible even when /health does not answer', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: '', pid: 4242, authMode: 'capabilities', rejected: 'unknown auth_mode' }),
      checkHealth: vi.fn().mockResolvedValue(false),
      isAlive: () => true,
      fetchHealth: vi.fn().mockResolvedValue({ ok: false, protocolVersion: null }),
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.status()).toBe('error')
    } finally {
      manager.stop()
      warn.mockRestore()
    }
  })

  describe('a refused daemon.json (rejected) and who may spawn', () => {
    const rejected = (pid: number): ExternalDaemonState => ({ port: 5555, token: '', pid, authMode: 'capabilities', rejected: 'unknown auth_mode' })
    const silent = { ok: false, protocolVersion: null }

    it('processAlive: pid 0 (own process group), pid 1 (EPERM) and junk are never a daemon; a real pid is', () => {
      expect(processAlive(0)).toBe(false)
      expect(processAlive(1)).toBe(false)
      expect(processAlive(-5)).toBe(false)
      expect(processAlive(Number.NaN)).toBe(false)
      expect(processAlive(process.pid)).toBe(true)
    })

    for (const pid of [0, 1]) {
      it(`pid ${pid} is no live daemon: the record is stale and the manager spawns`, async () => {
        const spawnProcess = vi.fn(() => fakeChild(111))
        const external: ExternalDaemonSource = {
          ...launchAgent(), read: () => rejected(pid), checkHealth: vi.fn(), isAlive: processAlive, fetchHealth: vi.fn(),
        }
        const manager = new BackendManager({ external, spawnProcess })
        await manager.start()
        expect(spawnProcess).toHaveBeenCalledTimes(1)
        expect(external.fetchHealth).not.toHaveBeenCalled()
        manager.stop()
      })
    }

    it('a dead pid is stale: spawns (a live-pid-only guard would let this regress silently)', async () => {
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(), read: () => rejected(4242), checkHealth: vi.fn(), isAlive: () => false, fetchHealth: vi.fn(),
      }
      const manager = new BackendManager({ external, spawnProcess })
      await manager.start()
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      manager.stop()
    })

    it('silent /health: ticks never spawn, but after 3 silent probes the tray start works and the detail says to delete daemon.json', async () => {
      vi.useFakeTimers()
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
      const spawnProcess = vi.fn(() => fakeChild(111))
      const external: ExternalDaemonSource = {
        ...launchAgent(), read: () => rejected(4242), checkHealth: vi.fn(), isAlive: () => true, fetchHealth: vi.fn().mockResolvedValue(silent),
      }
      const manager = new BackendManager({ external, spawnProcess })
      try {
        await manager.start() // probe 1
        expect(manager.statusDetail()?.hint).toBeUndefined()
        manager.startDaemon()
        expect(spawnProcess).not.toHaveBeenCalled() // still blocked: too early
        await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS) // probe 2
        expect(spawnProcess).not.toHaveBeenCalled()
        await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS) // probe 3
        expect(spawnProcess).not.toHaveBeenCalled() // the automatic loop never spawns
        expect(manager.statusDetail()).toMatchObject({ reason: 'unknown auth_mode', hint: 'delete_daemon_json' })
        manager.startDaemon()
        expect(spawnProcess).toHaveBeenCalledTimes(1)
      } finally {
        manager.stop()
        warn.mockRestore()
        vi.useRealTimers()
      }
    })

    it('an answering /health resets the count: the tray start stays blocked', async () => {
      vi.useFakeTimers()
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
      const spawnProcess = vi.fn(() => fakeChild(111))
      const fetchHealth = vi.fn().mockResolvedValue(silent)
      const external: ExternalDaemonSource = {
        ...launchAgent(), read: () => rejected(4242), checkHealth: vi.fn(), isAlive: () => true, fetchHealth,
      }
      const manager = new BackendManager({ external, spawnProcess })
      try {
        await manager.start()
        await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
        fetchHealth.mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
        await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS * 3)
        manager.startDaemon()
        expect(spawnProcess).not.toHaveBeenCalled()
        expect(manager.statusDetail()?.hint).toBeUndefined()
      } finally {
        manager.stop()
        warn.mockRestore()
        vi.useRealTimers()
      }
    })
  })

  it('does not spawn over an incompatible external daemon, and the health loop does not retry', async () => {
    vi.useFakeTimers()
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: vi.fn().mockResolvedValue({
        ok: true,
        protocolVersion: CLIENT_PROTOCOL_VERSION + 1,
      }),
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()

      // The external daemon holds the singleton lock. Spawning (now, or on a
      // later health tick) fails and retries forever.
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(getBackendEndpoint()).toBeNull()
      expect(manager.status()).toBe('error')
      const detail = manager.statusDetail()
      expect(detail).toEqual({
        kind: 'protocol_mismatch', daemonVersion: CLIENT_PROTOCOL_VERSION + 1,
        clientVersion: CLIENT_PROTOCOL_VERSION, recordedVersion: CLIENT_PROTOCOL_VERSION, pid: 4242,
      })

      const warnsAfterStart = warn.mock.calls.length
      expect(warnsAfterStart).toBeGreaterThan(0)

      for (let i = 0; i < MAX_HEALTH_FAILURES + 2; i++) {
        await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
      }

      expect(spawnProcess).not.toHaveBeenCalled()
      expect(warn.mock.calls.length).toBe(warnsAfterStart)
      expect(manager.status()).toBe('error')
      expect(external.checkHealth).not.toHaveBeenCalled()

      manager.restart()
      manager.startDaemon()
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(getBackendEndpoint()).toBeNull()
    } finally {
      manager.stop()
      warn.mockRestore()
    }
  })

  it('blocked, then the other side becomes compatible → a later tick reuses it', async () => {
    vi.useFakeTimers()
    let live = CLIENT_PROTOCOL_VERSION + 1
    const fetchHealth = vi.fn(async () => ({ ok: true, protocolVersion: live }))
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth,
    }
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
    try {
      await manager.start()
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.status()).toBe('error')
      expect(manager.isExternalDaemon()).toBe(false)

      live = CLIENT_PROTOCOL_VERSION
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)

      expect(manager.status()).toBe('running')
      expect(fetchHealth.mock.calls.length).toBeGreaterThanOrEqual(2)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(true)
      expect(manager.externalDaemonPid()).toBe(4242)
      expect(getBackendEndpoint()).toEqual({ port: 5555 })
      expect(manager.statusDetail()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('blocked, then a hold whose work fails (a rolled-back install): supervision comes back, so the occupant going lets a later tick spawn (PR-Daemon B4b B1)', async () => {
    vi.useFakeTimers()
    let health: { ok: boolean; protocolVersion: number | null } = { ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION + 1 }
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: vi.fn(async () => health),
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()
      expect(manager.status()).toBe('error')
      await expect(manager.whileStopped(async () => { throw new Error('not_started') })).rejects.toThrow('not_started')
      expect(manager.status()).toBe('error')
      health = { ok: false, protocolVersion: null }
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.status()).not.toBe('stopped')
    } finally {
      manager.stop()
    }
  })

  it('a tray stop while blocked is kept through a hold: still stopped afterwards', async () => {
    vi.useFakeTimers()
    let health: { ok: boolean; protocolVersion: number | null } = { ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION + 1 }
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth: vi.fn(async () => health),
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()
      manager.stopDaemon()
      expect(await manager.whileStopped(async () => 'ran')).toBe('ran')
      health = { ok: false, protocolVersion: null }
      // The occupant gone: only a manager the user had not stopped spawns now.
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS * 3)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('blocked, then the occupant stops answering → a later tick clears the block and spawns once', async () => {
    vi.useFakeTimers()
    let health: { ok: boolean; protocolVersion: number | null } = {
      ok: true,
      protocolVersion: CLIENT_PROTOCOL_VERSION + 1,
    }
    const fetchHealth = vi.fn(async () => health)
    const spawnProcess = vi.fn(() => fakeChild(111))
    const external: ExternalDaemonSource = {
      ...launchAgent(),
      read: () => ({ port: 5555, token: 'tok', pid: 4242, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }),
      checkHealth: vi.fn().mockResolvedValue(false),
      fetchHealth,
    }
    const manager = new BackendManager({ external, spawnProcess })
    try {
      await manager.start()
      expect(manager.status()).toBe('error')
      expect(spawnProcess).not.toHaveBeenCalled()

      health = { ok: false, protocolVersion: null }
      await vi.advanceTimersByTimeAsync(HEALTH_INTERVAL_MS)

      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.status()).not.toBe('error')
      expect(manager.statusDetail()).toBeNull()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(fetchHealth.mock.calls.length).toBeGreaterThanOrEqual(2)
    } finally {
      manager.stop()
    }
  })
})

describe('resolveNodeEntryFrom (REV-01: path depth, no injection)', () => {
  const want = path.resolve('/R/packages/node-daemon/dist/server.js')
  it.each(['/R/apps/desktop/dist/main', '/R/apps/desktop/src/main'])('%s → <repo>/packages/node-daemon/dist/server.js', (dir) => {
    expect(resolveNodeEntryFrom(dir, () => true)).toBe(want)
  })
  it('throws with a build hint when the file is absent', () => {
    expect(() => resolveNodeEntryFrom('/R/apps/desktop/dist/main', () => false)).toThrow(/node-daemon build/)
  })
  it('the real __dirname (src/main) resolves to this checkout\'s packages/node-daemon', () => {
    expect(resolveNodeEntryFrom(__dirname, () => true)).toBe(path.resolve(__dirname, '../../../../packages/node-daemon/dist/server.js'))
    expect(fs.existsSync(path.resolve(__dirname, '../../../../packages/node-daemon/package.json'))).toBe(true)
  })
})

describe('selectedBackend (ADR-037 / CORE-8: node-daemon not shipped)', () => {
  const prevB = process.env['AGENT24_BACKEND']
  const prevN = process.env['NODE_ENV']
  const restore = (k: string, v: string | undefined) => {
    if (v === undefined) delete process.env[k]
    else process.env[k] = v
  }
  afterEach(() => {
    restore('AGENT24_BACKEND', prevB)
    restore('NODE_ENV', prevN)
    vi.restoreAllMocks()
  })
  const ok = () => '/fake/server.js'
  const noWarnSpy = () => vi.spyOn(console, 'warn').mockImplementation(() => {})

  it('packaged + AGENT24_BACKEND=node → rust, with a warning', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    const warn = noWarnSpy()
    expect(selectedBackend(true, ok)).toBe('rust')
    expect(warn).toHaveBeenCalledOnce()
  })

  it('dev + AGENT24_BACKEND=node → node', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    expect(selectedBackend(false, ok)).toBe('node')
  })

  it('unset → rust in both modes', () => {
    delete process.env['AGENT24_BACKEND']
    expect(selectedBackend(true, ok)).toBe('rust')
    expect(selectedBackend(false, ok)).toBe('rust')
  })

  it('dev + node but node-daemon unresolvable → warn and fall back to rust (no throw)', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    const warn = noWarnSpy()
    const bad = () => {
      throw new Error('Cannot find module')
    }
    expect(selectedBackend(false, bad)).toBe('rust')
    expect(warn).toHaveBeenCalledOnce()
  })

  it('BackendManager: injected isPackaged=true wins over inherited NODE_ENV=development', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    process.env['NODE_ENV'] = 'development'
    noWarnSpy()
    expect(new BackendManager({ isPackaged: true, resolveNode: ok }).backendKind()).toBe('rust')
  })

  it('BackendManager: kind follows the injected isPackaged (false → node)', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    process.env['NODE_ENV'] = 'production'
    expect(new BackendManager({ isPackaged: false, resolveNode: ok }).backendKind()).toBe('node')
  })

  it('BackendManager: no injection fails closed (rust)', () => {
    process.env['AGENT24_BACKEND'] = 'node'
    noWarnSpy()
    expect(new BackendManager({ resolveNode: ok }).backendKind()).toBe('rust')
  })
})

describe('resolveRustBinary (ADR-037: packaged decided by injected isPackaged)', () => {
  const prevN = process.env['NODE_ENV']
  const prevBin = process.env['AGENT24D_BIN']
  const prevRes = (process as { resourcesPath?: string }).resourcesPath
  afterEach(() => {
    if (prevN === undefined) delete process.env['NODE_ENV']
    else process.env['NODE_ENV'] = prevN
    if (prevBin === undefined) delete process.env['AGENT24D_BIN']
    else process.env['AGENT24D_BIN'] = prevBin
    ;(process as { resourcesPath?: string }).resourcesPath = prevRes
  })
  const exe = process.platform === 'win32' ? 'agent24d.exe' : 'agent24d'

  it('isPackaged=true + inherited NODE_ENV=development → resourcesPath/backend binary', () => {
    delete process.env['AGENT24D_BIN']
    process.env['NODE_ENV'] = 'development'
    ;(process as { resourcesPath?: string }).resourcesPath = '/app/Resources'
    expect(resolveRustBinary(true)).toBe(path.join('/app/Resources', 'backend', exe))
  })

  it('isPackaged=false + NODE_ENV=production → rust/target/debug', () => {
    delete process.env['AGENT24D_BIN']
    process.env['NODE_ENV'] = 'production'
    expect(resolveRustBinary(false)).toBe(
      path.join(path.resolve(__dirname, '..', '..', '..', '..'), 'rust', 'target', 'debug', exe),
    )
  })
})

describe('daemon credential stays out of the endpoint (KB-HOST-01 PR-A1)', () => {
  const savedBackend = process.env['AGENT24_BACKEND']

  afterEach(() => {
    if (savedBackend === undefined) delete process.env['AGENT24_BACKEND']
    else process.env['AGENT24_BACKEND'] = savedBackend
  })

  function childAnnouncing(ready: Record<string, unknown>): ChildProcess {
    const stdout = new PassThrough()
    const ee = new EventEmitter() as unknown as ChildProcess
    Object.assign(ee, { pid: 7, stdout, stderr: null, kill: vi.fn().mockReturnValue(true) })
    setImmediate(() => stdout.write(JSON.stringify({ type: 'ready', ...ready }) + '\n'))
    return ee
  }

  async function startWith(ready: Record<string, unknown>, authMode: DaemonAuthMode = 'legacy'): Promise<BackendManager> {
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({
      external,
      authMode,
      // dev build: the node reference daemon is only honoured outside a packaged app
      isPackaged: false,
      resolveNode: () => '/x/server.js',
      spawnProcess: () => childAnnouncing(ready),
    })
    await manager.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    return manager
  }

  it('the rust ready token becomes a bearer header, never part of the endpoint', async () => {
    delete process.env['AGENT24_BACKEND']
    const manager = await startWith({ port: 4100, token: 'secret' })
    expect(getBackendEndpoint()).toEqual({ port: 4100 })
    expect(daemonConnection()).toEqual({ port: 4100, authHeaders: { Authorization: 'Bearer secret' } })
    expect(daemonCliEndpoint()).toEqual({ port: 4100, token: 'secret' })
    manager.stop()
  })

  it('a rust daemon that announced no token gets no connection: nothing is sent without a credential', async () => {
    delete process.env['AGENT24_BACKEND']
    const events: string[] = []
    const stop = onDaemonReady(() => { events.push('ready') })
    try {
      const manager = await startWith({ port: 4101 })
      expect(getBackendEndpoint()).toEqual({ port: 4101 })
      expect(daemonConnection()).toBeNull()
      expect(daemonCliEndpoint()).toBeNull()
      expect(daemonAuthMode()).toBeNull()
      expect(events).toEqual([])
      manager.stop()
    } finally {
      stop()
    }
  })

  it('the health tick probes the current port', async () => {
    delete process.env['AGENT24_BACKEND']
    const checkHealth = vi.fn().mockResolvedValue(true)
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth })
    const manager = new BackendManager({ external, authMode: 'legacy', spawnProcess: () => childAnnouncing({ port: 4102, token: 't' }) })
    await manager.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    await (manager as unknown as { tick(): Promise<void> }).tick()
    expect(checkHealth).toHaveBeenLastCalledWith({ port: 4102 })
    manager.stop()
  })

  it('no credential outlives its daemon: exit, error, restart and stop all clear it', async () => {
    delete process.env['AGENT24_BACKEND']
    const children: ChildProcess[] = []
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({
      external,
      authMode: 'legacy',
      spawnProcess: () => {
        const child = childAnnouncing({ port: 4200 + children.length, token: `t${children.length}` })
        children.push(child)
        return child
      },
    })
    await manager.start()
    await vi.waitFor(() => expect(daemonConnection()).not.toBeNull())

    children[0].emit('exit', 1)
    expect(daemonConnection()).toBeNull()

    manager.restart()
    await vi.waitFor(() => expect(daemonConnection()?.port).toBe(4201))
    children[1].emit('error', new Error('spawn failed'))
    expect(daemonConnection()).toBeNull()

    manager.restart()
    expect(daemonConnection()).toBeNull()
    await vi.waitFor(() => expect(daemonConnection()?.port).toBe(4202))

    manager.stop()
    expect(daemonConnection()).toBeNull()
  })

  it('a dead external daemon\'s credential is gone before the fallback child is ready', async () => {
    let healthy = true
    const external: ExternalDaemonSource = withProbe({
      read: () => ({ port: 5558, token: 'external', pid: 4245, authMode: 'legacy' }),
      checkHealth: vi.fn(() => Promise.resolve(healthy)),
    })
    // The fallback child never announces readiness (no stdout).
    const silentChild = (): ChildProcess => {
      const ee = new EventEmitter() as unknown as ChildProcess
      Object.assign(ee, { pid: 9, stdout: null, stderr: null, kill: vi.fn().mockReturnValue(true) })
      return ee
    }
    const manager = new BackendManager({ external, spawnProcess: silentChild, authMode: 'legacy' })
    await manager.start()
    expect(daemonConnection()).not.toBeNull()
    expect(daemonAuthMode()).toBe('legacy')

    healthy = false
    const tick = (manager as unknown as { tick(): Promise<void> }).tick.bind(manager)
    for (let i = 0; i < 3; i++) await tick() // MAX_HEALTH_FAILURES
    expect(manager.isExternalDaemon()).toBe(false)
    expect(daemonConnection()).toBeNull()
    manager.stop()
  })

  it('the node mock takes no credential and is still reachable', async () => {
    process.env['AGENT24_BACKEND'] = 'node'
    const manager = await startWith({ port: 8765 })
    expect(daemonConnection()).toEqual({ port: 8765, authHeaders: {} })
    expect(daemonCliEndpoint()).toEqual({ port: 8765, token: '' })
    manager.stop()
  })

  it('a reused legacy record without a token gets no connection', async () => {
    const external: ExternalDaemonSource = withProbe({
      read: () => ({ port: 5556, token: '', pid: 4243, authMode: 'legacy' }),
      checkHealth: vi.fn().mockResolvedValue(true),
    })
    const manager = new BackendManager({ external, spawnProcess: vi.fn(), authMode: 'legacy' })
    await manager.start()
    expect(getBackendEndpoint()).toEqual({ port: 5556 })
    expect(daemonConnection()).toBeNull()
    manager.stop()
  })
})

describe('capability-mode startup (KB-HOST-01 PR-A2)', () => {
  const savedBackend = process.env['AGENT24_BACKEND']

  afterEach(() => {
    if (savedBackend === undefined) delete process.env['AGENT24_BACKEND']
    else process.env['AGENT24_BACKEND'] = savedBackend
    vi.restoreAllMocks()
  })

  function childAnnouncing(ready: Record<string, unknown>): ChildProcess {
    const stdout = new PassThrough()
    const ee = new EventEmitter() as unknown as ChildProcess
    Object.assign(ee, { pid: 8, stdout, stderr: null, kill: vi.fn().mockReturnValue(true) })
    setImmediate(() => stdout.write(JSON.stringify({ type: 'ready', ...ready }) + '\n'))
    return ee
  }

  it('the rust daemon runs in capability mode except on Windows; the node mock stays legacy', () => {
    expect(selectedAuthMode('rust', 'darwin')).toBe('capabilities')
    expect(selectedAuthMode('rust', 'linux')).toBe('capabilities')
    expect(selectedAuthMode('rust', 'win32')).toBe('legacy')
    expect(selectedAuthMode('node', 'darwin')).toBe('legacy')
  })

  it('spawns in capability mode and takes the host token from the private ready line', async () => {
    delete process.env['AGENT24_BACKEND']
    const spawnProcess = vi.fn(() =>
      childAnnouncing({ port: 4300, auth_mode: 'capabilities', product_host_token: 'host', generation: 'g' }),
    )
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    expect(spawnProcess).toHaveBeenCalledWith('rust', 'capabilities')
    expect(getBackendEndpoint()).toEqual({ port: 4300 })
    expect(daemonConnection()).toEqual({ port: 4300, authHeaders: { Authorization: 'Bearer host' } })
    manager.stop()
  })

  it('a daemon that answers in the other mode gets no connection', async () => {
    delete process.env['AGENT24_BACKEND']
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const asksCapabilities = new BackendManager({
      external,
      authMode: 'capabilities',
      spawnProcess: () => childAnnouncing({ port: 4301, token: 'legacy-token' }),
    })
    await asksCapabilities.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    expect(daemonConnection()).toBeNull()
    asksCapabilities.stop()

    const asksLegacy = new BackendManager({
      external,
      authMode: 'legacy',
      spawnProcess: () => childAnnouncing({ port: 4302, auth_mode: 'capabilities', product_host_token: 'host', token: 'x' }),
    })
    await asksLegacy.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    expect(daemonConnection()).toBeNull()
    asksLegacy.stop()

    // A host token under any other mode, or one that is not a string, is no
    // credential either (PR-Daemon #1184 Low 1 / Low A).
    for (const ready of [
      { port: 4313, auth_mode: 'legacy_single_token', product_host_token: 'x' },
      { port: 4314, auth_mode: 'capabilities', product_host_token: 42 },
    ]) {
      const error = vi.spyOn(console, 'error').mockImplementation(() => {})
      const manager = new BackendManager({ external, authMode: 'capabilities', spawnProcess: () => childAnnouncing(ready) })
      await manager.start()
      await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
      expect(daemonConnection()).toBeNull()
      expect(error).toHaveBeenCalledWith(expect.stringContaining('carries no credential'))
      manager.stop()
      error.mockRestore()
    }
  })

  it('another host\'s live capability daemon blocks: nothing reused, nothing spawned, until it is gone', async () => {
    let foreignAlive = true
    const spawnProcess = vi.fn(() =>
      childAnnouncing({ port: 4303, auth_mode: 'capabilities', product_host_token: 'mine' }),
    )
    const external: ExternalDaemonSource = withProbe({
      read: () => (foreignAlive ? { port: 5557, token: '', pid: 4244, authMode: 'capabilities' } : null),
      checkHealth: vi.fn().mockResolvedValue(true),
    })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    const tick = (manager as unknown as { tick(): Promise<void> }).tick.bind(manager)

    expect(spawnProcess).not.toHaveBeenCalled()
    expect(manager.isExternalDaemon()).toBe(false)
    expect(daemonConnection()).toBeNull()
    expect(manager.status()).toBe('blocked')
    expect(manager.foreignDaemonPid()).toBe(4244)

    for (let i = 0; i < 5; i++) await tick()
    expect(spawnProcess).not.toHaveBeenCalled()
    expect(manager.status()).toBe('blocked')

    foreignAlive = false
    await tick()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.foreignDaemonPid()).toBeNull()
    await vi.waitFor(() => expect(daemonConnection()?.port).toBe(4303))
    manager.stop()
  })

  it('a manual restart while blocked starts exactly one child and leaves the blocked state', async () => {
    let foreignAlive = true
    const children: ChildProcess[] = []
    const spawnProcess = vi.fn(() => {
      const child = childAnnouncing({ port: 4306 + children.length, auth_mode: 'capabilities', product_host_token: 'mine' })
      children.push(child)
      return child
    })
    const external: ExternalDaemonSource = withProbe({
      read: () => (foreignAlive ? { port: 5560, token: '', pid: 4247, authMode: 'capabilities' } : null),
      checkHealth: vi.fn().mockResolvedValue(true),
    })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    expect(manager.status()).toBe('blocked')

    manager.restart()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.foreignDaemonPid()).toBeNull()
    foreignAlive = false
    await (manager as unknown as { tick(): Promise<void> }).tick()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    manager.stop()
  })

  it('a reused legacy daemon that dies while another host takes the data dir leaves no connection behind', async () => {
    let healthyLegacy = true
    let record: ExternalDaemonState = { port: 5561, token: 'legacy', pid: 4248, authMode: 'legacy' }
    const spawnProcess = vi.fn(() => childAnnouncing({ port: 4310, auth_mode: 'capabilities', product_host_token: 'mine' }))
    const external: ExternalDaemonSource = withProbe({
      read: () => record,
      // The legacy daemon answers until it dies; the other host's always does.
      checkHealth: ({ port }) => Promise.resolve(port === 5562 || (port === 5561 && healthyLegacy)),
    })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
    await manager.start()
    expect(manager.isExternalDaemon()).toBe(true)

    healthyLegacy = false
    record = { port: 5562, token: '', pid: 4249, authMode: 'capabilities' }
    const tick = (manager as unknown as { tick(): Promise<void> }).tick.bind(manager)
    for (let i = 0; i < 3; i++) await tick() // MAX_HEALTH_FAILURES
    expect(manager.status()).toBe('blocked')
    expect(manager.foreignDaemonPid()).toBe(4249)
    expect(manager.isExternalDaemon()).toBe(false)
    expect(manager.externalDaemonPid()).toBeNull()
    expect(daemonConnection()).toBeNull()
    expect(spawnProcess).not.toHaveBeenCalled()
    manager.stop()
  })

  describe('a tray action during a pending probe wins over its stale result', () => {
    function blockedManager() {
      let probe: ((alive: boolean) => void) | null = null
      const spawnProcess = vi.fn(() => childAnnouncing({ port: 4311, auth_mode: 'capabilities', product_host_token: 'mine' }))
      const external: ExternalDaemonSource = withProbe({
        read: () => ({ port: 5563, token: '', pid: 4250, authMode: 'capabilities' }),
        checkHealth: vi.fn().mockResolvedValue(true),
      })
      const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
      const holdNextProbe = () => {
        vi.mocked(external.checkHealth).mockImplementationOnce(() => new Promise((resolve) => { probe = resolve }))
      }
      const tick = (manager as unknown as { tick(): Promise<void> }).tick.bind(manager)
      return { manager, spawnProcess, holdNextProbe, tick, answer: (alive: boolean) => probe!(alive) }
    }

    it('stop or app quit: the foreign daemon going away meanwhile starts nothing', async () => {
      for (const action of ['stopDaemon', 'stop'] as const) {
        const m = blockedManager()
        await m.manager.start()
        expect(m.manager.status()).toBe('blocked')
        m.holdNextProbe()
        const pending = m.tick()
        m.manager[action]()
        m.answer(false)
        await pending
        expect(m.spawnProcess).not.toHaveBeenCalled()
        m.manager.stop()
      }
    })

    it('restart or start: exactly one child, and a late `foreign` answer does not re-block it', async () => {
      for (const action of ['restart', 'startDaemon'] as const) for (const alive of [false, true]) {
        const m = blockedManager()
        await m.manager.start()
        m.holdNextProbe()
        const pending = m.tick()
        m.manager[action]()
        m.answer(alive)
        await pending
        expect(m.spawnProcess).toHaveBeenCalledTimes(1)
        expect(m.manager.foreignDaemonPid()).toBeNull()
        expect(m.manager.status()).not.toBe('blocked')
        m.manager.stop()
      }
    })

    it('app quit during the first probe of start(): no child and no health loop afterwards', async () => {
      vi.useFakeTimers()
      try {
        const m = blockedManager()
        m.holdNextProbe()
        const starting = m.manager.start()
        m.manager.stop()
        m.answer(false)
        await starting
        await vi.advanceTimersByTimeAsync(25_000) // five health intervals
        expect(m.spawnProcess).not.toHaveBeenCalled()
        expect(vi.getTimerCount()).toBe(0)
      } finally {
        vi.useRealTimers()
      }
    })

    it('stop during a failing health tick of our own child starts no replacement', async () => {
      const spawnProcess = vi.fn(() => childAnnouncing({ port: 4312, auth_mode: 'capabilities', product_host_token: 'mine' }))
      let probe: ((alive: boolean) => void) | null = null
      const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(false) })
      const manager = new BackendManager({ external, spawnProcess, authMode: 'legacy' })
      await manager.start()
      const tick = (manager as unknown as { tick(): Promise<void> }).tick.bind(manager)
      for (let i = 0; i < 2; i++) await tick() // one short of MAX_HEALTH_FAILURES
      vi.mocked(external.checkHealth).mockImplementationOnce(() => new Promise((resolve) => { probe = resolve }))
      const pending = tick()
      manager.stopDaemon()
      probe!(false)
      await pending
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.status()).toBe('stopped')
      manager.stop()
    })
  })

  it('a stale capability record (daemon not answering) does not block: spawns its own', async () => {
    const spawnProcess = vi.fn(() =>
      childAnnouncing({ port: 4304, auth_mode: 'capabilities', product_host_token: 'mine' }),
    )
    const external: ExternalDaemonSource = withProbe({
      read: () => ({ port: 5559, token: '', pid: 4246, authMode: 'capabilities' }),
      checkHealth: vi.fn().mockResolvedValue(false),
    })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    expect(spawnProcess).toHaveBeenCalledTimes(1)
    expect(manager.status()).not.toBe('blocked')
    await vi.waitFor(() => expect(daemonConnection()?.port).toBe(4304))
    manager.stop()
  })

  it('asking for legacy accepts only a legacy ready line, not an unknown mode', async () => {
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({
      external,
      authMode: 'legacy',
      spawnProcess: () => childAnnouncing({ port: 4305, auth_mode: 'something_new', token: 'x' }),
    })
    await manager.start()
    await vi.waitFor(() => expect(getBackendEndpoint()).not.toBeNull())
    expect(daemonConnection()).toBeNull()
    manager.stop()
  })

  it('a ready line is never echoed to the log, even when malformed', async () => {
    const log = vi.spyOn(console, 'log').mockImplementation(() => {})
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({
      external,
      authMode: 'capabilities',
      spawnProcess: () => childAnnouncing({ port: 'not-a-number', product_host_token: 'leaky' }),
    })
    await manager.start()
    await new Promise((r) => setTimeout(r, 50))
    expect(getBackendEndpoint()).toBeNull()
    expect(log.mock.calls.flat().join(' ')).not.toContain('leaky')
    manager.stop()
  })

  it('publishes a ready event for the first connection and again after restart', async () => {
    const events: Array<{ port: number; mode: ReturnType<typeof daemonAuthMode> }> = []
    const stop = onDaemonReady(() => {
      events.push({ port: daemonConnection()?.port ?? 0, mode: daemonAuthMode() })
    })
    const children: ChildProcess[] = []
    const external: ExternalDaemonSource = withProbe({ read: () => null, checkHealth: vi.fn().mockResolvedValue(true) })
    const manager = new BackendManager({
      external,
      authMode: 'capabilities',
      spawnProcess: () => {
        const child = childAnnouncing({
          port: 4400 + children.length,
          auth_mode: 'capabilities',
          product_host_token: `host-${children.length}`,
        })
        children.push(child)
        return child
      },
    })
    try {
      await manager.start()
      await vi.waitFor(() => expect(events).toEqual([{ port: 4400, mode: 'capabilities' }]))
      manager.restart()
      await vi.waitFor(() => expect(events).toEqual([
        { port: 4400, mode: 'capabilities' },
        { port: 4401, mode: 'capabilities' },
      ]))
    } finally {
      stop()
      manager.stop()
    }
  })
})

describe('BackendManager enrols with the LaunchAgent daemon (M5 B2)', () => {
  const record: ExternalDaemonState = {
    port: 5555, token: '', pid: 4242, authMode: 'capabilities', protocolVersion: CLIENT_PROTOCOL_VERSION,
    enrollEndpoint: '/data/enroll.sock', generation: 'gen-1',
  }
  const child = (): ChildProcess => Object.assign(new EventEmitter(), { pid: 111, stdout: null, stderr: null, kill: vi.fn() }) as unknown as ChildProcess
  let logged: () => string
  beforeEach(() => {
    const spies = [vi.spyOn(console, 'log').mockImplementation(() => {}), vi.spyOn(console, 'warn').mockImplementation(() => {})]
    logged = () => spies.flatMap((spy) => spy.mock.calls.flat()).join('\n')
  })
  afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers() })

  /** A session double: `renew` hands out `daily-2`, `daily-3`, …; `end` plays the daemon closing it. */
  function session(token = 'daily-1') {
    let n = 1
    const listeners: Array<(why: EnrolError) => void> = []
    const s = {
      token,
      renew: vi.fn(async () => { n += 1; s.token = `daily-${n}`; return s.token }),
      onClose: (l: (why: EnrolError) => void) => { listeners.push(l) },
      close: vi.fn(),
      turn: vi.fn(async (fn: (elevate: () => Promise<string>, token: string) => Promise<unknown>) => fn(async () => `grant-for-${s.token}`, s.token)),
      end: (code: string) => { for (const l of listeners.splice(0)) l(new EnrolError(code, code)) },
    }
    return s
  }
  function serviceDaemon(over: Partial<ExternalDaemonSource> = {}): ExternalDaemonSource {
    return {
      read: () => record,
      checkHealth: vi.fn().mockResolvedValue(true),
      fetchHealth: vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION }),
      serviceInstalled: () => true,
      acceptsToken: vi.fn().mockResolvedValue(true),
      requestShutdown: vi.fn().mockResolvedValue(202),
      isAlive: () => true,
      ...over,
    }
  }

  it('enrols on the advertised socket, uses the daily token, and never spawns', async () => {
    const s = session()
    const external = serviceDaemon({ enrol: vi.fn().mockResolvedValue(s) })
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(external.enrol).toHaveBeenCalledWith({ socketPath: '/data/enroll.sock', generation: 'gen-1', httpPort: 5555 })
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(external.requestShutdown).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(true)
      expect(manager.status()).toBe('running')
      expect(daemonConnection()).toEqual({ port: 5555, authHeaders: { Authorization: 'Bearer daily-1' } })
      expect(daemonAuthMode()).toBe('capabilities')
      expect(logged()).toContain('enrolled as first-party shell')
      expect(logged()).not.toContain('daily-1')
    } finally {
      manager.stop()
    }
    expect(s.close).toHaveBeenCalled()
    expect(daemonConnection()).toBeNull()
  })

  it('the service daemon is enrolled whatever serviceInstalled says: never taken over, never spawned over (M5 B6)', async () => {
    for (const managed of [true, false]) {
      const s = session()
      const external = serviceDaemon({ serviceInstalled: () => managed, enrol: vi.fn().mockResolvedValue(s) })
      const spawnProcess = vi.fn(child)
      const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
      await manager.start()
      try {
        expect(external.enrol).toHaveBeenCalledTimes(1)
        expect(external.requestShutdown).not.toHaveBeenCalled()
        expect(external.acceptsToken).not.toHaveBeenCalled()
        expect(spawnProcess).not.toHaveBeenCalled()
        expect(manager.isExternalDaemon()).toBe(true)
        expect(logged()).not.toContain('taking over CLI daemon')
      } finally {
        manager.stop()
      }
    }
  })

  it('with the LaunchAgent installed and nothing up yet: no spawn, it waits, then enrols once the service daemon writes its record (M5 B4a)', async () => {
    vi.useFakeTimers()
    let current: ExternalDaemonState | null = null
    const s = session()
    const spawnProcess = vi.fn(child)
    const external = serviceDaemon({ read: () => current, enrol: vi.fn().mockResolvedValue(s) })
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.serviceWaitMs()).toBe(0)
      await vi.advanceTimersByTimeAsync(30_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.serviceWaitMs()).toBe(30_000)
      current = record
      await vi.advanceTimersByTimeAsync(5_000)
      expect(external.enrol).toHaveBeenCalledTimes(1)
      expect(manager.isExternalDaemon()).toBe(true)
      expect(manager.serviceWaitMs()).toBeNull()
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('with the LaunchAgent installed, a legacy daemon is taken over and then waited on, never spawned over (M5 B4a)', async () => {
    const legacy: ExternalDaemonState = { port: 5557, token: 'tok', pid: 4243, authMode: 'legacy', protocolVersion: CLIENT_PROTOCOL_VERSION }
    let alive = true
    const external = serviceDaemon({
      read: () => (alive ? legacy : null),
      requestShutdown: vi.fn(async () => { alive = false; return 202 }),
      isAlive: () => alive,
    })
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external, spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(external.requestShutdown).toHaveBeenCalledWith({ port: 5557 }, 'tok')
      expect(external.acceptsToken).not.toHaveBeenCalled()
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.serviceWaitMs()).not.toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('with the LaunchAgent installed, a service daemon that dies is waited on, not spawned over (M5 B4a)', async () => {
    vi.useFakeTimers()
    let alive = true
    const s = session()
    const spawnProcess = vi.fn(child)
    const checkHealth = vi.fn(async () => alive)
    const manager = new BackendManager({
      external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s), isAlive: () => alive, checkHealth }),
      spawnProcess, authMode: 'capabilities',
    })
    await manager.start()
    try {
      expect(manager.serviceWaitMs()).toBeNull()
      alive = false
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(s.close).toHaveBeenCalled()
      expect(manager.serviceWaitMs()).not.toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('a tray stop while waiting for the service daemon: not waiting any more, and still nothing spawned (M5 B4a)', async () => {
    vi.useFakeTimers()
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ read: () => null }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(manager.serviceWaitMs()).not.toBeNull()
      manager.stopDaemon()
      expect(manager.serviceWaitMs()).toBeNull()
      await vi.advanceTimersByTimeAsync(60_000)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('stopped from the tray and started again: the wait counts from the new start, not from before the stop (M5 B4a)', async () => {
    vi.useFakeTimers()
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ read: () => null }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      await vi.advanceTimersByTimeAsync(40_000)
      manager.stopDaemon()
      await vi.advanceTimersByTimeAsync(40_000)
      expect(manager.serviceWaitMs()).toBeNull()
      manager.startDaemon()
      await vi.advanceTimersByTimeAsync(5_000)
      const waited = manager.serviceWaitMs()
      expect(waited).not.toBeNull()
      expect(waited!).toBeLessThanOrEqual(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('waiting, then the service daemon is up but refuses this app: the refusal is shown, not a wait (Codex B4a C3)', async () => {
    vi.useFakeTimers()
    let current: ExternalDaemonState | null = null
    const enrol = vi.fn().mockRejectedValue(new EnrolError('identity_rejected', 'unsigned'))
    const manager = new BackendManager({ external: serviceDaemon({ read: () => current, enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      expect(manager.serviceWaitMs()).not.toBeNull()
      current = record
      await vi.advanceTimersByTimeAsync(5_000)
      expect(enrol).toHaveBeenCalled()
      expect(manager.statusDetail()).toMatchObject({ kind: 'enrol_refused' })
      expect(manager.serviceWaitMs()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('renews before the daemon idles the connection out, and publishes each new token', async () => {
    vi.useFakeTimers()
    const s = session()
    const manager = new BackendManager({ external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s) }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      expect(s.renew).toHaveBeenCalledTimes(1)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer daily-2' })
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer daily-3' })
      expect(logged()).not.toMatch(/daily-\d/)
    } finally {
      manager.stop()
    }
  })

  it('a connection that ends under a live daemon is enrolled again on the next tick', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const second = session('again-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(second)
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      first.end('daemon_unavailable')
      expect(daemonConnection()).toBeNull()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(enrol).toHaveBeenCalledTimes(2)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it.each([
    ['identity_rejected', '登记被拒'],
    ['unsupported_version', '登记被拒'],
    ['timeout', '登记失败'],
  ])('an enrolment that fails with %s has its own state: no spawn, not absent, not foreign', async (code) => {
    vi.useFakeTimers()
    const enrol = vi.fn().mockRejectedValue(new EnrolError(code, `daemon said ${code}`))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(manager.status()).toBe('error')
      expect(manager.statusDetail()).toEqual({ kind: 'enrol_refused', code, pid: 4242 })
      // QA L2: what main.ts's residentStop reads: only a lasting refusal lets a stop skip the presence box.
      expect(refusedThisApp(manager.statusDetail(), 4242)).toBe(code !== 'timeout')
      expect(manager.foreignDaemonPid()).toBeNull()
      expect(manager.isExternalDaemon()).toBe(false)
      expect(daemonConnection()).toBeNull()
      // The tray cannot start one over it either; the next probes retry, logged once.
      manager.startDaemon()
      manager.restart()
      await vi.advanceTimersByTimeAsync(15_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(enrol.mock.calls.length).toBeGreaterThan(1)
      expect(logged().split(`did not enrol this app (${code})`).length - 1).toBe(1)
    } finally {
      manager.stop()
    }
  })

  it('a service daemon that dies is let go: its connection is closed before the app spawns its own', async () => {
    vi.useFakeTimers()
    let alive = true
    const s = session()
    const spawnProcess = vi.fn(child)
    const checkHealth = vi.fn(async () => alive)
    // The LaunchAgent is gone too (uninstalled): only then may the app spawn (M5 B4a).
    const manager = new BackendManager({
      external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s), isAlive: () => alive, checkHealth, serviceInstalled: () => false }),
      spawnProcess, authMode: 'capabilities',
    })
    await manager.start()
    try {
      alive = false
      await vi.advanceTimersByTimeAsync(15_000)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(s.close).toHaveBeenCalled()
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      expect(s.renew).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('the service daemon identity is gone before our own child is spawned (M5 B6 c2)', async () => {
    // The reverse of enrolment: knowledge-host.ts must not take our own
    // child's connection for the service daemon's.
    vi.useFakeTimers()
    let alive = true
    const s = session()
    let manager: BackendManager | null = null
    const atSpawn: Array<ReturnType<typeof serviceDaemonOf>> = []
    const spawnProcess = vi.fn(() => {
      atSpawn.push(serviceDaemonOf(manager!))
      return child()
    })
    manager = new BackendManager({
      external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s), isAlive: () => alive, checkHealth: vi.fn(async () => alive), serviceInstalled: () => false }),
      spawnProcess, authMode: 'capabilities',
    })
    await manager.start()
    try {
      expect(serviceDaemonOf(manager)).toEqual({ pid: 4242, generation: 'gen-1' })
      alive = false
      await vi.advanceTimersByTimeAsync(15_000)
      expect(atSpawn).toEqual([null])
    } finally {
      manager.stop()
    }
  })

  it('once the refusing daemon is gone, the app spawns its own', async () => {
    vi.useFakeTimers()
    let alive = true
    const enrol = vi.fn().mockRejectedValue(new EnrolError('identity_rejected', 'unsigned'))
    const spawnProcess = vi.fn(child)
    // The LaunchAgent is gone too (uninstalled): only then may the app spawn (M5 B4a).
    const manager = new BackendManager({ external: serviceDaemon({ enrol, isAlive: () => alive, serviceInstalled: () => false }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      alive = false
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.statusDetail()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('a capability record without an enrolment socket stays foreign and is never enrolled', async () => {
    const enrol = vi.fn()
    const noSocket: ExternalDaemonState = { ...record }
    delete noSocket.enrollEndpoint
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ read: () => noSocket, enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      expect(enrol).not.toHaveBeenCalled()
      expect(manager.foreignDaemonPid()).toBe(4242)
      expect(manager.status()).toBe('blocked')
      expect(spawnProcess).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('a tray start or restart while enrolling spawns nothing and lets the enrolment finish (Codex B2 C1)', async () => {
    const s = session()
    let finish: (v: unknown) => void = () => {}
    const enrol = vi.fn(() => new Promise((resolve) => { finish = resolve }))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol: enrol as ExternalDaemonSource['enrol'] }), spawnProcess, authMode: 'capabilities' })
    const starting = manager.start()
    await vi.waitFor(() => expect(enrol).toHaveBeenCalled())
    try {
      manager.restart()
      manager.startDaemon()
      finish(s)
      await starting
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(manager.isExternalDaemon()).toBe(true)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer daily-1' })
    } finally {
      manager.stop()
    }
  })

  it('a tray restart between a lost connection and the next enrolment spawns nothing (Codex B2 C1)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(session('again-1'))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      first.end('daemon_unavailable')
      manager.restart()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
    } finally {
      manager.stop()
    }
  })

  it('lost, then stopped from the tray, then started: the app enrols again, it is not stuck stopped (Codex B2 r2 C1)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(session('again-1'))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      first.end('daemon_unavailable')
      manager.stopDaemon()
      expect(manager.status()).toBe('stopped')
      manager.startDaemon()
      expect(manager.status()).not.toBe('stopped')
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
    } finally {
      manager.stop()
    }
  })

  it('a tray restart during the probe of a re-enrolment spawns nothing (Codex B2 r2 C2)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(session('again-1'))
    let answer: (v: { ok: boolean; protocolVersion: number }) => void = () => {}
    const fetchHealth = vi.fn()
      .mockResolvedValueOnce({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
      .mockImplementationOnce(() => new Promise((resolve) => { answer = resolve }))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol, fetchHealth }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      first.end('daemon_unavailable')
      await vi.advanceTimersByTimeAsync(5_000)
      expect(fetchHealth).toHaveBeenCalledTimes(2)
      manager.restart()
      manager.startDaemon()
      answer({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
      await vi.advanceTimersByTimeAsync(0)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
    } finally {
      manager.stop()
    }
  })

  it('a connection lost while the health loop gives up on the daemon does not outlive the spawn (Codex B2 C2)', async () => {
    vi.useFakeTimers()
    let alive = true
    const s = session()
    let probes = 0
    const checkHealth = vi.fn(async () => {
      probes += 1
      // The third failed probe: the connection ends while it is awaited.
      if (probes === 3) { alive = false; s.end('daemon_unavailable') }
      return false
    })
    const spawnProcess = vi.fn(child)
    // The LaunchAgent is gone too (uninstalled): only then may the app spawn (M5 B4a).
    const manager = new BackendManager({
      external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s), checkHealth, isAlive: () => alive, serviceInstalled: () => false }),
      spawnProcess, authMode: 'capabilities',
    })
    await manager.start()
    try {
      await vi.advanceTimersByTimeAsync(15_000)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      // Our own child now: the next ticks probe it, they do not go back to the record.
      await vi.advanceTimersByTimeAsync(10_000)
      expect(spawnProcess).toHaveBeenCalledTimes(1)
      expect(manager.foreignDaemonPid()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('while enrolled, the service daemon is the presence target; not once the connection ends or is stopped (M5 B3)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(session('again-1'))
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    expect(manager.presenceTarget()).toBeNull()
    await manager.start()
    try {
      expect(manager.presenceTarget()).toEqual({ socketPath: '/data/enroll.sock', generation: 'gen-1' })
      first.end('daemon_unavailable')
      expect(manager.presenceTarget()).toBeNull()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(manager.presenceTarget()).toEqual({ socketPath: '/data/enroll.sock', generation: 'gen-1' })
      manager.stopDaemon()
      expect(manager.presenceTarget()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('the service daemon identity is set before each connection is published, and a renewal leaves it alone (M5 B6 c2)', async () => {
    // knowledge-host.ts tells daemons apart by serviceDaemonOf(): a listener
    // that already sees the new connection must see the new identity too.
    vi.useFakeTimers()
    const s = session()
    const seen: Array<{ token: string | undefined; daemon: ReturnType<typeof serviceDaemonOf> }> = []
    const manager = new BackendManager({ external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s) }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    const off = onDaemonReady(() => {
      seen.push({ token: daemonConnection()?.authHeaders.Authorization, daemon: serviceDaemonOf(manager) })
    })
    await manager.start()
    try {
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      expect(seen).toEqual([
        { token: 'Bearer daily-1', daemon: { pid: 4242, generation: 'gen-1' } },
        { token: 'Bearer daily-2', daemon: { pid: 4242, generation: 'gen-1' } },
      ])
    } finally {
      off()
      manager.stop()
    }
  })

  it("while enrolled, the service daemon's /health version; null once the connection ends (M5 B5)", async () => {
    const s = session('daily-1')
    const fetchHealth = vi.fn().mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION, version: '0.5.9' })
    const manager = new BackendManager({ external: serviceDaemon({ enrol: vi.fn().mockResolvedValue(s), fetchHealth }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      expect(manager.serviceDaemonVersion()).toBe('0.5.9')
      s.end('daemon_unavailable')
      expect(manager.serviceDaemonVersion()).toBeNull()
    } finally {
      manager.stop()
    }
  })

  it('while the service daemon restarts, nothing is spawned over it; afterwards it is enrolled with again (M5 B5)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(session('again-1'))
    let alive = true
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol, isAlive: () => alive }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      await manager.whileServiceRestarts(async () => {
        alive = false
        first.end('daemon_unavailable')
        await vi.advanceTimersByTimeAsync(30_000)
        expect(spawnProcess).not.toHaveBeenCalled()
        alive = true
      })
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(enrol).toHaveBeenCalledTimes(2)
      expect(manager.presenceTarget()).toEqual({ socketPath: '/data/enroll.sock', generation: 'gen-1' })
    } finally {
      manager.stop()
    }
  })

  it('overlapping service holds: nothing is spawned until the last one ends (PR-Daemon #1783 N1)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(session('again-1'))
    let alive = true
    let plist = true
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol, isAlive: () => alive, serviceInstalled: () => plist }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      let endSecond = () => {}
      const second = new Promise<void>((resolve) => { endSecond = resolve })
      let held: Promise<void> | null = null
      await manager.whileServiceRestarts(async () => {
        held = manager.whileServiceRestarts(() => second)
        // A stop: the service daemon gone, its LaunchAgent removed.
        alive = false
        plist = false
        first.end('daemon_unavailable')
      })
      // The first has ended; the second still holds.
      await vi.advanceTimersByTimeAsync(30_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      endSecond()
      await held
      await vi.advanceTimersByTimeAsync(30_000)
      // Then, with no LaunchAgent, this app runs its own again.
      expect(spawnProcess).toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('while enrolled, daemonElevation elevates on the current token connection; not once it ends or is stopped (M5 B3)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(session('again-1'))
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    expect(daemonElevation()).toBeNull()
    await manager.start()
    try {
      const request = { method: 'POST', path: '/api/v1/shutdown', body: '', summary: 's' }
      await expect(daemonElevation()?.(async (elevate) => elevate(request))).resolves.toBe('grant-for-daily-1')
      expect(first.turn).toHaveBeenCalledTimes(1)
      // Renewed: still this connection.
      await vi.advanceTimersByTimeAsync(5 * 60_000)
      await expect(daemonElevation()?.(async (elevate) => elevate(request))).resolves.toBe('grant-for-daily-2')
      first.end('daemon_unavailable')
      expect(daemonElevation()).toBeNull()
      await vi.advanceTimersByTimeAsync(5_000)
      await expect(daemonElevation()?.(async (elevate) => elevate(request))).resolves.toBe('grant-for-again-1')
      manager.stopDaemon()
      expect(daemonElevation()).toBeNull()
    } finally {
      manager.stop()
    }
    expect(daemonElevation()).toBeNull()
  })

  it('a steady disconnect, then start, attaches to the service daemon again instead of spawning (B3a, PR-Daemon #1726)', async () => {
    vi.useFakeTimers()
    const enrol = vi.fn().mockResolvedValueOnce(session('daily-1')).mockResolvedValueOnce(session('again-1'))
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      manager.stopDaemon()
      expect(daemonConnection()).toBeNull()
      manager.startDaemon()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
      // restart on the reused service daemon enrols again too.
      enrol.mockResolvedValueOnce(session('third-1'))
      manager.restart()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer third-1' })
    } finally {
      manager.stop()
    }
  })

  it('a stop that supersedes a re-enrolment probe, then start: enrolled again at the next tick, nothing spawned (B3a, PR-Daemon #1726 P2)', async () => {
    vi.useFakeTimers()
    const first = session('daily-1')
    const enrol = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(session('again-1'))
    let answer: (v: { ok: boolean; protocolVersion: number }) => void = () => {}
    const fetchHealth = vi.fn()
      .mockResolvedValueOnce({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
      .mockImplementationOnce(() => new Promise((resolve) => { answer = resolve }))
      .mockResolvedValue({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
    const spawnProcess = vi.fn(child)
    const manager = new BackendManager({ external: serviceDaemon({ enrol, fetchHealth }), spawnProcess, authMode: 'capabilities' })
    await manager.start()
    try {
      first.end('daemon_unavailable')
      await vi.advanceTimersByTimeAsync(5_000)
      manager.stopDaemon()
      answer({ ok: true, protocolVersion: CLIENT_PROTOCOL_VERSION })
      await vi.advanceTimersByTimeAsync(0)
      manager.startDaemon()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(spawnProcess).not.toHaveBeenCalled()
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
    } finally {
      manager.stop()
    }
  })

  it('a refused enrolment is tried again on a doubling backoff, not every tick (B3a, PR-Daemon #1726)', async () => {
    vi.useFakeTimers()
    const enrol = vi.fn().mockRejectedValue(new EnrolError('identity_rejected', 'unsigned'))
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      // Tries at 0, then after 5, 10, 20, 40, 80 s: six in the first 155 s, against 32 ticks.
      await vi.advanceTimersByTimeAsync(160_000)
      expect(enrol).toHaveBeenCalledTimes(6)
      expect(manager.statusDetail()).toEqual({ kind: 'enrol_refused', code: 'identity_rejected', pid: 4242 })
      // Capped at five minutes.
      enrol.mockClear()
      await vi.advanceTimersByTimeAsync(30 * 60_000)
      expect(enrol.mock.calls.length).toBeLessThanOrEqual(7)
      expect(enrol.mock.calls.length).toBeGreaterThanOrEqual(5)
    } finally {
      manager.stop()
    }
  })

  it('a tray start while the enrolment is refused leaves nothing behind: once it succeeds it is not redone (B3a)', async () => {
    vi.useFakeTimers()
    const s = session('ok-1')
    const enrol = vi.fn().mockRejectedValueOnce(new EnrolError('identity_rejected', 'unsigned')).mockResolvedValue(s)
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      manager.startDaemon()
      manager.restart()
      await vi.advanceTimersByTimeAsync(5_000)
      expect(enrol).toHaveBeenCalledTimes(2)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer ok-1' })
      await vi.advanceTimersByTimeAsync(15_000)
      expect(enrol).toHaveBeenCalledTimes(2)
      expect(s.close).not.toHaveBeenCalled()
    } finally {
      manager.stop()
    }
  })

  it('a success clears the backoff: a later failure against the same daemon starts again from one tick (Codex B3a C1)', async () => {
    vi.useFakeTimers()
    const ok = session('ok-1')
    const enrol = vi.fn()
    for (let i = 0; i < 4; i++) enrol.mockRejectedValueOnce(new EnrolError('timeout', 'slow'))
    enrol.mockResolvedValueOnce(ok).mockRejectedValueOnce(new EnrolError('timeout', 'slow')).mockResolvedValue(session('again-1'))
    const manager = new BackendManager({ external: serviceDaemon({ enrol }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      // Four failures (0, 5, 15, 35 s) then success at 75 s: the backoff had reached 40 s.
      await vi.advanceTimersByTimeAsync(80_000)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer ok-1' })
      ok.end('daemon_unavailable')
      // Re-enrolled at the next tick: fails once, then is tried again a tick later, not 80 s later.
      await vi.advanceTimersByTimeAsync(5_000)
      expect(manager.statusDetail()).toMatchObject({ kind: 'enrol_refused', code: 'timeout' })
      await vi.advanceTimersByTimeAsync(5_000)
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer again-1' })
    } finally {
      manager.stop()
    }
  })

  it('a refused enrolment is tried again at the next tick when the daemon is a new one (B3a)', async () => {
    vi.useFakeTimers()
    let current: ExternalDaemonState = record
    const s = session('new-1')
    const enrol = vi.fn().mockRejectedValueOnce(new EnrolError('identity_rejected', 'unsigned'))
      .mockRejectedValueOnce(new EnrolError('identity_rejected', 'unsigned'))
      .mockResolvedValue(s)
    const manager = new BackendManager({ external: serviceDaemon({ enrol, read: () => current }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    await manager.start()
    try {
      await vi.advanceTimersByTimeAsync(5_000)
      expect(enrol).toHaveBeenCalledTimes(2)
      // The backoff is now 10 s; a daemon with a new generation is tried at once.
      current = { ...record, generation: 'gen-2' }
      await vi.advanceTimersByTimeAsync(5_000)
      expect(enrol).toHaveBeenCalledTimes(3)
      expect(enrol).toHaveBeenLastCalledWith(expect.objectContaining({ generation: 'gen-2' }))
      expect(daemonConnection()?.authHeaders).toEqual({ Authorization: 'Bearer new-1' })
    } finally {
      manager.stop()
    }
  })

  it('an enrolment that lands after the app quit is closed, not used', async () => {
    const s = session()
    let finish: (v: unknown) => void = () => {}
    const enrol = vi.fn(() => new Promise((resolve) => { finish = resolve }))
    const manager = new BackendManager({ external: serviceDaemon({ enrol: enrol as ExternalDaemonSource['enrol'] }), spawnProcess: vi.fn(child), authMode: 'capabilities' })
    const starting = manager.start()
    await vi.waitFor(() => expect(enrol).toHaveBeenCalled())
    manager.stop()
    finish(s)
    await starting
    expect(s.close).toHaveBeenCalled()
    expect(daemonConnection()).toBeNull()
  })
})
