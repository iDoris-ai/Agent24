// KB-C2-03: the area the KnowledgeView is drawn over, in the same place as
// Design. The page only reports where that area is and the theme; main owns
// the view, its address and its isolation (main/knowledge-view.ts). The
// sidebar entry that opens this page comes with #1625.

import { useContext, useEffect, useRef, useState } from 'react'
import type { KnowledgeRepairCause, KnowledgeRepairReport, KnowledgeViewCitation, KnowledgeViewConfirmAsk, KnowledgeViewResult, KnowledgeViewState, KnowledgeViewTheme } from '../../shared/ipc-types'
import { CapabilitiesContext } from '../capabilities/types'
import { Icon } from '../components/Icon'
import { useSelfRepair } from '../components/useSelfRepair'
import { useT, type T } from '../i18n'
import { Button } from '../ui'
import { embedRect, onModalChange } from '../ui/modal'
import './frame.css'
import { knowledgeViewMessages } from './Knowledge.i18n'
import { KnowledgeSettings } from './settings/KnowledgeSettings'
import { handOffToAssistant } from './chat/handoff'
import { getHistoryState } from './chat/history'
import { KnowledgeEntryPanel, usePendingEntry } from './chat/knowledge-entry'
import { KnowledgeEntryDraftsBar, KnowledgeEntryDraftsPanel, useDraftsPanel } from './knowledge-entry-drafts'

/** The app shell marks light mode with `.app.light` (App.tsx). */
function currentTheme(el: HTMLElement | null): KnowledgeViewTheme {
  return el?.closest('.app')?.classList.contains('light') ? 'light' : 'dark'
}

type Shown = { kind: 'message'; key: string; reloadable: boolean } | null

/** Display only: what the state card leads with. Loading spins; not set up yet is neutral; the rest went wrong. */
function toneOf(key: string): 'loading' | 'setup' | 'error' {
  if (key === 'loading') return 'loading'
  if (SETTINGS_KEYS.has(key)) return 'setup'
  return 'error'
}

const CLOSED_CODES = new Set<string>(['crash_loop', 'session_rejected', 'revocation_mismatch', 'probe_failed', 'empty_scope', 'bridge_closed'])

/** Not bound yet, or Off: the way out is the connection settings on this page (KB-C1). */
const SETTINGS_KEYS = new Set(['unavailable.knowledge_off', 'unavailable.not_configured', 'closed.bridge_closed_final'])

/** Same shift as embedRect uses while a modal covers the native WebContentsView (ui/modal.ts). */
const PARKED_X = 20_000

/**
 * What main looks into before the user is asked anything. The other closings
 * are limits on a misbehaving page or a key that sees nothing (§9.2): the way
 * out of those is the user's.
 */
const REPAIRABLE = new Set(['closed.probe_failed', 'degraded.load_failed', 'degraded.session_unavailable', 'unavailable.knowledge_off', 'unavailable.not_configured'])

type ViewKey = keyof (typeof knowledgeViewMessages)['en']

function causeLine(report: KnowledgeRepairReport, t: T<ViewKey>): string {
  const { cause, local } = report
  if (cause === null) return t('repair.ok')
  if (local && (cause === 'unreachable' || cause === 'page_missing')) return t(`repair.${cause}_local`)
  return t(`repair.${cause}`)
}

function triedLine(report: KnowledgeRepairReport, t: T<ViewKey>): string {
  const step = (cause: KnowledgeRepairCause): string => {
    if (cause === 'local_starting' || cause === 'local_downloading') return t('repair.step.wait')
    if (cause === 'unreachable' || cause === 'unauthorized') return t(report.local ? 'repair.step.restart' : 'repair.step.retry')
    return t('repair.step.start')
  }
  const steps = [...new Set(report.tried.map(step))]
  return steps.length === 0 ? '' : t('repair.tried', { steps: steps.join(t('repair.step.join')) })
}

