// M5 B5 (#1741): bringing the LaunchAgent's daemon up to the one this app
// ships. launchd runs the copy at `<data_dir>/bin/agent24d` (B1, agent24-cli
// `service.rs`), and that file may change only while no daemon runs from it:
// the daemon runs its modules from its own path. So: an elevated
// `POST /shutdown` (the presence box, once), wait for that daemon to exit,
// copy when the bytes differ, `launchctl kickstart -k`. The entry to it is B4's.
// U1 (David 11-19): the upgrade itself now stops and starts the job through
// launchd (`upgradeServiceByLaunchd`), with no presence box; see `bootoutService`.

import { execFile } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { daemonConnection, daemonElevation, DAEMON_EXIT_WAIT_MS, processAlive, readExternalDaemonState, type BackendStatusDetail } from './backend-manager'
import { REJECTED_CODES } from './daemon-enroll'
import type { BackendRefusalResult, UpgradeHint } from '../shared/ipc-types'
import { sendElevating } from './elevated-request'

export const SERVICE_LABEL = 'ai.auraai.agent24'

/** `agent24d --version` prints `agent24d 0.6.0`. */
export function parseDaemonVersion(stdout: string): string | null {
  return /^agent24d (\S+)\s*$/.exec(stdout)?.[1] ?? null
}

export function bundledDaemonVersion(bin: string): Promise<string | null> {
  return new Promise((resolve) => {
    execFile(bin, ['--version'], { timeout: 10_000 }, (err, stdout) => resolve(err ? null : parseDaemonVersion(stdout)))
  })
}

/** `a.b.c`, optionally `-pre` and `+build`; null when it is not one. */
function semver(v: string | null): [number, number, number, string | null] | null {
  const m = v === null ? null : /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/.exec(v)
  return m ? [Number(m[1]), Number(m[2]), Number(m[3]), m[4] ?? null] : null
}

/** A newer bundle or the same version with a stale plist: never an older daemon over a store a newer
 * one migrated (PR-Daemon B5a B1); an unknown version is never a reason. */
export function upgradeNeeded(bundled: string | null, running: string | null, plistStale = false): boolean {
  const b = semver(bundled)
  const r = semver(running)
  if (!b || !r) return false
  if (bundled === running) return plistStale
  for (const i of [0, 1, 2] as const) if (b[i] !== r[i]) return b[i] > r[i]
  return b[3] === null && r[3] !== null
}

/** Never a dev build or an `AGENT24D_BIN` override (PR-Daemon B5a N3). */
export function upgradesFromBundle(packaged: boolean, env: NodeJS.ProcessEnv): boolean {
  return packaged && !env['AGENT24D_BIN']
}

export function serviceDaemonCopyPath(dataDir: string): string {
  return path.join(dataDir, 'bin', 'agent24d')
}

function sha256(file: string): string | null {
  try {
    return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex')
  } catch {
    return null
  }
}

/** As `service.rs` `copy_daemon`: bytes only (no extended attributes, so no
 * quarantine flag), into an owner-only directory that is not a link, written
 * next to the target and renamed over it. Left as it was when it fails. */
export function copyDaemonIfChanged(src: string, dest: string): 'same' | 'copied' {
  const bytes = fs.readFileSync(src)
  const dir = path.dirname(dest)
  fs.mkdirSync(dir, { recursive: true })
  if (!fs.lstatSync(dir).isDirectory()) throw new Error(`${dir} is not a directory (a link is refused)`)
  fs.chmodSync(dir, 0o700)
  // Same bytes in a plain file only: a link there is replaced (Codex B5a C1).
  const there = fs.lstatSync(dest, { throwIfNoEntry: false })
  if (there?.isFile() && crypto.createHash('sha256').update(bytes).digest('hex') === sha256(dest)) {
    fs.chmodSync(dest, 0o755) // as copy_daemon, which always rewrites (PR-Daemon B5a N2)
    return 'same'
  }
  const temp = path.join(dir, `.agent24d.${process.pid}.tmp`)
  fs.rmSync(temp, { force: true })
  try {
    const fd = fs.openSync(temp, 'wx', 0o755)
    try {
      fs.writeFileSync(fd, bytes)
      fs.fchmodSync(fd, 0o755)
      fs.fsyncSync(fd)
    } finally {
      fs.closeSync(fd)
    }
    fs.renameSync(temp, dest)
  } catch (err) {
    fs.rmSync(temp, { force: true })
    throw err
  }
  return 'copied'
}

/** The job's own `pid = N`, one tab in; a nested block's is not it (`service.rs` `job_pid`). */
export function jobPid(print: string): number | null {
  const pid = /^\tpid = (\d+)$/m.exec(print)?.[1]
  return pid ? Number(pid) : null
}

/** launchd's process for the job; null when it runs none. */
export function servicePid(uid: number): Promise<number | null> {
  return new Promise((resolve) => {
    execFile('launchctl', ['print', `gui/${uid}/${SERVICE_LABEL}`], { timeout: 10_000 }, (err, stdout) => resolve(err ? null : jobPid(stdout)))
  })
}

