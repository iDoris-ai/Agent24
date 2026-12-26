import { useCallback, useEffect, useRef, useState } from 'react'
import { Button, Select, TextField } from '../../ui'
import { Icon } from '../../components/Icon'
import { useLocale, useT, type Locale, type T } from '../../i18n'
import { sin90Write } from './api'
import { remindersShouldRefresh } from './refresh'
import {
  clock, defaultFormTime, isoWeekday, localDateTime, nextOccurrence, readReminders, scheduleOf, toLocalRfc3339,
  type ReminderRepeat, type Sin90Reminder,
} from './reminders'
import { sin90Messages } from './Sin90.i18n'

type Key = keyof typeof sin90Messages.en

const WEEKDAYS = ['weekday.1', 'weekday.2', 'weekday.3', 'weekday.4', 'weekday.5', 'weekday.6', 'weekday.7'] as const
const REPEATS = [
  ['none', 'rem.repeat.none'], ['daily', 'rem.repeat.daily'], ['weekly', 'rem.repeat.weekly'], ['monthly', 'rem.repeat.monthly'],
] as const

interface Draft {
  title: string
  note: string
  date: string
  time: string
  repeat: ReminderRepeat
}

function dayText(t: T<Key>, locale: Locale, when: Date, now: Date): string {
  const monthName = new Intl.DateTimeFormat(locale === 'zh' ? 'zh-CN' : locale, { month: 'short' }).format(when)
  const vars = { year: when.getFullYear(), month: when.getMonth() + 1, day: when.getDate(), monthName }
  return t(when.getFullYear() === now.getFullYear() ? 'rem.date' : 'rem.dateYear', vars)
}

function whenText(t: T<Key>, locale: Locale, reminder: Sin90Reminder, now: Date): string {
  const schedule = scheduleOf(reminder.repeat, new Date(reminder.at))
  if (schedule.repeat === 'daily') return t('rem.when.daily', { time: schedule.time })
  if (schedule.repeat === 'weekly') return t('rem.when.weekly', { weekday: t(WEEKDAYS[schedule.weekday - 1]), time: schedule.time })
  if (schedule.repeat === 'monthly') return t('rem.when.monthly', { day: schedule.day, time: schedule.time })
  return t('rem.when.once', { date: dayText(t, locale, schedule.at, now), time: clock(schedule.at) })
}

function nextText(t: T<Key>, locale: Locale, reminder: Sin90Reminder, now: Date): string | null {
  const next = nextOccurrence(reminder.repeat, new Date(reminder.at), now)
  if (!next) return null
  return t('rem.next', { date: dayText(t, locale, next, now), weekday: t(WEEKDAYS[isoWeekday(next) - 1]), time: clock(next) })
}

