import { useState, useEffect, useCallback, useRef } from 'react'
import { listRuns, cancelRun, createRun, type Run, type RunStatus } from './agent/api'
import { useLocale, useT } from '../i18n'
import { runsMessages } from './Runs.i18n'
import { userWords } from './chat/user-words'
import { groupRuns, matchesFilter, runSeconds, RUN_FILTERS, type RunFilter } from './runsView'
import { Icon } from '../components/Icon'
import { Button } from '../ui'
import { SettingsNotice } from './settings/parts'
import './runs.css'

const STATUS_LABELS: Record<RunStatus, 'status.queued' | 'status.running' | 'status.awaitingApproval' | 'status.completed' | 'status.failed' | 'status.cancelled'> = {
  queued: 'status.queued',
  running: 'status.running',
  awaiting_approval: 'status.awaitingApproval',
  completed: 'status.completed',
  failed: 'status.failed',
  cancelled: 'status.cancelled',
}

const FILTER_LABELS: Record<RunFilter, 'filter.all' | 'filter.active' | 'filter.failed' | 'filter.completed'> = {
  all: 'filter.all',
  active: 'filter.active',
  failed: 'filter.failed',
  completed: 'filter.completed',
}

/** A failed run whose model service was not ready reads as "try again
 *  shortly", the same advice a busy supervisor gets. SW-5: the kernel now
 *  answers `starting` / `unavailable` (503); the old iDoris codes may still
 *  appear and stay in the same class. */
const NOT_READY_CODES = new Set(['idoris_supervisor_busy', 'idoris_unavailable', 'idoris_starting', 'starting', 'unavailable'])

function isTerminal(s: RunStatus): boolean {
  return s === 'completed' || s === 'failed' || s === 'cancelled'
}

function formatStamp(iso: string, locale: string, opts: Intl.DateTimeFormatOptions): string {
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  try {
    return new Intl.DateTimeFormat(locale, opts).format(d)
  } catch {
    return iso
  }
}

function groupHeading(key: string, locale: string, t: (k: 'group.active' | 'group.today' | 'group.yesterday' | 'group.unknown') => string): string {
  if (key === 'active') return t('group.active')
  if (key === 'today') return t('group.today')
  if (key === 'yesterday') return t('group.yesterday')
  if (key === 'unknown') return t('group.unknown')
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(key)
  if (!m) return key
  const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]))
  try {
    return new Intl.DateTimeFormat(locale, { dateStyle: 'medium' }).format(d)
  } catch {
    return key
  }
}

function collapsedLine(prompt: string): string {
  return prompt.trim().replace(/\s+/g, ' ')
}