export function kickstartService(uid: number): Promise<void> {
  return new Promise((resolve, reject) => {
    execFile('launchctl', ['kickstart', '-k', `gui/${uid}/${SERVICE_LABEL}`], { timeout: 30_000 }, (err) => (err ? reject(err) : resolve()))
  })
}

/** U1 (David 11-19, option C): the app replacing the daemon it ships stops the
 * LaunchAgent's job itself, `launchctl bootout`, with no presence box. Any
 * process of this user can run that command, so the box on `/shutdown` never
 * guarded this way of stopping the service; the app taking it gives nothing
 * new to anyone. Only the upgrade uses it: a stop the user asks for (the
 * tray's 「完全退出」), a restart for a model source and the documents
 * module's replacement still go through the elevated `/shutdown`.
 * A failed bootout is `bootout_failed`: the upgrade stops there, nothing is
 * replaced, and the hint says it failed. */
export function bootoutService(uid: number, run: typeof execFile = execFile): Promise<{ status: number; code?: string }> {
  return new Promise((resolve) => {
    run('launchctl', ['bootout', `gui/${uid}/${SERVICE_LABEL}`], { timeout: 30_000 }, (err) => resolve(err ? { status: 500, code: 'bootout_failed' } : { status: 200 }))
  })
}

/** After a bootout the job is no longer loaded: `bootstrap` loads its plist
 * again, and RunAtLoad starts it. */
export function bootstrapService(uid: number, plist: string, run: typeof execFile = execFile): Promise<void> {
  return new Promise((resolve, reject) => {
    run('launchctl', ['bootstrap', `gui/${uid}`, plist], { timeout: 30_000 }, (err) => (err ? reject(err) : resolve()))
  })
}

/** The CLI that may check and refresh the plist, or null when this app runs
 * from a disk image or a translocated copy: its resource paths are gone once
 * it quits, so they must never be written into the service's plist. */
export function plistCli(bundle: string | null, cli: string): string | null {
  return bundle === null ? null : cli
}

/** Only the bundled CLI knows how to render the service install snapshot. */
export function servicePlist(cli: string, action: 'check' | 'refresh', run: typeof execFile = execFile): Promise<boolean> {
  const args = ['service', 'plist']
  if (action === 'refresh') args.push('--refresh')
  return new Promise((resolve, reject) => {
    run(cli, args, { timeout: 10_000 }, (err, stdout) => {
      if (err) reject(err)
      else resolve(stdout.trim() === 'stale')
    })
  })
}

/** U1: what the launchd upgrade needs besides `UpgradeDeps`. */
export interface LaunchdUpgrade {
  uid: number
  plist: string
  /** `plistCli`: null leaves the installed plist as it is. */
  cli: string | null
  /** The installed copy launchd runs, and the bundled file it is made from. */
  dest: string
  src: string
  /** `agent24d --version` of a file; null when it does not run. */
  versionOf: (bin: string) => Promise<string | null>
  run?: typeof execFile
}

export type LaunchdUpgradeOutcome = UpgradeOutcome

/** U1 (David 11-19, option C; PM's two points): the upgrade stopped and
 * started by launchd, no presence box. bootout → wait for the exit → keep the
 * old file aside → copy → check the copy (same sha as the bundled file, and it
 * runs and says the bundled version) → the documents module → bootstrap.
 * A copy that fails its check is put back before anything starts
 * (`verify_failed`); a start that fails puts the old file back and starts that
 * (`rolled_back`), or says the service is down (`rollback_failed`). */
export function upgradeServiceByLaunchd(deps: UpgradeDeps, o: LaunchdUpgrade): Promise<LaunchdUpgradeOutcome> {
  return deps.hold(async (): Promise<LaunchdUpgradeOutcome> => {
    const down = await bootoutService(o.uid, o.run)
    if (down.status !== 200) return { ok: false, stage: 'shutdown', code: down.code ?? 'bootout_failed' }
    const start = async () => {
      try { await bootstrapService(o.uid, o.plist, o.run) } catch { return false }
      return deps.started()
    }
    if (!(await deps.exited())) {
      // Nothing touched: the old daemon is still there; launchd takes the job back.
      await start()
      return { ok: false, stage: 'exit', code: 'still_running' }
    }
    let old: Buffer | null = null
    try { old = fs.readFileSync(o.dest) } catch { old = null }
    const putBack = (): boolean => {
      if (old === null) return false
      try {
        const temp = `${o.dest}.${process.pid}.restore`
        fs.writeFileSync(temp, old, { mode: 0o755 })
        fs.renameSync(temp, o.dest)
        return true
      } catch {
        return false
      }
    }
    let copied = false
    try {
      copied = deps.copy() === 'copied'
    } catch (err) {
      await start()
      return { ok: false, stage: 'copy', code: (err as NodeJS.ErrnoException).code ?? 'copy_failed' }
    }
    if (copied) {
      const [want, got] = await Promise.all([o.versionOf(o.src), o.versionOf(o.dest)])
      if (sha256(o.dest) !== sha256(o.src) || want === null || got !== want) {
        const back = putBack()
        await start()
        return { ok: false, stage: 'verify', code: back ? 'verify_failed' : 'verify_failed_not_restored' }
      }
    }
    try { await deps.between?.() } catch { /* reported by the work itself */ }
    if (o.cli !== null) {
      try {
        await servicePlist(o.cli, 'refresh', o.run)
      } catch (err) {
        console.warn('[service] plist refresh failed, starting with the previous plist', err)
      }
    }
    if (await start()) return { ok: true, copied }
    if (!copied || !putBack()) return { ok: false, stage: 'rollback', code: 'rollback_failed' }
    // bootstrap may have loaded the job that then failed: out again, then the old file in.
    await bootoutService(o.uid, o.run)
    return (await start())
      ? { ok: false, stage: 'rollback', code: 'rolled_back' }
      : { ok: false, stage: 'rollback', code: 'rollback_failed' }
  })
}

