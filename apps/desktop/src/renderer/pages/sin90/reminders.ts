// Reminder rows and their time arithmetic. Everything here is local time: the
// card shows the user's own clock, and the server repeats in the `tz` we send.

export type ReminderRepeat = 'none' | 'daily' | 'weekly' | 'monthly'

export interface Sin90Reminder {
  id: string
  title: string
  note: string | null
  repeat: ReminderRepeat
  at: string
  tz: string | null
  status: string
}

const REPEATS = new Set<string>(['none', 'daily', 'weekly', 'monthly'])

function parseReminder(value: unknown): Sin90Reminder | null {
  if (typeof value !== 'object' || value === null) return null
  const row = value as Record<string, unknown>
  const { id, title, repeat, at } = row
  if (typeof id !== 'string' || typeof title !== 'string' || typeof at !== 'string') return null
  if (typeof repeat !== 'string' || !REPEATS.has(repeat) || Number.isNaN(Date.parse(at))) return null
  return {
    id, title, at,
    repeat: repeat as ReminderRepeat,
    note: typeof row['note'] === 'string' && row['note'].trim() ? row['note'] : null,
    tz: typeof row['tz'] === 'string' ? row['tz'] : null,
    status: typeof row['status'] === 'string' ? row['status'] : 'active',
  }
}

/** `{"reminders":[...]}`. Rows this page cannot show are dropped, not fatal. */
export function readReminders(data: unknown): Sin90Reminder[] {
  const rows = (data as { reminders?: unknown } | null)?.reminders
  if (!Array.isArray(rows)) return []
  return rows.map(parseReminder).filter((row): row is Sin90Reminder => row !== null)
}

function pad(value: number): string {
  return String(value).padStart(2, '0')
}

/** `getTimezoneOffset()` minutes (UTC − local) → `+07:00`. */
export function offsetString(timezoneOffsetMinutes: number): string {
  const east = -timezoneOffsetMinutes
  const abs = Math.abs(east)
  return `${east < 0 ? '-' : '+'}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`
}

/** `2026-12-15` + `10:00` on this machine's clock, or null when either is not a real date/time. */
export function localDateTime(date: string, time: string): Date | null {
  const d = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date)
  const t = /^(\d{2}):(\d{2})$/.exec(time)
  if (!d || !t) return null
  const [year, month, day, hour, minute] = [d[1], d[2], d[3], t[1], t[2]].map(Number)
  const out = new Date(year, month - 1, day, hour, minute, 0, 0)
  // `new Date` rolls 02-31 into March and 25:00 into tomorrow; that is not what was typed.
  if (out.getFullYear() !== year || out.getMonth() !== month - 1 || out.getDate() !== day) return null
  if (out.getHours() !== hour || out.getMinutes() !== minute) return null
  return out
}

/** The `at` field: local wall time with this machine's offset at that moment. */
export function toLocalRfc3339(date: string, time: string): string | null {
  const when = localDateTime(date, time)
  if (!when) return null
  return `${date}T${time}:00${offsetString(when.getTimezoneOffset())}`
}

export function dateInput(when: Date): string {
  return `${when.getFullYear()}-${pad(when.getMonth() + 1)}-${pad(when.getDate())}`
}

export function clock(when: Date): string {
  return `${pad(when.getHours())}:${pad(when.getMinutes())}`
}

/** New-reminder defaults: the next whole hour (which is tomorrow 00:00 after 23:00). */
export function defaultFormTime(now: Date): { date: string; time: string } {
  const next = new Date(now.getFullYear(), now.getMonth(), now.getDate(), now.getHours() + 1, 0, 0, 0)
  return { date: dateInput(next), time: clock(next) }
}

/** Monday = 1 … Sunday = 7, matching the page's `weekday.N` labels. */
export function isoWeekday(when: Date): number {
  return when.getDay() === 0 ? 7 : when.getDay()
}

export type ReminderSchedule =
  | { repeat: 'none'; at: Date }
  | { repeat: 'daily'; time: string }
  | { repeat: 'weekly'; weekday: number; time: string }
  | { repeat: 'monthly'; day: number; time: string }

export function scheduleOf(repeat: ReminderRepeat, at: Date): ReminderSchedule {
  const time = clock(at)
  if (repeat === 'daily') return { repeat, time }
  if (repeat === 'weekly') return { repeat, weekday: isoWeekday(at), time }
  if (repeat === 'monthly') return { repeat, day: at.getDate(), time }
  return { repeat: 'none', at }
}

/** Next time a repeating reminder is due, strictly after `now` and never before its first time.
 *  A month without that day (the 31st in June) is skipped. One-off reminders have no "next". */
export function nextOccurrence(repeat: ReminderRepeat, at: Date, now: Date): Date | null {
  if (repeat === 'none') return null
  if (at.getTime() > now.getTime()) return at
  const hour = at.getHours()
  const minute = at.getMinutes()
  const on = (year: number, month: number, day: number): Date => new Date(year, month, day, hour, minute, 0, 0)
  const y = now.getFullYear()
  const m = now.getMonth()
  const d = now.getDate()
  if (repeat === 'daily') {
    const today = on(y, m, d)
    return today.getTime() > now.getTime() ? today : on(y, m, d + 1)
  }
  if (repeat === 'weekly') {
    const ahead = (at.getDay() - now.getDay() + 7) % 7
    const candidate = on(y, m, d + ahead)
    return candidate.getTime() > now.getTime() ? candidate : on(y, m, d + ahead + 7)
  }
  const day = at.getDate()
  for (let step = 0; step < 48; step += 1) {
    const candidate = on(y, m + step, day)
    if (candidate.getDate() === day && candidate.getTime() > now.getTime()) return candidate
  }
  return null
}
