import fs from 'node:fs'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createDaemonRetry, createFirstFrameWait, FIRST_FRAME_BOUND_MS, type FirstFrameReason } from './first-frame-boot'

// UI-08: the first window is created after the IPC the shell calls, and the
// bundled-module gate still holds the daemon. That gate's synchronous install
// runs only after the first frame releases, on a later turn.
describe('desktop first-frame boot order', () => {
  const main = fs.readFileSync(path.join(__dirname, 'main.ts'), 'utf8')
  const ready = main.slice(main.indexOf('app.whenReady().then'))
  const windowFn = main.slice(main.indexOf('function createMainWindow'), main.indexOf('function showOrCreateWindow'))

  it('registers the bridge before loading a window and waits for its first frame before starting hosts', () => {
    const bridge = ready.indexOf('registerIpcHandlers(')
    const show = ready.indexOf('mainWin = createMainWindow()')
    const painted = ready.indexOf('await firstFrame.released')
    const retry = ready.indexOf('retryDaemon: () => daemonRetry.retry()')
    const gate = ready.indexOf('backendManager.holdStartUntil(')
    const install = ready.indexOf('daemonRetry.install()')
    const start = ready.indexOf('void backendManager.start()')
    expect(bridge).toBeGreaterThan(-1)
    expect(retry).toBeGreaterThan(bridge)
    expect(retry).toBeLessThan(painted)
    expect(show).toBeGreaterThan(bridge)
    expect(painted).toBeGreaterThan(show)
    expect(windowFn.indexOf('const frame = firstFrameWait')).toBeGreaterThan(-1)
    expect(windowFn.indexOf('frame.bind(')).toBeGreaterThan(-1)
    expect(windowFn.indexOf('paint.shown()')).toBeGreaterThan(-1)
    expect(windowFn.indexOf('paint.failed()')).toBeGreaterThan(-1)
    expect(install).toBeGreaterThan(gate)
    expect(install).toBeLessThan(start)
    for (const host of ['new OpenDesignComponentInstaller', 'ensureBundledOsModules(', 'backendManager.start()', 'new KnowledgeLoginStore']) {
      expect(ready.indexOf(host)).toBeGreaterThan(painted)
    }
  })
})

describe('first-frame wait', () => {
  afterEach(() => { vi.useRealTimers() })

  it('releases when ready-to-show never fires', async () => {
    vi.useFakeTimers()
    const show = vi.fn()
    const wait = createFirstFrameWait()
    wait.bind(show)
    let reason: FirstFrameReason | undefined
    void wait.released.then((next) => { reason = next })
    await vi.advanceTimersByTimeAsync(FIRST_FRAME_BOUND_MS - 1)
    expect(reason).toBeUndefined()
    expect(show).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(reason).toBe('timeout')
    expect(show).toHaveBeenCalledTimes(1)
  })

  it('a normal first frame cancels the timeout and continues on the next turn', async () => {
    vi.useFakeTimers()
    const order: string[] = []
    const wait = createFirstFrameWait()
    const paint = wait.bind(() => order.push('show'))
    const continued = wait.released.then((reason) => order.push(reason))
    paint.shown()
    expect(order).toEqual(['show'])
    await Promise.resolve()
    expect(order).toEqual(['show'])
    await vi.advanceTimersByTimeAsync(0)
    await continued
    expect(order).toEqual(['show', 'shown'])
    await vi.advanceTimersByTimeAsync(FIRST_FRAME_BOUND_MS)
    expect(order).toEqual(['show', 'shown'])
  })

  it('a repeated trigger releases startup once', async () => {
    vi.useFakeTimers()
    const show = vi.fn()
    const wait = createFirstFrameWait()
    const paint = wait.bind(show)
    const reasons: FirstFrameReason[] = []
    void wait.released.then((reason) => reasons.push(reason))
    paint.shown()
    paint.shown()
    paint.failed()
    expect(show).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(0)
    await vi.advanceTimersByTimeAsync(FIRST_FRAME_BOUND_MS)
    expect(reasons).toEqual(['shown'])
    expect(show).toHaveBeenCalledTimes(1)
  })

  it('a load failure releases startup and cancels the timeout', async () => {
    vi.useFakeTimers()
    const show = vi.fn()
    const wait = createFirstFrameWait()
    const paint = wait.bind(show)
    paint.failed()
    await expect(wait.released).resolves.toBe('failed')
    expect(show).toHaveBeenCalledTimes(1)
    paint.failed()
    paint.shown()
    await vi.advanceTimersByTimeAsync(FIRST_FRAME_BOUND_MS)
    expect(show).toHaveBeenCalledTimes(1)
  })

  it('retry before the gate is installed does not start the daemon', () => {
    vi.useFakeTimers()
    const restart = vi.fn()
    const refreshTray = vi.fn()
    const daemonRetry = createDaemonRetry({ restart, refreshTray })
    daemonRetry.retry()
    expect(restart).not.toHaveBeenCalled()
    expect(refreshTray).not.toHaveBeenCalled()
    daemonRetry.install()
    daemonRetry.retry()
    expect(restart).toHaveBeenCalledTimes(1)
    expect(refreshTray).toHaveBeenCalledTimes(1)
  })
})
