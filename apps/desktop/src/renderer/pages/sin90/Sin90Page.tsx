import { PriorityBoard, CompletionMaterial, TaskInbox } from './LoopWorkbench'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Badge, Button, Card, EmptyState, ErrorNotice, PageHeader, SegmentedTabs, Select, TextField } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolLoading, ToolNotice } from '../toolParts'
import { useLocale, useT, type T } from '../../i18n'
import {
  exportToFile, fetchAreas, fetchBlocks, fetchDataStatus, fetchDirections, fetchPlans,
  fetchProgress, fetchProposals, fetchReviews, fetchReviewSettings, fetchRhythms,
  fetchRoutines, fetchTasks, fetchToday, fetchWeekAttention, fetchWeeks,
  importFromFile, sin90Write, WriteFailed, writesAvailable,
} from './api'
import {
  blockTransitions, currentWeek, firstDirectionId, groupDirections, isoWeekUTC,
  isWeeklyReviewKind, latestRhythm, legalPlanParents, routineNext, taskTransitions, weekNext,
  type DirectionGroup, type Sin90Area, type Sin90Block, type Sin90Direction,
  type Sin90Proposal, type Sin90Review, type Sin90Task, type Sin90Today,
  type Sin90Week, type Sin90WeekAttention, type Sin90PeriodPlan,
  type Sin90PlanProgress, type Sin90ReviewSettings, type Sin90DataStatus,
} from './model'
import { sin90ShouldRefresh } from './refresh'
import { describeOp, sourceLabel } from './sentences'
import { sin90Messages } from './Sin90.i18n'
import { BriefingCard } from './BriefingCard'
import { RemindersCard } from './RemindersCard'
import { Sin90Player } from './Sin90Player'
import './sin90.css'

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

interface ConfirmState {
  title: string
  message: string
  onConfirm: () => void
}

type Key = keyof typeof sin90Messages.en
type Layer = 'direction' | 'rhythm' | 'today' | 'review'
function taskLabel(t: T<Key>, status: string): string { return status === 'done' ? t('task.done') : status === 'dropped' ? t('task.dropped') : status === 'in_progress' ? t('task.in_progress') : status === 'planned' ? t('task.planned') : t('task.backlog') }
function blockLabel(t: T<Key>, status: string): string { return status === 'planned' ? t('blockPlanned') : status === 'started' ? t('blockStarted') : status === 'completed' ? t('blockCompleted') : status === 'skipped' ? t('blockSkipped') : t('statusUnknown') }
function weekLabel(t: T<Key>, status: string): string { return status === 'planning' ? t('week.planning') : status === 'active' ? t('week.active') : status === 'reviewing' ? t('week.reviewing') : status === 'closed' ? t('week.closed') : t('statusUnknown') }
function reviewLabel(t: T<Key>, status: string): string { return status === 'draft' ? t('reviewDraft') : status === 'pending' ? t('reviewPending') : status === 'completed' || status === 'complete' ? t('reviewCompleted') : status === 'accepted' ? t('reviewAccepted') : t('statusUnknown') }
function reviewKindLabel(t: T<Key>, kind: string): string { return isWeeklyReviewKind(kind) ? t('reviewWeekly') : kind === 'daily' ? t('reviewDaily') : t('reviewOther') }
function impact(op: unknown, t: T<Key>): string {
  if (typeof op !== 'object' || op === null || !('op' in op)) return t('impact.rhythm')
  const name = (op as { op?: unknown }).op
  return name === 'transition_task' ? t('impact.today') : name === 'create_tasks' || name === 'create_task' || name === 'carry_over_task' ? t('impact.week') : t('impact.rhythm')
}
function opKind(op: unknown): unknown { return typeof op === 'object' && op !== null && 'op' in op ? op.op : null }
function progressLabel(t: T<Key>, status: string): string { return status === 'at_risk' ? t('progress.risk') : status === 'behind' ? t('progress.behind') : t('progress.ok') }

const tabs: Layer[] = ['direction', 'rhythm', 'today']
const DELEGATION_CODES = new Set([
  'module_delegation_required',
  'module_delegation_denied',
  'presence_denied',
  'presence_timeout',
  'presence_unavailable',
])
const TASK_ID = /^[A-Za-z0-9_-]{1,80}$/

/** Capture returns the task itself. Anything else is not an id, so we do not evaluate the whole queue. */
function capturedTaskId(data: unknown): string | null {
  if (typeof data !== 'object' || data === null) return null
  const value = (data as { id?: unknown }).id
  return typeof value === 'string' && TASK_ID.test(value) ? value : null
}

/** 今天页上方两栏各默认显示的条数：一天做三四件事已经很好。 */
const MUST_DO_SHOWN = 3

