import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { execFile } from 'node:child_process'
import { SERVICE_LABEL, ServiceUpgrader, copyDaemonIfChanged, plistCli, servicePlist, upgradeServiceByLaunchd, type UpgradeDeps } from './resident-service'
import { ServiceModuleUpdates, type WarmupModule } from './bundled-warmup'
import * as modules from './documents-module'

const dirs: string[] = []
afterEach(() => vi.restoreAllMocks())
afterEach(() => { for (const d of dirs) fs.rmSync(d, { recursive: true, force: true }); dirs.length = 0 })

/** A fake `execFile` recording launchctl and bundled CLI calls; `fail(args, n)` says which fail. */
function launchctl(fail: (args: string[], n: number) => boolean = () => false) {
  const calls: string[][] = []
  const run = ((cmd: string, args: string[], _opts: unknown, cb: (err: Error | null, stdout: string) => void) => {
    if (args[0] === 'service') expect(path.basename(cmd)).toBe('agent24')
    calls.push(args)
    const stdout = args[0] === 'service' && args.length === 2 ? 'stale\n' : 'current\n'
    cb(fail(args, calls.filter((c) => c[0] === args[0]).length) ? new Error(`${args[0]} failed`) : null, stdout)
  }) as unknown as typeof execFile
  return { calls, run }
}

/** The installed old daemon and the bundled new one, as files. */
function files() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'u1-'))
  dirs.push(dir)
  const src = path.join(dir, 'bundled-agent24d')
  const dest = path.join(dir, 'bin', 'agent24d')
  fs.writeFileSync(src, 'NEW')
  fs.mkdirSync(path.dirname(dest))
  fs.writeFileSync(dest, 'OLD')
  return { src, dest, cli: path.join(dir, 'agent24') }
}

function deps(f: { src: string; dest: string }) {
  const d: UpgradeDeps = {
    shutdown: vi.fn(async () => ({ status: 200 })),
    exited: vi.fn(async () => true),
    copy: vi.fn(() => copyDaemonIfChanged(f.src, f.dest)),
    kickstart: vi.fn(async () => {}),
    started: vi.fn(async () => true),
    hold: (work) => work(),
  }
  return d
}

const versionOf = (bin: string) => Promise.resolve(fs.readFileSync(bin, 'utf8') === 'NEW' ? '0.6.50' : '0.6.49')
const BOOTOUT = ['bootout', `gui/501/${SERVICE_LABEL}`]
const REFRESH = ['service', 'plist', '--refresh']
const BOOTSTRAP = ['bootstrap', 'gui/501', '/p']