/** The one place to go for a cause the App cannot fix, if there is one. */
function nextFor(report: KnowledgeRepairReport): { kind: 'page'; target: string; label: ViewKey } | { kind: 'settings'; label: ViewKey } | null {
  switch (report.cause) {
    case 'local_embedding': return { kind: 'page', target: 'localModels', label: 'repair.openModels' }
    case 'local_unavailable':
    case 'unauthorized':
    case 'not_found': return { kind: 'settings', label: 'action.connectionSettings' }
    case 'unreachable': return report.local ? null : { kind: 'settings', label: 'action.connectionSettings' }
    default: return null
  }
}

function shownFor(result: KnowledgeViewResult | null, state: KnowledgeViewState | null): Shown {
  if (state) {
    if (state.state === 'loading') return { kind: 'message', key: 'loading', reloadable: false }
    if (state.state === 'degraded') return { kind: 'message', key: `degraded.${state.code}`, reloadable: state.code !== 'crashed' }
    // U6.6: past the third bridge closing only the connection settings on this page open it again.
    if (state.state === 'closed' && state.final) return { kind: 'message', key: 'closed.bridge_closed_final', reloadable: false }
    if (state.state === 'closed') return { kind: 'message', key: `closed.${state.code}`, reloadable: true }
    if (state.state === 'unavailable') return { kind: 'message', key: `unavailable.${state.code}`, reloadable: false }
    if (state.state === 'ready') return null
  }
  if (result && !result.ok && result.code !== 'superseded') {
    if (CLOSED_CODES.has(result.code)) return { kind: 'message', key: `closed.${result.code}`, reloadable: true }
    if (result.code === 'load_failed' || result.code === 'session_unavailable') return { kind: 'message', key: `degraded.${result.code}`, reloadable: true }
    return { kind: 'message', key: `unavailable.${result.code}`, reloadable: false }
  }
  return null
}

