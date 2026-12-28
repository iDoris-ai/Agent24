import { lazy, Suspense, useContext, useEffect, useMemo, useRef, useState } from 'react'
import type { Agent24API } from '../main/preload'
import type { DaemonStartupFailure } from '../shared/ipc-types'

declare global {
  interface Window { agent24: Agent24API }
}
import ChatPage from './pages/Chat'
import { chatMessages } from './pages/Chat.i18n'
import { ErrorNotice } from './ui'
import type { ChatHistoryRecord } from '../shared/chat-history'
import { loadConversation, openConversation, registerChatPage } from './pages/chat/history'
import { DraftProvider } from './pages/chat/DraftInbox'
import { ProactiveBanner } from './pages/chat/ProactiveBanner'
import { useSeeingOpenConversation } from './pages/chat/proactive'
import HomePage from './pages/Home'
import { listOsModules } from './pages/agent/api'
import SchedulesPage from './pages/Schedules'
import CommunicationPage from './pages/comm/Communication'
import VoicePanel from './pages/voice/VoicePanel'
import CreativePage from './pages/Creative'
import KnowledgePage from './pages/Knowledge'
import MemoryPage from './pages/Memory'
import DocumentsPage from './pages/documents/Documents'
import ArkPage from './pages/ark/ArkPage'
import { Sidebar } from './capabilities/Sidebar'
import { AppUpdateBadge } from './components/AppUpdate'
import { Breadcrumb } from './capabilities/Breadcrumb'
import { CapabilityPage } from './capabilities/CapabilityPage'
import CapabilitiesPage from './pages/Capabilities'
import { useCapabilityStatus } from './capabilities/useCapabilityStatus'
import { revokeKernelConsent } from './kernel-consent/kernelConsentApi'
import { CapabilitiesProvider, NavPrefsProvider, useCapabilityRoute } from './capabilities/providers'
import { CapabilitiesContext, NavPrefsContext } from './capabilities/types'
import { capabilitiesMessages } from './capabilities/capabilities.i18n'
import { BrandMark, Wordmark } from './components/Brand'
import { useT } from './i18n'
import { appMessages } from './App.i18n'
import { Button, Notice } from './ui'
import { SidebarSearch } from './components/SidebarSearch'
import { ColumnsContext } from './components/Columns'
import { Icon } from './components/Icon'
import { WindowNav } from './components/WindowNav'
import { useNavigation } from './nav/useNavigation'
import { StartupPending, type StartupPendingProps } from './startup/StartupPending'
import { CHAT_DEFAULT_MODEL_EVENT, shellHealthDelayMs } from './shell-status'

// UI-38: these pages, and the model panels only they use, stay out of the first screen.
const ModelsPage = lazy(() => import('./pages/Models'))
const SettingsPage = lazy(() => import('./pages/Settings'))

/** ME4-desktop-model-ui: `GET /api/v1/models`'s `default_model` field
 * (`rust/apps/agent24d/src/routes.rs`) — the daemon's own `DEFAULT_MODEL`
 * (`agent24-models::router::ModelRouter::from_env`), not a client-side guess.
 * `null`/missing/non-string all mean "the daemon has none to report" —
 * exported for its unit test. */
/** A database newer than this binary (migration applied, then missing here). */
export function daemonStartupHint(failure: { error: string } | null | undefined): 'migration_newer' | null {
  if (!failure) return null
  const error = failure.error
  if (/migration/i.test(error) && /previously applied/i.test(error) && /missing/i.test(error)) return 'migration_newer'
  return null
}

export function extractDaemonDefaultModel(res: { ok: boolean; data: unknown }): string | null {
  if (!res.ok) return null
  const data = res.data as { default_model?: unknown } | null
  const dm = data?.default_model
  return typeof dm === 'string' && dm.trim() !== '' ? dm : null
}