type ShutdownReason = 'module_update' | 'service_upgrade' | 'model_source' | 'user_quit'

/** The elevated `POST /api/v1/shutdown` (the presence box): its status and,
 * on a refusal, the daemon's code. */
export async function elevatedShutdown(reason?: ShutdownReason): Promise<{ status: number; code?: string }> {
  const body = reason ? { reason } : undefined
  const res = await sendElevating({ method: 'POST', path: '/api/v1/shutdown', body }, {}, { connection: daemonConnection, elevation: daemonElevation })
  return { status: res.status, code: (res.data as { error?: { code?: string } } | null)?.error?.code }
}

export type UpgradeOutcome =
  | { ok: true; copied: boolean }
  // U1: 'verify' and 'rollback' come from the launchd upgrade only.
  | { ok: false; stage: 'shutdown' | 'exit' | 'copy' | 'kickstart' | 'verify' | 'rollback'; code: string }

export interface UpgradeDeps {
  /** The elevated `POST /api/v1/shutdown`: its status and, on a refusal, the daemon's code. */
  shutdown: (reason: ShutdownReason) => Promise<{ status: number; code?: string }>
  /** Resolves true once the daemon that was shut down has exited. */
  exited: () => Promise<boolean>
  copy: () => 'same' | 'copied'
  kickstart: () => Promise<void>
  /** Resolves true once a new service daemon is on record: only then may the hold end. */
  started: () => Promise<boolean>
  /** Runs `work` with this app spawning nothing of its own (the lock is the service's). */
  hold: <T>(work: () => Promise<T>) => Promise<T>
  /** U1: more work that needs the service stopped (the bundled documents
   * module replaced), done in the same stop so the user confirms once. */
  between?: () => Promise<unknown>
}

/** A restart of the service daemon for another reason than an upgrade (a
 * model source saved): the installed file is replaced only when the same gate
 * as an upgrade says so, a packaged app whose bundled daemon is newer;
 * otherwise it is only stopped and started (PR-Daemon #1909 ⑤). */
export function restartDeps(deps: UpgradeDeps, gate: { fromBundle: boolean; bundled: string | null; running: string | null }): UpgradeDeps {
  return {
    ...deps,
    shutdown: () => deps.shutdown('model_source'),
    copy: gate.fromBundle && upgradeNeeded(gate.bundled, gate.running) ? deps.copy : () => 'same',
  }
}

/** Nothing is started when the shutdown was refused. Once it was approved the
 * service is always started again, since a clean exit is not restarted by
 * launchd (PR-Daemon B5a N1): from the old file, left whole, when the old
 * daemon did not exit in time (no copy then) or the copy failed. */
export function upgradeService(deps: UpgradeDeps): Promise<UpgradeOutcome> {
  return deps.hold(async (): Promise<UpgradeOutcome> => {
    const down = await deps.shutdown('service_upgrade')
    if (down.status < 200 || down.status >= 300) return { ok: false, stage: 'shutdown', code: down.code ?? `http_${down.status}` }
    const gone = await deps.exited()
    let copied = false
    let copyError: string | null = null
    if (gone) {
      try {
        copied = deps.copy() === 'copied'
      } catch (err) {
        copyError = (err as NodeJS.ErrnoException).code ?? 'copy_failed'
      }
      // Its failure is the documents module's own to report; the service starts again regardless.
      try { await deps.between?.() } catch { /* reported by the work itself */ }
    }
    try {
      await deps.kickstart()
    } catch {
      return { ok: false, stage: 'kickstart', code: 'kickstart_failed' }
    }
    if (!(await deps.started())) return { ok: false, stage: 'kickstart', code: 'not_started' }
    if (!gone) return { ok: false, stage: 'exit', code: 'still_running' }
    return copyError === null ? { ok: true, copied } : { ok: false, stage: 'copy', code: copyError }
  })
}

async function until(check: () => boolean, ms: number): Promise<boolean> {
  for (const end = Date.now() + ms; !check(); await new Promise((r) => setTimeout(r, 200))) {
    if (Date.now() >= end) return false
  }
  return true
}

/** What the real steps read of the system; tests put their own (QA #1744). */
export interface UpgradeSystem {
  alive: (pid: number) => boolean
  jobPid: () => Promise<number | null>
  record: () => { pid: number } | null
  exitWaitMs: number
  startWaitMs: number
}

const realSystem = (): UpgradeSystem => ({
  alive: processAlive,
  jobPid: () => servicePid(process.getuid!()),
  record: readExternalDaemonState,
  exitWaitMs: DAEMON_EXIT_WAIT_MS,
  startWaitMs: 30_000,
})

