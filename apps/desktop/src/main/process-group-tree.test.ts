import { describe, expect, it, vi } from 'vitest'

import { PosixProcessGroupTree, type KillFn } from './process-group-tree'

const errno = (code: string) => Object.assign(new Error(code), { code })

describe('PosixProcessGroupTree', () => {
  function tree(kill: KillFn) { return new PosixProcessGroupTree(4321, kill) }

  it('sends the graceful signal to the launcher pid only, never to the group', async () => {
    const kill = vi.fn()
    await tree(kill).signal(false)
    expect(kill.mock.calls).toEqual([[-4321, 0], [4321, 'SIGTERM']])
  })

  it('sends the forced signal to the negative pgid', async () => {
    const kill = vi.fn()
    await tree(kill).signal(true)
    expect(kill).toHaveBeenLastCalledWith(-4321, 'SIGKILL')
    expect(kill).not.toHaveBeenCalledWith(4321, 'SIGKILL')
  })

  it('treats ESRCH as an empty group', async () => {
    const t = tree(() => { throw errno('ESRCH') })
    await expect(t.isEmpty()).resolves.toBe(true)
  })

  it('treats a live group as non-empty and EPERM as non-empty', async () => {
    await expect(tree(() => true).isEmpty()).resolves.toBe(false)
    await expect(tree(() => { throw errno('EPERM') }).isEmpty()).resolves.toBe(false)
  })

  it('surfaces unexpected errors instead of calling the group empty', async () => {
    await expect(tree(() => { throw errno('EINVAL') }).isEmpty()).rejects.toThrow('EINVAL')
    await expect(tree((_pid, signal) => { if (signal === 'SIGTERM') throw errno('EPERM'); return true }).signal(false)).rejects.toThrow('EPERM')
  })

  it('ignores ESRCH from the graceful and forced signals themselves', async () => {
    await expect(tree(() => { throw errno('ESRCH') }).signal(false)).resolves.toBeUndefined()
    const kill = vi.fn((_pid: number, signal: NodeJS.Signals | 0) => { if (signal === 'SIGKILL') throw errno('ESRCH'); return true })
    await expect(tree(kill).signal(true)).resolves.toBeUndefined()
  })

  it('retires permanently after SIGKILL ESRCH even when the pgid is reused', async () => {
    const kill = vi.fn((_pid: number, signal: NodeJS.Signals | 0) => {
      if (signal === 'SIGKILL') throw errno('ESRCH')
      return true
    })
    const t = tree(kill)
    await t.signal(true)
    expect(kill).toHaveBeenLastCalledWith(-4321, 'SIGKILL')
    kill.mockImplementation(() => true)
    kill.mockClear()
    await t.signal(true)
    await t.signal(false)
    await expect(t.isEmpty()).resolves.toBe(true)
    expect(kill).not.toHaveBeenCalled()
  })

  it('never SIGKILLs a group that is already gone', async () => {
    const kill = vi.fn((): boolean => { throw errno('ESRCH') })
    await tree(kill).signal(true)
    expect(kill.mock.calls.map((call) => call.slice(1))).toEqual([[0]])
  })

  it('retires after observing an empty group: no further signal of any kind is sent (pgid reuse)', async () => {
    const kill = vi.fn((): boolean => { throw errno('ESRCH') })
    const t = tree(kill)
    await expect(t.isEmpty()).resolves.toBe(true)
    kill.mockClear()
    await t.signal(true)
    await t.signal(false)
    await expect(t.isEmpty()).resolves.toBe(true)
    expect(kill).not.toHaveBeenCalled()
  })

  it('stays live while the group exists, so a later force still reaches it', async () => {
    const kill = vi.fn(() => true)
    const t = tree(kill)
    await expect(t.isEmpty()).resolves.toBe(false)
    await t.signal(true)
    expect(kill).toHaveBeenLastCalledWith(-4321, 'SIGKILL')
  })

  it('refuses pids that could address everything (0, 1, negative)', () => {
    for (const pid of [0, 1, -5, 1.5]) expect(() => new PosixProcessGroupTree(pid, vi.fn())).toThrow()
  })
})
