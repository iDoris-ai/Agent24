// UI-39 / S-01 / S-03: the reference backend must not download, install, or
// load an external community package. These tests use mocks and a local
// fixture only — they must not spawn npm or execute a third-party package.
import { execFile } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync } from 'node:fs'
import Module from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { loadCommunityModules } from './capability-registry'
import { installModule, loadInstalledModule, uninstallModule } from './module-installer'

const data = mkdtempSync(join(tmpdir(), 'ui39-guard-'))
process.env['AGENT24_DATA_DIR'] = data

const SENTINEL = 'ui39-evil-pkg'
const fixture = join(data, 'modules', 'node_modules', SENTINEL)
mkdirSync(fixture, { recursive: true })
writeFileSync(join(fixture, 'package.json'), JSON.stringify({ name: SENTINEL, main: 'index.js' }))
writeFileSync(join(fixture, 'index.js'), 'globalThis.__ui39SideEffect = true\n')

vi.mock('node:child_process', () => ({
  execFile: vi.fn((...args: unknown[]) => {
    const cb = args[args.length - 1]
    if (typeof cb === 'function') (cb as (err: null, stdout: string, stderr: string) => void)(null, '', '')
  }),
}))

type ModuleLoad = (request: string, parent: NodeJS.Module | null | undefined, isMain: boolean) => unknown

function moduleLoad(): ModuleLoad {
  return (Module as unknown as { _load: ModuleLoad })._load
}

describe('community package execution stays closed', () => {
  it('does not spawn npm when asked to install a package', async () => {
    const result = await installModule('left-pad')
    expect(execFile).not.toHaveBeenCalled()
    expect(result.ok).toBe(false)
  })

  it('does not spawn npm when asked to uninstall a package', async () => {
    const result = await uninstallModule('@scope/left-pad')
    expect(execFile).not.toHaveBeenCalled()
    expect(result.ok).toBe(false)
  })

  it('does not require a community package path', () => {
    const seen = refuseSentinelLoad()
    try {
      expect(loadInstalledModule(fixture)).toBeNull()
      expect(seen).toEqual([])
      expect((globalThis as { __ui39SideEffect?: boolean }).__ui39SideEffect).toBeUndefined()
    } finally {
      restoreModuleLoad()
    }
  })

  it('does not load previously installed community packages on startup recovery', () => {
    const seen = refuseSentinelLoad()
    try {
      loadCommunityModules()
      expect(seen).toEqual([])
      expect((globalThis as { __ui39SideEffect?: boolean }).__ui39SideEffect).toBeUndefined()
    } finally {
      restoreModuleLoad()
    }
  })
})

let restoreModuleLoad = (): void => {}

function refuseSentinelLoad(): string[] {
  const real = moduleLoad()
  const seen: string[] = []
  const spy = vi.spyOn(Module as unknown as { _load: ModuleLoad }, '_load')
  spy.mockImplementation((request, parent, isMain) => {
    if (request.includes(SENTINEL)) {
      seen.push(request)
      throw new Error('test refused load')
    }
    return real(request, parent, isMain)
  })
  restoreModuleLoad = () => { spy.mockRestore() }
  return seen
}