export default function KnowledgePage({ connectionSettingsRequest = 0 }: { connectionSettingsRequest?: number } = {}): JSX.Element {
  const t = useT(knowledgeViewMessages)
  const { open } = useContext(CapabilitiesContext)
  const hostRef = useRef<HTMLDivElement>(null)
  const settingsRef = useRef<HTMLElement>(null)
  // True while the connection settings must sit where the native view would be drawn.
  const coverRef = useRef(connectionSettingsRequest > 0)
  const viewRect = (host: HTMLElement) => {
    const rect = embedRect(host)
    return coverRef.current ? { ...rect, x: rect.x + PARKED_X } : rect
  }
  const [settingsOpen, setSettingsOpen] = useState(() => connectionSettingsRequest > 0)
  const [result, setResult] = useState<KnowledgeViewResult | null>(null)
  const [state, setState] = useState<KnowledgeViewState | null>(null)
  const [citation, setCitation] = useState<KnowledgeViewCitation>(null)
  const [confirmAsk, setConfirmAsk] = useState<Exclude<KnowledgeViewConfirmAsk, null> | null>(null)
  // KB-SOP-01a: a conversation the history list asked about ("沉淀为知识条目").
  const entry = usePendingEntry()
  // KB-SOP-01b-2: local drafts. Visible only while the three panels above are
  // closed; under one of them it stays mounted but hidden, so unsaved edits stay.
  const draftsPanel = useDraftsPanel()

  // M2 B1: the view's latest state, the last theme main was given (by show, a re-report or reload),
  // and the theme re-report the show effect owns (a no-op outside it).
  const viewState = useRef<KnowledgeViewState | null>(null)
  const sentTheme = useRef<KnowledgeViewTheme | null>(null)
  const reportTheme = useRef<() => void>(() => {})
  useEffect(() => window.agent24.knowledgeView.onState((next) => { viewState.current = next; setState(next) }), [])
  // A theme change held back while the view was not ready goes out once it is.
  useEffect(() => { if (state?.state === 'ready') reportTheme.current() }, [state])
  useEffect(() => window.agent24.knowledgeView.onCitation((next) => setCitation(next)), [])
  useEffect(() => window.agent24.knowledgeView.onConfirm((ask) => {
    setConfirmAsk(ask)
    // M4 A7: the dialog waits in the open conversation too (read only, never set here).
    if (ask) void window.agent24.knowledgeView.shown(ask.id, getHistoryState().activeId)
  }), [])

  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    let cancelled = false
    const syncBounds = (): void => {
      if (!cancelled) void window.agent24.knowledgeView.bounds(viewRect(host))
    }
    const observer = new ResizeObserver(syncBounds)
    observer.observe(host)
    const offModal = onModalChange(syncBounds)
    window.addEventListener('resize', syncBounds)
    sentTheme.current = currentTheme(host)
    void window.agent24.knowledgeView.show(viewRect(host), sentTheme.current).then(
      (r) => { if (!cancelled) setResult(r) },
      () => { if (!cancelled) setResult({ ok: false, code: 'window_unavailable' }) },
    )
    // M2 B1: a shell class change re-reports the theme when it differs from the last one sent.
    // Only while the view is ready: in any other state show() would load or rebuild the view
    // (a crash's backoff, a failed load), so the change waits for the next 'ready'.
    const shell = host.closest('.app')
    reportTheme.current = () => {
      const theme = currentTheme(host)
      if (cancelled || theme === sentTheme.current || viewState.current?.state !== 'ready') return
      sentTheme.current = theme
      void window.agent24.knowledgeView.show(viewRect(host), theme).then(
        (r) => { if (!cancelled) setResult(r) },
        () => { if (!cancelled) setResult({ ok: false, code: 'window_unavailable' }) },
      )
    }
    const themeObserver = new MutationObserver(() => reportTheme.current())
    if (shell) themeObserver.observe(shell, { attributes: true, attributeFilter: ['class'] })
    return () => {
      cancelled = true
      observer.disconnect()
      offModal()
      themeObserver.disconnect()
      reportTheme.current = () => {}
      window.removeEventListener('resize', syncBounds)
      void window.agent24.knowledgeView.hide()
    }
  }, [])

  const reload = (): void => {
    const host = hostRef.current
    if (!host) return
    setState(null)
    sentTheme.current = currentTheme(host)
    void window.agent24.knowledgeView.reload(viewRect(host), sentTheme.current).then(setResult, () => setResult({ ok: false, code: 'window_unavailable' }))
  }

  const acceptConfirm = (id: string): void => {
    void window.agent24.knowledgeView.answer(id, true)
    open('assistant', 'other')
    setConfirmAsk(null)
  }
  const declineConfirm = (id: string): void => {
    void window.agent24.knowledgeView.answer(id, false)
    setConfirmAsk(null)
  }

  const shown = shownFor(result, state)
  const { repair, retry } = useSelfRepair<KnowledgeRepairReport>(
    shown && REPAIRABLE.has(shown.key) ? shown.key : null,
    (manual) => window.agent24.knowledge?.repair?.(manual) ?? null,
    reload,
  )
  const repairing = shown !== null && REPAIRABLE.has(shown.key) && repair.state === 'running'
  // Off is not a fault: the message for it already says what to do.
  const report = shown !== null && REPAIRABLE.has(shown.key) && repair.state === 'done' && repair.report.cause !== 'off' ? repair.report : null
  const next = report && nextFor(report)
  const handOff = (): void => {
    if (!report) return
    handOffToAssistant(t('repair.handOffText', { cause: causeLine(report, t), tried: triedLine(report, t) }))
    open('assistant', 'other')
  }
  const embedReady = state?.state === 'ready'
  // Not set up or broken: the settings are already on this page. While the embedded page is up, the header opens them.
  const showSettings = settingsOpen || (shown !== null && toneOf(shown.key) !== 'loading')
  coverRef.current = showSettings
  useEffect(() => {
    if (connectionSettingsRequest > 0) setSettingsOpen(true)
  }, [connectionSettingsRequest])
  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    void window.agent24.knowledgeView.bounds(viewRect(host))
  }, [showSettings])
  useEffect(() => {
    if (!showSettings || connectionSettingsRequest === 0) return
    settingsRef.current?.scrollIntoView?.({ block: 'nearest' })
    settingsRef.current?.focus()
  }, [showSettings, connectionSettingsRequest])
  const focusSettings = (): void => {
    const el = settingsRef.current
    if (!el) return
    el.scrollIntoView?.({ block: 'nearest' })
    el.focus()
  }
  return (
    <div className="knowledge-page">
      {embedReady && (
        <div className="knowledge-toolbar">
          <Button type="button" variant={settingsOpen ? undefined : 'ghost'} onClick={() => setSettingsOpen((openNow) => !openNow)}>
            {settingsOpen ? t('action.back') : t('action.connectionSettings')}
          </Button>
        </div>
      )}
      <div ref={hostRef} className={showSettings ? 'knowledge-host knowledge-host--settings' : 'knowledge-host'}>
        {shown && repairing && (
          <div className="knowledge-message frame-state" role="status">
            <span className="frame-spinner frame-spinner--large" aria-hidden="true" />
            <div className="frame-state-text">{t('repair.running')}</div>
          </div>
        )}
        {report && (
          <div className="knowledge-message frame-state" role="status">
            <span className="frame-state-icon frame-state-icon--danger" aria-hidden="true"><Icon name="warning" size={20} /></span>
            <div className="frame-state-text">{causeLine(report, t)}</div>
            {report.tried.length > 0 && <div className="frame-state-text frame-state-note">{triedLine(report, t)}</div>}
            <div className="frame-state-actions">
              {next?.kind === 'page' && <Button type="button" variant="primary" onClick={() => open(next.target, 'other')}>{t(next.label)}</Button>}
              {next?.kind === 'settings' && <Button type="button" variant="primary" onClick={focusSettings}>{t(next.label)}</Button>}
              <Button type="button" variant={next ? undefined : 'primary'} onClick={retry}><Icon name="refresh" size={14} />{t('repair.again')}</Button>
              <Button type="button" onClick={handOff}><Icon name="chat" size={14} />{t('repair.handOff')}</Button>
            </div>
          </div>
        )}
        {shown && !repairing && !report && (
          <div className="knowledge-message frame-state" role="status">
            {toneOf(shown.key) === 'loading'
              ? <span className="frame-spinner frame-spinner--large" aria-hidden="true" />
              : <span className={`frame-state-icon${toneOf(shown.key) === 'error' ? ' frame-state-icon--danger' : ''}`} aria-hidden="true"><Icon name={toneOf(shown.key) === 'error' ? 'warning' : 'book'} size={20} /></span>}
            <div className="frame-state-text">{t(shown.key as Parameters<typeof t>[0])}</div>
            {shown.reloadable && <Button type="button" variant="primary" onClick={reload}><Icon name="refresh" size={14} />{t('action.reload')}</Button>}
          </div>
        )}
        {showSettings && (
          <section ref={settingsRef} id="knowledge-connection-settings" className="knowledge-connection" tabIndex={-1} aria-label={t('action.connectionSettings')}>
            <KnowledgeSettings />
          </section>
        )}
      </div>
      {entry && <KnowledgeEntryPanel ask={entry} />}
      {!entry && confirmAsk && (
        <section className="knowledge-confirm" role="dialog" aria-modal="false">
          <p className="knowledge-confirm-count">{t('confirm.count', { count: confirmAsk.count })}</p>
          <ul className="knowledge-confirm-titles">
            {confirmAsk.titles.map((title, index) => (
              <li key={index}>{title ?? t('citation.untitled')}</li>
            ))}
          </ul>
          <div className="knowledge-panel-actions">
            <Button type="button" variant="primary" size="sm" onClick={() => acceptConfirm(confirmAsk.id)}>{t('confirm.accept')}</Button>
            <Button type="button" variant="ghost" size="sm" onClick={() => declineConfirm(confirmAsk.id)}>{t('confirm.decline')}</Button>
          </div>
        </section>
      )}
      {!entry && !confirmAsk && citation && (
        <aside className="knowledge-citation" aria-label={t('citation.title')}>
          <div className="knowledge-citation-title">{citation.title ?? t('citation.untitled')}</div>
          <div className="knowledge-citation-text">{citation.text}</div>
          <div className="knowledge-panel-actions">
            <Button type="button" size="sm" onClick={() => setCitation(null)}>{t('citation.dismiss')}</Button>
          </div>
        </aside>
      )}
      {/* Kept mounted while another panel is on top, so its unsaved edits stay. */}
      {draftsPanel && <KnowledgeEntryDraftsPanel hidden={Boolean(entry || confirmAsk || citation)} />}
      {!entry && !confirmAsk && !citation && !draftsPanel && <KnowledgeEntryDraftsBar />}
    </div>
  )
}
