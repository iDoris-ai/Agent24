import { useEffect, useState } from 'react'
import { Button, Select, TextArea } from '../../ui'
import { Icon } from '../../components/Icon'
import { formatDateTime, useLocale, useT } from '../../i18n'
import { fetchCompletionMaterial, fetchPriority, taskCatalogFor } from './api'
import { isoWeekUTC, type Sin90Task, type Sin90Today } from './model'
import { ALL_TASKS_PAGE_SIZE, countTasksById, createdDateRange, isQuadrant, pageCount, quadrants, tasksByCreatedDesc, type CompletionEvidence, type Priority, type Quadrant } from './loop-model'
import { sin90Messages } from './Sin90.i18n'

type Write = (body: Record<string, unknown>) => void

function useWeeklyCompletions(revision: Sin90Today | null) {
  const [rows, setRows] = useState<CompletionEvidence[] | null>(null)
  useEffect(() => {
    let live = true
    void fetchCompletionMaterial(isoWeekUTC(new Date())).catch(() => null).then((value) => { if (live) setRows(value) })
    return () => { live = false }
  }, [revision])
  return rows
}

export function PriorityBoard({ today, enabled, write, complete }: {
  today: Sin90Today; enabled: boolean; write: Write; complete: (task: Sin90Task) => void
}) {
  const t = useT(sin90Messages)
  const [tasks, setTasks] = useState<Sin90Task[]>([])
  const [priorities, setPriorities] = useState<Map<string, Priority | null>>(new Map())
  const [loading, setLoading] = useState(true)
  const completions = useWeeklyCompletions(today)
  useEffect(() => {
    let live = true
    setLoading(true)
    void (async () => {
      const all = await taskCatalogFor(today)
      const rows = [...new Map([...(all ?? []), ...today.must_do, ...today.inbox, ...today.carry_over_candidates].map((task) => [task.id, task])).values()]
        .filter((task) => !['done', 'dropped', 'carried_over'].includes(task.status))
      const records = await Promise.all(rows.map(async (task): Promise<[string, Priority | null]> => [task.id, await fetchPriority(task.id).catch(() => null)]))
      if (live) { setTasks(rows); setPriorities(new Map(records)); setLoading(false) }
    })()
    return () => { live = false }
  }, [today])
  const supported = [...priorities.values()].some((priority) => priority !== null)
  const quadrantOf = (task: Sin90Task): Quadrant | null => priorities.get(task.id)?.effective?.quadrant ?? null
  const tasksIn = (quadrant: Quadrant | null) => tasks.filter((task) => quadrantOf(task) === quadrant)
  const shown = (count: number | null) => count === null ? '—' : String(count)
  const counts = [
    ...quadrants.map((quadrant) => ({ label: t(`q.${quadrant}`), count: loading ? null : tasksIn(quadrant).length })),
    { label: t('unevaluated'), count: loading ? null : tasksIn(null).length },
    { label: t('completedTaskCount'), count: completions === null ? null : countTasksById(completions) },
  ]
  return <section aria-label={t('priorityBoard')} className="sin90-stack">
    <header className="sin90-priority-heading">
      <h2>{t('priorityBoard')}</h2>
      <ul className="sin90-priority-counts" aria-label={t('priorityBoard')}>
        {counts.map((item) => <li key={item.label}><span>{item.label}</span><strong>{shown(item.count)}</strong></li>)}
      </ul>
    </header>
    {loading ? <p role="status" className="sin90-loading">{t('loading')}</p> : <>
      {tasks.length > 0 && !supported && <p className="sin90-muted">{t('priorityUnavailable')}</p>}
      <div className="sin90-quadrants">{quadrants.map((quadrant) => {
        const rows = tasksIn(quadrant)
        const title = t(`q.${quadrant}`)
        return <section aria-label={title} className={`sin90-quadrant sin90-quadrant-${quadrant}`} key={quadrant}>
          <header className="sin90-quadrant-head"><i className="sin90-quadrant-mark" aria-hidden="true" /><h3>{title}</h3><p>{t(`qAction.${quadrant}`)}</p></header>
          <ul className="sin90-list">{rows.map((task) => {
            const priority = priorities.get(task.id) ?? null
            return <li key={task.id} aria-label={task.title} className="sin90-quadrant-task">
              <button type="button" className="sin90-check" aria-label={t('action.done')} title={t('action.done')} disabled={!enabled} onClick={() => complete(task)} />
              <strong className="sin90-task-title">{task.title}</strong>
              <span className="sin90-priority-source">{priority?.human_override ? t('priorityHuman') : t('prioritySystem')}</span>
            </li>
          })}</ul>{rows.length === 0 && <p className="sin90-empty">{t('none')}</p>}
        </section>
      })}</div>
    </>}
    <div className="sin90-cols2">
      <section aria-label={t('unevaluated')} className="ui-card sin90-priority-column">
        <h3 className="sin90-card-title">{t('unevaluated')}</h3>
        {loading ? <p role="status" className="sin90-loading">{t('loading')}</p> : <>
          <ul className="sin90-list">{tasksIn(null).map((task) => <UnevaluatedTask key={task.id} task={task} priority={priorities.get(task.id) ?? null} enabled={enabled} write={write} complete={complete} />)}</ul>
          {tasksIn(null).length === 0 && <p className="sin90-empty">{t('none')}</p>}
        </>}
      </section>
      <CompletedWeek rows={completions} />
    </div>
  </section>
}

