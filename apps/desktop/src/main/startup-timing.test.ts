import { describe, expect, it } from 'vitest'
import { createStartupTiming, runAfterWindowShown } from './startup-timing'

describe('startup timing', () => {
  it('records whenReady, ready-to-show and backend-ready from the clock it is given', () => {
    let clock = 10
    const timing = createStartupTiming(() => clock)
    timing.mark('whenReady')
    clock = 25
    timing.mark('ready-to-show')
    clock = 80
    timing.mark('backend-ready')
    expect(timing.marks()).toEqual([
      { name: 'whenReady', at: 10 },
      { name: 'ready-to-show', at: 25 },
      { name: 'backend-ready', at: 80 },
    ])
    expect(timing.elapsed('whenReady', 'ready-to-show')).toBe(15)
    expect(timing.elapsed('ready-to-show', 'backend-ready')).toBe(55)
    expect(timing.elapsed('whenReady', 'backend-ready')).toBe(70)
  })

  it('keeps the first time a mark is seen and does not invent a missing span', () => {
    const timing = createStartupTiming(() => 1)
    timing.mark('whenReady', 4)
    timing.mark('whenReady', 9)
    expect(timing.at('whenReady')).toBe(4)
    expect(timing.at('backend-ready')).toBeNull()
    expect(timing.elapsed('whenReady', 'backend-ready')).toBeNull()
    expect(timing.elapsed('ready-to-show', 'backend-ready')).toBeNull()
  })
})

describe('runAfterWindowShown', () => {
  it('shows the window before deferred work is even scheduled, and does not run that work on this turn', () => {
    const order: string[] = []
    const queued: Array<() => void> = []
    runAfterWindowShown(
      () => order.push('show'),
      () => order.push('work'),
      (fn) => { order.push('schedule'); queued.push(fn) },
    )
    expect(order).toEqual(['show', 'schedule'])
    expect(queued).toHaveLength(1)
    queued[0]?.()
    expect(order).toEqual(['show', 'schedule', 'work'])
  })
})
