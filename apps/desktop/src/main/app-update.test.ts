import { execFileSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AppUpdateState } from '../shared/ipc-types'
import { LEGACY_LABEL } from './legacy-service.json'
import { AppUpdater, installedBundle, newer, parseRelease, SWAP_SCRIPT, type AppUpdaterDeps } from './app-update'

const DMG = Buffer.from('the new version')
const SHA = crypto.createHash('sha256').update(DMG).digest('hex')
const NAME = 'Agent24-0.8.0-arm64.dmg'
const release = (over: Record<string, unknown> = {}, asset: Record<string, unknown> = {}) => ({
  tag_name: 'v0.8.0', draft: false, prerelease: false, body: '说明',
  assets: [{ name: NAME, browser_download_url: `https://github.com/iDoris-ai/Agent24/releases/download/v0.8.0/${NAME}`, digest: `sha256:${SHA}`, size: DMG.length, ...asset }],
  ...over,
})
const DR = 'identifier "ai.idoris.agent24" and anchor apple generic and certificate leaf[subject.OU] = HYAP444FN9'

let dir: string
let bundle: string
beforeEach(() => {
  dir = fs.mkdtempSync(path.join(os.tmpdir(), 'app-update-'))
  bundle = path.join(dir, 'Apps', 'Agent24.app')
  fs.mkdirSync(path.join(bundle, 'Contents', 'MacOS'), { recursive: true })
})
afterEach(() => { fs.rmSync(dir, { recursive: true, force: true }) })

function setup(over: Partial<AppUpdaterDeps> = {}, opts: { bundleId?: string; signed?: boolean; version?: string; dr?: string } = {}) {
  const calls: string[][] = []
  const states: AppUpdateState[] = []
  const launch = vi.fn()
  const quit = vi.fn()
  const deps: AppUpdaterDeps = {
    version: '0.7.0', platform: 'darwin', arch: 'arm64', packaged: true, pid: 4242,
    execPath: path.join(bundle, 'Contents/MacOS/Agent24'), userData: path.join(dir, 'ud'),
    fetch: async (url) => url.includes('api.github.com') ? Response.json(release()) : new Response(new Uint8Array(DMG)),
    run: (bin) => async (args) => {
      calls.push([path.basename(bin), ...args])
      if (bin.endsWith('ditto')) fs.mkdirSync(args[1], { recursive: true })
      if (bin.endsWith('plutil')) return { code: 0, output: args[1] === 'CFBundleIdentifier' ? `${opts.bundleId ?? 'ai.idoris.agent24'}\n` : `${opts.version ?? '0.8.0'}\n` }
      if (bin.endsWith('codesign') && args[0] === '-d') return { code: 0, output: `Executable=x\ndesignated => ${opts.dr ?? DR}\n` }
      if (bin.endsWith('codesign')) return { code: opts.signed === false ? 3 : 0, output: '' }
      return { code: 0, output: '' }
    },
    launch, quit, onChange: (s) => states.push(s), ...over,
  }
  fs.mkdirSync(deps.userData, { recursive: true })
  return { updater: new AppUpdater(deps), calls, states, launch, quit, deps }
}

describe('versions and the release feed', () => {
  it('compares x.y.z numerically and takes nothing else for newer', () => {
    expect(newer('0.7.10', '0.7.9')).toBe(true)
    expect(newer('0.7.0', '0.7.0')).toBe(false)
    expect(newer('0.6.9', '0.7.0')).toBe(false)
    expect(newer('0.8.0-preview.1', '0.7.0')).toBe(false)
  })
  it('takes only the final release, this repository\'s own link and a registered sha256', () => {
    expect(parseRelease(release(), 'arm64')).toMatchObject({ version: '0.8.0', sha256: SHA, notes: '说明' })
    expect(parseRelease(release(), 'x64')).toBeNull()
    expect(parseRelease(release({ prerelease: true }), 'arm64')).toBeNull()
    expect(parseRelease(release({}, { digest: null }), 'arm64')).toBeNull()
    expect(parseRelease(release({}, { browser_download_url: `https://evil.example/${NAME}` }), 'arm64')).toBeNull()
    expect(parseRelease(null, 'arm64')).toBeNull()
  })
  it('is the app installed in a folder, not one run from a disk image or quarantine', () => {
    expect(installedBundle('/Applications/Agent24.app/Contents/MacOS/Agent24')).toBe('/Applications/Agent24.app')
    expect(installedBundle('/Volumes/Agent24/Agent24.app/Contents/MacOS/Agent24')).toBeNull()
    expect(installedBundle('/private/var/folders/x/AppTranslocation/y/d/Agent24.app/Contents/MacOS/Agent24')).toBeNull()
    expect(installedBundle('/repo/node_modules/electron')).toBeNull()
  })
})

