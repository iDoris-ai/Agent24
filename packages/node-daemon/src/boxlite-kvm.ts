// Shared Linux KVM gate for BoxLite.
// The native binding abort()s the process when /dev/kvm is missing or not
// read-write, and that abort escapes try/catch. Check before the native
// module — and therefore before JsBoxlite / SimpleBox / CodeBox — is loaded.
// macOS uses Hypervisor.framework and is not gated here.

import { accessSync, constants } from 'node:fs'

export const LINUX_KVM_DEVICE = '/dev/kvm'

export interface BoxliteNativeModule {
  CodeBox?: new () => { run(code: string): Promise<string>; stop(): Promise<void> }
  SimpleBox?: new (opts: object) => unknown
}

/** Null when BoxLite may load. A string means fail closed before the native constructor. */
export function linuxKvmUnavailableReason(): string | null {
  if (process.platform !== 'linux') return null
  try {
    accessSync(LINUX_KVM_DEVICE, constants.R_OK | constants.W_OK)
    return null
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    return `Linux 上 BoxLite 需要可读写的 /dev/kvm，当前不可用。技术详情：${detail}`
  }
}

/** Load the native binding only after the Linux KVM check has passed. */
export function requireBoxliteNative(): BoxliteNativeModule {
  const blocked = linuxKvmUnavailableReason()
  if (blocked) throw new Error(blocked)
  // eslint-disable-next-line @typescript-eslint/no-require-imports, @typescript-eslint/no-var-requires
  return require('@boxlite-ai/boxlite') as BoxliteNativeModule
}
