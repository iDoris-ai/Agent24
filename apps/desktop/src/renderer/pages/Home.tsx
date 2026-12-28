import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { MachineFigure } from './home/MachineFigure'
import { ColumnFacts, ColumnSection, InColumn } from '../components/Columns'
import { Icon } from '../components/Icon'
import { Button, IconButton } from '../ui'
import './home/home.css'
import { useLocale, useT, type T } from '../i18n'
import { homeMessages } from './home/home.i18n'
import { appMessages } from '../App.i18n'
import { RecentActivity } from './home/RecentActivity'
import {
  STAGES, STATIONS, STATION_BY_ID, machineAt, stepTo, type MachineState, type StationId,
} from './home/machine-model'
import { DraftInbox, useDraftCount } from './chat/DraftInbox'
import { filtersOf } from './chat/filters'
import { getHistoryState, openConversation, subscribeHistory } from './chat/history'
import { useRunStatuses } from './chat/run-status'
import type { ChatHistoryPending, ChatHistorySummary } from '../../shared/chat-history'

type HomeKey = keyof typeof homeMessages.en

/** The readout caption for a machine state — the same words feed aria-valuetext. */
function captionOf(s: MachineState, t: T<HomeKey>): string {
  const source = t(s.stage === 'reply' ? `source.${s.source}.back` : `source.${s.source}`)
  return t(`stage.${s.stage}`, { source })
}

export interface HomePageProps {
  backendOk: boolean | null
  /** QA 0.6.1 §3c: the service daemon did not enrol this app (said instead of 「not answering」). */
  refusal?: { code: string; permanent: boolean } | null
  moduleCount: number
  defaultModel?: string | null
  onNavigate: (page: string) => void
}

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

