import { useState, useEffect, useCallback, useContext, useId, useMemo, useRef, useSyncExternalStore } from 'react'
import {
  listSchedules,
  createSchedule,
  deleteSchedule,
  ScheduleDeleteError,
  updateSchedule,
  runScheduleNow,
  type Schedule,
  type ScheduleSpec,
  type DisabledBy,
} from './agent/api'
import { previewNextFire, formatPreview, type ScheduleSpecInput } from './schedule/cronPreview'
import { formatDateTime, useT, useLocale, type T } from '../i18n'
import { schedulesMessages } from './Schedules.i18n'
import { CapabilitiesContext } from '../capabilities/types'
import { getHistoryState, openConversation, subscribeHistory } from './chat/history'
import { Badge, Button, Dialog, ErrorNotice, IconButton, PageHeader } from '../ui'
import { Icon } from '../components/Icon'
import { ToolGroup, ToolNotice } from './toolParts'

type SchedKey = keyof typeof schedulesMessages.en

type SpecType = 'cron' | 'every' | 'at'

/** A `datetime-local` value (`YYYY-MM-DDTHH:mm`, this machine's local time)
 *  as the UTC ISO 8601 the daemon takes (`…Z`, whole seconds); '' when there
 *  is none. The daemon stays authoritative for the time it stores. */
function localToIso(value: string): string {
  const at = value ? new Date(value) : null
  return at && !Number.isNaN(at.getTime()) ? at.toISOString().replace(/\.\d{3}Z$/, 'Z') : ''
}

function buildSpec(type: SpecType, expr: string, tz: string, secs: string, ts: string): ScheduleSpec {
  if (type === 'cron') return { type: 'cron', expr, tz: tz.trim() || null }
  if (type === 'every') return { type: 'every', secs: Number(secs) }
  return { type: 'at', ts }
}

/** M4 A6: a schedule's runs go to a conversation of its own (A5, main's
 *  schedule-conversations.ts); its entry, once it has one. Asked again as
 *  the list of conversations changes: the first run starts it. */
function ScheduleHome({ scheduleId, label }: { scheduleId: string; label: string }) {
  const { open } = useContext(CapabilitiesContext)
  const { items } = useSyncExternalStore(subscribeHistory, getHistoryState)
  const [home, setHome] = useState<string | null>(null)
  useEffect(() => {
    let live = true
    void window.agent24?.chatHistory?.ofSchedule?.(scheduleId)
      .then(id => { if (live) setHome(id) })
      .catch(() => { if (live) setHome(null) })
    return () => { live = false }
  }, [scheduleId, items])
  if (home === null) return null
  return (
    <Button type="button" size="sm" onClick={() => { openConversation(home); open('assistant', 'other') }}>
      {label}
    </Button>
  )
}

