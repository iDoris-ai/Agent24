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
      SimpleBox: class {
        constructor() {
          native.constructed += 1
          throw new Error('native-ctor-reached')
        }
      },
    }
  },
}))

async function loadService() {
  vi.resetModules()
  return import('./boxlite-service')
}

beforeEach(() => {
  kvm.linuxKvmUnavailableReason.mockReset()
  kvm.linuxKvmUnavailableReason.mockReturnValue(null)
  native.loads = 0
  native.constructed = 0
})

describe('boxlite-service KVM gate', () => {
  it('Linux KVM 不可用时启动服务失败关闭，且不构造 SimpleBox', async () => {
    kvm.linuxKvmUnavailableReason.mockReturnValue('kvm-blocked')
    const svc = await loadService()

    expect(svc.isServiceAvailable()).toBe(false)
    expect(native.loads).toBe(0)
    expect(native.constructed).toBe(0)

    const result = await svc.startService('example-service-box', {
      image: 'python:slim',
      port: 8000,
    })
    expect(result.ok).toBe(false)
    expect(result.error).toContain('kvm-blocked')
    expect(native.loads).toBe(0)
    expect(native.constructed).toBe(0)
  })

  it('检查通过时仍初始化原生绑定，并会进入 SimpleBox 构造器', async () => {
    const svc = await loadService()

    expect(svc.isServiceAvailable()).toBe(true)
    expect(native.loads).toBe(1)
    expect(native.constructed).toBe(0)

    const result = await svc.startService('example-service-box', {
      image: 'python:slim',
      port: 8000,
    })
    expect(result).toEqual({ ok: false, error: 'native-ctor-reached' })
    expect(native.constructed).toBe(1)
  })
})