function UnevaluatedTask({ task, priority, enabled, write, complete }: {
  task: Sin90Task; priority: Priority | null; enabled: boolean; write: Write; complete: (task: Sin90Task) => void
}) {
  const t = useT(sin90Messages)
  return <li aria-label={task.title} className="sin90-quadrant-task sin90-unevaluated-task">
    <button type="button" className="sin90-check" aria-label={t('action.done')} title={t('action.done')} disabled={!enabled} onClick={() => complete(task)} />
    <strong className="sin90-task-title">{task.title}</strong>
    <Select id={`priority-${task.id}`} className="sin90-unevaluated-pick" label={t('chooseQuadrant')} value="" disabled={!enabled || !priority} onChange={(event) => {
      const quadrant = event.target.value
      if (!isQuadrant(quadrant)) return
      write({ op: 'overridePriority', id: task.id, quadrant, rationale: '' })
    }}>
      <option value="">{t('chooseQuadrantPrompt')}</option>
      {quadrants.map((value) => <option key={value} value={value}>{t(`q.${value}`)}</option>)}
    </Select>
  </li>
}

function CompletedWeek({ rows }: { rows: CompletionEvidence[] | null }) {
  const t = useT(sin90Messages)
  return <section aria-label={t('completedThisWeek')} className="ui-card sin90-priority-column sin90-completed">
    <header className="sin90-completed-heading"><h3 className="sin90-card-title">{t('completedThisWeek')}</h3><small>{t('weekOnly')}</small></header>
    {rows === null ? <p className="sin90-muted">{t('completionUnavailable')}</p> : rows.length === 0 ? <p className="sin90-empty">{t('noCompletions')}</p> : <ul className="sin90-completed-scroll">{rows.slice().reverse().map((row) => <CompletedRecord key={`${row.task_id}-${row.completed_at}`} row={row} />)}</ul>}
  </section>
}

