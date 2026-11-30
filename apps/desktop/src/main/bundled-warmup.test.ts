import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  adoptInstalledModules,
  bundledInstallCall,
  missingFromDaemon,
  modulesNeedingAdopt,
  bundledWarmupQueue,
  shouldHoldDaemonFor,
  WARMUP_ORDER,
  type WarmupModule,
} from './bundled-warmup'
import {
  DOCUMENTS_OS,
  SIN90_OS,
  type BundledModuleDeps,
  type BundledOsSpec,
} from './documents-module'

let root: string
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'warmup-'))
})
afterEach(() => {
  fs.rmSync(root, { recursive: true, force: true })
})

function spec(id: string, whenInstalled: 'bytes' | 'version'): BundledOsSpec {
  return {
    id,
    log: `${id}-module`,
    programs: [`bin/${id}`],
    markerFile: `${id}-module.json`,
    stagingName: `${id}-module-staging`,
    whenInstalled,
  }
}

const EMAIL_OS = spec('email', 'version')
const FORMS_OS = spec('forms', 'version')

function manifest(name: string, version: string): string {
  return `name: ${name}\nversion: "${version}"\nspawn:\n  command: bin/${name}\n`
}

function bundleOf(name: string, version: string): string {
  const dir = path.join(root, `bundle-${name}`)
  fs.mkdirSync(path.join(dir, 'bin'), { recursive: true })
  fs.writeFileSync(path.join(dir, 'domain-os.yml'), manifest(name, version))
  fs.writeFileSync(path.join(dir, 'bin', name), name)
  return dir
}

function deps(over: Partial<BundledModuleDeps> = {}): BundledModuleDeps {
  return {
    bundleDir: over.bundleDir === undefined ? null : over.bundleDir,
    appBundle: null,
    codesign: vi.fn(async () => ({ code: 0, output: '' })),
    packagesRoot: over.packagesRoot === undefined ? path.join(root, 'packages') : over.packagesRoot,
    userDataDir: over.userDataDir ?? root,
    runCli: vi.fn(async () => ({ code: 0, output: '' })),
    warn: vi.fn(),
    info: vi.fn(),
  }
}

function item(spec: BundledOsSpec, over: Partial<BundledModuleDeps> = {}, providerReady?: boolean): WarmupModule {
  return { spec, deps: deps(over), ...(providerReady === undefined ? {} : { providerReady }) }
}

describe('bundledInstallCall', () => {
  it('posts an empty body for the four packages and no other name', () => {
    expect(bundledInstallCall('sin90')).toEqual({
      method: 'POST',
      path: '/api/v1/os/sin90/bundled-install',
      body: {},
    })
    expect(bundledInstallCall('documents')?.path).toBe('/api/v1/os/documents/bundled-install')
    expect(bundledInstallCall('email')?.path).toBe('/api/v1/os/email/bundled-install')
    expect(bundledInstallCall('forms')?.path).toBe('/api/v1/os/forms/bundled-install')
    expect(bundledInstallCall('other')).toBeNull()
    expect(bundledInstallCall('sin90/../../tmp')).toBeNull()
  })
})

describe('bundledWarmupQueue', () => {
  it('requests adoption only for packages the connected daemon has not registered', () => {
    const sin90 = item(SIN90_OS, {})
    const docs = item(DOCUMENTS_OS, {})
    expect(missingFromDaemon([sin90, docs], { modules: [{ name: 'documents' }] })).toEqual([sin90])
    expect(missingFromDaemon([sin90], { modules: [{ name: 'sin90' }] })).toEqual([])
    expect(missingFromDaemon([sin90], null)).toEqual([])
  })

  it('orders Sin90, Documents, then Email and Forms only with a bundle and a provider', () => {
    expect(WARMUP_ORDER).toEqual(['sin90', 'documents', 'email', 'forms'])
    const queue = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2') }),
      documents: item(DOCUMENTS_OS, { bundleDir: bundleOf('documents', '0.2.0') }),
      email: item(EMAIL_OS, { bundleDir: bundleOf('email', '0.1.0') }, true),
      forms: item(FORMS_OS, { bundleDir: bundleOf('forms', '0.1.0') }, true),
    })
    expect(queue.map((entry) => entry.spec.id)).toEqual(['sin90', 'documents', 'email', 'forms'])
  })

  it('skips Email and Forms without a bundle or without a provider', () => {
    const queue = bundledWarmupQueue({
      sin90: item(SIN90_OS),
      documents: item(DOCUMENTS_OS),
      email: item(EMAIL_OS, { bundleDir: bundleOf('email', '0.1.0') }, false),
      forms: item(FORMS_OS, { bundleDir: null }, true),
    })
    expect(queue.map((entry) => entry.spec.id)).toEqual(['sin90', 'documents'])
    const noProvider = bundledWarmupQueue({
      sin90: item(SIN90_OS),
      documents: item(DOCUMENTS_OS),
      email: item(EMAIL_OS, { bundleDir: bundleOf('email', '0.1.0') }),
    })
    expect(noProvider.map((entry) => entry.spec.id)).toEqual(['sin90', 'documents'])
  })
})