/** The real steps, for the enrolled service daemon `pid`. */
export function serviceUpgradeDeps(
  o: { bin: string; dataDir: string; pid: number; hold: UpgradeDeps['hold'] },
  sys: UpgradeSystem = realSystem(),
): UpgradeDeps {
  return {
    shutdown: elevatedShutdown,
    // And launchd has not run it again from that file (an exit not 0; Codex B5a C3).
    exited: async () => (await until(() => !sys.alive(o.pid), sys.exitWaitMs)) && (await sys.jobPid()) === null,
    copy: () => copyDaemonIfChanged(o.bin, serviceDaemonCopyPath(o.dataDir)),
    kickstart: () => kickstartService(process.getuid!()),
    started: () => until(() => {
      const state = sys.record()
      return state !== null && state.pid !== o.pid && sys.alive(state.pid)
    }, sys.startWaitMs),
    hold: o.hold,
  }
}

/** D2: runs `work` with the service daemon stopped (the presence box once,
 * as an upgrade), then starts it again. The documents module can only be
 * replaced while no daemon holds the store's lock. Nothing happens when the
 * shutdown is refused. */
export function whileServiceStopped<T>(deps: UpgradeDeps, work: () => Promise<T>): Promise<{ ok: true; value: T } | { ok: false; code: string }> {
  return deps.hold(async () => {
    const down = await deps.shutdown('module_update')
    if (down.status < 200 || down.status >= 300) return { ok: false as const, code: down.code ?? `http_${down.status}` }
    await deps.exited()
    let value: T
    try {
      value = await work()
    } finally {
      try { await deps.kickstart() } catch { /* reported below */ }
    }
    if (!(await deps.started())) return { ok: false as const, code: 'not_started' }
    return { ok: true as const, value }
  })
}

/** One upgrade per run, asked once the enrolled service daemon's version is
 * not the bundled one: the presence box is the user's say (PM 11-09). A
 * refused box leaves the hint and is not asked again until the next launch. */
/** U1: the shutdown could not be asked of anyone (the presence connection not
 * up yet, a daemon going away): not a refusal, so it is tried again. */
const UNASKED: readonly string[] = ['presence_unavailable', 'closed', 'busy', 'timeout', 'daemon_unavailable', 'backend_not_ready', 'shutdown_failed', 'http_503']
/** U1: how long after an unasked shutdown it is tried again, and how many times. */
export const UPGRADE_RETRY_MS = 30_000
export const UPGRADE_ATTEMPTS = 5

export class ServiceUpgrader {
  private tried = false
  private failed: string | null = null
  private running = false
  private attempts = 0
  private retryAt = 0

  constructor(private readonly deps: {
    bundled: () => string | null
    running: () => string | null
    plistStale?: () => boolean
    /** The LaunchAgent's plist is there: kickstart restarts that job only (Codex B5a C2). */
    installed: () => boolean
    pid: () => number | null
    /** U1: enrolled with the service daemon and its presence connection up:
     * the elevated shutdown can show its box. Asked before that, it answered
     * `presence_unavailable` and the upgrade was never tried again. */
    ready: () => boolean
    run: (pid: number) => Promise<UpgradeOutcome>
    now?: () => number
  }) {}

  private needed(): boolean {
    return upgradeNeeded(this.deps.bundled(), this.deps.running(), !this.tried && this.deps.plistStale?.())
  }

  /** Wait for any automatic upgrade before offering a separate module restart. */
  due(): boolean {
    return this.running || (!this.tried && this.deps.installed() && this.needed())
  }

  tick(): void {
    const now = (this.deps.now ?? Date.now)()
    const pid = this.deps.pid()
    if (this.tried || this.running || now < this.retryAt || pid === null || !this.deps.ready()) return
    if (!this.deps.installed() || !this.needed()) return
    this.running = true
    this.attempts++
    void this.deps.run(pid).then(
      (o) => {
        this.running = false
        if (o.ok) { this.tried = true; return }
        if (o.stage === 'shutdown' && UNASKED.includes(o.code) && this.attempts < UPGRADE_ATTEMPTS) {
          this.retryAt = now + UPGRADE_RETRY_MS
          return
        }
        this.tried = true
        // A refused box is the user's say; anything else is shown (U1: never silent).
        if (!(o.stage === 'shutdown' && o.code === 'presence_denied')) this.failed = o.code
      },
      () => { this.running = false; this.tried = true; this.failed = 'upgrade_failed' },
    )
  }

  hint(modulesPending = false): UpgradeHint {
    if (modulesPending && !this.due()) return { kind: 'module_update' }
    if (this.failed !== null) return { kind: 'failed', code: this.failed }
    return this.needed() ? { kind: 'needed' } : null
  }
}

/** `launchctl print`'s own `runs = N`: how many times launchd has started the
 * job. A job that runs on keeps it; one that keeps failing pushes it up even
 * when every look finds it running (PR-Daemon B5b B1; Codex on its first fix). */
export function jobRuns(print: string): number | null {
  const runs = /^\truns = (\d+)$/m.exec(print)?.[1]
  return runs === undefined ? null : Number(runs)
}

