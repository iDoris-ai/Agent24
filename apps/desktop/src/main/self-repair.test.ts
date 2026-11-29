import { describe, expect, it, vi } from 'vitest'
import { runSelfRepair } from './self-repair'

describe('runSelfRepair', () => {
  it('follows one cause to the next, and runs each fix once', async () => {
    const seen = ['a', 'b', 'a'] as const
    let i = 0
    const a = vi.fn(async () => {}), b = vi.fn(async () => { throw new Error('no') })
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    expect(await runSelfRepair<'a' | 'b'>({ diagnose: async () => seen[i++], fixes: { a, b } })).toEqual({ cause: 'a', tried: ['a', 'b'] })
    expect(a).toHaveBeenCalledTimes(1)
    expect(warn).toHaveBeenCalledTimes(1)
    warn.mockRestore()
  })
})