export default function RunsPage() {
  const t = useT(runsMessages)
  const locale = useLocale()
  const [runs, setRuns] = useState<Run[]>([])
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [filter, setFilter] = useState<RunFilter>('all')
  const [limit, setLimit] = useState(20)
  const [error, setError] = useState<string | null>(null)
  const [retrying, setRetrying] = useState(false)
  const retryInFlight = useRef(false)

  // Only the latest refresh's result may land (review C7 poll-race guard).
  const reqSeq = useRef(0)
  const refresh = useCallback(() => {
    const seq = ++reqSeq.current
    listRuns()
      .then((r) => {
        if (seq !== reqSeq.current) return
        setRuns(r)
        setError(null)
      })
      .catch((e: unknown) => {
        if (seq !== reqSeq.current) return
        setError(e instanceof Error ? e.message : String(e))
      })
  }, [])

  useEffect(() => {
    refresh()
    const timer = setInterval(refresh, 3000)
    return () => clearInterval(timer)
  }, [refresh])

  const onCancel = async (id: string) => {
    try {
      await cancelRun(id)
      refresh()
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  const onConfirmRerun = async (run: Run) => {
    if (retryInFlight.current) return
    retryInFlight.current = true
    setRetrying(true)
    try {
      const rerun = await createRun({
        prompt: run.input.prompt,
        model_override: run.input.model_override,
        mode: run.input.mode,
        workspace_id: run.input.workspace_id,
        session_id: run.session_id,
        headroom_confirmed: true,
      })
      reqSeq.current += 1
      setRuns(prev => [rerun, ...prev])
      onPickFilter('all')
      setSelectedId(rerun.id)
      setError(null)
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      retryInFlight.current = false
      setRetrying(false)
    }
  }

  const onPickFilter = (next: RunFilter) => {
    setFilter(next)
    setLimit(20)
  }

  const filtered = runs.filter((run) => matchesFilter(run.status, filter))
  // Unfinished runs lead, so an old one still waiting is never behind "Show more".
  const ordered = [...filtered.filter((r) => !isTerminal(r.status)), ...filtered.filter((r) => isTerminal(r.status))]
  const visible = ordered.slice(0, limit)
  const groups = groupRuns(visible)
  const remaining = filtered.length - visible.length

  return (
    <div className="content runs">
      <header className="runs-head">
        <h2>{t('title')}</h2>
        <p>{t('subtitle')}</p>
      </header>

      {error && <SettingsNotice className="runs-error" tone="danger" role="alert">{error}</SettingsNotice>}

      {runs.length > 0 && (
        <div className="runs-filters" role="group" aria-label={t('filter.label')}>
          {RUN_FILTERS.map((id) => {
            const count = runs.filter((run) => matchesFilter(run.status, id)).length
            const label = t(FILTER_LABELS[id])
            return (
              <button
                key={id}
                type="button"
                aria-pressed={filter === id}
                onClick={() => onPickFilter(id)}
              >
                {`${label} ${count}`}
              </button>
            )
          })}
        </div>
      )}

      {runs.length === 0 && (
        <div className="runs-empty">{t('list.empty')}</div>
      )}
      {runs.length > 0 && filtered.length === 0 && (
        <div className="runs-empty">{t('filter.empty')}</div>
      )}

      {groups.map((group) => (
        <section key={group.key} className="runs-group">
          <h3>{groupHeading(group.key, locale, t)}</h3>
          <div className="runs-card">
            {group.runs.map((run) => {
              const open = selectedId === run.id
              const words = userWords(run.input.prompt)
              const secs = runSeconds(run)
              const time = formatStamp(
                run.created_at,
                locale,
                group.key === 'active'
                  ? { dateStyle: 'short', timeStyle: 'short' }
                  : { hour: 'numeric', minute: '2-digit' },
              )
              const meta = [
                t(STATUS_LABELS[run.status]),
                time,
                secs != null
                  ? (secs < 60
                    ? t('duration.seconds', { s: secs })
                    : t('duration.minutes', { m: Math.floor(secs / 60), s: secs % 60 }))
                  : null,
                t('usage.short', { count: run.usage.total_tokens }),
              ].filter((part): part is string => part != null)
              const showFull = collapsedLine(run.input.prompt) !== words
              return (
                <div key={run.id} className={`run-item${open ? ' is-open' : ''}`}>
                  <button
                    type="button"
                    className="run-row"
                    data-state={run.status}
                    aria-expanded={open}
                    onClick={() => setSelectedId(open ? null : run.id)}
                  >
                    <span className="run-dot" data-state={run.status} />
                    <span className="run-row-body">
                      <span className="run-row-title">{words}</span>
                      <span className="run-row-meta">
                        <span className="run-row-meta-text">{meta.join(' · ')}</span>
                        {run.schedule_id ? (
                          <span className="run-clock" title={t('list.scheduled')}>
                            <Icon name="clock" size={12} />
                          </span>
                        ) : null}
                      </span>
                    </span>
                    <span className="run-chevron"><Icon name="chevronDown" size={12} /></span>
                  </button>
                  {open && (
                    <div className="run-detail">
                      <div className="run-detail-top">
                        <code>{run.id}</code>
                        {!isTerminal(run.status) && (
                          <Button type="button" variant="danger" size="sm" onClick={() => onCancel(run.id)}>
                            {t('detail.cancel')}
                          </Button>
                        )}
                      </div>
                      <div className="run-detail-block">
                        <span className="run-kicker">{t('detail.prompt')}</span>
                        {words}
                      </div>
                      {showFull && (
                        <details>
                          <summary>{t('detail.fullPrompt')}</summary>
                          <pre>{run.input.prompt}</pre>
                        </details>
                      )}
                      {run.output && (
                        <div className="run-detail-block">
                          <span className="run-kicker">{t('detail.output')}</span>
                          <div className="run-output">{run.output.text}</div>
                        </div>
                      )}
                      {run.status === 'failed' && run.error?.code === 'idoris_headroom_confirmation_required' ? (
                        <div className="run-detail-block">
                          <p>{t('headroom.explanation')}</p>
                          {run.input.knowledge_binding_id
                            ? <p>{t('headroom.hostOnly')}</p>
                            : <Button type="button" size="sm" disabled={retrying} onClick={() => void onConfirmRerun(run)}>{t('headroom.confirm')}</Button>}
                        </div>
                      ) : run.error && NOT_READY_CODES.has(run.error.code) ? (
                        <p role="status">{t('error.supervisorBusy')}</p>
                      ) : run.error && (
                        <div className="run-detail-error">
                          <strong>{t('detail.error', { code: run.error.code })}</strong> {run.error.message}
                        </div>
                      )}
                      <div className="run-detail-foot">
                        {t('detail.created', { date: formatStamp(run.created_at, locale, { dateStyle: 'short', timeStyle: 'medium' }) })}
                        {run.ended_at && ` · ${t('detail.ended', { date: formatStamp(run.ended_at, locale, { dateStyle: 'short', timeStyle: 'medium' }) })}`}
                        {' · '}
                        {t('usage.full', { count: run.usage.total_tokens })}
                      </div>
                    </div>
                  )}
                </div>
              )
            })}
          </div>
        </section>
      ))}

      {remaining > 0 && (
        <Button type="button" size="sm" className="runs-more" onClick={() => setLimit((n) => n + 20)}>
          {t('list.more', { count: remaining })}
        </Button>
      )}
    </div>
  )
}