export function serviceRuns(uid: number): Promise<number | null> {
  return new Promise((resolve) => {
    execFile('launchctl', ['print', `gui/${uid}/${SERVICE_LABEL}`], { timeout: 10_000 }, (err, stdout) => resolve(err ? null : jobRuns(stdout)))
  })
}

/** The pid on record when it can be the service's daemon: one with an
 * enrolment socket (a legacy one has none) that this app did not spawn; our
 * own child writes the socket too (`server.rs`; Codex B5b C1, R3). */
export function serviceRecordPid(state: { pid: number; enrollEndpoint?: string } | null, spawned: (pid: number) => boolean): number | null {
  return state && state.enrollEndpoint !== undefined && !spawned(state.pid) ? state.pid : null
}

export const LOOP_WINDOW_MS = 60_000
export const LOOP_PIDS = 3
export const LOOP_RESTARTS = 2
const RUNS_CHECK_MS = 10_000

/** M5 B5 ②: the LaunchAgent's daemon keeps exiting and launchd keeps starting
 * it (a failed migration today: CORE-5 is off). Within a minute, either
 * several daemons on record, or launchd started the job at least twice more
 * (one that fails before it writes a record). One restart, such as an upgrade,
 * is not a loop. Only while the plist is there and this app is not enrolled. */
export class CrashLoopDetector {
  private pids: { pid: number; at: number }[] = []
  private runs: { runs: number; at: number }[] = []
  private runsAt = -Infinity
  private era = 0

  constructor(private readonly deps: {
    now: () => number
    installed: () => boolean
    enrolled: () => boolean
    recordPid: () => number | null
    runs: () => Promise<number | null>
  }) {}

  async sample(): Promise<void> {
    const now = this.deps.now()
    if (!this.deps.installed() || this.deps.enrolled()) {
      this.pids = []
      this.runs = []
      this.era++
      return
    }
    const pid = this.deps.recordPid()
    if (pid !== null && this.pids.at(-1)?.pid !== pid) this.pids.push({ pid, at: now })
    this.pids = this.pids.filter((p) => now - p.at < LOOP_WINDOW_MS)
    if (now - this.runsAt >= RUNS_CHECK_MS) {
      this.runsAt = now
      const era = this.era
      const runs = await this.deps.runs()
      // Enrolled meanwhile: what launchd said then is no longer this run (Codex on B1 R2 C2).
      if (era !== this.era) return
      if (runs !== null) {
        // Fewer than before: the job was loaded again, so count from here (Codex on B1 R2 C1).
        if (runs < (this.runs.at(-1)?.runs ?? runs)) this.runs = []
        this.runs.push({ runs, at: now })
      }
    }
    this.runs = this.runs.filter((r) => now - r.at < LOOP_WINDOW_MS)
  }

  looping(): boolean {
    if (new Set(this.pids.map((p) => p.pid)).size >= LOOP_PIDS) return true
    const seen = this.runs.map((r) => r.runs)
    return Math.max(...seen) - Math.min(...seen) >= LOOP_RESTARTS
  }
}

// ── Resident service auto-install and `agent24 service install` ────────────
// The answer is kept in `<data_dir>/desktop/resident-consent.json`; declined
// disables automatic installation, while a missing service is repaired.
// Version 2 (jason 12-26): only the Settings switch (or `agent24 service
// uninstall`) declines. Version 1 also wrote declined on 「完全退出」, so a
// version 1 file is not read: the service comes back at the next launch.

export const CONSENT_VERSION = 2
export const INSTALL_START_WAIT_MS = 30_000

export type ConsentAnswer = 'allow' | 'declined'
export interface ConsentRecord { version: typeof CONSENT_VERSION; answer: ConsentAnswer; at: string }

export function consentPath(dataDir: string): string {
  return path.join(dataDir, 'desktop', 'resident-consent.json')
}

/** The kept answer; null when there is none, or it is not one this version
 * wrote (a broken or older file is asked again). */
export function readConsent(file: string): ConsentRecord | null {
  try {
    const value: unknown = JSON.parse(fs.readFileSync(file, 'utf8'))
    if (typeof value !== 'object' || value === null || Array.isArray(value)) return null
    const { version, answer, at } = value as { version: unknown; answer: unknown; at: unknown }
    if (version !== CONSENT_VERSION || (answer !== 'allow' && answer !== 'declined') || typeof at !== 'string') return null
    return { version: CONSENT_VERSION, answer, at }
  } catch {
    return null
  }
}

/** Written next to the target and renamed over it, owner-only (0600) in a
 * directory created when missing. */
export function writeConsent(file: string, answer: ConsentAnswer, now: Date): void {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  const temp = path.join(path.dirname(file), `.resident-consent.${process.pid}.tmp`)
  fs.rmSync(temp, { force: true })
  try {
    const fd = fs.openSync(temp, 'wx', 0o600)
    try {
      fs.writeFileSync(fd, JSON.stringify({ version: CONSENT_VERSION, answer, at: now.toISOString() }))
      fs.fchmodSync(fd, 0o600)
      fs.fsyncSync(fd)
    } finally {
      fs.closeSync(fd)
    }
    fs.renameSync(temp, file)
  } catch (err) {
    fs.rmSync(temp, { force: true })
    throw err
  }
}