function BackendOffline({ failure, reasonOpen, onToggleReason, onRetry }: {
  failure: DaemonStartupFailure | null
  reasonOpen: boolean
  onToggleReason: () => void
  onRetry: () => void
}): JSX.Element {
  const t = useT(appMessages)
  const hint = daemonStartupHint(failure)
  const raw = failure ? (failure.error || failure.code) : ''
  return (
    <>
      <span title={failure ? raw : undefined}>{failure ? t('backend.startFailed') : t('backend.offline')}</span>
      {failure && (
        <span className="backend-failure">
          {hint === 'migration_newer' && <span className="backend-failure-hint" title={raw}>{t('backend.migrationNewer')}</span>}
          <button type="button" className="backend-failure-toggle" aria-expanded={reasonOpen} title={raw} onClick={onToggleReason}>
            {t('backend.reason')}
          </button>
          {reasonOpen && <span className="backend-failure-raw">{raw}</span>}
        </span>
      )}
      <button type="button" className="backend-retry" onClick={onRetry}>{t('backend.retry')}</button>
    </>
  )
}

// VI-04: the macOS traffic lights sit over the sidebar's top-left (hiddenInset).
const isMacPlatform = (): boolean => typeof navigator !== 'undefined' && navigator.platform.startsWith('Mac')

export function App({ rememberPage = false, backendReady = true, startup = null }: {
  rememberPage?: boolean
  /** Business pages and daemon reads wait until this is true. The shell does not. */
  backendReady?: boolean
  startup?: Omit<StartupPendingProps, 'pageTitle'> | null
} = {}): JSX.Element {
  return (
    <CapabilitiesProvider rememberPage={rememberPage} daemonReady={backendReady}>
      <DraftProvider ready={backendReady}>
        <NavPrefsProvider><AppShell backendReady={backendReady} startup={startup} /></NavPrefsProvider>
      </DraftProvider>
    </CapabilitiesProvider>
  )
}