export default function SchedulesPage() {
  const t = useT(schedulesMessages)
  const locale = useLocale()
  const [schedules, setSchedules] = useState<Schedule[]>([])
  const [operationError, setOperationError] = useState<string | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [clearing, setClearing] = useState(false)
  const [confirmingClear, setConfirmingClear] = useState(false)
  const [notice, setNotice] = useState<string | null>(null)
  const [showFired, setShowFired] = useState(false)
  const formId = useId()
  const typeId = useId()

  // Create form state
  const [name, setName] = useState('')
  const [prompt, setPrompt] = useState('')
  const [specType, setSpecType] = useState<SpecType>('cron')
  const [expr, setExpr] = useState('0 8 * * *')
  const [tz, setTz] = useState('UTC')
  const [secs, setSecs] = useState('3600')
  const [ts, setTs] = useState('')
  const [atLocal, setAtLocal] = useState('')

  // Monotonic request token: only the latest refresh's result may land, so a
  // slow poll can't overwrite fresher post-mutation state (review C7).
  const reqSeq = useRef(0)
  const refresh = useCallback(() => {
    const seq = ++reqSeq.current
    listSchedules()
      .then((s) => {
        if (seq !== reqSeq.current) return // a newer refresh superseded this one
        setSchedules(s)
        setRefreshError(null)
      })
      .catch((e: unknown) => {
        if (seq !== reqSeq.current) return
        setRefreshError(e instanceof Error ? e.message : String(e))
      })
  }, [])

  useEffect(() => {
    refresh()
    const timer = setInterval(refresh, 5000)
    return () => clearInterval(timer)
  }, [refresh])

  // A 1-Hz clock so the preview (especially `at`) stays live as time passes,
  // not only when the form changes.
  const [nowTick, setNowTick] = useState(() => Date.now())
  useEffect(() => {
    const t = setInterval(() => setNowTick(Date.now()), 1000)
    return () => clearInterval(t)
  }, [])

  // Live next-fire preview (recomputed on form change AND each clock tick)
  const preview = useMemo(() => {
    const specInput: ScheduleSpecInput = {
      type: specType,
      expr,
      tz,
      secs: Number(secs),
      ts,
    }
    return previewNextFire(specInput, new Date(nowTick))
    // locale is a dep because previewNextFire translates its messages
  }, [specType, expr, tz, secs, ts, nowTick, locale])

  const onCreate = async () => {
    setOperationError(null)
    setNotice(null)
    if (name.trim() === '' || prompt.trim() === '') {
      setOperationError(t('error.required'))
      return
    }
    if (preview.isError) {
      setOperationError(t('error.invalidSpec', { msg: preview.message ?? '' }))
      return
    }
    try {
      await createSchedule({
        name: name.trim(),
        spec: buildSpec(specType, expr, tz, secs, ts),
        action: { type: 'agent_run', prompt: prompt.trim() },
      })
      setName('')
      setPrompt('')
      setOperationError(null)
      setNotice(t('notice.created'))
      refresh()
    } catch (e: unknown) {
      setOperationError(e instanceof Error ? e.message : String(e))
    }
  }

  const onToggle = async (s: Schedule) => {
    setOperationError(null)
    setNotice(null)
    try {
      // `effective_enabled` reflects module suspend/system-disable on top of
      // `enabled`; older daemons never send it, so `?? enabled` keeps this
      // desktop build working against them (design §8.2/§13 1.2.2d).
      const eff = s.effective_enabled ?? s.enabled
      await updateSchedule(s.id, { enabled: !eff })
      refresh()
    } catch (e: unknown) {
      setOperationError(e instanceof Error ? e.message : String(e))
    }
  }

  const onDelete = async (id: string) => {
    setOperationError(null)
    setNotice(null)
    try {
      await deleteSchedule(id)
      refresh()
    } catch (e: unknown) {
      setOperationError(e instanceof Error ? e.message : String(e))
    }
  }

  const onClearFired = async (ids: string[]) => {
    if (clearing) return
    setOperationError(null)
    setNotice(null)
    setClearing(true)
    const results = await Promise.allSettled(ids.map(async (id) => {
      await deleteSchedule(id, { onlyIfCompleted: true })
      ++reqSeq.current
      setSchedules((rows) => rows.filter((row) => row.id !== id))
    }))
    const failed = results.filter((r) => r.status === 'rejected')
    if (failed.length > 0) {
      const reasons = [...new Set(failed.map(({ reason }: { reason: unknown }) => {
        if (reason instanceof ScheduleDeleteError) {
          if (reason.status === 409) return t('error.notCompleted')
          if (reason.status === 404) return t('error.notFound')
          if (reason.status === 401 || reason.status === 403) return t('error.permission')
          return t('error.service')
        }
        return t('error.connection')
      }))]
      setOperationError(t('error.clearFailed', { n: failed.length, reasons: reasons.join('；') }))
    } else {
      setNotice(t('notice.cleared', { n: ids.length }))
    }
    setClearing(false)
    setConfirmingClear(false)
    refresh()
  }

  const onRunNow = async (id: string) => {
    setOperationError(null)
    setNotice(null)
    try {
      // A module row's run_now returns a fire_id (delivered to the module,
      // no AgentRun happens), not a run_id — tell them apart by prefix
      // (design §8.2) so the notice never reads "已触发运行 undefined".
      const outcome = await runScheduleNow(id)
      setNotice(
        outcome.startsWith('fire_') ? t('notice.firedToModule', { id: outcome }) : t('notice.runTriggered', { id: outcome }),
      )
      refresh()
    } catch (e: unknown) {
      setOperationError(e instanceof Error ? e.message : String(e))
    }
  }

  const fired = schedules.filter(isFiredOneTime)
  const active = schedules.filter((x) => !isFiredOneTime(x))

  const renderRow = (s: Schedule) => {
    // `?? enabled` is the load-bearing forward-compat fallback (design
    // §8.2): an older daemon never sends `effective_enabled`, so this
    // desktop build must keep reading plain `enabled` for it.
    const eff = s.effective_enabled ?? s.enabled
    const reason = s.owner ? disabledReasonText(s.disabled_by, t) : null
    return (
      <li key={s.id} className={`tl-row${eff ? '' : ' tl-row--muted'}`}>
        <span className="tl-row-icon"><Icon name="clock" /></span>
        <div className="tl-row-main">
          <div className="tl-row-title">
            <span>{s.name}</span>
            {reason && <Badge tone={s.disabled_by === 'user' ? 'neutral' : 'warning'}>{reason}</Badge>}
            {s.consecutive_failures > 0 && (
              <Badge tone="warning">{t('item.failures', { n: s.consecutive_failures })}</Badge>
            )}
          </div>
          <div className="tl-row-desc sched-desc">
            <span>{specSummary(s.spec, t)}</span>
            {s.owner && <span>{t('item.fromModule', { module: s.owner.module })}</span>}
            <span>
              {s.next_run_at ? t('item.next', { at: formatDateTime(s.next_run_at) }) : t('item.noNext')}
              {s.last_run_at && t('item.last', { at: formatDateTime(s.last_run_at) })}
            </span>
            {/* `action` is null exactly when `owner` is set (design §8.1) —
                a module row has no AgentRun prompt to show, ever. */}
            {s.action === null && (
              <span>{t('item.handledBy', { module: s.owner?.module ?? t('item.unknownModule') })}</span>
            )}
          </div>
        </div>
        <div className="tl-row-side">
          <ScheduleHome scheduleId={s.id} label={t('item.openConversation')} />
          <Button type="button" size="sm" variant="ghost" onClick={() => onRunNow(s.id)}>
            {t('item.runNow')}
          </Button>
          <Button type="button" size="sm" variant="ghost" onClick={() => onToggle(s)}>
            {eff ? t('item.disable') : t('item.enable')}
          </Button>
          <IconButton type="button" size="sm" variant="ghost" aria-label={t('item.delete')} title={t('item.delete')} onClick={() => onDelete(s.id)}>
            <Icon name="trash" />
          </IconButton>
        </div>
      </li>
    )
  }

  const types: SpecType[] = ['cron', 'every', 'at']

  return (
    <div className="content tl-page">
      <PageHeader title={t('title')} subtitle={t('sub')} />

      {operationError && (
        <ErrorNotice message={operationError} actionLabel={t('error.close')} onAction={() => setOperationError(null)} className="sched-error" />
      )}
      {refreshError && <ToolNotice tone="danger" role="alert">{refreshError}</ToolNotice>}
      {notice && <ToolNotice tone="success" role="status">{notice}</ToolNotice>}

      {/* Create form */}
      <section className="tl-card tl-card--pad" aria-labelledby={formId}>
        <h2 className="tl-card-title" id={formId}>{t('form.title')}</h2>
        <div className="tl-field-row">
          <label className="tl-field">
            <span>{t('form.nameLabel')}</span>
            <input placeholder={t('form.namePlaceholder')} value={name} onChange={(e) => setName(e.target.value)} />
          </label>
          <label className="tl-field">
            <span>{t('form.promptLabel')}</span>
            <input placeholder={t('form.promptPlaceholder')} value={prompt} onChange={(e) => setPrompt(e.target.value)} />
          </label>
        </div>
        <div className="tl-field-row">
          <div className="tl-field">
            <span id={typeId}>{t('form.typeLabel')}</span>
            <div className="ui-segmented sched-types" role="group" aria-labelledby={typeId}>
              {types.map((st) => (
                <button key={st} type="button" aria-pressed={specType === st} onClick={() => setSpecType(st)}>
                  {t(`form.type.${st}`)}
                </button>
              ))}
            </div>
          </div>
          {specType === 'cron' && (
            <>
              <label className="tl-field">
                <span>{t('form.cronLabel')}</span>
                <input className="tl-mono" placeholder="0 8 * * *" value={expr} onChange={(e) => setExpr(e.target.value)} />
              </label>
              <label className="tl-field">
                <span>{t('form.tzLabel')}</span>
                <input placeholder="UTC" value={tz} onChange={(e) => setTz(e.target.value)} />
              </label>
            </>
          )}
          {specType === 'every' && (
            <label className="tl-field">
              <span>{t('form.secsLabel')}</span>
              <input type="number" placeholder={t('form.secsPlaceholder')} value={secs} onChange={(e) => setSecs(e.target.value)} />
            </label>
          )}
          {specType === 'at' && (
            <label className="tl-field">
              <span>{t('form.tsLabel')}</span>
              <input type="datetime-local" value={atLocal} onChange={(e) => { setAtLocal(e.target.value); setTs(localToIso(e.target.value)) }} />
            </label>
          )}
        </div>

        <div className="sched-form-foot">
          {/* Live preview */}
          <p className={`tl-hint${preview.isError ? ' tl-bad' : ''}`} data-testid="preview">
            {preview.isError ? (
              t('preview.next', { value: preview.message ?? '' })
            ) : preview.next ? (
              <>
                {t('preview.next', { value: formatPreview(preview.next) })}
                {preview.approximate && t('preview.approx')}
              </>
            ) : (
              t('preview.next', { value: preview.message ?? '' })
            )}
          </p>
          <Button type="button" variant="primary" onClick={onCreate}>
            {t('form.create')}
          </Button>
        </div>
      </section>

      {/* List */}
      <ToolGroup title={t('list.title')}>
        {active.length === 0 ? (
          <div className="tl-card"><p className="tl-empty">{t(schedules.length ? 'list.noActive' : 'list.empty')}</p></div>
        ) : (
          <ul className="tl-card tl-list">{active.map(renderRow)}</ul>
        )}
      </ToolGroup>

      {/* Fired one-time rows (e.g. the agent's self-wake): kept for audit, but
          folded away so they don't bury live schedules. */}
      {fired.length > 0 && (
        <div className="tl-card sched-fired">
          <div className="tl-row">
            <span className="tl-row-icon"><Icon name="checkCircle" /></span>
            <span className="tl-row-main tl-row-title">{t('fired.summary', { n: fired.length })}</span>
            <div className="tl-row-side">
              <Button type="button" size="sm" variant="ghost" disabled={clearing} onClick={() => setConfirmingClear(true)}>
                {t('fired.clear')}
              </Button>
              <Button type="button" size="sm" variant="ghost" aria-expanded={showFired} onClick={() => setShowFired((v) => !v)}>
                {showFired ? t('fired.collapse') : t('fired.expand')}
                <Icon name={showFired ? 'chevronUp' : 'chevronDown'} />
              </Button>
            </div>
          </div>
          {showFired && <ul className="tl-list sched-fired-list">{fired.map(renderRow)}</ul>}
        </div>
      )}
      {fired.length > 0 && confirmingClear && (
        <Dialog
          title={t('fired.clear')}
          closeLabel={t('error.close')}
          onClose={() => { if (!clearing) setConfirmingClear(false) }}
          actions={<>
            <Button type="button" variant="ghost" disabled={clearing} onClick={() => setConfirmingClear(false)}>{t('fired.cancel')}</Button>
            <Button type="button" variant="danger" disabled={clearing} onClick={() => onClearFired(fired.map((f) => f.id))}>
              {t('fired.confirmAction')}
            </Button>
          </>}
        >
          <p>{t('fired.confirm', { n: fired.length })}</p>
        </Dialog>
      )}
    </div>
  )
}

/** Older daemons without completed leave rows visible for safety. */
export function isFiredOneTime(s: Schedule): boolean {
  return !s.owner && s.completed === true
}

function disabledReasonText(by: DisabledBy | undefined, t: T<SchedKey>): string | null {
  switch (by) {
    case 'user':
      return t('disabled.user')
    case 'system':
      return t('disabled.system')
    case 'module':
      return t('disabled.module')
    default:
      return null
  }
}

function specSummary(spec: ScheduleSpec, t: T<SchedKey>): string {
  if (spec.type === 'cron') return `cron ${spec.expr}${spec.tz ? ` @${spec.tz}` : ''}`
  if (spec.type === 'every') return t('spec.every', { secs: spec.secs })
  return t('spec.at', { ts: spec.ts })
}