/** Only a packaged macOS app that ships its own daemon installs automatically;
 * an explicit decline remains respected. */
export function shouldAutoInstall(o: { platform: NodeJS.Platform; fromBundle: boolean; installed: boolean; consent: ConsentRecord | null }): boolean {
  return o.platform === 'darwin' && o.fromBundle && !o.installed && o.consent?.answer !== 'declined'
}

export type InstallOutcome = { ok: true } | { ok: false; stage: 'install' | 'start'; code: string }

export interface InstallDeps {
  /** `agent24 service install`; rejects when it fails. */
  install: () => Promise<void>
  /** Resolves true once the service daemon is on record (within INSTALL_START_WAIT_MS). */
  started: () => Promise<boolean>
  /** `agent24 service uninstall`; idempotent. */
  uninstall: () => Promise<void>
  /** Runs `work` with this app's own daemon stopped and nothing spawned (`whileStopped`). */
  hold: <T>(work: () => Promise<T>) => Promise<T>
  /** The plist is there already, looked at once the hold has begun: another
   * install queued ahead did it, and installing again would bootout that
   * service daemon with no presence box (Codex B4c2 C1). */
  installed?: () => boolean
}

const INSTALL_REASON_MAX = 200

/** First stderr line, with KEY/TOKEN/SECRET/PASSWORD assignments and Bearer
 * tokens removed. Paths stay: the launchctl line names the plist. FU: other
 * secret shapes are not detected. */
export function publicInstallReason(stderr: string): string {
  const line = stderr.split(/\r?\n/).map((s) => s.trim()).find((s) => s.length > 0) ?? ''
  return line
    .replace(/\bBearer\s+\S+/gi, 'Bearer [redacted]')
    .replace(/\b([A-Za-z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD)[A-Za-z0-9_]*)\s*=\s*\S+/gi, '$1=[redacted]')
    .slice(0, INSTALL_REASON_MAX)
}

function stderrText(err: unknown): string {
  if (typeof err !== 'object' || err === null || !('stderr' in err)) return ''
  const raw = (err as { stderr?: unknown }).stderr
  if (typeof raw === 'string') return raw
  if (raw instanceof Uint8Array) return Buffer.from(raw).toString('utf8')
  return ''
}

function installErrorCode(err: unknown): string {
  let base = 'install_failed'
  if (typeof err === 'object' && err !== null && 'code' in err) {
    if (typeof err.code === 'string') base = err.code
    else if (typeof err.code === 'number') base = `exit_${err.code}`
  }
  const reason = publicInstallReason(stderrText(err))
  return reason ? `${base}: ${reason}` : base
}

/** Inside one hold: install, then wait for the service daemon. Any failure
 * uninstalls once, so that no half-installed plist is left; when that
 * uninstall fails too, its failure is ignored and the plist may stay (known
 * Low, Codex B4b C4). The hold's end brings this app's own daemon back. */
export function installService(deps: InstallDeps): Promise<InstallOutcome> {
  return deps.hold(async (): Promise<InstallOutcome> => {
    if (deps.installed?.()) return { ok: true }
    const failed = async (stage: 'install' | 'start', code: string): Promise<InstallOutcome> => {
      try { await deps.uninstall() } catch { /* its own failure is ignored */ }
      return { ok: false, stage, code }
    }
    try {
      await deps.install()
    } catch (err) {
      return failed('install', installErrorCode(err))
    }
    if (!(await deps.started())) return failed('start', 'not_started')
    return { ok: true }
  })
}

export type ConsentOutcome = 'installed' | { failed: string }

/** Install automatically and keep allow only after a successful install. */
export async function autoInstallService(deps: {
  install: () => Promise<InstallOutcome>
  record: () => void
}): Promise<ConsentOutcome> {
  let outcome: InstallOutcome
  try { outcome = await deps.install() } catch { return { failed: 'install_failed' } }
  if (!outcome.ok) return { failed: outcome.code }
  deps.record()
  return 'installed'
}

/** What the real steps run and read; tests put their own. */
export interface InstallSystem {
  run: (bin: string, args: string[], env: NodeJS.ProcessEnv) => Promise<void>
  record: () => { pid: number; enrollEndpoint?: string } | null
  alive: (pid: number) => boolean
  spawned: (pid: number) => boolean
  startWaitMs: number
}

const realInstallSystem = (spawned: (pid: number) => boolean): InstallSystem => ({
  run: (bin, args, env) => new Promise((resolve, reject) => {
    execFile(bin, args, { env, timeout: 60_000 }, (err) => (err ? reject(err) : resolve()))
  }),
  record: readExternalDaemonState,
  alive: processAlive,
  spawned,
  startWaitMs: INSTALL_START_WAIT_MS,
})

/** The real steps: the bundled CLI with `AGENT24D_BIN` set to the bundled
 * daemon (so the copy launchd runs is this app's), once `ready` (the bundled
 * documents module's launch install) is done: the service daemon starts as
 * soon as it is bootstrapped (Codex B4b C2). Started means a live daemon on
 * record with an enrolment socket that this app did not spawn and that was
 * not the one on record before the install (Codex B4b C3). */