function AppShell({ backendReady, startup }: {
  backendReady: boolean
  startup: Omit<StartupPendingProps, 'pageTitle'> | null
}): JSX.Element {
  const { route, navigate } = useCapabilityRoute()
  const { defs, open } = useContext(CapabilitiesContext)
  const { prefs } = useContext(NavPrefsContext)
  const selected = route.kind === 'capability' ? defs.find(d => d.id === route.id) : undefined
  const page = route.kind === 'page' ? route.page : selected?.page
  const c = useT(capabilitiesMessages)
  const statusFor = useCapabilityStatus(backendReady && page === 'capabilities')
  // M6 C2: the open conversation is seen while the main chat shows and the
  // window has the focus (docs/ui/ASSISTANT-C.md §7).
  useSeeingOpenConversation(backendReady && page === 'assistant')
  useEffect(() => window.agent24.onCliToolSettings?.(() => navigate('settings')), [navigate])
  useEffect(() => {
    if (!prefs.showOverview && route.kind === 'page' && route.page === 'home') open('assistant', 'other')
  }, [prefs.showOverview, route, open])
  const chat = useT(chatMessages)
  const [offline, setOffline] = useState<ChatHistoryRecord | string | null>(null)
  useEffect(() => {
    if (backendReady) {
      if (typeof offline === 'string' && page === 'assistant') openConversation(offline)
      if (offline) setOffline(null)
      return
    }
    return registerChatPage(id => { void loadConversation(id).then(setOffline, () => setOffline(id)) }, () => setOffline(null))
  }, [backendReady, offline, page])
  const [backendOk, setBackendOk] = useState<boolean | null>(null)
  const [modulesPending, setModulesPending] = useState(false)
  const [updatingModules, setUpdatingModules] = useState(false)
  async function updateModules() {
    setUpdatingModules(true)
    try {
      if (await window.agent24.updateBundledModules()) setModulesPending(false)
    } catch { /* Keep the hint available for an explicit retry. */ }
    finally { setUpdatingModules(false) }
  }
  const [startupFailure, setStartupFailure] = useState<DaemonStartupFailure | null>(null)
  const [reasonOpen, setReasonOpen] = useState(false)
  // QA 0.6.1 §3c: the service daemon's refusal, said instead of plain offline.
  const [refusal, setRefusal] = useState<{ code: string; permanent: boolean } | null>(null)
  const [version, setVersion] = useState<string>('')
  const [sidebarOpen, setSidebarOpen] = useState(true)
  const [searching, setSearching] = useState(false)
  const [darkMode, setDarkMode] = useState(true)
  // Domain-OS modules actually mounted (state==='mounted') in the daemon (`GET /api/v1/os`) — the Home card.
  const [osModuleCount, setOsModuleCount] = useState(0)
  const [daemonDefaultModel, setDaemonDefaultModel] = useState<string | null>(null)
  const [backendPort, setBackendPort] = useState<number | null>(null)
  // Where pages put what goes in the side columns (components/Columns.tsx).
  const [leftHost, setLeftHost] = useState<HTMLElement | null>(null)
  const [rightHost, setRightHost] = useState<HTMLElement | null>(null)
  // P4: a page's own path (文档 › 名称) takes the topbar title's place.
  const [topHost, setTopHost] = useState<HTMLElement | null>(null)
  const columns = useMemo(() => ({ left: leftHost, right: rightHost, top: topHost }), [leftHost, rightHost, topHost])
  const [rightOpen, setRightOpen] = useState(true)
  const hasRight = page === 'home' || page === 'assistant'
  const inSettings = page === 'settings'
  // Back from Settings goes to the page it was opened from.
  const before = useRef(route)
  if (!inSettings) before.current = route
  const leaveSettings = () => {
    const to = before.current
    if (to.kind === 'capability') open(to.id, to.origin)
    else navigate(to.page === 'settings' ? 'home' : to.page)
  }
  const mac = isMacPlatform()
  const { back, forward } = useNavigation({ page, mac })
  // The window's material takes the page's theme; the page is see-through
  // only where the window has a material.
  useEffect(() => { void window.agent24.setUiTheme?.(darkMode ? 'dark' : 'light') }, [darkMode])
  useEffect(() => {
    if (!mac) return
    document.documentElement.classList.add('glass-window')
    return () => document.documentElement.classList.remove('glass-window')
  }, [mac])

  // The top bar names only the daemon's default model. No local probe.
  const t = useT(appMessages)
  const llmLabel = daemonDefaultModel
    ? t('llm.daemonDefault', { model: daemonDefaultModel })
    : t('llm.notReady')
  const llmTitle = daemonDefaultModel ? t('llm.dailyHint') : undefined

  useEffect(() => {
    void window.agent24.getAppVersion?.().then(setVersion)
  }, [])

  useEffect(() => {
    if (!backendReady) return
    let disposed = false
    let timer = 0
    let running = false
    let queued = false
    let queuedModel = false
    let sawOk = false
    let nextModelRefresh = 0

    const readStartupFailure = () => {
      void window.agent24.backendEndpoint()
        .then((e) => { if (!disposed) setStartupFailure(e?.startupFailure ?? null) })
        .catch(() => { /* keep the last reason */ })
    }
    const schedule = (ok: boolean) => {
      window.clearTimeout(timer)
      if (disposed || document.visibilityState === 'hidden') return
      timer = window.setTimeout(() => { void run(false) }, shellHealthDelayMs(ok))
    }
    // Health stays on a timer. The model label is read on the first success,
    // when health recovers, and on focus, visibility, backend-ready, or a
    // saved default. A five-minute refresh also picks up external model changes.
    const run = (readModel: boolean): Promise<void> => {
      if (disposed) return Promise.resolve()
      if (running) {
        queued = true
        queuedModel = queuedModel || readModel
        return Promise.resolve()
      }
      running = true
      window.clearTimeout(timer)
      let ok = false
      return window.agent24.backendProxy({ method: 'GET', path: '/api/v1/health' })
        .then((res) => {
          if (disposed) return
          ok = res.ok
          setBackendOk(res.ok)
          if (res.ok) setRefusal(null)
          else void window.agent24.backendRefusal?.().then((next) => { if (!disposed) setRefusal(next) }, () => { if (!disposed) setRefusal(null) })
          if (res.ok) {
            void window.agent24.residentServiceStatus?.().then(status => {
              if (!disposed) setModulesPending(status.upgrade?.kind === 'module_update')
            }, () => { /* keep the last hint */ })
            const readModels = readModel || !sawOk || Date.now() >= nextModelRefresh
            sawOk = true
            setStartupFailure(null)
            void listOsModules()
              .then((l) => { if (!disposed) setOsModuleCount(Array.isArray(l.modules) ? l.modules.filter((m) => m.state === 'mounted').length : 0) })
              .catch(() => { /* keep the last count */ })
            // FU-93: show the daemon's real port, not a hardcoded guess.
            void window.agent24.backendEndpoint().then((e) => { if (!disposed) setBackendPort(e?.port ?? null) })
            if (readModels) {
              void window.agent24.backendProxy({ method: 'GET', path: '/api/v1/models' })
                .then((r) => {
                  if (disposed) return
                  const model = extractDaemonDefaultModel(r)
                  // Retry on the next health tick until iDoris reports its binding.
                  nextModelRefresh = model ? Date.now() + 300_000 : 0
                  setDaemonDefaultModel(model)
                })
                .catch(() => {
                  if (disposed) return
                  nextModelRefresh = 0
                  setDaemonDefaultModel(null)
                })
            }
          } else {
            sawOk = false
            setDaemonDefaultModel(null)
            readStartupFailure()
          }
        })
        .catch(() => {
          if (disposed) return
          ok = false
          sawOk = false
          setBackendOk(false)
          setDaemonDefaultModel(null)
          readStartupFailure()
        })
        .finally(() => {
          running = false
          if (disposed) return
          if (queued) {
            const next = queuedModel
            queued = false
            queuedModel = false
            void run(next)
            return
          }
          schedule(ok)
        })
    }
    const wake = () => {
      if (document.visibilityState === 'hidden') {
        window.clearTimeout(timer)
        return
      }
      void run(true)
    }
    window.addEventListener('focus', wake)
    document.addEventListener('visibilitychange', wake)
    window.addEventListener(CHAT_DEFAULT_MODEL_EVENT, wake)
    const stopReady = window.agent24.onBackendReady?.(() => { void run(true) })
    void run(true)
    return () => {
      disposed = true
      window.clearTimeout(timer)
      window.removeEventListener('focus', wake)
      document.removeEventListener('visibilitychange', wake)
      window.removeEventListener(CHAT_DEFAULT_MODEL_EVENT, wake)
      stopReady?.()
    }
  }, [backendReady])

  const pageTitle = selected ? c(selected.nameKey)
    : page === 'capabilities' ? t('nav.capabilities')
      : page === 'home' ? t('title.home')
        : page === 'settings' ? t('title.settings') : t('nav.capabilities')
  const activeId = selected?.id ?? page ?? ''

  return (
    <div className={`app${darkMode ? '' : ' light'}${mac ? ' mac' : ''}`}>
      <ColumnsContext.Provider value={columns}>
      {/* ── Sidebar ── */}
      <aside className={`sidebar${sidebarOpen ? '' : ' collapsed'}`}>
        <div className="sidebar-logo">
          <BrandMark className="sidebar-logo-img" />
          <div className="sidebar-logo-text">
            <Wordmark className="sidebar-wordmark" />
          </div>
          {!mac && <button className="tool-btn" aria-label={t('sidebar.hide')} title={t('sidebar.hide')} onClick={() => setSidebarOpen(false)}><Icon name="panelLeft" /></button>}
        </div>

        <SidebarSearch active={searching} setActive={setSearching} openSidebar={() => setSidebarOpen(true)}
          showChat={() => open('assistant', 'sidebar')} shortcut={mac ? '⌘K' : 'Ctrl K'} />
        {inSettings && (
          <div className="sidebar-nav settings-nav" hidden={searching}>
            <button className="nav-item" onClick={leaveSettings}><Icon name="back" /><span className="nav-label">{t('settings.back')}</span></button>
            <div className="nav-section">{t('nav.settings')}</div>
            <div ref={setLeftHost} />
          </div>
        )}
        {/* Kept mounted: a rename or a search in it is not lost. */}
        <div className="sidebar-main" hidden={inSettings || searching}><Sidebar activeId={activeId} navigate={navigate} showConversations={backendReady} /></div>

        <div className="sidebar-footer">
          <div className="backend-status">
            <div className={`status-dot ${backendOk === true ? 'online' : backendOk === false ? 'offline' : ''}`} />
            {backendOk === true && (
              <span>{t('backend.online')}{backendPort !== null ? ` :${backendPort}` : ''}</span>
            )}
            {backendOk === false && !refusal && (
              <BackendOffline failure={startupFailure} reasonOpen={reasonOpen} onToggleReason={() => setReasonOpen((open) => !open)}
                onRetry={() => { void window.agent24.retryBackend() }} />
            )}
            {backendOk === false && refusal && (
              <span>{t(refusal.permanent ? 'backend.refused' : 'backend.enrolRetrying', { code: refusal.code })}</span>
            )}
            {backendOk === null && <span>{t('backend.checking')}</span>}
          </div>
          {backendOk === false && refusal?.permanent && <p className="backend-refused-hint">{t('backend.refusedHint')}</p>}
        </div>
      </aside>

      {/* ── Main ── */}
      <div className={`main${sidebarOpen ? '' : ' sidebar-hidden'}`}>
        <div className="topbar">
          {!mac && (
            <WindowNav back={back} forward={forward} mac={mac}>
              {!sidebarOpen && <button className="tool-btn" aria-label={t('sidebar.show')} title={t('sidebar.show')} onClick={() => setSidebarOpen(true)}><Icon name="panelLeft" /></button>}
            </WindowNav>
          )}
          <span className="topbar-title"><span className="topbar-page">{pageTitle}</span><span className="topbar-path" ref={setTopHost} /></span>
          <AppUpdateBadge />
          {version && <span className="topbar-version">v{version}</span>}
          {(page === 'assistant' || page === 'home') && (
            <span className="topbar-sub" title={llmTitle}>{llmLabel}</span>
          )}
          <button
            className="tool-btn"
            onClick={() => setDarkMode(d => !d)}
            title={darkMode ? t('theme.toLight') : t('theme.toDark')}
          >
            <Icon name={darkMode ? 'moon' : 'sun'} />
          </button>
          {hasRight && (
            <button className="tool-btn column-toggle" aria-label={t(rightOpen ? 'column.hide' : 'column.show')} title={t(rightOpen ? 'column.hide' : 'column.show')}
              aria-expanded={rightOpen} onClick={() => setRightOpen(o => !o)}><Icon name="panelRight" /></button>
          )}
        </div>

        {backendReady && modulesPending && (
          <Notice role="status" action={
            <Button type="button" size="sm" disabled={updatingModules} onClick={() => { void updateModules() }}>{t('modules.update')}</Button>
          }>{t('modules.hint')}</Notice>
        )}
        {selected && route.kind === 'capability' && <Breadcrumb capability={selected} origin={route.origin} onBack={() => navigate('capabilities')} />}

        {!backendReady && startup && (page === 'assistant' && offline
          ? typeof offline === 'string'
            ? <ErrorNotice message={chat('history.disconnected')} actionLabel={chat('history.retry')} onAction={() => void window.agent24.retryBackend()} />
            : <div className="chat-messages">{offline.messages.map((message, i) =>
                <div key={i} className={`message ${message.role}`}>
                  <div className="message-bubble">{message.content}</div>
                </div>)}</div>
          : <StartupPending pageTitle={pageTitle} {...startup} />)}

        {/* Review M3: the chat suffix no longer takes a default-model prop —
            it shows ONLY the server's own reported model_id (chat-latency.ts),
            never the topbar's daemon-default guess standing in for it.
            M1-T14: ChatPage stays MOUNTED for the app's whole lifetime — only
            hidden via `display: none` — so navigating away to another page
            and back never unmounts it. Unmounting would drop its message
            list, input draft and per-conversation session_id (see Chat.tsx's
            `useState(() => genChatSessionId())`), silently starting a new D1
            memory session on every round trip through another page. */}
        {backendReady && <div
          style={
            page === 'assistant'
              ? { display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }
              : { display: 'none' }
          }
        >
          {/* M6 C2: "The assistant has something to say (n)". */}
          <ProactiveBanner />
          <ChatPage shown={page === 'assistant'} onOpenSettings={() => open('settings/models', 'other')} />
        </div>}
        {backendReady && page === 'home' && (
          <HomePage
            backendOk={backendOk}
            defaultModel={daemonDefaultModel}
            refusal={refusal}
            moduleCount={osModuleCount}
            onNavigate={(target) => {
              const def = defs.find(d => d.page === target || d.id === target)
              if (def) open(def.id, 'other')
              // M4 A6: the run store's station opens Settings → Activity.
              else if (target.startsWith('settings/')) open(target, 'other')
              else navigate(target)
            }}
          />
        )}
        {backendReady && page === 'documents'        && <DocumentsPage />}
        {backendReady && page === 'schedules'        && <SchedulesPage />}
        {backendReady && page === 'communication'    && <CommunicationPage />}
        {backendReady && page === 'voice'            && <VoicePanel />}
        {backendReady && page === 'creative'         && <CreativePage />}
        {backendReady && page === 'knowledgeBase' && (
          <KnowledgePage connectionSettingsRequest={route.kind === 'page' && route.page === 'knowledgeBase' && route.connectionSettings ? (route.key ?? 1) : 0} />
        )}
        {backendReady && page === 'models' && (
          <Suspense fallback={null}><ModelsPage /></Suspense>
        )}
        {backendReady && page === 'memory'           && <MemoryPage />}
        {backendReady && page === 'settings' && (
          <Suspense fallback={null}>
            <SettingsPage key={route.kind === 'page' ? route.key : undefined} initialTab={route.kind === 'page' ? route.initialTab : undefined} />
          </Suspense>
        )}
        {backendReady && page === 'capabilities'     && <CapabilitiesPage statusFor={statusFor} grantsFor={statusFor.grantsFor} isolationFor={statusFor.isolationFor} consentFor={statusFor.consentFor} onRevoke={(id) => { void revokeKernelConsent(id) }} onOpenSettings={() => open('settings/general', 'capabilities', { focus: 'slots' })} />}
        {backendReady && page === 'ark'             && <ArkPage />}
        {backendReady && selected && !['assistant', 'documents', 'schedules', 'communication', 'voice', 'creative', 'knowledgeBase', 'models', 'memory', 'ark'].includes(selected.page)
          && <CapabilityPage capability={selected} />}
      </div>

      {/* UI-24: beside the traffic lights, at one place however the sidebar is.
          After the drag regions it lies over: a later no-drag wins. */}
      {mac && (
        <div className="window-chrome">
          <WindowNav back={back} forward={forward} mac={mac}>
            <button className="tool-btn" aria-label={t(sidebarOpen ? 'sidebar.hide' : 'sidebar.show')} title={t(sidebarOpen ? 'sidebar.hide' : 'sidebar.show')} onClick={() => setSidebarOpen(o => !o)}><Icon name="panelLeft" /></button>
          </WindowNav>
        </div>
      )}

      {/* ── Right column ── */}
      <aside className="column-right" aria-label={t('column.label')} hidden={!hasRight || !rightOpen}>
        <div className="column-head">{t(page === 'assistant' ? 'column.conversation' : 'column.status')}</div>
        <div className="column-body" ref={setRightHost} />
      </aside>
      </ColumnsContext.Provider>
    </div>
  )
}
