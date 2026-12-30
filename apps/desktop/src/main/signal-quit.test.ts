import { afterEach, describe, expect, it, vi } from 'vitest'
import { createCreativeShutdown } from './creative-quit'
import { createSignalQuit, SIGNAL_QUIT_BUDGET_MS } from './signal-quit'

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })

function fakeSignals() {
  const listeners = new Map<string, Set<() => void>>()
  return {
    on(signal: string, listener: () => void) {
      const set = listeners.get(signal) ?? new Set<() => void>()
      set.add(listener)
      listeners.set(signal, set)
    },
    off(signal: string, listener: () => void) {
      listeners.get(signal)?.delete(listener)
    },
    emit(signal: 'SIGTERM' | 'SIGINT') {
      for (const listener of listeners.get(signal) ?? []) listener()
    },
  }
}

function harness(overrides: { serviceMode?: () => boolean; stopHosted?: () => Promise<void> } = {}) {
  const proc = fakeSignals()
  const deps = {
    markQuitting: vi.fn(),
    prepare: vi.fn(),
    stopHosted: overrides.stopHosted ?? vi.fn(async () => {}),
    stopOwnedDaemon: vi.fn(),
    serviceMode: overrides.serviceMode ?? (() => false),
    releaseResources: vi.fn(),
    quit: vi.fn(),
    exit: vi.fn(),
  }
  const signal = createSignalQuit(deps)
  const uninstall = signal.install(proc)
  const shutdown = createCreativeShutdown(
    { prepare: vi.fn(), stop: vi.fn(async () => {}), cleanup: vi.fn(), quit: vi.fn() },
    { bypass: () => signal.exiting() },
  )
  return { proc, deps, signal, shutdown, uninstall }
}

describe('signal quit', () => {
  it('keeps a 5 second cap', () => {
    expect(SIGNAL_QUIT_BUDGET_MS).toBe(5_000)
  })

  it.each(['SIGTERM', 'SIGINT'] as const)('after %s, before-quit and will-quit do not preventDefault', (name) => {
    const { proc, shutdown, uninstall } = harness()
    const before = { preventDefault: vi.fn() }
    shutdown.beforeQuit(before)
    expect(before.preventDefault).toHaveBeenCalledOnce()

    proc.emit(name)
    const event = { preventDefault: vi.fn() }
    shutdown.beforeQuit(event)
    shutdown.willQuit(event)
    expect(event.preventDefault).not.toHaveBeenCalled()
    uninstall()
  })

  it('calls app.exit when hosted teardown does not finish within the budget', async () => {
    vi.useFakeTimers()
    const { proc, deps, uninstall } = harness({ stopHosted: () => new Promise<void>(() => {}) })
    proc.emit('SIGTERM')
    expect(deps.quit).toHaveBeenCalledOnce()
    expect(deps.exit).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(SIGNAL_QUIT_BUDGET_MS - 1)
    expect(deps.exit).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(deps.exit).toHaveBeenCalledOnce()
    expect(deps.exit).toHaveBeenCalledWith(0)
    expect(deps.releaseResources).toHaveBeenCalledOnce()
    uninstall()
  })

  it('does not stop the background daemon in service mode', async () => {
    vi.useFakeTimers()
    const { proc, deps, uninstall } = harness({ serviceMode: () => true, stopHosted: () => new Promise<void>(() => {}) })
    proc.emit('SIGTERM')
    expect(deps.stopOwnedDaemon).not.toHaveBeenCalled()
    expect(deps.markQuitting).toHaveBeenCalledOnce()
    await vi.advanceTimersByTimeAsync(SIGNAL_QUIT_BUDGET_MS)
    expect(deps.stopOwnedDaemon).not.toHaveBeenCalled()
    expect(deps.exit).toHaveBeenCalledWith(0)
    uninstall()
  })

  it('reaps only the daemon child this process spawned', () => {
    const { proc, deps, uninstall } = harness({ serviceMode: () => false })
    proc.emit('SIGTERM')
    expect(deps.stopOwnedDaemon).toHaveBeenCalledOnce()
    uninstall()
  })
})