export function serviceInstallDeps(
  o: { cli: string; daemonBin: string; ready: Promise<unknown>; hold: InstallDeps['hold']; spawned: (pid: number) => boolean; installed: () => boolean },
  sys: InstallSystem = realInstallSystem(o.spawned),
): InstallDeps {
  const env = { ...process.env, AGENT24D_BIN: o.daemonBin }
  let before: number | null = null
  return {
    install: async () => {
      await o.ready.catch(() => {})
      before = sys.record()?.pid ?? null
      await sys.run(o.cli, ['service', 'install'], env)
    },
    uninstall: () => sys.run(o.cli, ['service', 'uninstall'], { ...env, AGENT24_SERVICE_KEEP_CONSENT: '1' }),
    started: () => until(() => {
      const state = sys.record()
      return state !== null && state.pid !== before && state.enrollEndpoint !== undefined && !sys.spawned(state.pid) && sys.alive(state.pid)
    }, sys.startWaitMs),
    hold: o.hold,
    installed: o.installed,
  }
}

// ── M5 B4c: stopping the service for good (the tray's 「完全退出」) ─────────
// Shutdown first, then uninstall: the plist's KeepAlive is
// {SuccessfulExit:false} (service.rs), so a daemon that exits 0 is not started
// again and nothing races for the lock (PM r1 ①). A refused or timed-out
// presence box changes nothing.

export type StopOutcome = { ok: true } | { ok: false; stage: 'shutdown' | 'uninstall'; code: string }

export interface StopDeps {
  /** The elevated `POST /shutdown` while enrolled with the service daemon;
   * null when not enrolled. */
  shutdown: (() => Promise<{ status: number; code?: string }>) | null
  /** Not enrolled, yet a live service daemon is on record (the tray's
   * disconnect, a refused enrolment): it is not stopped without the presence
   * box (Codex B4c1 C1), so nothing changes until this app is enrolled again.
   * Not enrolled and none on record (a crash loop, waiting), or the one on
   * record refused this app for good (QA 0.6.1 §3c: no presence connection
   * to ask through): the uninstall's bootout stops whatever launchd runs.
   * That last case is a deliberate exception to Codex B4c1 C1: there the
   * daemon would enrol this app, so its box is asked; a refused one never
   * will, and the stop is what `agent24 service uninstall` does anyway. */
  unreachable: () => boolean
  /** Resolves true once the daemon that was shut down has exited; false when
   * the wait ran out (the bootout then stops it). */
  exited: () => Promise<boolean>
  /** `agent24 service uninstall`. */
  uninstall: () => Promise<void>
  /** Runs `work` with this app spawning nothing (`whileServiceRestarts`). */
  hold: <T>(work: () => Promise<T>) => Promise<T>
  /** The Settings switch keeps the answer as declined; 「完全退出」 keeps nothing. */
  record: () => void
}

/** Inside one hold: shutdown (when there is a daemon to ask), wait for it to
 * exit, uninstall, then record. A refused or failed shutdown stops there with
 * nothing changed; a failed record is ignored (the plist is gone already). */
export function stopService(deps: StopDeps): Promise<StopOutcome> {
  return deps.hold(async (): Promise<StopOutcome> => {
    if (!deps.shutdown && deps.unreachable()) return { ok: false, stage: 'shutdown', code: 'not_connected' }
    if (deps.shutdown) {
      let down: { status: number; code?: string }
      try { down = await deps.shutdown() } catch { return { ok: false, stage: 'shutdown', code: 'shutdown_failed' } }
      if (down.status < 200 || down.status >= 300) return { ok: false, stage: 'shutdown', code: down.code ?? `http_${down.status}` }
      await deps.exited()
    }
    try { await deps.uninstall() } catch (err) {
      return { ok: false, stage: 'uninstall', code: installErrorCode(err) }
    }
    try { deps.record() } catch { /* the plist is gone already */ }
    return { ok: true }
  })
}

/** What the real steps run and read; tests put their own. */
export interface StopSystem {
  run: (bin: string, args: string[], env: NodeJS.ProcessEnv) => Promise<void>
  record: () => { pid: number; enrollEndpoint?: string } | null
  alive: (pid: number) => boolean
  shutdown: () => Promise<{ status: number; code?: string }>
  exitWaitMs: number
}

const realStopSystem = (): StopSystem => ({
  run: realInstallSystem(() => false).run,
  record: readExternalDaemonState,
  alive: processAlive,
  shutdown: () => elevatedShutdown('user_quit'),
  exitWaitMs: DAEMON_EXIT_WAIT_MS,
})

/** The real steps for the enrolled service daemon `pid` (null when not
 * enrolled), with the bundled CLI. */
export function serviceStopDeps(
  o: { cli: string; pid: number | null; spawned: (pid: number) => boolean; hold: StopDeps['hold']; record: () => void; refused?: (pid: number) => boolean; keepConsent?: boolean },
  sys: StopSystem = realStopSystem(),
): StopDeps {
  const pid = o.pid
  return {
    shutdown: pid === null ? null : sys.shutdown,
    unreachable: () => {
      const other = pid === null ? serviceRecordPid(sys.record(), o.spawned) : null
      return other !== null && sys.alive(other) && !(o.refused?.(other) ?? false)
    },
    exited: () => until(() => pid === null || !sys.alive(pid), sys.exitWaitMs),
    // 「完全退出」 stops this once: the CLI's uninstall must not write declined.
    uninstall: () => sys.run(o.cli, ['service', 'uninstall'], o.keepConsent ? { ...process.env, AGENT24_SERVICE_KEEP_CONSENT: '1' } : process.env),
    hold: o.hold,
    record: o.record,
  }
}