describe('getting a new version ready', () => {
  it('downloads, checks and verifies it against this app\'s own signer before it is offered', async () => {
    const { updater, calls, states } = setup()
    await updater.check()
    expect(updater.status()).toMatchObject({ phase: 'ready', version: '0.8.0', notes: '说明', error: null })
    expect(states.map(s => s.phase)).toEqual(['checking', 'downloading', 'ready'])
    expect(calls.find(c => c[0] === 'codesign' && c[1] === '--verify')).toEqual(['codesign', '--verify', '--deep', '--strict', `-R=${DR}`, expect.stringMatching(/0\.8\.0\/Agent24\.app$/)])
    expect(calls.some(c => c[0] === 'hdiutil' && c[1] === 'detach')).toBe(true)
  })
  it.each([
    ['bytes that are not the registered ones', { fetch: async (url: string) => url.includes('api.github.com') ? Response.json(release({}, { digest: `sha256:${'0'.repeat(64)}` })) : new Response(new Uint8Array(DMG)) }, {}, 'verify_failed'],
    ['the old bundle identifier', {}, { bundleId: LEGACY_LABEL }, 'verify_failed'],
    ['another signer', {}, { signed: false }, 'signature_mismatch'],
    ['an ad-hoc app, which has no signer to compare with', {}, { dr: 'cdhash H"ab"' }, 'signature_mismatch'],
    ['a package that is another version', {}, { version: '0.9.9' }, 'verify_failed'],
    ['an unreachable feed', { fetch: async () => new Response('', { status: 500 }) }, {}, 'check_failed'],
  ])('refuses %s: nothing to restart into, nothing swapped on quit', async (_what, over, opts, error) => {
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    const { updater, launch, quit } = setup(over as Partial<AppUpdaterDeps>, opts)
    await updater.check()
    expect(updater.status()).toMatchObject({ phase: 'failed', error })
    expect(updater.restart()).toBe(false)
    updater.onQuit()
    expect(quit).not.toHaveBeenCalled()
    expect(launch).not.toHaveBeenCalled()
  })
  it('offers nothing at the same version, and is off outside an installed macOS app', async () => {
    const same = setup({ version: '0.8.0' })
    await same.updater.check()
    expect(same.updater.status().phase).toBe('idle')
    const fetch = vi.fn()
    for (const over of [{ platform: 'linux' }, { packaged: false }]) {
      const { updater } = setup({ ...over, fetch })
      await updater.check()
      expect(updater.status().supported).toBe(false)
    }
    expect(fetch).not.toHaveBeenCalled()
  })
  it('a dev package looks only at the local folder, once the ready mark is there', async () => {
    const fetch = vi.fn()
    const { updater, deps } = setup({ version: '0.7.148-dev-unsigned', fetch }, { version: '0.7.149-dev-unsigned' })
    const local = path.join(deps.userData, 'app-update', 'local')
    fs.mkdirSync(path.join(local, 'Agent24.app'), { recursive: true })
    await updater.check()
    expect(updater.status().phase).toBe('idle')
    fs.writeFileSync(path.join(local, 'ready'), '0.7.149-dev-unsigned\n')
    await updater.check()
    expect(updater.status()).toMatchObject({ phase: 'ready', version: '0.7.149-dev-unsigned' })
    fs.writeFileSync(path.join(local, 'ready'), '0.7.147-dev-unsigned\n')
    expect(fetch).not.toHaveBeenCalled()
  })
})

describe('putting it in place', () => {
  it('restarting quits and reopens; quitting without asking swaps and stays closed', async () => {
    const a = setup()
    await a.updater.check()
    expect(a.updater.restart()).toBe(true)
    expect(a.quit).toHaveBeenCalledOnce()
    a.updater.onQuit()
    a.updater.onQuit()
    expect(a.launch).toHaveBeenCalledExactlyOnceWith(['-c', SWAP_SCRIPT, 'agent24-update', '4242', bundle, expect.stringMatching(/Agent24\.app$/), '1'])
    const b = setup()
    await b.updater.check()
    b.updater.onQuit()
    expect(b.launch.mock.calls[0][0].at(-1)).toBe('0')
  })
  it('says what it was updated to, once, on the first run of a new version', () => {
    const first = setup()
    first.updater.start(); first.updater.stop()
    expect(first.updater.status().updatedTo).toBeNull()
    const second = setup({ version: '0.8.0' })
    second.updater.start(); second.updater.stop()
    expect(second.updater.status().updatedTo).toBe('0.8.0')
    const third = setup({ version: '0.8.0' })
    third.updater.start(); third.updater.stop()
    expect(third.updater.status().updatedTo).toBeNull()
  })
  it.skipIf(process.platform !== 'darwin')('the script puts the new app where the old one was, and leaves the old one when there is no new one', () => {
    fs.writeFileSync(path.join(bundle, 'v'), 'old')
    const staged = path.join(dir, 'staged', 'Agent24.app')
    const swap = () => execFileSync('/bin/sh', ['-c', SWAP_SCRIPT, 'agent24-update', '999999', bundle, staged, '0'])
    swap()
    expect(fs.readFileSync(path.join(bundle, 'v'), 'utf8')).toBe('old')
    fs.mkdirSync(staged, { recursive: true })
    fs.writeFileSync(path.join(staged, 'v'), 'new')
    swap()
    expect(fs.readFileSync(path.join(bundle, 'v'), 'utf8')).toBe('new')
    expect(fs.existsSync(staged)).toBe(false)
    expect(fs.existsSync(`${staged}.old`)).toBe(false)
  })
})