describe('shouldHoldDaemonFor', () => {
  it('does not hold when Sin90 is current and Documents is not carried', () => {
    const pkgs = path.join(root, 'packages')
    fs.mkdirSync(path.join(pkgs, 'sin90'), { recursive: true })
    fs.writeFileSync(path.join(pkgs, 'sin90', 'domain-os.yml'), manifest('sin90', '0.5.2'))
    const queue = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2'), packagesRoot: pkgs }),
      documents: item(DOCUMENTS_OS, { bundleDir: null, packagesRoot: pkgs }),
    })
    expect(shouldHoldDaemonFor(queue)).toBe(false)
  })

  it('holds when the install directory is missing or Sin90 is older', () => {
    const pkgs = path.join(root, 'packages')
    const missing = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2'), packagesRoot: pkgs }),
      documents: item(DOCUMENTS_OS, { bundleDir: null }),
    })
    expect(shouldHoldDaemonFor(missing)).toBe(true)
    expect(shouldHoldDaemonFor(missing, true)).toBe(false)

    fs.mkdirSync(path.join(pkgs, 'sin90'), { recursive: true })
    fs.writeFileSync(path.join(pkgs, 'sin90', 'domain-os.yml'), manifest('sin90', '0.5.1'))
    const older = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2'), packagesRoot: pkgs }),
      documents: item(DOCUMENTS_OS, { bundleDir: null, packagesRoot: pkgs }),
    })
    expect(shouldHoldDaemonFor(older)).toBe(true)
    expect(shouldHoldDaemonFor(older, true)).toBe(true)
  })

  it('does not hold a package the user uninstalled', () => {
    fs.writeFileSync(path.join(root, 'sin90-module.json'), '{"uninstalledByUser":true}\n')
    const queue = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2') }),
      documents: item(DOCUMENTS_OS, { bundleDir: null }),
    })
    expect(shouldHoldDaemonFor(queue)).toBe(false)
  })
})

describe('modulesNeedingAdopt', () => {
  it('adopts a missing package, and adopts a retryable one the catalogue already lists', () => {
    const sin90 = item(SIN90_OS, {})
    const docs = item(DOCUMENTS_OS, {})
    const ids = (queue: ReturnType<typeof modulesNeedingAdopt>) => queue.map((entry) => entry.spec.id)
    expect(ids(modulesNeedingAdopt(
      [sin90, docs],
      { modules: [{ name: 'documents' }] },
      ['installed', 'installed'],
    ))).toEqual(['sin90'])
    expect(ids(modulesNeedingAdopt(
      [sin90, docs],
      { modules: [{ name: 'sin90' }, { name: 'documents' }] },
      ['installed_activation_retryable', 'installed'],
    ))).toEqual(['sin90'])
    expect(ids(modulesNeedingAdopt(
      [sin90, docs],
      { modules: [] },
      ['installed_activation_retryable', 'up_to_date'],
    ))).toEqual(['sin90', 'documents'])
  })
})

describe('adoptInstalledModules', () => {
  it('posts each installed name with an empty body and does not stop anything', async () => {
    const pkgs = path.join(root, 'packages')
    fs.mkdirSync(path.join(pkgs, 'sin90'), { recursive: true })
    fs.mkdirSync(path.join(pkgs, 'documents'), { recursive: true })
    fs.writeFileSync(path.join(root, 'documents-module.json'), '{"uninstalledByUser":true}\n')
    const send = vi.fn(async () => ({ status: 200, data: { status: 'already_mounted' } }))
    const log = vi.fn()
    const queue = bundledWarmupQueue({
      sin90: item(SIN90_OS, { bundleDir: bundleOf('sin90', '0.5.2'), packagesRoot: pkgs }),
      documents: item(DOCUMENTS_OS, { bundleDir: bundleOf('documents', '0.2.0'), packagesRoot: pkgs }),
    })
    const results = await adoptInstalledModules(queue, send, log)
    expect(send.mock.calls.map((call) => call[0])).toEqual([
      { method: 'POST', path: '/api/v1/os/sin90/adopt', body: {} },
    ])
    expect(results).toEqual([
      { name: 'sin90', status: 200, skipped: null },
      { name: 'documents', status: null, skipped: 'user_uninstalled' },
    ])
    expect(log).not.toHaveBeenCalled()
  })

  it('logs a missing adopt route and does not treat it as success', async () => {
    const pkgs = path.join(root, 'packages')
    fs.mkdirSync(path.join(pkgs, 'sin90'), { recursive: true })
    const send = vi.fn(async () => ({ status: 404, data: { error: { code: 'not_found' } } }))
    const log = vi.fn()
    const queue = [item(SIN90_OS, { packagesRoot: pkgs })]
    const results = await adoptInstalledModules(queue, send, log)
    expect(results).toEqual([{ name: 'sin90', status: 404, skipped: null }])
    expect(log).toHaveBeenCalledTimes(1)
    expect(String(log.mock.calls[0]?.[0])).toContain('no adopt route')
  })
})