/** QA 0.6.1 §3c: the service daemon `pid` refused this app for good (an
 * unsigned build, another protocol): this app has no presence connection to
 * ask through while that daemon runs, so the stop goes straight to the
 * uninstall, as `agent24 service uninstall` would. */
export function refusedThisApp(detail: BackendStatusDetail | null, pid: number): boolean {
  return detail?.kind === 'enrol_refused' && detail.pid === pid && REJECTED_CODES.has(detail.code)
}

/** What the window is told of a refused enrolment (the daemon's code only). */
export function enrolRefusal(detail: BackendStatusDetail | null): BackendRefusalResult | null {
  return detail?.kind === 'enrol_refused' ? { code: detail.code, permanent: REJECTED_CODES.has(detail.code) } : null
}

// ── M5 B4c2: the Settings switch ──────────────────────────────────────────

/** On: install (as the first-launch Allow), kept as allow. Off: stop and keep
 * declined, so it stays off until switched on again (「完全退出」 stops the
 * same way but keeps the answer: the next launch installs it again). Already in that state:
 * nothing to do. A failed record is ignored (the plist says what is true). */
export async function setResident(on: boolean, deps: {
  installed: () => boolean
  install: () => Promise<InstallOutcome>
  stop: () => Promise<StopOutcome>
  record: (answer: ConsentAnswer) => void
}): Promise<{ ok: true } | { ok: false; stage: 'install' | 'start' | 'shutdown' | 'uninstall'; code: string }> {
  if (on) {
    if (deps.installed()) return { ok: true }
    let outcome: InstallOutcome
    try { outcome = await deps.install() } catch { return { ok: false, stage: 'install', code: 'install_failed' } }
    if (!outcome.ok) return { ok: false, stage: outcome.stage, code: outcome.code }
    try { deps.record('allow') } catch { /* the plist says it is on */ }
    return { ok: true }
  }
  if (!deps.installed()) return { ok: true }
  let outcome: StopOutcome
  try { outcome = await deps.stop() } catch { return { ok: false, stage: 'shutdown', code: 'shutdown_failed' } }
  return outcome.ok ? { ok: true } : { ok: false, stage: outcome.stage, code: outcome.code }
}

/** The tray's message for a failed 「完全退出」 (QA on B4c1): not connected;
 * stopped but the plist is still there; or not stopped at all. */
export function stopFailureKey(outcome: { stage: 'shutdown' | 'uninstall'; code: string }): 'tray.serviceNotConnected' | 'tray.serviceStoppedNotRemoved' | 'tray.serviceNotStopped' {
  if (outcome.code === 'not_connected') return 'tray.serviceNotConnected'
  if (outcome.stage === 'uninstall') return 'tray.serviceStoppedNotRemoved'
  return 'tray.serviceNotStopped'
}

// M5 B4c3 (PR-Daemon #1783 N1/N2): the install and the stop, whoever asks
// (the first-launch box, the Settings switch, the tray's 「完全退出」), run one
// at a time. One asked while the last one queued (or running) is the same kind
// gets that one's outcome, not a second presence box or uninstall; any other
// waits its turn, so the plist and the consent answer end as the last asked
// left them (a stop, an install, a stop: the third runs, after the install;
// R1 C1 and QA).
// `work` is called only when its turn comes, so what it reads (the enrolled
// pid) is read then.
export interface ResidentOutcomes { install: InstallOutcome; stop: StopOutcome }
export function residentOps(): <K extends keyof ResidentOutcomes>(op: K, work: () => Promise<ResidentOutcomes[K]>) => Promise<ResidentOutcomes[K]> {
  let tail: Promise<unknown> = Promise.resolve()
  let last: { op: keyof ResidentOutcomes; run: Promise<unknown> } | null = null
  return <K extends keyof ResidentOutcomes>(op: K, work: () => Promise<ResidentOutcomes[K]>) => {
    if (last?.op === op) return last.run as Promise<ResidentOutcomes[K]>
    const run: Promise<ResidentOutcomes[K]> = tail.then(() => work()).finally(() => { if (last?.run === run) last = null })
    last = { op, run }
    tail = run.catch(() => {})
    return run
  }
}

/** M5 B4c3 (Codex C2, R2 C1): an install is done once this app is enrolled
 * with the new service daemon and its presence connection is up (`enrolled`),
 * so that a stop right after it (queued, or the switch turned off again) has
 * the presence box to ask, instead of `not_connected` or `presence_unavailable`. Not enrolled within `ms` (refused,
 * slow), it is done anyway: the service is installed and running. */
export async function installedAndEnrolled(install: () => Promise<InstallOutcome>, enrolled: () => boolean, ms: number): Promise<InstallOutcome> {
  const outcome = await install()
  if (outcome.ok) await until(enrolled, ms)
  return outcome
}