function HomeMachine({
  backendOk, refusal, onNavigate,
}: {
  backendOk: boolean | null
  refusal: { code: string; permanent: boolean } | null
  onNavigate: (page: string) => void
}) {
  const [time, setTime] = useState(0)
  const [playing, setPlaying] = useState(() => !prefersReducedMotion())
  const [focus, setFocus] = useState<StationId | null>(null)
  const [picked, setPicked] = useState<StationId>('daemon')
  const status = backendOk === true ? 'online' : backendOk === false ? 'offline' : 'checking'
  const running = playing && status === 'online'
  const last = useRef<number | null>(null)
  const t = useT(homeMessages)
  const ta = useT(appMessages)
  const refused = status === 'offline' && refusal
    ? ta(refusal.permanent ? 'backend.refused' : 'backend.enrolRetrying', { code: refusal.code })
    : null

  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)')
    const onChange = (e: MediaQueryListEvent) => { if (e.matches) setPlaying(false) }
    mq.addEventListener?.('change', onChange)
    return () => mq.removeEventListener?.('change', onChange)
  }, [])

  useEffect(() => {
    if (!running || typeof requestAnimationFrame !== 'function') return
    let id = 0
    const tick = (now: number) => {
      if (last.current !== null) {
        const dt = Math.min(now - last.current, 100)
        setTime((v) => v + dt)
      }
      last.current = now
      id = requestAnimationFrame(tick)
    }
    id = requestAnimationFrame(tick)
    return () => { cancelAnimationFrame(id); last.current = null }
  }, [running])

  const s = machineAt(time)
  const step = (delta: number) => { setPlaying(false); setTime((v) => stepTo(v, delta)) }
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'ArrowRight') step(1)
    else if (e.key === 'ArrowLeft') step(-1)
    else if (e.key === 'Home') { setPlaying(false); setTime((v) => stepTo(v, -machineAt(v).stageIndex)) }
    else if (e.key === 'End') { setPlaying(false); setTime((v) => stepTo(v, STAGES.length - 1 - machineAt(v).stageIndex)) }
    else if (e.key === ' ') setPlaying((p) => !p)
    else return
    e.preventDefault()
  }

  const shown = STATION_BY_ID[focus ?? picked]
  const caption = status === 'online'
    ? captionOf(s, t)
    : refused !== null ? (refusal?.permanent ? `${refused} — ${ta('backend.refusedHint')}` : refused)
      : status === 'offline' ? t('readout.offline') : t('readout.checking')

  return (
    <div className="home-machine">
      <div
        className="home-figure"
        tabIndex={0}
        role="slider"
        aria-label={t('figure.label')}
        aria-valuemin={1}
        aria-valuemax={STAGES.length}
        aria-valuenow={s.stageIndex + 1}
        aria-valuetext={status === 'online' ? t('readout.aria', { step: s.stageIndex + 1, total: STAGES.length, caption }) : caption}
        onKeyDown={onKey}
      >
        <div className="home-figure-label" aria-hidden="true">{t('figure.label')}</div>
        <MachineFigure state={s} status={status} focus={focus} onFocus={setFocus} onPick={setPicked} label={t('figure.svgLabel')} />
      </div>

      <aside className="home-panel">
        <div className={`home-readout is-${status}`}>
          <div className="home-readout-head">
            <span className="home-step">{status === 'online' ? `${s.stageIndex + 1} / ${STAGES.length}` : '— / —'}</span>
            <span className="home-run">{t('readout.run', { n: s.runNo + 1 })}</span>
          </div>
          <div className="home-caption" aria-live={playing && status === 'online' ? 'off' : 'polite'}>{caption}</div>
          <div className="home-progress" aria-hidden="true">
            {STAGES.map((st, i) => (
              <span key={st.id} className={i < s.stageIndex ? 'done' : i === s.stageIndex ? 'now' : ''} />
            ))}
          </div>
          <div className="home-controls">
            <IconButton type="button" size="sm" onClick={() => step(-1)} aria-label={t('ctl.prev')}><Icon name="back" size={14} /></IconButton>
            <Button type="button" size="sm" onClick={() => setPlaying((p) => !p)} disabled={status !== 'online'}>
              <Icon name={playing ? 'pause' : 'play'} size={14} />
              {playing ? t('ctl.pause') : t('ctl.play')}
            </Button>
            <IconButton type="button" size="sm" onClick={() => step(1)} aria-label={t('ctl.next')}><Icon name="chevronRight" size={14} /></IconButton>
          </div>
        </div>

        <ol className="home-legend">
          {STATIONS.map((st) => (
            <li key={st.id}>
              <button
                type="button"
                className={`${status === 'online' && s.lit.includes(st.id) ? 'is-lit' : ''}${shown.id === st.id ? ' is-focus' : ''}`}
                onMouseEnter={() => setFocus(st.id)}
                onMouseLeave={() => setFocus(null)}
                onClick={() => setPicked(st.id)}
              >
                <span className="home-legend-n">{st.n}</span>
                <span className="home-legend-name">{t(`st.${st.id}.name`)}</span>
                <span className="home-legend-sub">{t(`st.${st.id}.sub`)}</span>
              </button>
            </li>
          ))}
        </ol>

        <div className="home-detail">
          <div className="home-detail-name">{shown.n} · {t(`st.${shown.id}.name`)}</div>
          <p>{t(`st.${shown.id}.detail`)}</p>
          {shown.page && (
            <Button type="button" size="sm" onClick={() => onNavigate(shown.page!)}>{t('detail.open')}</Button>
          )}
        </div>
      </aside>
    </div>
  )
}

function waitingOnYou(items: ChatHistorySummary[], statuses: ReadonlyMap<string, string>): ChatHistorySummary[] {
  return items.filter(item =>
    item.archived_at == null
    && filtersOf(item, id => statuses.get(id)).has('mine'))
}

/** Real pending copy only. A label that repeats the conversation title is omitted. */
function pendingLabel(pending: ChatHistoryPending, title: string): string | null {
  const label = pending.label.trim()
  if (!label || label === title) return null
  return label
}

/**
 * Overview: availability, confirmations, and recent tasks. The machine
 * figure stays inside the guide and is mounted only while that guide is open.
 */