export function Sin90Page() {
  const t = useT(sin90Messages)
  const currentLocale = useLocale()
  const initialLang = (currentLocale === 'zh' || currentLocale === 'en' || currentLocale === 'th') ? currentLocale : 'zh'
  const [demoLang, setDemoLang] = useState<'zh' | 'en' | 'th'>(initialLang)
  useEffect(() => {
    if (currentLocale === 'zh' || currentLocale === 'en' || currentLocale === 'th') {
      setDemoLang(currentLocale)
    }
  }, [currentLocale])

  const [dataStatus, setDataStatus] = useState<Sin90DataStatus | null>(null)
  const [bannerDismissed, setBannerDismissed] = useState<boolean>(() => {
    try {
      return localStorage.getItem('sin90:demo-banner-dismissed') === '1'
    } catch {
      return false
    }
  })
  const [dataPanelOpen, setDataPanelOpen] = useState(false)
  const [confirmAction, setConfirmAction] = useState<ConfirmState | null>(null)

  const [layer, setLayer] = useState<Layer>('today')
  const [today, setToday] = useState<Sin90Today | null>(null)
  const [areas, setAreas] = useState<Sin90Area[]>([])
  const [groups, setGroups] = useState<DirectionGroup[] | null>(null)
  const [directions, setDirections] = useState<Sin90Direction[]>([])
  const [selected, setSelected] = useState<string | null>(null)
  const [tasks, setTasks] = useState<Sin90Task[]>([])
  const [weeks, setWeeks] = useState<Sin90Week[]>([])
  const [blocks, setBlocks] = useState<Sin90Block[]>([])
  const [routines, setRoutines] = useState<Awaited<ReturnType<typeof fetchRoutines>>>([])
  const [rhythms, setRhythms] = useState<Awaited<ReturnType<typeof fetchRhythms>>>([])
  const [proposals, setProposals] = useState<Sin90Proposal[]>([])
  const [reviews, setReviews] = useState<Sin90Review[]>([])
  const [attention, setAttention] = useState<Sin90WeekAttention | null>(null)
  const [periodPlans, setPeriodPlans] = useState<Sin90PeriodPlan[]>([])
  const [progress, setProgress] = useState<Sin90PlanProgress[]>([])
  const [reviewSettings, setReviewSettings] = useState<Sin90ReviewSettings>({ auto: true, cadence: 'weekly', weekday: 7, hour: 18 })
  const [planKind, setPlanKind] = useState<'year' | 'half' | 'quarter' | 'month'>('year')
  const [planPeriod, setPlanPeriod] = useState(String(new Date().getFullYear()))
  const [planParent, setPlanParent] = useState('')
  const [planTarget, setPlanTarget] = useState('')
  const [planMetric, setPlanMetric] = useState<'none' | 'count' | 'minutes'>('none')
  const [planMetricTarget, setPlanMetricTarget] = useState('')
  const [planEdits, setPlanEdits] = useState<Record<string, { target: string; metricTarget: string }>>({})
  const [areaEditing, setAreaEditing] = useState<Record<string, boolean>>({})
  const [areaDrafts, setAreaDrafts] = useState<Record<string, { current: string; ideal: string }>>({})
  const [failure, setFailure] = useState<string | null>(null)
  const [note, setNote] = useState('')
  const [minutes, setMinutes] = useState('90')
  const [focusOpen, setFocusOpen] = useState(false)
  const [mustDoOpen, setMustDoOpen] = useState(false)
  const [canWrite, setCanWrite] = useState(false)
  const [busy, setBusy] = useState(false)
  const [proposalsOpen, setProposalsOpen] = useState(false)
  const seq = useRef(0)
  const selectedRef = useRef<string | null>(null)
  selectedRef.current = selected
  const load = useCallback((directionId: string | null) => {
    const token = ++seq.current
    setFailure(null)
    void (async () => {
      try {
        const [td, a, d, pp, ds] = await Promise.all([
          fetchToday(),
          fetchAreas(),
          fetchDirections(),
          fetchPlans(),
          fetchDataStatus().catch(() => null),
        ])
        if (token !== seq.current) return
        const visibleDirections = d.filter((item) => item.id !== 'sin90-triage')
        const gs = groupDirections(a, visibleDirections)
        const still = (id: string | null) => id !== null && d.some((item) => item.id === id)
        const chosen = still(selectedRef.current) ? selectedRef.current : still(directionId) ? directionId : firstDirectionId(gs)
        // Week data loads even with no direction yet, so a new user can open a week.
        const [ts, data, progressRows, settings] = await Promise.all([chosen ? fetchTasks(chosen) : Promise.resolve([] as Awaited<ReturnType<typeof fetchTasks>>), Promise.all([fetchWeeks(), fetchBlocks(), fetchRoutines(), fetchRhythms(), fetchProposals(), fetchReviews()]), Promise.all(visibleDirections.map((item) => fetchProgress(item.id).catch(() => []))).then((rows) => rows.flat()), fetchReviewSettings().catch(() => ({ auto: true, cadence: 'weekly' as const, weekday: 7, hour: 18 }))])
        const [ws, bs, rs, rys, ps, revs] = data
        const wk = currentWeek(ws, isoWeekUTC(new Date()))
        const att = wk ? await fetchWeekAttention(wk.id).catch(() => null) : null
        if (token !== seq.current) return
        // A refresh that started earlier must not snap the direction the user has since picked.
        const latest = still(selectedRef.current) ? selectedRef.current : chosen
        const taskRows = latest === chosen ? ts : latest ? await fetchTasks(latest) : []
        if (token !== seq.current) return
        setToday(td); setAreas(a); setGroups(gs); setDirections(visibleDirections); setSelected(latest); setTasks([...taskRows]); setWeeks([...ws]); setBlocks([...bs]); setRoutines([...rs]); setRhythms([...rys]); setProposals([...ps]); setReviews([...revs]); setAttention(att); setPeriodPlans(pp); setProgress(progressRows); setReviewSettings(settings)
        if (ds) setDataStatus(ds)
      } catch (err) { if (token === seq.current) setFailure(err instanceof Error ? err.message : 'Could not load Sin90.') }
    })()
  }, [])
  useEffect(() => { load(null) }, [load])
  useEffect(() => { const listen = window.agent24.onSin90Event; if (!listen) return; return listen((event) => { if (sin90ShouldRefresh(event.kind)) load(selectedRef.current) }) }, [load])
  useEffect(() => { let live = true; void writesAvailable().then((available) => { if (live) setCanWrite(available) }); return () => { live = false } }, [])
  const focusWasOpen = useRef(false)
  useEffect(() => {
    if (!focusOpen) {
      if (focusWasOpen.current && layer === 'today') document.getElementById('sin90-schedule-focus-open')?.focus()
      focusWasOpen.current = false
      return
    }
    focusWasOpen.current = true
    if (layer !== 'today') return
    const target = document.getElementById('sin90-schedule-focus')?.querySelector('input, select, button')
    if (target instanceof HTMLElement) target.focus()
  }, [focusOpen, layer, directions.length])
  const reportWriteError = (err: unknown) => {
    setFailure(err instanceof WriteFailed && DELEGATION_CODES.has(err.code) ? t('error.moduleDelegation') : err instanceof Error ? err.message : t('loadError'))
  }
  const write = (body: Record<string, unknown>, onSuccess?: () => void) => {
    if (!canWrite || busy) return
    setBusy(true); setFailure(null)
    void sin90Write(body).then(() => { onSuccess?.(); load(selectedRef.current) }).catch(reportWriteError).finally(() => setBusy(false))
  }
  const enabled = canWrite && !busy
  const direction = directions.find((item) => item.id === selected) ?? null
  const week = currentWeek(weeks, isoWeekUTC(new Date()))
  const attentionText = attention ? t('attention', { planned_min: attention.planned_min, actual_min: attention.actual_min, deviation_min: attention.deviation_min }) : null
  const pending = proposals.filter((proposal) => proposal.status === 'pending')
  const taskTitle = (id: string) => [...tasks, ...(today?.must_do ?? []), ...(today?.inbox ?? [])].find((task) => task.id === id)?.title ?? id
  const dirTitle = (id: string) => directions.find((item) => item.id === id)?.title ?? id
  const layerName = (value: Layer) => value === 'direction' ? t('layer.direction') : value === 'rhythm' ? t('layer.rhythm') : t('today')
  // One at a time: `write` guards on `busy`, so a loop of writes would race.
  const acceptAll = () => {
    if (!canWrite || busy) return
    setBusy(true); setFailure(null)
    void (async () => { try { for (const proposal of pending) await sin90Write({ op: 'acceptProposal', id: proposal.id }) } catch (err) { reportWriteError(err) } finally { setBusy(false); load(selectedRef.current) } })()
  }
  const completeTask = (task: Sin90Task) => {
    if (!canWrite || busy) return
    const paths: Record<string, string[]> = { backlog: ['planned', 'in_progress', 'done'], planned: ['in_progress', 'done'], in_progress: ['done'] }
    const path = paths[task.status]
    if (!path) { setFailure(t('taskNoCompletePath')); return }
    setBusy(true); setFailure(null)
    void (async () => { try { for (const to of path) await sin90Write({ op: 'transitionTask', id: task.id, to }) } catch (err) { reportWriteError(err) } finally { setBusy(false); load(selectedRef.current) } })()
  }
  const capture = () => {
    const text = note.trim()
    if (!canWrite || busy || !text) return
    setBusy(true)
    setFailure(null)
    void (async () => {
      let saved: unknown
      try {
        saved = await sin90Write({ op: 'capture', text })
      } catch (err) {
        reportWriteError(err)
        setBusy(false)
        return
      }
      setNote((current) => current.trim() === text ? '' : current)
      setBusy(false)
      load(selectedRef.current)
      const taskId = capturedTaskId(saved)
      let evalError: unknown = null
      if (taskId) {
        try {
          await sin90Write({ op: 'evaluatePriority', id: taskId })
        } catch (err) {
          evalError = err
        }
      }
      load(selectedRef.current)
      if (evalError) reportWriteError(evalError)
    })()
  }
  const reviewMode = layer === 'review'

  const onBannerClear = () => {
    setConfirmAction({
      title: t('demoBannerClear'),
      message: t('demoBannerClearConfirm'),
      onConfirm: () => {
        setConfirmAction(null)
        write({ op: 'dataReset' })
      },
    })
  }

  const dismissBanner = () => {
    setBannerDismissed(true)
    try {
      localStorage.setItem('sin90:demo-banner-dismissed', '1')
    } catch {
      // ignore
    }
  }

  const [savedPath, setSavedPath] = useState<string | null>(null)
  const handleExport = () => {
    if (!canWrite || busy) return
    setBusy(true)
    setFailure(null)
    setSavedPath(null)
    void exportToFile()
      .then(setSavedPath)
      .catch((err: unknown) => {
        setFailure(err instanceof WriteFailed && DELEGATION_CODES.has(err.code) ? t('error.moduleDelegation') : err instanceof Error ? err.message : t('loadError'))
      })
      .finally(() => setBusy(false))
  }

  const handleImport = () => {
    setConfirmAction({
      title: t('dataPanelImport'),
      message: t('dataPanelImportConfirm'),
      onConfirm: () => {
        setConfirmAction(null)
        if (!canWrite || busy) return
        setBusy(true)
        setFailure(null)
        void importFromFile()
          .then(() => load(selectedRef.current))
          .catch((err: unknown) => {
            setFailure(err instanceof WriteFailed && DELEGATION_CODES.has(err.code) ? t('error.moduleDelegation') : err instanceof Error ? err.message : t('loadError'))
          })
          .finally(() => setBusy(false))
      },
    })
  }

  const handleRestoreBackup = (name: string) => {
    setConfirmAction({
      title: t('dataPanelRestoreBackup'),
      message: t('dataPanelRestoreBackupConfirm', { name }),
      onConfirm: () => {
        setConfirmAction(null)
        write({ op: 'dataRestoreBackup', name })
      },
    })
  }

  const handleLoadDemo = () => {
    setConfirmAction({
      title: t('dataPanelLoadDemoAction'),
      message: t('dataPanelLoadDemoConfirm'),
      onConfirm: () => {
        setConfirmAction(null)
        setBannerDismissed(false)
        try { localStorage.removeItem('sin90:demo-banner-dismissed') } catch { /* ignore */ }
        write({ op: 'dataReset', template: 'graduate', lang: demoLang })
      },
    })
  }

  const handleSwitchDemoLanguage = () => {
    setConfirmAction({
      title: t('dataPanelLoadDemoAction'),
      message: t('dataPanelLoadDemoConfirm'),
      onConfirm: () => {
        setConfirmAction(null)
        write({ op: 'dataReset', template: 'graduate', lang: currentLocale })
      },
    })
  }

  const handleClear = () => {
    setConfirmAction({
      title: t('dataPanelClearAction'),
      message: t('dataPanelClearConfirm'),
      onConfirm: () => {
        setConfirmAction(null)
        write({ op: 'dataReset' })
      },
    })
  }

  // Rhythm is the whole week: every block, not one direction's.
  const weekBlocks = blocks
  const windowLabel = (value: string) => value === 'n/a' ? t('window.na') : value === 'ongoing' ? t('window.ongoing') : value
  const progressTone = (status: string | undefined) => status === 'at_risk' ? 'danger' as const : status === 'behind' ? 'warning' as const : 'success' as const
  const minutesOk = Number.isInteger(Number(minutes)) && Number(minutes) >= 1 && Number(minutes) <= 10080
  const addBlockForm = (onSuccess?: () => void) => (
    <form id={onSuccess ? 'sin90-schedule-focus' : undefined} className="sin90-form-row sin90-add-block" onSubmit={(event) => { event.preventDefault(); if (!direction || !minutesOk || !enabled) return; write({ op: 'createBlock', directionId: direction.id, plannedMinutes: Number(minutes) }, onSuccess) }} onKeyDown={onSuccess ? (event) => { if (event.key === 'Escape') setFocusOpen(false) } : undefined}>
      <TextField id="sin90-block-minutes" label={t('blockMinutes')} inputMode="numeric" value={minutes} onChange={(event) => setMinutes(event.target.value)} />
      <Select id="sin90-block-direction" label={t('blockDirection')} value={selected ?? ''} onChange={(event) => setSelected(event.target.value)}>{directions.map((item) => <option key={item.id} value={item.id}>{item.title}</option>)}</Select>
      <Button type="submit" size="sm" disabled={!enabled || !minutesOk || !direction}><Icon name="plus" />{t('addBlock')}</Button>
    </form>
  )
  function renderWeek() { return <>
    {week ? <p className="sin90-meta">{t('thisWeek', { week: week.iso_week })} · {weekLabel(t, week.status)}</p> : <p className="sin90-muted">{t('noWeek')}</p>}
    {attentionText && <p className="sin90-meta">{attentionText}</p>}
    <ul className="sin90-list sin90-block-queue">{weekBlocks.map((block, index) => <li key={block.id} className="sin90-row">
      <span className="sin90-row-main"><strong className="sin90-row-title">{block.task_id ? taskTitle(block.task_id) : dirTitle(block.direction_id ?? '')}</strong><small className="sin90-row-desc">{block.direction_id ? dirTitle(block.direction_id) : ''} · {block.planned_minutes} {t('minuteUnit')} · {t('queueBlock', { index: index + 1 })}</small></span>
      <Badge>{blockLabel(t, block.status)}</Badge>
      <span className="sin90-row-actions">{blockTransitions(block.status).map((to) => <Button key={to} type="button" size="sm" variant={to === 'started' ? 'secondary' : 'ghost'} disabled={!enabled} onClick={() => write({ op: 'transitionBlock', id: block.id, to })}>{to === 'completed' ? t('action.completed') : to === 'started' ? t('action.started') : t('action.skipped')}</Button>)}</span>
    </li>)}
    {routines.filter((routine) => routine.status !== 'retired').map((routine) => { const next = routineNext(routine.status); return <li className="sin90-row sin90-routine-record" key={routine.id}><span className="sin90-row-main"><strong className="sin90-row-title">{routine.title}</strong></span>{next && <Button type="button" size="sm" variant="ghost" disabled={!enabled} onClick={() => write({ op: 'transitionRoutine', id: routine.id, to: next })}>{next === 'paused' ? t('pause') : t('resume')}</Button>}</li> })}
    </ul>
    {addBlockForm()}
    {latestRhythm(rhythms) && <p className="sin90-meta">{t('rhythm')}: {directions.map((item) => `${item.title} ${latestRhythm(rhythms)?.allocations.find((row) => row.direction_id === item.id)?.pct ?? 0}%`).join(' · ')}</p>}
  </>}

  // Every reset, restore and demo load asks here first (inside the data panel when it is open).
  const confirmCard = () => confirmAction && <div className="sin90-confirm-card" role="alert">
    <Icon name="warning" />
    <div className="sin90-confirm-body">
      <p className="sin90-confirm-title">{confirmAction.title}</p>
      <p>{confirmAction.message}</p>
      <div className="sin90-actions">
        <Button type="button" variant="danger" size="sm" disabled={!enabled} onClick={confirmAction.onConfirm}>{t('dataPanelConfirmBtn')}</Button>
        <Button type="button" variant="secondary" size="sm" disabled={!enabled} onClick={() => setConfirmAction(null)}>{t('dataPanelCancelBtn')}</Button>
      </div>
    </div>
  </div>

  const proposalCard = (proposal: Sin90Proposal, withImpactRow: boolean) => <article className="sin90-proposal" key={proposal.id}>
    <div className="sin90-tags"><Badge>{sourceLabel(proposal.source)}</Badge>{withImpactRow && proposal.ops.map((op) => impact(op, t)).map((text, index) => <Badge key={index}>{text}</Badge>)}</div>
    {proposal.ops.map((op, index) => <p key={index}>{!withImpactRow && <><Badge>{impact(op, t)}</Badge> </>}{describeOp(op, taskTitle, dirTitle)}</p>)}
    {proposal.rationale && <p className="sin90-muted">{proposal.rationale}</p>}
    <div className="sin90-actions">
      <Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'acceptProposal', id: proposal.id })}>{t('accept')}</Button>
      <Button type="button" size="sm" variant="ghost" disabled={!enabled} onClick={() => write({ op: 'rejectProposal', id: proposal.id })}>{t('reject')}</Button>
    </div>
  </article>

  return <main className="sin90-page">
    <PageHeader
      title={t('pageTitle')}
      besideTitle={<Sin90Player />}
      actions={
        <>
          <SegmentedTabs label={t('layers')} tabs={tabs.map((value) => ({ value, label: layerName(value) }))} value={reviewMode ? '' : layer} onChange={(value) => { if (tabs.includes(value as Layer)) setLayer(value as Layer) }} />
          <Button type="button" size="sm" aria-pressed={reviewMode} onClick={() => setLayer('review')} aria-label={t('review')}><Icon name="refresh" />{t('review')}</Button>
          <Button type="button" size="sm" aria-pressed={dataPanelOpen} onClick={() => setDataPanelOpen((v) => !v)} aria-label={t('dataPanelButton')}><Icon name="box" />{t('dataPanelButton')}</Button>
        </>
      }
    />
    {failure && <ErrorNotice message={failure} actionLabel={t('retry')} onAction={() => load(selected)} />}
    {!canWrite && <ToolNotice role="status" icon="lock">{t('writesOff')}</ToolNotice>}
    {!groups && !failure && <ToolLoading>{t('loading')}</ToolLoading>}

    {dataStatus?.template && !bannerDismissed && (
      <aside className="sin90-banner" aria-label={t('demoBannerTitle', { title: dataStatus.template.title })}>
        <Icon name="info" />
        <div className="sin90-banner-body">
          <p className="sin90-banner-title">{t('demoBannerTitle', { title: dataStatus.template.title })}</p>
          <p className="sin90-banner-guide">{dataStatus.template.guide}</p>
          <div className="sin90-actions">
            {dataStatus.template.lang !== currentLocale && (currentLocale === 'zh' || currentLocale === 'en' || currentLocale === 'th') && <Button type="button" size="sm" disabled={!enabled} onClick={handleSwitchDemoLanguage}>{t('demoBannerSwitchLanguage', { language: currentLocale === 'zh' ? '中文' : currentLocale === 'en' ? 'English' : 'ไทย' })}</Button>}
            <Button type="button" variant="danger" size="sm" disabled={!enabled} onClick={onBannerClear}>{t('demoBannerClear')}</Button>
            <Button type="button" variant="ghost" size="sm" onClick={dismissBanner}>{t('demoBannerDismiss')}</Button>
          </div>
        </div>
      </aside>
    )}

    {!dataPanelOpen && confirmCard()}

    {dataPanelOpen && (
      <div className="sin90-view">
        <Card title={t('dataPanelTitle')} actions={<Button type="button" size="sm" variant="ghost" onClick={() => setDataPanelOpen(false)}>{t('dataPanelClose')}</Button>} className="sin90-data-panel-card">
          {confirmCard()}

          <section className="sin90-data-section">
            <h3 className="sin90-label">{t('dataPanelSummaryTitle')}</h3>
            <p>
              {t('dataPanelCounts', {
                areas: dataStatus?.counts.areas ?? 0,
                directions: dataStatus?.counts.directions ?? 0,
                plans: dataStatus?.counts.plans ?? 0,
                tasks: dataStatus?.counts.tasks ?? 0,
              })}
            </p>
            <p className="sin90-muted">
              {dataStatus?.template
                ? t('dataPanelIsDemo', { title: dataStatus.template.title, time: dataStatus.template.loaded_at })
                : t('dataPanelIsNotDemo')}
            </p>
          </section>

          <section className="sin90-data-section">
            <div className="sin90-actions">
              <Button type="button" size="sm" disabled={!enabled} onClick={handleExport}><Icon name="download" />{t('dataPanelExport')}</Button>
              <Button type="button" size="sm" disabled={!enabled} onClick={handleImport}><Icon name="upload" />{t('dataPanelImport')}</Button>
            </div>
            <p className="sin90-muted">{t('dataPanelExportHint')}</p>
            {savedPath && <p role="status" className="sin90-export-result">{t('backupSaved', { path: savedPath })}</p>}
          </section>

          <section className="sin90-data-section">
            <h3 className="sin90-label">{t('dataPanelBackupsTitle')}</h3>
            {(!dataStatus?.backups || dataStatus.backups.length === 0) ? (
              <p className="sin90-muted">{t('dataPanelBackupsNone')}</p>
            ) : (
              <ul className="sin90-list">
                {dataStatus.backups.map((b) => (
                  <li key={b.name} className="sin90-row sin90-backup-row">
                    <span className="sin90-row-main">
                      <strong className="sin90-row-title sin90-mono">{b.name}</strong>
                      <small className="sin90-row-desc">{b.at} · {formatBytes(b.bytes)}</small>
                    </span>
                    <Button type="button" size="sm" variant="ghost" disabled={!enabled} onClick={() => handleRestoreBackup(b.name)}>{t('dataPanelRestoreBackup')}</Button>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="sin90-data-section">
            <h3 className="sin90-label">{t('dataPanelLoadDemoTitle')}</h3>
            <div className="sin90-form-row">
              <Select
                id="sin90-demo-lang"
                label={t('dataPanelLoadDemoLanguage')}
                value={demoLang}
                onChange={(e) => setDemoLang(e.target.value as 'zh' | 'en' | 'th')}
              >
                <option value="zh">中文 (zh)</option>
                <option value="en">English (en)</option>
                <option value="th">ไทย (th)</option>
              </Select>
              <Button type="button" size="sm" disabled={!enabled} onClick={handleLoadDemo}>{t('dataPanelLoadDemoAction')}</Button>
            </div>
          </section>

          <section className="sin90-data-section">
            <h3 className="sin90-label">{t('dataPanelClearTitle')}</h3>
            <div className="sin90-actions">
              <Button type="button" size="sm" variant="danger" disabled={!enabled} onClick={handleClear}>{t('dataPanelClearAction')}</Button>
            </div>
          </section>
        </Card>
      </div>
    )}

    {layer === 'today' && <div className="sin90-cols2 sin90-today-top">
      <BriefingCard />
      {today && (
        <Card title={t('mustDo')} className="sin90-today-card">
          <ul className="sin90-list">{(mustDoOpen ? today.must_do : today.must_do.slice(0, MUST_DO_SHOWN)).map((task) => <li key={task.id} aria-label={task.title} className="sin90-task-row">
            <button type="button" className="sin90-check" aria-label={taskLabel(t, task.status) === t('task.done') ? t('task.done') : t('action.done')} title={taskLabel(t, task.status) === t('task.done') ? t('task.done') : t('action.done')} disabled={!enabled || task.status === 'done'} onClick={() => completeTask(task)}>{task.status === 'done' && <Icon name="check" size={12} />}</button>
            <span className={task.status === 'done' ? 'sin90-task-title sin90-task-done' : 'sin90-task-title'}>{task.title}</span>
            <span className="sin90-task-direction" title={directions.find((item) => item.id === task.direction_id)?.title ?? t('uncategorized')}>{directions.find((item) => item.id === task.direction_id)?.title ?? t('uncategorized')}</span>
            <details className="sin90-menu"><summary aria-label={t('taskActions')} title={t('taskActions')}><Icon name="more" /></summary><div>{taskTransitions(task.status).filter((to) => to !== 'done').map((to) => <button key={to} type="button" disabled={!enabled} onClick={() => write({ op: 'transitionTask', id: task.id, to })}>{to === 'planned' ? t('taskSchedule') : to === 'in_progress' ? t('taskStart') : to === 'dropped' ? t('taskDrop') : t('action.done')}</button>)}</div></details>
          </li>)}</ul>
          {today.must_do.length > MUST_DO_SHOWN && <Button type="button" variant="ghost" size="sm" className="sin90-more" aria-expanded={mustDoOpen} onClick={() => setMustDoOpen((open) => !open)}>{mustDoOpen ? t('mustDoLess') : t('mustDoMore', { count: String(today.must_do.length - MUST_DO_SHOWN) })}</Button>}
          {today.must_do.length === 0 && <p className="sin90-empty">{t('none')}</p>}
          {pending.some((p) => p.ops.some((op) => opKind(op) === 'assign_task_direction')) && <div className="sin90-classified">
            <h3 className="sin90-sub-title"><Icon name="spark" />{t('classified')}</h3>
            <div className="sin90-actions"><Button type="button" size="sm" disabled={!enabled} onClick={acceptAll}>{t('acceptAll')}</Button><Button type="button" size="sm" variant="ghost" onClick={() => { setLayer('today'); setProposalsOpen(true) }}>{t('reviewOneByOne')}</Button></div>
          </div>}
        </Card>
      )}
    </div>}
    {layer === 'today' && today && <div className="sin90-view">
      <div className="sin90-cols2">
        <section className="ui-card sin90-capture-card">
          <form className="sin90-capture" onSubmit={(event) => { event.preventDefault(); capture() }}><TextField label={t('captureLabel')} placeholder={t('capturePlaceholder')} value={note} onChange={(event) => setNote(event.target.value)} /><Button type="submit" aria-label={t('capture')} disabled={!enabled || !note.trim()}>{t('capture')}</Button></form>
          <p className="sin90-hint">{t('captureHint')}</p>
        </section>
        <Card title={t('nextBlock')} className="sin90-focus-card" actions={<Button id="sin90-schedule-focus-open" type="button" size="sm" aria-expanded={focusOpen} aria-controls="sin90-schedule-focus" onClick={() => setFocusOpen((open) => !open)}><Icon name="plus" />{t('scheduleFocus')}</Button>}>
          <div className="sin90-row">
            <p className="sin90-row-main">{today.deep_block ? <><strong className="sin90-row-title">{today.deep_block.task_id ? taskTitle(today.deep_block.task_id) : dirTitle(today.deep_block.direction_id ?? '')}</strong><span className="sin90-row-desc">{today.deep_block.direction_id ? dirTitle(today.deep_block.direction_id) : tasks.find((task) => task.id === today.deep_block?.task_id)?.direction_id ? dirTitle(tasks.find((task) => task.id === today.deep_block?.task_id)?.direction_id ?? '') : ''} · {today.deep_block.planned_minutes} {t('minuteUnit')} · {t('queueBlock', { index: Math.max(1, blocks.findIndex((b) => b.id === today.deep_block?.id) + 1) })}</span></> : <span className="sin90-muted">{t('emptyFocus')}</span>}</p>
            {today.deep_block?.status === 'planned' && <Button type="button" variant="primary" size="sm" disabled={!enabled} onClick={() => write({ op: 'transitionBlock', id: today.deep_block?.id, to: 'started' })}>{t('action.started')}</Button>}
          </div>
          {focusOpen && (directions.length === 0 ? <div id="sin90-schedule-focus" className="sin90-add-block" onKeyDown={(event) => { if (event.key === 'Escape') setFocusOpen(false) }}><p className="sin90-muted">{t('scheduleFocusNeedsDirection')}</p><div className="sin90-actions"><Button type="button" size="sm" onClick={() => { setFocusOpen(false); setLayer('direction') }}>{t('goToDirections')}</Button></div></div> : addBlockForm(() => setFocusOpen(false)))}
        </Card>
      </div>
      <RemindersCard enabled={enabled} onError={reportWriteError} />
      <PriorityBoard today={today} enabled={enabled} write={write} complete={completeTask} />
      <h2 className="sin90-section-title">{t('overview')}</h2>
      <div className="sin90-cols2">
        <Card title={t('weekSummary')} actions={<Button type="button" size="sm" variant="ghost" onClick={() => setLayer('rhythm')}>{t('seeWeek')}</Button>}>{week ? <><p className="sin90-meta">{t('thisWeek', { week: week.iso_week })}</p><p>{attentionText ?? t('attentionUnavailable')}</p></> : <p className="sin90-muted">{t('noWeek')}</p>}</Card>
        <Card title={t('directions')}><ul className="sin90-list">{directions.slice(0, 4).map((item) => <li key={item.id} className="sin90-row"><span className="sin90-row-main sin90-row-title">{item.title}</span><Badge>{windowLabel(item.target_window)}</Badge></li>)}</ul>{directions.length === 0 && <p className="sin90-empty">{t('noDirections')}</p>}</Card>
      </div>
      <TaskInbox today={today} onExport={handleExport} enabled={enabled} savedPath={savedPath} />
    </div>}

    {layer === 'direction' && groups && <div className="sin90-view">
      <h2 className="sin90-section-title">{t('systemsTitle')}</h2>
      {areas.length === 0 && <Card title={t('systemsEmptyTitle')}><p className="sin90-muted">{t('systemsEmpty')}</p><div className="sin90-actions"><Button type="button" variant="primary" size="sm" disabled={!enabled} onClick={() => write({ op: 'installPack' })}>{t('installSystems')}</Button></div></Card>}
      <div className="sin90-cols2">{groupDirections(areas, directions).map((group) => {
        const area = areas.find((item) => item.id === group.areaId)
        const draft = area ? areaDrafts[area.id] ?? { current: area.current_state ?? '', ideal: area.ideal_state ?? '' } : null
        return <Card key={group.areaId ?? 'loose'} title={group.title ?? t('uncategorized')}>
          {area && <section className="sin90-area-state">
            <dl className="sin90-kv"><dt>{t('currentState')}</dt><dd>{area.current_state || '—'}</dd><dt>{t('idealState')}</dt><dd>{area.ideal_state || '—'}</dd></dl>
            <Button type="button" size="sm" variant="ghost" onClick={() => { setAreaDrafts((rows) => ({ ...rows, [area.id]: { current: area.current_state ?? '', ideal: area.ideal_state ?? '' } })); setAreaEditing((rows) => ({ ...rows, [area.id]: true })) }}><Icon name="edit" />{t('edit')}</Button>
            {areaEditing[area.id] && draft && <div className="sin90-form-box sin90-area-edit">
              <TextField id={`${area.id}-current`} label={t('currentState')} value={draft.current} onChange={(event) => setAreaDrafts((rows) => ({ ...rows, [area.id]: { ...draft, current: event.target.value } }))} />
              <TextField id={`${area.id}-ideal`} label={t('idealState')} value={draft.ideal} onChange={(event) => setAreaDrafts((rows) => ({ ...rows, [area.id]: { ...draft, ideal: event.target.value } }))} />
              <div className="sin90-actions">
                <Button type="button" size="sm" disabled={!enabled} onClick={() => { setAreas((rows) => rows.map((row) => row.id === area.id ? { ...row, current_state: draft.current, ideal_state: draft.ideal } : row)); setAreaEditing((rows) => ({ ...rows, [area.id]: false })); write({ op: 'updateArea', id: area.id, current_state: draft.current || null, ideal_state: draft.ideal || null }) }}>{t('save')}</Button>
                <Button type="button" size="sm" variant="ghost" onClick={() => setAreaEditing((rows) => ({ ...rows, [area.id]: false }))}>{t('cancel')}</Button>
              </div>
            </div>}
          </section>}
          <ul className="sin90-list">{group.directions.map((item) => {
            const plans = periodPlans.filter((plan) => plan.direction_id === item.id)
            const parents = legalPlanParents(planKind, planPeriod, plans, item.id)
            const yearNow = new Date().getFullYear()
            const years = [yearNow, yearNow + 1, yearNow + 2].map((year) => plans.find((plan) => plan.kind === 'year' && Number(plan.period) === year))
            const shown = plans.filter((plan) => plan.kind === 'year' ? Number(plan.period) >= yearNow && Number(plan.period) <= yearNow + 2 : plan.kind === 'quarter' ? plan.period === `${yearNow}-Q${Math.floor(new Date().getMonth() / 3) + 1}` : plan.kind === 'month' ? plan.period === `${yearNow}-${String(new Date().getMonth() + 1).padStart(2, '0')}` : plan.kind === 'half' && plan.period.startsWith(String(yearNow)))
            return <li className="sin90-direction-editor" key={item.id}>
              <div className="sin90-direction-heading"><strong>{item.title}</strong><Badge>{windowLabel(item.target_window)}</Badge></div>
              <p className="sin90-three-year-goal"><strong>{t('threeYearGoal')}：</strong>{item.goal_3y || '—'}</p>
              <div className="sin90-year-progress">{years.map((plan, index) => {
                const state = plan && progress.find((row) => row.plan_id === plan.id)
                const pct = state?.expected && state.actual !== null ? Math.max(0, Math.min(100, Math.round(state.actual / state.expected * 100))) : 0
                const yearName = t(index === 0 ? 'thisYear' : index === 1 ? 'nextYear' : 'yearAfterNext')
                return <div className="sin90-year-progress-item" key={index}>
                  <strong>{yearName}</strong>
                  <span>{plan?.target || '—'}</span>
                  <div className="sin90-progress-track" role="progressbar" aria-label={`${yearName} ${t('progress')}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}><span style={{ width: `${pct}%` }} /></div>
                  <small>{plan ? progressLabel(t, state?.status ?? 'on_track') : t('noPlan')}</small>
                </div>
              })}</div>
              <details className="sin90-plan-edit"><summary className="sin90-plan-edit-toggle"><Icon name="edit" />{t('editPlans')}</summary><div className="sin90-direction-content">
                <div className="sin90-form-box sin90-form-row">
                  <TextField id={`${item.id}-goal-3y`} label={t('threeYearGoal')} value={item.goal_3y ?? ''} onChange={(event) => setDirections((rows) => rows.map((row) => row.id === item.id ? { ...row, goal_3y: event.target.value } : row))} />
                  <TextField id={`${item.id}-goal-from-year`} label={t('goalFromYear')} inputMode="numeric" value={item.goal_from_year ?? ''} onChange={(event) => setDirections((rows) => rows.map((row) => row.id === item.id ? { ...row, goal_from_year: event.target.value ? Number(event.target.value) : null } : row))} />
                  <Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'updateDirection', id: item.id, goal3y: item.goal_3y || null, goalFromYear: item.goal_from_year ?? null })}>{t('save')}</Button>
                </div>
                <ul className="sin90-list">{shown.map((plan) => {
                  const state = progress.find((row) => row.plan_id === plan.id)
                  return <li key={plan.id} className="sin90-plan-row">
                    <strong className="sin90-row-title">{t(`period.${plan.kind}`)} · {plan.period}</strong>
                    <div className="sin90-form-row">
                      <TextField id={`${plan.id}-target-edit`} label={t('planTarget')} value={planEdits[plan.id]?.target ?? plan.target} onChange={(event) => setPlanEdits((rows) => ({ ...rows, [plan.id]: { target: event.target.value, metricTarget: rows[plan.id]?.metricTarget ?? String(plan.metric_target ?? '') } }))} />
                      <TextField id={`${plan.id}-metric-edit`} label={t('metricTarget')} inputMode="numeric" value={planEdits[plan.id]?.metricTarget ?? String(plan.metric_target ?? '')} onChange={(event) => setPlanEdits((rows) => ({ ...rows, [plan.id]: { target: rows[plan.id]?.target ?? plan.target, metricTarget: event.target.value } }))} />
                    </div>
                    <div className="sin90-actions">
                      <Badge tone={progressTone(state?.status)}>{progressLabel(t, state?.status ?? 'on_track')}{state?.status === 'at_risk' ? ` · ${t('missWeeks', { weeks: state.miss_streak })}` : ''}</Badge>
                      <Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'updatePeriodPlan', id: plan.id, target: planEdits[plan.id]?.target ?? plan.target, metricTarget: planEdits[plan.id]?.metricTarget === '' ? null : Number(planEdits[plan.id]?.metricTarget ?? plan.metric_target) })}>{t('save')}</Button>
                      <Button type="button" size="sm" variant="ghost" disabled={!enabled} onClick={() => write({ op: 'updatePeriodPlan', id: plan.id, status: 'dropped' })}>{t('drop')}</Button>
                    </div>
                  </li>
                })}</ul>
                <div className="sin90-form-box sin90-plan-form">
                  <Select id={`${item.id}-plan-kind`} label={t('planLevel')} value={planKind} onChange={(event) => { const next = event.target.value as typeof planKind; const now = new Date(); const year = now.getFullYear(); setPlanKind(next); setPlanPeriod(next === 'year' ? String(year) : next === 'half' ? `${year}-H${now.getMonth() < 6 ? 1 : 2}` : next === 'quarter' ? `${year}-Q${Math.floor(now.getMonth() / 3) + 1}` : `${year}-${String(now.getMonth() + 1).padStart(2, '0')}`); setPlanParent('') }}>{(['year','half','quarter','month'] as const).map((kind) => <option key={kind} value={kind}>{t(`period.${kind}`)}</option>)}</Select>
                  <TextField id={`${item.id}-plan-period`} label={t('planPeriod')} value={planPeriod} onChange={(event) => setPlanPeriod(event.target.value)} />
                  <Select id={`${item.id}-plan-parent`} label={t('planParent')} value={planParent} onChange={(event) => setPlanParent(event.target.value)}><option value="">{t('noParent')}</option>{parents.map((parent) => <option key={parent.id} value={parent.id}>{parent.period} · {parent.target}</option>)}</Select>
                  <TextField id={`${item.id}-new-plan-target`} label={t('planTarget')} value={planTarget} onChange={(event) => setPlanTarget(event.target.value)} />
                  <Select id={`${item.id}-plan-metric`} label={t('planMetric')} value={planMetric} onChange={(event) => setPlanMetric(event.target.value as typeof planMetric)}><option value="none">{t('noNumber')}</option><option value="count">{t('count')}</option><option value="minutes">{t('minuteUnit')}</option></Select>
                  <TextField id={`${item.id}-plan-metric-target`} label={t('metricTarget')} inputMode="numeric" value={planMetricTarget} onChange={(event) => setPlanMetricTarget(event.target.value)} />
                  <div className="sin90-plan-form-submit"><Button type="button" size="sm" disabled={!enabled || !planTarget.trim() || (planKind !== 'year' && !planParent)} onClick={() => write({ op: 'createPeriodPlan', directionId: item.id, kind: planKind, period: planPeriod, parentId: planParent || null, target: planTarget, metric: planMetric, metricTarget: planMetricTarget ? Number(planMetricTarget) : null })}><Icon name="plus" />{t('addPlan')}</Button></div>
                </div>
              </div></details>
            </li>
          })}</ul>
        </Card>
      })}</div>
      {groups.length === 0 && areas.length > 0 && <EmptyState description={t('noDirections')} action={null} />}
    </div>}

    {layer === 'rhythm' && <div className="sin90-view">
      <div className={`sin90-period-columns${periodPlans.every((plan) => plan.kind !== 'half') ? ' sin90-period-no-half' : ''}`}>{(['year', 'half', 'quarter', 'month'] as const).map((kind) => <Card key={kind} title={t(`period.${kind}`)} className={kind === 'half' && periodPlans.every((plan) => plan.kind !== kind) ? 'sin90-half-empty' : undefined}>
        <ul className="sin90-list">{periodPlans.filter((plan) => plan.kind === kind).map((plan) => { const status = progress.find((row) => row.plan_id === plan.id); return <li className="sin90-rhythm-plan" key={plan.id}>
          <div className="sin90-rhythm-direction" title={directions.find((item) => item.id === plan.direction_id)?.title ?? ''}>{directions.find((item) => item.id === plan.direction_id)?.title ?? ''}</div>
          <p className="sin90-rhythm-target">{plan.target}</p>
          <small className="sin90-rhythm-meta">{plan.metric_target !== null ? `${plan.metric_target}${plan.metric === 'minutes' ? ` ${t('minuteUnit')}` : ` ${t('count')}`} · ` : ''}{progressLabel(t, status?.status ?? 'on_track')}</small>
          {status?.status === 'at_risk' && <p className="sin90-risk">{t('missWeeks', { weeks: status.miss_streak })}</p>}
        </li> })}</ul>
        {periodPlans.every((plan) => plan.kind !== kind) && <p className="sin90-empty">{t('none')}</p>}
      </Card>)}</div>
      <Card title={t('weekColumn')} className="sin90-week-column" actions={week && weekNext(week.status) ? <Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'transitionWeek', id: week.id, to: weekNext(week.status) })}>{weekNext(week.status) === 'active' ? t('startWeek') : weekNext(week.status) === 'reviewing' ? t('reviewWeek') : t('closeWeek')}</Button> : !week ? <Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'createWeek', isoWeek: isoWeekUTC(new Date()) })}><Icon name="plus" />{t('openWeek')}</Button> : undefined}>{renderWeek()}</Card>
    </div>}

    {layer === 'review' && <div className="sin90-cols2 sin90-view">
      <div className="sin90-stack">
        <CompletionMaterial revision={today} enabled={enabled} write={write} />
        <Card title={t('recentReviews')} actions={<Button type="button" size="sm" disabled={!enabled || reviews.some((review) => isWeeklyReviewKind(review.kind) && review.period === isoWeekUTC(new Date()))} onClick={() => write({ op: 'createWeeklyReview', isoWeek: isoWeekUTC(new Date()) })}>{t('startWeeklyReview')}</Button>}>
          {reviews.length === 0 ? <p className="sin90-empty">{t('none')}</p> : reviews.map((review) => <article className="sin90-proposal" key={review.id}>
            <div className="sin90-tags"><Badge>{reviewKindLabel(t, review.kind)}</Badge><span className="sin90-meta">{review.period}</span><Badge tone={review.status === 'pending' ? 'warning' : review.status === 'accepted' || review.status === 'completed' || review.status === 'complete' ? 'success' : 'neutral'}>{reviewLabel(t, review.status)}</Badge></div>
            {review.body && <p className="sin90-review-body">{review.body}</p>}
            {isWeeklyReviewKind(review.kind) && review.status === 'draft' && <div className="sin90-actions"><Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'aiSummarize', reviewId: review.id })}><Icon name="spark" />{t('summarizeReview')}</Button></div>}
          </article>)}
          {pending.map((proposal) => proposalCard(proposal, true))}
        </Card>
      </div>
      <div className="sin90-stack">
        <Card title={t('autoReview')}>
          <div className="sin90-form-stack">
            <label className="sin90-check-row"><input type="checkbox" checked={reviewSettings.auto} onChange={(event) => setReviewSettings((value) => ({ ...value, auto: event.target.checked }))} /> {t('autoReview')}</label>
            <div className="sin90-form-row">
              <Select label={t('frequency')} value={reviewSettings.cadence} onChange={(event) => setReviewSettings((value) => ({ ...value, cadence: event.target.value as Sin90ReviewSettings['cadence'] }))}><option value="weekly">{t('weekly')}</option><option value="monthly">{t('monthly')}</option></Select>
              <Select label={t('weekday')} value={String(reviewSettings.weekday)} onChange={(event) => setReviewSettings((value) => ({ ...value, weekday: Number(event.target.value) }))}>{[1,2,3,4,5,6,7].map((day) => <option key={day} value={day}>{t(day === 1 ? 'weekday.1' : day === 2 ? 'weekday.2' : day === 3 ? 'weekday.3' : day === 4 ? 'weekday.4' : day === 5 ? 'weekday.5' : day === 6 ? 'weekday.6' : 'weekday.7')}</option>)}</Select>
              <TextField label={t('hour')} inputMode="numeric" value={String(reviewSettings.hour)} onChange={(event) => setReviewSettings((value) => ({ ...value, hour: Number(event.target.value) }))} />
            </div>
            <div className="sin90-actions"><Button type="button" size="sm" disabled={!enabled} onClick={() => write({ op: 'putReviewSettings', ...reviewSettings })}>{t('save')}</Button></div>
          </div>
        </Card>
        <Card title={t('reviewImpact')}><div className="sin90-tags"><Badge>{t('impact.today')}</Badge><Badge>{t('impact.week')}</Badge><Badge>{t('impact.rhythm')}</Badge></div></Card>
      </div>
    </div>}
    {proposalsOpen && <div className="sin90-view"><Card title={t('proposals')} actions={<Button type="button" size="sm" variant="ghost" onClick={() => setProposalsOpen(false)}>{t('close')}</Button>}>{pending.map((proposal) => proposalCard(proposal, false))}</Card></div>}
  </main>
}