describe('U1 option C: the upgrade stops and starts the service through launchd', () => {
  it.each([true, false])('offers a module restart only without a service upgrade (upgrade due: %s)', async (due) => {
    const f = files()
    const d = deps(f)
    const { calls, run } = launchctl()
    const doc = { spec: modules.DOCUMENTS_OS } as WarmupModule
    const replace = vi.spyOn(modules, 'ensureBundledOsModules').mockImplementation(async () => {
      calls.push(['replace'])
      return ['upgraded']
    })
    const updates = new ServiceModuleUpdates()
    let running = due ? '0.6.49' : '0.6.50'
    d.started = async () => { running = '0.6.50'; return true }
    const upgrader = new ServiceUpgrader({
      installed: () => true, pid: () => 42, ready: () => updates.pending !== null,
      bundled: () => '0.6.50', running: () => running,
      run: () => upgradeServiceByLaunchd(updates.upgradeDeps(d), { uid: 501, plist: '/p', ...f, versionOf, run }),
    })
    upgrader.tick()
    expect(calls).toEqual([])
    updates.pending = [doc]
    const hint = () => upgrader.hint(!!updates.pending?.length)
    expect(hint()?.kind).toBe(due ? 'needed' : 'module_update')
    upgrader.tick()
    if (due) {
      expect(hint()?.kind).not.toBe('module_update')
      await vi.waitFor(() => expect(upgrader.due()).toBe(false))
      expect(calls).toEqual([BOOTOUT, ['replace'], REFRESH, BOOTSTRAP])
      expect(replace).toHaveBeenCalledWith([doc])
      expect(hint()).toBeNull()
    } else {
      expect(calls).toEqual([])
      expect(hint()?.kind).toBe('module_update')
    }
    expect(d.shutdown).not.toHaveBeenCalled()
  })

  it('boots the job out (no elevated /shutdown, no presence box), copies, checks the copy, bootstraps', async () => {
    const f = files()
    const { calls, run } = launchctl()
    const d = deps(f)
    const out = await upgradeServiceByLaunchd(d, { uid: 501, plist: '/p', ...f, versionOf, run })
    expect(out).toEqual({ ok: true, copied: true })
    expect(d.shutdown).not.toHaveBeenCalled()
    expect(calls).toEqual([BOOTOUT, REFRESH, BOOTSTRAP])
    expect(fs.readFileSync(f.dest, 'utf8')).toBe('NEW')
  })

  it('records a failed plist refresh and still bootstraps the job', async () => {
    const f = files()
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const { calls, run } = launchctl((args) => args[0] === 'service')
    const out = await upgradeServiceByLaunchd(deps(f), { uid: 501, plist: '/p', ...f, versionOf, run })
    expect(calls).toEqual([BOOTOUT, REFRESH, BOOTSTRAP])
    expect(warn).toHaveBeenCalledOnce()
    expect(out.ok).toBe(true)
  })

  it('leaves the plist alone when the app runs from a disk image or a translocated copy', async () => {
    const f = files()
    // What main passes for /Volumes/Agent24/Agent24.app and AppTranslocation: installedBundle is null.
    expect(plistCli(null, f.cli)).toBeNull()
    expect(plistCli('/Applications/Agent24.app', f.cli)).toBe(f.cli)
    const { calls, run } = launchctl()
    const out = await upgradeServiceByLaunchd(deps(f), { uid: 501, plist: '/p', ...f, cli: plistCli(null, f.cli), versionOf, run })
    expect(calls).toEqual([BOOTOUT, BOOTSTRAP])
    expect(out.ok).toBe(true)
    // No check either: with nothing reported stale, the same version does not restart.
    const upgrader = new ServiceUpgrader({
      installed: () => true, pid: () => 42, ready: () => true,
      bundled: () => '0.8.0', running: () => '0.8.0', plistStale: () => false,
      run: () => { throw new Error('must not run') },
    })
    expect(upgrader.due()).toBe(false)
  })

  it('restarts once for a stale plist even when the daemon is identical', async () => {
    const f = files()
    fs.copyFileSync(f.src, f.dest)
    const { calls, run } = launchctl()
    const d = deps(f)
    const stale = await servicePlist(f.cli, 'check', run)
    const upgrader = new ServiceUpgrader({
      installed: () => true, pid: () => 42, ready: () => true,
      bundled: () => '0.8.0', running: () => '0.8.0', plistStale: () => stale,
      run: () => upgradeServiceByLaunchd(d, { uid: 501, plist: '/p', ...f, versionOf, run }),
    })
    expect(upgrader.due()).toBe(true)
    upgrader.tick()
    await vi.waitFor(() => expect(upgrader.due()).toBe(false))
    upgrader.tick()
    expect(calls).toEqual([['service', 'plist'], BOOTOUT, REFRESH, BOOTSTRAP])
    expect(d.shutdown).not.toHaveBeenCalled()
    expect(upgrader.hint()).toBeNull()
  })

  it('a failed bootout is reported, and nothing is replaced or started', async () => {
    const f = files()
    const { calls, run } = launchctl((args) => args[0] === 'bootout')
    const d = deps(f)
    const out = await upgradeServiceByLaunchd(d, { uid: 501, plist: '/p', ...f, versionOf, run })
    expect(out).toEqual({ ok: false, stage: 'shutdown', code: 'bootout_failed' })
    expect(d.copy).not.toHaveBeenCalled()
    expect(calls).toEqual([BOOTOUT])
    expect(fs.readFileSync(f.dest, 'utf8')).toBe('OLD')
  })

  it('a copy that does not say the bundled version is put back before anything starts (PM 11-19 ①)', async () => {
    const f = files()
    const { calls, run } = launchctl()
    const out = await upgradeServiceByLaunchd(deps(f), { uid: 501, plist: '/p', ...f, versionOf: async () => null, run })
    expect(out).toEqual({ ok: false, stage: 'verify', code: 'verify_failed' })
    expect(fs.readFileSync(f.dest, 'utf8')).toBe('OLD')
    expect(calls).toEqual([BOOTOUT, BOOTSTRAP])
  })

  it('a new daemon that does not start is rolled back to the old one, which is started (PM 11-19 ①)', async () => {
    const f = files()
    const { calls, run } = launchctl((args, n) => args[0] === 'bootstrap' && n === 1)
    const out = await upgradeServiceByLaunchd(deps(f), { uid: 501, plist: '/p', ...f, versionOf, run })
    expect(out).toEqual({ ok: false, stage: 'rollback', code: 'rolled_back' })
    expect(fs.readFileSync(f.dest, 'utf8')).toBe('OLD')
    expect(calls).toEqual([BOOTOUT, REFRESH, BOOTSTRAP, BOOTOUT, BOOTSTRAP])
  })

  it('says so when even the old one does not start again', async () => {
    const f = files()
    const { run } = launchctl((args) => args[0] === 'bootstrap')
    const out = await upgradeServiceByLaunchd(deps(f), { uid: 501, plist: '/p', ...f, versionOf, run })
    expect(out).toEqual({ ok: false, stage: 'rollback', code: 'rollback_failed' })
  })
})