/** 「今天」里的提醒，一行长条，多条时轮流显示。到点的通知和响铃由后台负责，这里只管列出、新建、取消和删除。 */
export function RemindersCard({ enabled, onError, now = () => new Date(), rotateMs = 4000 }: {
  /** The page's own switch for writes (human key readable, no other write running). */
  enabled: boolean
  onError: (err: unknown) => void
  now?: () => Date
  /** How long one reminder stays on the strip before the next one. */
  rotateMs?: number
}) {
  const t = useT(sin90Messages)
  const locale = useLocale()
  const [rows, setRows] = useState<Sin90Reminder[]>([])
  const [state, setState] = useState<'loading' | 'ready' | 'unsupported' | 'failed'>('loading')
  const [draft, setDraft] = useState<Draft | null>(null)
  const [past, setPast] = useState(false)
  const [busy, setBusy] = useState(false)
  const seq = useRef(0)

  const load = useCallback(() => {
    const token = ++seq.current
    void (async () => {
      try {
        const res = await window.agent24.backendProxy({ method: 'GET', path: '/api/v1/sin90/reminders' })
        if (token !== seq.current) return
        if (res.ok) {
          setRows(readReminders(res.data))
          setState('ready')
        } else {
          // A Sin90 from before reminders has no such route.
          setState(res.status === 404 ? 'unsupported' : 'failed')
        }
      } catch {
        if (token === seq.current) setState('failed')
      }
    })()
  }, [])

  useEffect(() => {
    load()
    return () => { seq.current += 1 }
  }, [load])
  useEffect(() => {
    const listen = window.agent24.onSin90Event
    if (!listen) return
    return listen((event) => { if (remindersShouldRefresh(event.kind)) load() })
  }, [load])

  const canWrite = enabled && !busy && state !== 'unsupported'
  const write = (body: Record<string, unknown>, done?: () => void): void => {
    if (!canWrite) return
    setBusy(true)
    void sin90Write(body)
      .then(() => { done?.(); load() })
      .catch(onError)
      .finally(() => setBusy(false))
  }

  const toggleForm = (): void => {
    setPast(false)
    setDraft((open) => open ? null : { title: '', note: '', repeat: 'none', ...defaultFormTime(now()) })
  }
  const edit = (patch: Partial<Draft>): void => {
    setPast(false)
    setDraft((current) => current ? { ...current, ...patch } : current)
  }
  const title = draft?.title.trim() ?? ''
  const when = draft ? localDateTime(draft.date, draft.time) : null
  const save = (): void => {
    if (!draft || !title || !when) return
    const at = toLocalRfc3339(draft.date, draft.time)
    if (!at) return
    if (draft.repeat === 'none' && when.getTime() <= now().getTime()) {
      setPast(true)
      return
    }
    const note = draft.note.trim()
    write({
      op: 'createReminder', title, ...(note ? { note } : {}), repeat: draft.repeat, at,
      tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
    }, () => setDraft(null))
  }

  // 长条一次只显示一条，隔几秒换下一条；鼠标停在上面、菜单或表单开着时不换，免得点到别的条目。
  const [index, setIndex] = useState(0)
  const [held, setHeld] = useState(false)
  const [menuOpen, setMenuOpen] = useState(false)
  const paused = held || menuOpen || draft !== null
  useEffect(() => {
    if (paused || rows.length < 2) return
    const timer = setInterval(() => setIndex((i) => i + 1), rotateMs)
    return () => clearInterval(timer)
  }, [paused, rows.length, rotateMs])

  const current = now()
  const position = rows.length > 0 ? index % rows.length : 0
  const reminder = state !== 'unsupported' ? rows[position] : undefined
  const next = reminder ? nextText(t, locale, reminder, current) : null
  // 换了一条（轮到下一条，或这一条被取消、删除）时，上一条的菜单已经不在了。
  const shownId = reminder?.id
  useEffect(() => { setMenuOpen(false) }, [shownId])
  return (
    <section className="ui-card sin90-reminders" onMouseEnter={() => setHeld(true)} onMouseLeave={() => setHeld(false)}>
      <div className="sin90-reminder-strip">
        <h2 className="sin90-reminder-heading"><Icon name="clock" />{t('rem.title')}</h2>
        {state === 'unsupported' && <p className="sin90-muted sin90-reminder-line">{t('rem.unsupported')}</p>}
        {state === 'failed' && <p className="sin90-muted sin90-reminder-line">{t('rem.loadFailed')}</p>}
        {state === 'ready' && rows.length === 0 && <p className="sin90-muted sin90-reminder-line">{t('rem.empty')}</p>}
        {state === 'loading' && <span className="sin90-reminder-line" />}
        {reminder && (
          <ul className="sin90-reminder-ticker">
            <li key={reminder.id} aria-label={reminder.title} className="sin90-reminder-tick">
              <span className="sin90-reminder-when">{whenText(t, locale, reminder, current)}</span>
              <strong className="sin90-row-title">{reminder.title}</strong>
              {reminder.note && <small className="sin90-row-desc">{reminder.note}</small>}
              {next && <small className="sin90-row-desc sin90-reminder-next">{next}</small>}
              {rows.length > 1 && <small className="sin90-reminder-count">{position + 1}/{rows.length}</small>}
              <details className="sin90-menu" onToggle={(event) => setMenuOpen(event.currentTarget.open)}>
                <summary aria-label={t('rem.actions')} title={t('rem.actions')}><Icon name="more" /></summary>
                <div>
                  <button type="button" disabled={!canWrite} onClick={() => write({ op: 'cancelReminder', id: reminder.id })}>{t('rem.cancel')}</button>
                  <button type="button" disabled={!canWrite} onClick={() => write({ op: 'deleteReminder', id: reminder.id })}>{t('rem.delete')}</button>
                </div>
              </details>
            </li>
          </ul>
        )}
        <Button type="button" size="sm" variant="ghost" className="sin90-reminder-add" disabled={!canWrite} aria-expanded={draft !== null} aria-label={t('rem.new')} title={t('rem.new')} onClick={toggleForm}><Icon name="plus" /></Button>
      </div>
      {draft && (
        <form className="sin90-form-box sin90-form-stack" onSubmit={(event) => { event.preventDefault(); save() }}>
          <TextField id="sin90-reminder-title" label={t('rem.field.title')} value={draft.title} maxLength={200} required autoFocus onChange={(event) => edit({ title: event.target.value })} />
          <TextField id="sin90-reminder-note" label={t('rem.field.note')} value={draft.note} maxLength={2000} onChange={(event) => edit({ note: event.target.value })} />
          <div className="sin90-form-row">
            <TextField id="sin90-reminder-date" type="date" label={t('rem.field.date')} value={draft.date} required onChange={(event) => edit({ date: event.target.value })} />
            <TextField id="sin90-reminder-time" type="time" label={t('rem.field.time')} value={draft.time} required error={past ? t('rem.past') : undefined} onChange={(event) => edit({ time: event.target.value })} />
            <Select id="sin90-reminder-repeat" label={t('rem.field.repeat')} value={draft.repeat} onChange={(event) => edit({ repeat: event.target.value as ReminderRepeat })}>
              {REPEATS.map(([value, key]) => <option key={value} value={value}>{t(key)}</option>)}
            </Select>
          </div>
          <div className="sin90-actions">
            <Button type="submit" size="sm" disabled={!canWrite || !title || !when}>{t('save')}</Button>
            <Button type="button" size="sm" variant="ghost" onClick={toggleForm}>{t('cancel')}</Button>
          </div>
        </form>
      )}
    </section>
  )
}
