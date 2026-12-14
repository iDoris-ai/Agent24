import { describe, expect, it } from 'vitest'
import {
  defaultFormTime, localDateTime, nextOccurrence, offsetString, readReminders, scheduleOf, toLocalRfc3339,
} from './reminders'

// Local-time constructors on both sides, so these hold in any timezone.
const at = (y: number, m: number, d: number, hh = 0, mm = 0) => new Date(y, m - 1, d, hh, mm, 0, 0)

describe('reminder schedule', () => {
  it('describes the four repeat kinds', () => {
    const first = at(2026, 12, 15, 10, 0) // a Tuesday
    expect(scheduleOf('none', first)).toEqual({ repeat: 'none', at: first })
    expect(scheduleOf('daily', first)).toEqual({ repeat: 'daily', time: '10:00' })
    expect(scheduleOf('weekly', first)).toEqual({ repeat: 'weekly', weekday: 2, time: '10:00' })
    expect(scheduleOf('monthly', first)).toEqual({ repeat: 'monthly', day: 15, time: '10:00' })
    expect(scheduleOf('weekly', at(2026, 12, 20, 9, 5))).toEqual({ repeat: 'weekly', weekday: 7, time: '09:05' })
  })
})

describe('nextOccurrence', () => {
  const first = at(2026, 11, 15, 10, 0)

  it('has no next time for a one-off reminder', () => {
    expect(nextOccurrence('none', at(2026, 12, 20, 15, 30), at(2026, 12, 14, 9, 0))).toBeNull()
  })

  it('monthly on the 15th at 10:00: this month before the 15th, next month after it', () => {
    expect(nextOccurrence('monthly', first, at(2026, 12, 14, 9, 0))).toEqual(at(2026, 12, 15, 10, 0))
    expect(nextOccurrence('monthly', first, at(2026, 12, 15, 9, 59))).toEqual(at(2026, 12, 15, 10, 0))
    expect(nextOccurrence('monthly', first, at(2026, 12, 15, 10, 0))).toEqual(at(2027, 1, 15, 10, 0))
    expect(nextOccurrence('monthly', first, at(2026, 12, 16, 8, 0))).toEqual(at(2027, 1, 15, 10, 0))
  })

  it('monthly on the 31st skips months that have no 31st', () => {
    expect(nextOccurrence('monthly', at(2026, 1, 31, 8, 0), at(2026, 2, 1, 0, 0))).toEqual(at(2026, 3, 31, 8, 0))
  })

  it('weekly lands on the same weekday', () => {
    const tuesday = at(2026, 12, 1, 10, 0)
    expect(nextOccurrence('weekly', tuesday, at(2026, 12, 14, 9, 0))).toEqual(at(2026, 12, 15, 10, 0))
    expect(nextOccurrence('weekly', tuesday, at(2026, 12, 15, 9, 0))).toEqual(at(2026, 12, 15, 10, 0))
    expect(nextOccurrence('weekly', tuesday, at(2026, 12, 15, 11, 0))).toEqual(at(2026, 12, 22, 10, 0))
  })

  it('daily moves to tomorrow once today’s time has passed', () => {
    const daily = at(2026, 12, 1, 8, 30)
    expect(nextOccurrence('daily', daily, at(2026, 12, 14, 7, 0))).toEqual(at(2026, 12, 14, 8, 30))
    expect(nextOccurrence('daily', daily, at(2026, 12, 14, 9, 0))).toEqual(at(2026, 12, 15, 8, 30))
    expect(nextOccurrence('daily', daily, at(2026, 12, 31, 9, 0))).toEqual(at(2027, 1, 1, 8, 30))
  })

  it('never comes before the first time', () => {
    const later = at(2027, 3, 5, 10, 0)
    expect(nextOccurrence('daily', later, at(2026, 12, 14, 9, 0))).toEqual(later)
  })
})

describe('local date and time to the at field', () => {
  it('formats the offset', () => {
    expect(offsetString(-420)).toBe('+07:00')
    expect(offsetString(0)).toBe('+00:00')
    expect(offsetString(300)).toBe('-05:00')
    expect(offsetString(-330)).toBe('+05:30')
    expect(offsetString(210)).toBe('-03:30')
  })

  it('keeps the wall time and names the same instant', () => {
    const out = toLocalRfc3339('2026-12-15', '10:00')
    expect(out).toMatch(/^2026-12-15T10:00:00[+-]\d{2}:\d{2}$/)
    expect(new Date(out!).getTime()).toBe(at(2026, 12, 15, 10, 0).getTime())
    expect(out!.slice(19)).toBe(offsetString(at(2026, 12, 15, 10, 0).getTimezoneOffset()))
  })

  it('refuses what is not a real date or time', () => {
    expect(toLocalRfc3339('2026-02-31', '10:00')).toBeNull()
    expect(toLocalRfc3339('2026-12-15', '25:00')).toBeNull()
    expect(toLocalRfc3339('', '10:00')).toBeNull()
    expect(localDateTime('2026-12-15', '')).toBeNull()
  })

  it('defaults a new reminder to the next whole hour', () => {
    expect(defaultFormTime(at(2026, 12, 14, 9, 20))).toEqual({ date: '2026-12-14', time: '10:00' })
    expect(defaultFormTime(at(2026, 12, 14, 9, 0))).toEqual({ date: '2026-12-14', time: '10:00' })
    expect(defaultFormTime(at(2026, 12, 31, 23, 40))).toEqual({ date: '2027-01-01', time: '00:00' })
  })
})

describe('readReminders', () => {
  it('reads the list and drops rows it cannot show', () => {
    const rows = readReminders({ reminders: [
      { id: 'r1', title: '交电费', note: '', task_id: null, repeat: 'none', at: '2026-12-20T15:30:00+07:00', tz: 'Asia/Bangkok', status: 'active' },
      { id: 'r2', title: '坏的', repeat: 'hourly', at: '2026-12-20T15:30:00+07:00' },
      { id: 'r3', title: '坏的', repeat: 'daily', at: 'soon' },
      'nope',
    ] })
    expect(rows).toEqual([
      { id: 'r1', title: '交电费', note: null, repeat: 'none', at: '2026-12-20T15:30:00+07:00', tz: 'Asia/Bangkok', status: 'active' },
    ])
    expect(readReminders({})).toEqual([])
    expect(readReminders(null)).toEqual([])
  })
})
