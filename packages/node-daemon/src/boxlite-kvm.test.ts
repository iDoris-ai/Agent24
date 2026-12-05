import { afterEach, describe, expect, it, vi } from 'vitest'
import { constants } from 'node:fs'

const accessSync = vi.hoisted(() => vi.fn())

vi.mock('node:fs', async () => {
  const actual = await vi.importActual<typeof import('node:fs')>('node:fs')
  return { ...actual, accessSync }
})

import { LINUX_KVM_DEVICE, linuxKvmUnavailableReason, requireBoxliteNative } from './boxlite-kvm'

const originalPlatform = process.platform

function setPlatform(platform: NodeJS.Platform): void {
  Object.defineProperty(process, 'platform', { value: platform, configurable: true })
}

afterEach(() => {
  setPlatform(originalPlatform)
  accessSync.mockReset()
})

describe('linuxKvmUnavailableReason', () => {
  it('macOS 不查 /dev/kvm，BoxLite 仍可走 Hypervisor.framework', () => {
    setPlatform('darwin')
    accessSync.mockImplementation(() => {
      throw new Error('should not touch kvm on macOS')
    })

    expect(linuxKvmUnavailableReason()).toBeNull()
    expect(accessSync).not.toHaveBeenCalled()
  })

  it('Linux 在 /dev/kvm 可读写时放行', () => {
    setPlatform('linux')
    accessSync.mockImplementation(() => undefined)

    expect(linuxKvmUnavailableReason()).toBeNull()
    expect(accessSync).toHaveBeenCalledOnce()
    expect(accessSync).toHaveBeenCalledWith(LINUX_KVM_DEVICE, constants.R_OK | constants.W_OK)
  })

  it('Linux 无法读写 /dev/kvm 时失败关闭', () => {
    setPlatform('linux')
    accessSync.mockImplementation(() => {
      throw Object.assign(new Error('EACCES: permission denied'), { code: 'EACCES' })
    })

    const reason = linuxKvmUnavailableReason()
    expect(reason).toEqual(expect.stringContaining(LINUX_KVM_DEVICE))
    expect(reason).toEqual(expect.stringContaining('EACCES'))
    expect(accessSync).toHaveBeenCalledWith(LINUX_KVM_DEVICE, constants.R_OK | constants.W_OK)
  })

  it('Linux 上 /dev/kvm 不存在时同样失败关闭', () => {
    setPlatform('linux')
    accessSync.mockImplementation(() => {
      throw Object.assign(new Error('ENOENT: no such file'), { code: 'ENOENT' })
    })

    expect(linuxKvmUnavailableReason()).toEqual(expect.stringContaining('ENOENT'))
  })

  it('加载原生绑定前失败关闭，不进入 BoxLite 构造器', () => {
    setPlatform('linux')
    accessSync.mockImplementation(() => {
      throw new Error('EACCES: permission denied')
    })

    expect(() => requireBoxliteNative()).toThrow(LINUX_KVM_DEVICE)
    expect(accessSync).toHaveBeenCalledWith(LINUX_KVM_DEVICE, constants.R_OK | constants.W_OK)
  })
})