export default function HomePage({ backendOk, refusal = null, moduleCount, defaultModel, onNavigate }: HomePageProps) {
  const [guideOpen, setGuideOpen] = useState(false)
  const status = backendOk === true ? 'online' : backendOk === false ? 'offline' : 'checking'
  const t = useT(homeMessages)
  const ta = useT(appMessages)
  const when = new Intl.DateTimeFormat(useLocale(), { dateStyle: 'short', timeStyle: 'short' })
  const history = useSyncExternalStore(subscribeHistory, getHistoryState)
  const runIds = history.items.flatMap(item => item.archived_at == null ? item.tasks.map(task => task.run_id) : [])
  const statuses = useRunStatuses(runIds)
  const refused = status === 'offline' && refusal
    ? ta(refusal.permanent ? 'backend.refused' : 'backend.enrolRetrying', { code: refusal.code })
    : null
  const daemonLabel = status === 'online'
    ? t('live.running')
    : refused ?? (status === 'offline' ? t('live.offline') : t('live.checking'))
  const online = status === 'online'
  const mine = online ? waitingOnYou(history.items, statuses) : []
  const draftCount = useDraftCount()
  const count = mine.length + draftCount

  const openConfirm = (id: string) => {
    onNavigate('assistant')
    openConversation(id)
  }

  return (
    <div className="content home-page">
      <header className="home-intro">
        <h1>{t('page.title')}</h1>
        <p>{t('page.brief')}</p>
      </header>

      <InColumn side="right">
        <ColumnSection title={t('column.status')}>
          <ColumnFacts rows={[
            [t('live.engine'), <span key="engine" className={online ? 'is-ok' : undefined}>{daemonLabel}</span>],
            [t('live.modules'), online ? t('live.moduleCount', { n: moduleCount }) : '—'],
            [t('live.defaultModel'), online ? (defaultModel ?? '—') : '—'],
          ]} />
        </ColumnSection>
      </InColumn>

      <div className="home-overview-grid">
        <section className="home-panel-card home-confirmations" aria-labelledby="home-confirm-heading">
          <header className="home-card-head">
            <div className="home-card-titles">
              <div className="home-card-title-row">
                <h2 id="home-confirm-heading">{t('confirm.title')}{online && count > 0 ? <span className="ui-badge home-confirm-count">{count}</span> : null}</h2>
              </div>
              <p>{t('confirm.sub')}</p>
            </div>
          </header>
          {online && draftCount > 0 && <DraftInbox />}
          {!online ? <p className="home-empty">{t('confirm.unavailable')}</p> : count === 0 ? <p className="home-empty">{t('confirm.empty')}</p> : mine.map((item, index) => {
            const notes = item.pending.flatMap(pending => {
              const label = pendingLabel(pending, item.title)
              return label || pending.at ? [{ id: pending.id, label, at: pending.at }] : []
            })
            const askedAt = notes.map(note => note.at).find(at => Number.isFinite(Date.parse(at)))
            return (
            <div className="home-confirm-item" key={item.id}>
              <span className="home-confirm-icon" aria-hidden="true"><Icon name="shield" /></span>
              <div className="home-confirm-body">
              <h3>{item.title}</h3>
              {notes.map(note => note.label ? <p className="home-confirm-label" key={note.id}>{note.label}</p> : null)}
              {/* VI: one solid gold on the page, the first thing waiting on the user. */}
              <Button
                type="button"
                variant={index === 0 ? 'primary' : 'secondary'}
                className="home-confirm-open"
                disabled={history.busy}
                onClick={() => openConfirm(item.id)}
              >{t('confirm.open')}</Button>
              {askedAt ? <time className="home-confirm-time" dateTime={askedAt}>{when.format(new Date(askedAt))}</time> : null}
              </div>
            </div>
            )
          })}
        </section>
        <RecentActivity backendOk={backendOk} onNavigate={onNavigate} />
      </div>

      <details className="home-guide" onToggle={(e) => setGuideOpen(e.currentTarget.open)}>
        <summary>
          <span className="home-guide-icon" aria-hidden="true"><Icon name="info" /></span>
          <span>
            <b>{t('guide.title')}</b>
            <small>{t('guide.sub')}</small>
          </span>
        </summary>
        {guideOpen && (
          <>
            <p className="home-guide-hint">{t('page.sub')}</p>
            <HomeMachine backendOk={backendOk} refusal={refusal} onNavigate={onNavigate} />
          </>
        )}
      </details>
    </div>
  )
}
