import { beforeEach, describe, expect, it, vi } from 'vitest'

const kvm = vi.hoisted(() => ({
  linuxKvmUnavailableReason: vi.fn<() => string | null>(() => null),
}))

const native = vi.hoisted(() => ({
  loads: 0,
  constructed: 0,
}))

vi.mock('./boxlite-kvm', () => ({
  linuxKvmUnavailableReason: kvm.linuxKvmUnavailableReason,
  requireBoxliteNative: () => {
    const blocked = kvm.linuxKvmUnavailableReason()
    if (blocked) throw new Error(blocked)
    native.loads += 1
    return {
      CodeBox: class {
        constructor() {
          native.constructed += 1
        }
        async run(): Promise<string> {
          return 'ok'
        }
        async stop(): Promise<void> {}
      },
    }
  },
}))

async function loadHost() {
  vi.resetModules()
  return import('./boxlite-host')
}

beforeEach(() => {
  kvm.linuxKvmUnavailableReason.mockReset()
  kvm.linuxKvmUnavailableReason.mockReturnValue(null)
  native.loads = 0
  native.constructed = 0
})

describe('boxlite-host KVM gate', () => {
  it('Linux KVM 不可用时不加载原生模块，也不构造 CodeBox', async () => {
    kvm.linuxKvmUnavailableReason.mockReturnValue('kvm-blocked')
    const host = await loadHost()

    expect(host.isBoxliteAvailable()).toBe(false)
    expect(host.getBoxliteError()).toContain('kvm-blocked')
    expect(native.loads).toBe(0)
    expect(native.constructed).toBe(0)

    const result = await host.runPython('print(1)')
    expect(result.ok).toBe(false)
    if (!result.ok) expect(result.error).toContain('kvm-blocked')
    expect(native.loads).toBe(0)
    expect(native.constructed).toBe(0)
  })

  it('检查通过时仍加载绑定并构造 CodeBox', async () => {
    const host = await loadHost()

    expect(host.isBoxliteAvailable()).toBe(true)
    expect(host.getBoxliteError()).toBeNull()
    expect(native.loads).toBe(1)
    expect(native.constructed).toBe(0)

    const result = await host.runPython('print(1)')
    expect(result).toEqual({ ok: true, output: 'ok' })
    expect(native.constructed).toBe(1)
  })
})