function CompletedRecord({ row }: { row: CompletionEvidence }) {
  const t = useT(sin90Messages)
  const [open, setOpen] = useState(false)
  const locale = useLocale()
  const when = new Date(row.completed_at)
  const shortTime = when.toLocaleString(locale, { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  return <li className="sin90-completed-item">
    <button type="button" className="sin90-completed-toggle" aria-expanded={open} title={row.title} onClick={() => setOpen((value) => !value)}>
      <Icon name="checkCircle" />
      <span className="sin90-completed-title">{row.title}</span>
      <time dateTime={row.completed_at}>{shortTime}</time>
      <Icon name={open ? 'chevronUp' : 'chevronDown'} size={14} />
    </button>
    {open && <div className="sin90-completed-detail">
      <p>{t('completionQuadrant')}：{row.quadrant ? t(`q.${row.quadrant}`) : t('unevaluated')}</p>
      <strong>{row.title}</strong>
      {row.note && <p>{row.note}</p>}
      <p>{t('completedAt', { time: when.toLocaleString(locale) })}</p>
    </div>}
  </li>
}

export function CompletionMaterial({ revision, enabled, write }: { revision: Sin90Today | null; enabled: boolean; write: Write }) {
  const t = useT(sin90Messages)
  const rows = useWeeklyCompletions(revision)
  return <section aria-label={t('completionMaterial')} className="ui-card sin90-material"><h2 className="sin90-card-title">{t('completionMaterial')}</h2>
    <p className="sin90-muted">{t('reviewProposalOnly')}</p>
    {rows === null ? <p className="sin90-muted">{t('completionUnavailable')}</p> : rows.length === 0 ? <p className="sin90-empty">{t('noCompletions')}</p> : rows.map((row) => <CompletionRow key={`${row.task_id}-${row.note}`} row={row} enabled={enabled} write={write} />)}
  </section>
}
function useTaskCatalog(today: Sin90Today) {
  const [state, setState] = useState<'loading' | 'missing' | 'ready'>('loading')
  const [tasks, setTasks] = useState<Sin90Task[]>([])
  useEffect(() => {
    let live = true
    setState('loading')
    void taskCatalogFor(today).then((rows) => {
      if (!live) return
      if (rows === null) { setTasks([]); setState('missing') }
      else { setTasks(rows); setState('ready') }
    })
    return () => { live = false }
  }, [today])
  return { state, tasks }
}

function archiveStatus(status: string) {
  switch (status) {
    case 'done': case 'dropped': case 'carried_over': return status
    default: return 'backlog'
  }
}

function formatCreatedDay(iso: string, locale: string): string {
  const time = Date.parse(iso)
  if (Number.isNaN(time)) return ''
  return new Intl.DateTimeFormat(locale, { year: 'numeric', month: 'numeric', day: 'numeric' }).format(time)
}

/** Full task list at the bottom of Today. Collapsed until the user opens it. */
export function TaskInbox({ today, onExport, enabled, savedPath }: { today: Sin90Today; onExport: () => void; enabled: boolean; savedPath: string | null }) {
  const t = useT(sin90Messages)
  const locale = useLocale()
  const { state, tasks } = useTaskCatalog(today)
  const [open, setOpen] = useState(false)
  const [page, setPage] = useState(1)
  useEffect(() => { setPage(1) }, [today])
  const sorted = tasksByCreatedDesc(tasks)
  const pages = pageCount(sorted.length)
  const current = Math.min(page, pages)
  const slice = sorted.slice((current - 1) * ALL_TASKS_PAGE_SIZE, current * ALL_TASKS_PAGE_SIZE)
  const totals = { backlog: 0, done: 0, dropped: 0, carried_over: 0 }
  for (const task of tasks) totals[archiveStatus(task.status)]++
  const statuses = ['backlog', 'done', 'dropped', 'carried_over'] as const
  const range = createdDateRange(sorted)
  const rangeText = range ? t('allTasksRange', { from: formatCreatedDay(range.from, locale), to: formatCreatedDay(range.to, locale) }) : t('allTasksNoRange')
  const count = state === 'ready' ? String(sorted.length) : '—'
  return <section aria-label={t('allTasks')} className="ui-card sin90-all-tasks">
    <div className="sin90-archive-header">
      <button type="button" className="sin90-all-tasks-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        <Icon name="doc" />
        <span className="sin90-all-tasks-title">{t('allTasksTitle', { count })}</span>
        {state === 'ready' && <span className="sin90-archive-counts">{statuses.filter(status => status === 'backlog' || status === 'done' || totals[status] > 0).map(status =>
          <span key={status} className={`ui-badge sin90-status-pill sin90-status-${status}`}>{t(`task.${status}`)} {totals[status]}</span>)}</span>}
        <span className="sin90-all-tasks-range">{state === 'missing' ? t('allTasksUnavailable') : t('allTasksScope', { range: rangeText })}</span>
        {!open && state === 'ready' && sorted.length > 0 && <small>{t('allTasksPage', { page: current, pages })}</small>}
        <span className="sin90-disclosure" aria-hidden="true"><Icon name={open ? 'chevronUp' : 'chevronDown'} /></span>
      </button>
      <Button type="button" size="sm" onClick={onExport} disabled={!enabled}><Icon name="download" />{t('fullBackup')}</Button>
    </div>
    {savedPath && <p role="status" className="sin90-export-result">{t('backupSaved', { path: savedPath })}</p>}
    {open && <div className="sin90-all-tasks-body">
      {state === 'loading' ? <p role="status" className="sin90-loading">{t('loading')}</p> : state === 'missing' ? <p className="sin90-muted">{t('allTasksUnavailable')}</p> : <>
        {sorted.length === 0 ? <p className="sin90-empty">{t('none')}</p> : <ul className="sin90-list sin90-all-tasks-list" aria-label={t('allTasks')}>
          {slice.map((task) => <li key={task.id} aria-label={task.title} className="sin90-all-tasks-row">
            <strong>{task.title}</strong>
            <span className={`ui-badge sin90-status-pill sin90-status-${archiveStatus(task.status)}`}>{t(`task.${archiveStatus(task.status)}`)}</span>
            <time dateTime={task.created_at ?? ''}>{task.created_at ? formatCreatedDay(task.created_at, locale) : t('allTasksNoRange')}</time>
          </li>)}
        </ul>}
        <div className="sin90-all-tasks-pager">
          <Button type="button" size="sm" variant="ghost" disabled={current <= 1} onClick={() => setPage(current - 1)}><Icon name="back" />{t('allTasksPrev')}</Button>
          <span className="sin90-meta">{t('allTasksPage', { page: current, pages })}</span>
          <Button type="button" size="sm" variant="ghost" disabled={current >= pages} onClick={() => setPage(current + 1)}>{t('allTasksNext')}<Icon name="chevronRight" /></Button>
        </div>
      </>}
    </div>}
  </section>
}

function CompletionRow({ row, enabled, write }: { row: CompletionEvidence; enabled: boolean; write: Write }) {
  const t = useT(sin90Messages)
  const [note, setNote] = useState(row.note ?? '')
  return <article aria-label={row.title} className="sin90-proposal"><strong className="sin90-row-title">{row.title}</strong><small className="sin90-row-desc">{t('completedAt', { time: formatDateTime(row.completed_at) })}</small>
    <p className="sin90-meta">{t('completionQuadrant')}：{row.quadrant ? t(`q.${row.quadrant}`) : t('unevaluated')}</p>
    <p>{row.note || t('noCompletionNote')}</p>
    <TextArea id={`completion-${row.task_id}`} label={t('completionNote')} value={note} maxLength={4000} disabled={!enabled} onChange={(event) => setNote(event.target.value)} />
    <div className="sin90-actions"><Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'completionNote', id: row.task_id, note })}>{t('saveCompletionNote')}</Button></div>
  </article>
}
