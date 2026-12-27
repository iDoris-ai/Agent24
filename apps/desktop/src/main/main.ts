// Agent24 main process entry — M2: integrates BackendManager daemon.

import { app, BrowserWindow, dialog, Menu, Tray, WebContentsView, nativeImage, net, safeStorage, session, ipcMain, shell, type MenuItemConstructorOptions } from 'electron'
import fs from 'node:fs'
import path from 'node:path'
import { registerIpcHandlers } from './ipc/index'
import { onChatHistoryChange } from './chat-history'
import { createScheduleConversations, type ScheduleConversations } from './schedule-conversations'
import { createAssistantApprovals, type AssistantApprovals, type RunOwner } from './assistant-approvals'
import { registerCliTool } from './ipc/cli-tool'
import { registerResidentService } from './ipc/resident-service'
import { registerOfficeEngine } from './ipc/office-engine'
import { registerPdfWordEngine } from './ipc/pdf-word-engine'
import { registerReplyExport } from './ipc/reply-export'
import { registerTranslationExport } from './ipc/translation-export'
import { registerDocDeliver } from './ipc/doc-deliver'
import { deliverDocument } from './doc-deliver'
import { registerDocAgentAccess } from './ipc/doc-agent-access'
import { KnowledgeReachability } from './knowledge-reachability'
import { OfficeEngine, realOfficeEngineDeps } from './office-engine'
import { PdfWordEngine, realPdfWordEngineDeps } from './pdf-word-engine'
import { getMainLocale, initMainLocale, mt, onMainLocaleChange } from './main-i18n'
import { buildTrayView, type TrayAction } from './tray-menu'
import { trayImageFor, windowsTaskbarIsLight } from './tray-icon'
import { glassWindowOptions } from './window-glass'
import { createDaemonRetry, createFirstFrameWait, type FirstFrameWait } from './first-frame-boot'
import { startupTiming } from './startup-timing'
import { createAppUrlPolicy, createIpcGuard, installNavigationGuards } from './ipc/guard'
import { BackendManager, daemonAuthMode, daemonCliEndpoint, daemonConnection, daemonElevation, launchAgentPlistExists, onDaemonReady, processAlive, readExternalDaemonState, resolveBundledRustBinary, resolveRustBinary, setBundledPackaged } from './backend-manager'
import { SERVICE_LABEL, serviceDaemonCopyPath, upgradeServiceByLaunchd } from './resident-service'
import { whileServiceStopped, bundledDaemonVersion, consentPath, CrashLoopDetector, enrolRefusal, refusedThisApp, installedAndEnrolled, installService, readConsent, residentOps, autoInstallService, serviceInstallDeps, serviceRecordPid, serviceRuns, serviceStopDeps, ServiceUpgrader, serviceUpgradeDeps, setResident, shouldAutoInstall, stopFailureKey, stopService, upgradesFromBundle, writeConsent, type ConsentAnswer, type InstallOutcome, type StopOutcome } from './resident-service'
import { PresencePoller, defaultPresenceDeps, presenceDialogOptions, showPresenceDialog } from './presence-poller'
import { PresenceConnection } from './presence-connection'
import { AgentEarEventBridge } from './agentear-events'
import { documentsCall, documentsEvent } from './documents'
import { withDocumentsDelegation } from './documents-delegation'
import { importFile } from './documents-import'
import { sendElevating } from './elevated-request'
import { sin90Event } from './sin90-event'
import { cliBinary } from './documents-cli'
import {
  adoptInstalledModules,
  bundledInstallCall,
  bundledWarmupQueue,
  modulesNeedingAdopt,
  shouldHoldDaemonFor,
} from './bundled-warmup'
import {
  CODESIGN,
  DOCUMENTS_OS,
  SIN90_OS,
  bundledInstallResult,
  type BundledModuleDeps,
  type CliResult,
  type BundledModuleOutcome,
  documentsModuleOnDisk,
  ensureBundledOsModules,
  modulesToReplaceWhileStopped,
  replaceAfterDaemonStart,
  execCli,
  installBundledDocumentsModule,
  packagesRootFor,
  type ModuleActionResult,
  uninstallDocumentsModule,
} from './documents-module'
import { dataDir, joinLiteral, tryDataDir } from './data-dir'
import { ArkComponent, classifyArkUrl, unavailableArkStatus, unsupportedArkStatus } from './ark/ark-component'
import { ARK_PACKS } from './ark/ark-manifest'
import { ArkStatusReporter, arkRuntimeVersion, mapArkReport, postArkReport } from './ark/ark-report'
import { AgentEarEventLog } from './agentear-log'
import { ModelCallLog } from './model-call-log'
import { IpcChannels } from '../shared/ipc-types'
import type { CreativeViewBounds, CreativeViewResult, DocumentsResults } from '../shared/ipc-types'
import {
  CREATIVE_SESSION_PARTITION,
  OPEN_DESIGN_PIN_VERSION,
  CreativeServeWeb,
  CreativeViewRequestFence,
  classifyCreativeUrl,
  loadCreativeView,
  resolveNodeRuntimeExecutable,
} from './creative-serve-web'
import { createCreativeShutdown } from './creative-quit'
import { AppUpdater } from './app-update'
import { OpenDesignComponentInstaller } from './open-design-component'
import { WeknoraLiteHost, installedWeknoraLiteProgram } from './weknora-lite-host'
import { WeknoraLiteInstaller } from './weknora-lite-component'
import { LiteKnowledge, fetchLiteEmbedding } from './knowledge-lite'
import { OpenDesignStatusReporter, mapOpenDesignReport, postOpenDesignReport } from './open-design-report'
import { knowledgePageDir } from './knowledge-page'
import { KnowledgeRepair } from './knowledge-repair'
import { fileAppliedStore, KnowledgeHost } from './knowledge-host'
import { serviceDaemonOf } from './service-daemon'
import { fetchOsPackageRelease, OsInstallPauseError, performOsPackageInstall } from './os-package-install'
import { realOsServicePause, runWhileServiceStopped } from './os-package-service'
import { KnowledgeLoginStore } from './knowledge-logins'
import { KNOWLEDGE_BINDING, KnowledgeController, KnowledgeSettingsStore } from './knowledge-settings'
import { knowledgeOnboarding } from './knowledge-onboard'
import { knowledgeUploads } from './knowledge-upload'
import { knowledgeAppInstanceId } from './knowledge-app-instance'
import { bindingTag, KnowledgeUiClient } from './knowledge-ui-client'
import { KnowledgeUiInstance } from './knowledge-ui-instance'
import { KNOWLEDGE_UI_ROUTES } from './knowledge-ui-routes'
// KB-C2-03: the KnowledgeView lives in its own module; the lines that wire it
// in below are additions only and leave the Creative view's paths untouched.
import { KnowledgeViewHost, registerKnowledgeViewIpc, resolveKnowledgeViewTarget, settingsKnowledgeViewTarget } from './knowledge-view'
// KB-SOP-01a (#1669): the knowledge entry admission, additions only.
import { createChatHistoryStore } from './chat-history'
import { uploadChatHistory } from './chat-history-upload'
import { daemonFloorReader } from './knowledge-entry-floor'
import { registerKnowledgeEntryIpc } from './knowledge-entry-ipc'
import { knowledgePending } from './knowledge-pending'
import { createEntryDraftStore } from './knowledge-entry-draft'
import { createCandidateStore } from './knowledge-candidate-store'
import { knowledgeEntrySubmission } from './knowledge-entry-submit'
import { newUlid } from './knowledge-bridge'
import { entryTarget } from './knowledge-entry-extract'
import { CHAT_TIMEOUT_MS, proxyError, proxyRequest } from './backend-proxy'

const CAPABILITY_INSTALL_WAIT_MS = 20_000

function capabilityConnectionReady(): boolean {
  return daemonAuthMode() === 'capabilities' && daemonConnection() !== null
}

/** Subscribe first, then look again, so a ready event that already fired is not missed. */
function waitForCapabilityConnection(timeoutMs: number): Promise<boolean> {
  return new Promise((resolve) => {
    let settled = false
    let stop = (): void => {}
    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      stop()
      resolve(capabilityConnectionReady())
    }, timeoutMs)
    stop = onDaemonReady(() => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      stop()
      resolve(capabilityConnectionReady())
    })
    if (!capabilityConnectionReady()) return
    settled = true
    clearTimeout(timer)
    stop()
    resolve(true)
  })
}

/**
 * Capability daemon: ask it to install the fixed staging slot. ProductHost is
 * not put on a child. A service shell elevates through the real presence dialog.
 * Null means this process has no usable daemon, and the CLI path remains.
 */
async function requestBundledInstall(name: string, waitForChild = false): Promise<CliResult | null> {
  const call = bundledInstallCall(name)
  if (call === null) return null
  if (!capabilityConnectionReady()) {
    const external = readExternalDaemonState()
    const serviceLive = external?.authMode === 'capabilities'
      && typeof external.enrollEndpoint === 'string'
      && external.enrollEndpoint.length > 0
      && external.rejected === undefined
      && processAlive(external.pid)
    if (!serviceLive && !waitForChild) return null
    if (!await waitForCapabilityConnection(CAPABILITY_INSTALL_WAIT_MS)) return null
  }
  const res = await sendElevating(call, { host: '127.0.0.1' }, {
    connection: daemonConnection,
    elevation: daemonElevation,
  })
  return bundledInstallResult(name, res.status, res.data)
}

/** A documents job, read until it ends or `ms` pass. */
async function documentsJobEnd(job: DocumentsResults['job'], ms: number): Promise<{ ok: true; job: DocumentsResults['job'] } | { ok: false; code?: string; message: string }> {
  const deadline = Date.now() + ms
  while (job.status === 'queued' || job.status === 'running' || job.status === 'cancelling') {
    if (Date.now() >= deadline) return { ok: false, message: 'timed out' }
    await new Promise((resolve) => setTimeout(resolve, 1000))
    const next = await documentsCall({ op: 'job', jobId: job.job_id }, daemonCliEndpoint)
    if (!next.ok) return { ok: false, code: next.error.code, message: next.error.message }
    job = next.data as DocumentsResults['job']
  }
  if (job.status === 'succeeded') return { ok: true, job }
  return { ok: false, code: job.error?.code, message: job.error?.message ?? job.status }
}

/** D4 (PR-Daemon #1915 B1): the translation's DOCX imported, then made a PDF
 * by the documents module in its sandbox; nothing is run here. */
async function importAndConvertTranslation(docxPath: string, pdfTitle: string): Promise<{ ok: boolean; code?: string; message?: string }> {
  const started = await withDocumentsDelegation(() => importFile(docxPath, daemonCliEndpoint))
  if (!started || !started.ok) {
    return { ok: false, message: started && !started.ok ? started.error.message : 'import failed' }
  }
  const imported = await documentsJobEnd(started.data, 120_000)
  if (!imported.ok) return imported
  const docx = (imported.job.result as { document_id?: string } | undefined)?.document_id ?? imported.job.document_id
  if (!docx) return { ok: false, message: 'the import named no document' }
  const converting = await withDocumentsDelegation(() => documentsCall({ op: 'convert', documentId: docx, title: pdfTitle }, daemonCliEndpoint))
  if (!converting.ok) return { ok: false, code: converting.error.code, message: converting.error.message }
  // A conversion runs up to 120 s before its import.
  const converted = await documentsJobEnd(converting.data as DocumentsResults['job'], 300_000)
  return converted.ok ? { ok: true } : converted
}

const isDev = process.env.NODE_ENV === 'development'
setBundledPackaged(app.isPackaged)
// D2b（Loop 2）：开发包打开模块工具授予入口（K1-6a-G 的宿主开关）；正式包不开。
if (app.getVersion().includes('-dev')) process.env['A24_MODULE_TOOL_GRANTS'] ??= '1'
const backendManager = new BackendManager({ isPackaged: app.isPackaged })
// M5 B5: the service daemon brought up to the agent24d this app ships.
let bundledVersion: string | null = null
if (upgradesFromBundle(app.isPackaged, process.env)) void bundledDaemonVersion(resolveRustBinary(app.isPackaged)).then((v) => { bundledVersion = v })
const serviceUpgrader = new ServiceUpgrader({
  bundled: () => bundledVersion,
  running: () => backendManager.serviceDaemonVersion(),
  installed: launchAgentPlistExists,
  pid: () => serviceDaemonOf(backendManager)?.pid ?? null,
  // U1: enrolled and the presence connection up (the Knowledge replay that follows asks through it).
  ready: () => presenceConnection?.ready === true,
  run: async (pid) => {
    const dataDir = tryDataDir()
    if (dataDir === null) return { ok: false, stage: 'copy', code: 'no_data_dir' }
    const hold = <T>(work: () => Promise<T>) => backendManager.whileServiceRestarts(work)
    // U1 (option C): stopped and started again by launchd, no presence box;
    // the Knowledge binding replayed to the new daemon is the one box left.
    const bin = resolveRustBinary(app.isPackaged)
    const deps = serviceUpgradeDeps({ bin, dataDir, pid, hold })
    // U1: bundled modules (documents, Sin90) that could not be replaced wait for this stop too.
    const replaceModule = moduleNeedsServiceStop
    const outcome = await upgradeServiceByLaunchd(replaceModule ? { ...deps, between: () => replaceModule() } : deps, {
      uid: process.getuid!(),
      plist: path.join(app.getPath('home'), 'Library', 'LaunchAgents', `${SERVICE_LABEL}.plist`),
      dest: serviceDaemonCopyPath(dataDir),
      src: bin,
      versionOf: bundledDaemonVersion,
    })
    // PM 11-19: a failed upgrade is said, not left to the tray's tooltip.
    if (!outcome.ok) showUpgradeFailure(outcome.code)
    return outcome
  },
})
/** U1: the upgrade did not finish: said in a box (not only the tray's tooltip). */
function showUpgradeFailure(code: string): void {
  const key = code === 'rolled_back' ? 'upgrade.rolledBack' : 'upgrade.failed'
  void dialog.showMessageBox({ type: 'warning', message: mt(key, { code }), noLink: true }).catch(() => {})
}
/** Set when a bundled module (documents, Sin90) could not be replaced at launch
 * because the service daemon holds the store: the work to do once it is stopped. */
let moduleNeedsServiceStop: (() => Promise<unknown>) | null = null
const crashLoop = new CrashLoopDetector({
  now: () => Date.now(),
  installed: () => process.platform === 'darwin' && launchAgentPlistExists(),
  enrolled: () => backendManager.presenceTarget() !== null,
  recordPid: () => serviceRecordPid(readExternalDaemonState(), (pid) => backendManager.spawned(pid)),
  runs: () => serviceRuns(process.getuid!()),
})
// A3-4 review M5: the sequenced/capped event log lives here, in main, so it
// survives the renderer's VoicePanel unmounting when the user switches
// sidebar pages (design §7.2's intent — a host-side log, not a per-tab one).
const agentEarLog = new AgentEarEventLog()
// ME4-desktop-model-ui: same "log lives in main, survives the panel
// unmounting" reasoning as agentEarLog above, for the kernel's `model.call`
// WS events instead of AgentEar's own transcript.
const modelCallLog = new ModelCallLog()
// Forwards raw WS-unwrapped agentear.event/1 objects into the log; the log's
// own subscribe() (wired below, in whenReady) fans newly-delivered envelopes
// out to the renderer. The second callback does the same for `model.call`
// events scoped to AgentEar (agentear-events.ts's `parseModelCallFrame`).
const agentEarBridge = new AgentEarEventBridge(
  (envelope) => agentEarLog.ingest(envelope),
  (call) => modelCallLog.ingest(call),
  // The Documenting OS's events go to the renderer as they come (ADR-DOC-01
  // D5); hints only, so nothing is kept for a window that is not there.
  (event) => {
    const doc = documentsEvent(event)
    if (doc && mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.DocumentsEvent, doc)
    const sin = sin90Event(event)
    if (sin && mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.Sin90Event, sin)
  },
  // M4 A3: runs' changes, for the history list's filters.
  ({ draft, ...event }) => {
    if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.RunEvent, event)
    // M4 A6: an approval of a run no conversation has, to the assistant's.
    if (event.type === 'approval.required') {
      assistantApprovals().route(event.run_id, draft)
        .catch((err) => console.error('[main] approval run not routed', event.run_id, err))
    }
  },
  // M4 A5: a schedule's run goes to the schedule's conversation, window or not.
  (run) => {
    scheduleConversations().record(run.schedule_id, run.run_id)
      .catch((err) => console.error('[main] schedule run not recorded', run.schedule_id, run.run_id, err))
  },
  // ...and those started while main was not listening.
  () => {
    scheduleConversations().catchUp(async () => {
      const conn = daemonConnection()
      if (!conn) throw new Error('backend_not_ready')
      // The daemon's list has every run, with its input and output, and no
      // paging: main's own request takes more than the window's 8 MB.
      const res = await proxyRequest(conn, { method: 'GET', path: '/api/v1/runs' }, { host: '127.0.0.1', maxBytes: RUNS_CATCH_UP_MAX_BYTES })
      const list = (res.data as { runs?: unknown } | null)?.runs
      if (!res.ok || !Array.isArray(list)) throw new Error(`runs_unavailable_${res.status}`)
      return list
    }).catch((err) => console.error('[main] schedule runs not caught up', err))
    assistantApprovals().catchUp(async () => {
      const res = await daemonGet('/api/v1/approvals?status=pending')
      const list = (res.data as { approvals?: unknown } | null)?.approvals
      if (!res.ok || !Array.isArray(list)) throw new Error(`approvals_unavailable_${res.status}`)
      return list
    }).catch((err) => console.error('[main] pending approvals not caught up', err))
    if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.Sin90Event, { kind: 'connected', payload: {} })
  },
)

// M4 A6: made on the first approval, once userData is settled.
async function daemonGet(apiPath: string) {
  const conn = daemonConnection()
  if (!conn) throw new Error('backend_not_ready')
  return proxyRequest(conn, { method: 'GET', path: apiPath }, { host: '127.0.0.1' })
}
let assistantApprovalsStore: AssistantApprovals | null = null
function assistantApprovals(): AssistantApprovals {
  assistantApprovalsStore ??= createAssistantApprovals({
    dir: app.getPath('userData'),
    history: createChatHistoryStore(app.getPath('userData')),
    ownerOf: async (runId): Promise<RunOwner> => {
      const run = await daemonGet(`/api/v1/runs/${encodeURIComponent(runId)}`)
      const data = run.data as { schedule_id?: unknown; session_id?: unknown } | null
      if (!run.ok || data === null) throw new Error(`run_unavailable_${run.status}`)
      if (typeof data.schedule_id === 'string' && data.schedule_id !== '') {
        return (await scheduleConversations().claim(data.schedule_id, runId)) ? 'schedule' : 'other'
      }
      if (typeof data.session_id !== 'string' || data.session_id === '') return 'other'
      const session = await daemonGet(`/api/v1/sessions/${encodeURIComponent(data.session_id)}`)
      // A session the daemon no longer has is no window's.
      if (session.status === 404) return 'other'
      const channel = (session.data as { channel?: unknown } | null)?.channel
      if (!session.ok || typeof channel !== 'string') throw new Error(`session_unavailable_${session.status}`)
      return channel === 'desktop' ? 'desktop' : 'other'
    },
    settled: (runId, recorded) => scheduleConversations().settle(runId, recorded),
    title: () => mt('assistant.conversationTitle'),
    onCatchUpFailure: (runId, err) => console.error('[main] approval run not caught up', runId, err),
  })
  return assistantApprovalsStore
}

// M4 A5: made on the first schedule's run, once userData is settled.
const RUNS_CATCH_UP_MAX_BYTES = 64 * 1024 * 1024
let scheduleConversationsStore: ScheduleConversations | null = null
function scheduleConversations(): ScheduleConversations {
  scheduleConversationsStore ??= createScheduleConversations({
    dir: app.getPath('userData'),
    history: createChatHistoryStore(app.getPath('userData')),
    scheduleName: async (scheduleId) => {
      const conn = daemonConnection()
      if (!conn) return null
      const res = await proxyRequest(conn, { method: 'GET', path: `/api/v1/schedules/${encodeURIComponent(scheduleId)}` }, { host: '127.0.0.1' })
      const name = (res.data as { name?: unknown } | null)?.name
      return res.ok && typeof name === 'string' ? name : null
    },
    title: (name) => mt('schedule.conversationTitle', { name }),
    onCatchUpFailure: (runId, err) => console.error('[main] schedule run not caught up', runId, err),
  })
  return scheduleConversationsStore
}

// FU-91: was hardcoded to 'http://localhost:5173' — if that port were taken
// by another project, the window silently loaded whatever else was listening
// there. `vite.config.ts` sets `strictPort: true` so `pnpm dev:vite` now
// fails loudly instead of picking a different port; this env var lets the
// main process agree with a non-default vite dev server URL when one is
// configured, while still defaulting to the same 5173 vite.config.ts uses.
const DEV_SERVER_URL = process.env.VITE_DEV_SERVER_URL ?? 'http://localhost:5173'
const DEV_SERVER_ORIGIN = new URL(DEV_SERVER_URL).origin
const DEV_SERVER_WS_ORIGIN = DEV_SERVER_ORIGIN.replace(/^http/, 'ws')

// A3: what counts as "the app's own page" for IPC sender checks and the main
// window's navigation guard — the vite dev server in dev, exactly the bundled
// renderer index.html when packaged.
const isAppUrl = createAppUrlPolicy({
  ...(isDev ? { devServerUrl: DEV_SERVER_URL } : {}),
  rendererIndexPath: path.join(__dirname, '../renderer/index.html'),
})

// Keep tray reference alive — GC would destroy it otherwise
let tray: Tray | null = null
// Mutable reference so tray handlers always point to the current window
let mainWin: BrowserWindow | null = null
// A replacement window can also deliver the first frame (e.g. from the Dock).
let firstFrameWait: FirstFrameWait | null = null
// A3: wraps every ipcMain.handle — the call must come from mainWin's main frame
// while it shows the app's own page. The Creative WebContentsView (a different
// WebContents, remote content) therefore can never reach these handlers.
const guard = createIpcGuard({ getMainWindow: () => mainWin, isTrustedUrl: isAppUrl })
// Set to true by before-quit so win.on('close') guard is skipped on app exit
let isQuitting = false
// F1b: periodic tray refresh so the menu-bar reflects live daemon status
let trayTimer: NodeJS.Timeout | null = null
let cliTool: ReturnType<typeof registerCliTool> | null = null
let cliCheckTicks = 0
let creativeServeWeb: CreativeServeWeb | null = null
// KB-HOST-01: Knowledge logins and the daemon's private Knowledge interface.
let knowledgeHost: KnowledgeHost | null = null
let knowledge: KnowledgeController | null = null
let knowledgeView: KnowledgeViewHost | null = null
// CORE-2 AgentEar S3: long-polls the daemon for native confirmation challenges.
let presencePoller: PresencePoller | null = null
// M5 B3: the same, over the presence connection, with the daemon the LaunchAgent runs.
let presenceConnection: PresenceConnection | null = null
let appUpdater: AppUpdater | null = null
let openDesignComponent: OpenDesignComponentInstaller | null = null
let ark: ArkComponent | null = null
let arkWindow: BrowserWindow | null = null
let arkServerOrigin = ''
const ARK_SESSION_PARTITION = 'ark-reader'
let arkSessionHardened = false

/** 方舟阅读器窗口。同一个窗口反复打开；只允许停在 kiwix-serve 的 origin 上。 */
function openArkWindow(url: string): void {
  let origin: string
  try { origin = new URL(url).origin } catch { return }
  arkServerOrigin = origin
  const external = (target: string): void => {
    if (classifyArkUrl(arkServerOrigin, target) !== 'external') return
    void shell.openExternal(target).catch((err) => console.error('openExternal failed', err))
  }
  if (arkWindow && !arkWindow.isDestroyed()) {
    arkWindow.focus()
    arkWindow.loadURL(url).catch(() => { /* 阅读器自己改 hash 会让首个加载报 ERR_FAILED，页面照常 */ })
    return
  }
  // 独立分区：主窗口那条全局 CSP 只挂在 defaultSession 上，kiwix 查看器要的内联
  // 脚本在这里不被挡；同时拒绝 ZIM 页面申请的一切权限和下载。
  const arkSession = session.fromPartition(ARK_SESSION_PARTITION)
  if (!arkSessionHardened) {
    arkSessionHardened = true
    arkSession.setPermissionRequestHandler((_wc, _permission, callback) => callback(false))
    arkSession.setPermissionCheckHandler(() => false)
    arkSession.on('will-download', (event) => event.preventDefault())
  }
  const win = new BrowserWindow({
    width: 1100,
    height: 800,
    title: '方舟 Ark',
    webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false, session: arkSession },
  })
  arkWindow = win
  win.on('closed', () => { if (arkWindow === win) arkWindow = null })
  win.webContents.setWindowOpenHandler(({ url: target }) => {
    external(target)
    return { action: 'deny' }
  })
  win.webContents.on('will-navigate', (event, target) => {
    if (classifyArkUrl(arkServerOrigin, target) === 'in-app') return
    event.preventDefault()
    external(target)
  })
  win.loadURL(url).catch(() => { /* 同上：阅读器改 hash 导致的 ERR_FAILED */ })
}
// KB-LITE-02 (3b): the local knowledge base's WeKnora Lite. 3c starts it and supplies the embedding.
let weknoraLite: WeknoraLiteHost | null = null
// Loop 9 3c: install-then-launch of that Lite, driven by the Knowledge settings.
let knowledgeLite: LiteKnowledge | null = null
let openDesignReporter: OpenDesignStatusReporter | null = null
let arkReporter: ArkStatusReporter | null = null
let stopDaemonReady: (() => void) | null = null
let creativeView: WebContentsView | null = null
let creativeOrigin: string | null = null
// The sidecar instance the view last loaded; a new instance forces a reload even on the same port.
let creativeLoadedInstanceId: string | null = null
const creativeViewFence = new CreativeViewRequestFence()

/** Resolves once the daemon has announced readiness (now, or within `timeoutMs`). */
function daemonReady(timeoutMs: number): Promise<void> {
  if (daemonConnection()) return Promise.resolve()
  return new Promise((resolve) => {
    const done = (): void => {
      clearTimeout(timer)
      off()
      resolve()
    }
    const timer = setTimeout(done, timeoutMs)
    const off = onDaemonReady(done)
  })
}

function normalizedBounds(bounds: CreativeViewBounds): Electron.Rectangle {
  return {
    x: Math.max(0, Math.round(bounds.x)),
    y: Math.max(0, Math.round(bounds.y)),
    width: Math.max(1, Math.round(bounds.width)),
    height: Math.max(1, Math.round(bounds.height)),
  }
}

function hideCreativeView(): void {
  creativeViewFence.invalidate()
  creativeOrigin = null
  if (!creativeView) return
  creativeView.setBounds({ x: 0, y: 0, width: 1, height: 1 })
}

async function showCreativeView(
  bounds: CreativeViewBounds,
  forceReload = false,
  requestGeneration = creativeViewFence.begin(),
): Promise<CreativeViewResult> {
  const win = mainWin
  if (!win || win.isDestroyed()) return { ok: false, error: 'Agent24 window is unavailable' }
  if (!creativeViewFence.isCurrent(requestGeneration)) return { ok: false, error: 'Creative view request superseded' }

  const service = creativeServeWeb
  if (!service) return { ok: false, error: 'Open Design host is unavailable' }
  const status = await service.start()
  if (!creativeViewFence.isCurrent(requestGeneration)) return { ok: false, error: 'Creative view request superseded' }
  if (status.state === 'needs-download') {
    return { ok: false, needsDownload: true, size: status.size }
  }
  if (status.state === 'failed' && status.notInstalled) {
    return { ok: false, notInstalled: true, error: status.error }
  }
  if (status.state !== 'ready' || !status.origin) {
    return { ok: false, error: status.error ?? 'Open Design did not become ready' }
  }
  creativeOrigin = status.origin

  if (!creativeView || creativeView.webContents.isDestroyed()) {
    creativeView = new WebContentsView({
      webPreferences: {
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
        partition: CREATIVE_SESSION_PARTITION,
      },
    })
    win.contentView.addChildView(creativeView)
    creativeView.webContents.setWindowOpenHandler(({ url }) => {
      const disposition = creativeOrigin ? classifyCreativeUrl(url, creativeOrigin) : 'blocked'
      // Preserve Open Design's existing desktop behavior: every HTTP(S)
      // target=_blank/window.open goes to the system browser, including
      // same-origin live-artifact preview URLs. Electron never gets a child
      // window for this surface.
      if (disposition === 'same-origin' || disposition === 'external-http') void shell.openExternal(url)
      return { action: 'deny' }
    })
    creativeView.webContents.on('will-navigate', (event, url) => {
      const disposition = creativeOrigin ? classifyCreativeUrl(url, creativeOrigin) : 'blocked'
      if (disposition === 'same-origin') return
      event.preventDefault()
      if (disposition === 'external-http') void shell.openExternal(url)
    })
    creativeView.webContents.on('will-redirect', (event, url, _isInPlace, isMainFrame) => {
      if (!isMainFrame) return
      const disposition = creativeOrigin ? classifyCreativeUrl(url, creativeOrigin) : 'blocked'
      if (disposition !== 'same-origin') event.preventDefault()
    })
  }

  creativeView.setBounds(normalizedBounds(bounds))
  const view = creativeView
  await loadCreativeView({
    forceReload,
    currentUrl: view.webContents.getURL(),
    origin: status.origin,
    loadedInstanceId: creativeLoadedInstanceId,
    instanceId: status.instanceId,
    loadURL: (url) => view.webContents.loadURL(url),
    isCurrent: () => creativeView === view && creativeViewFence.isCurrent(requestGeneration),
    rememberInstance: (instanceId) => { creativeLoadedInstanceId = instanceId },
  })
  return { ok: true, origin: status.origin }
}

async function restartCreativeView(bounds: CreativeViewBounds): Promise<CreativeViewResult> {
  const requestGeneration = creativeViewFence.begin()
  const service = creativeServeWeb
  if (!service) return { ok: false, error: 'Open Design host is unavailable' }
  await service.stop()
  creativeOrigin = null
  return showCreativeView(bounds, true, requestGeneration)
}

function createMainWindow(): BrowserWindow {
  const win = new BrowserWindow({
    width: 1280,
    height: 800,
    titleBarStyle: 'hiddenInset',
    ...glassWindowOptions(process.platform),
    show: false,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      // sandbox disabled: preload uses require('../shared/ipc-types') which
      // Electron's sandboxed require blocks. Re-enable after bundling preload.
      sandbox: false,
    },
  })

  // Bounded: ready-to-show continues startup next turn; a main-frame load
  // failure or FIRST_FRAME_BOUND_MS releases it too. -3 is an aborted load.
  const frame = firstFrameWait
  if (frame) {
    const paint = frame.bind(() => { if (!win.isDestroyed()) win.show() })
    win.once('ready-to-show', () => {
      startupTiming.mark('ready-to-show')
      paint.shown()
    })
    win.webContents.on('did-fail-load', (_event, errorCode, _desc, _url, isMainFrame) => {
      if (!isMainFrame || errorCode === -3) return
      paint.failed()
    })
  }

  // A3: the main window only ever shows the app itself. Navigation elsewhere is
  // blocked; http(s) targets open in the system browser, window.open is denied.
  installNavigationGuards(win.webContents, isAppUrl, (url) => {
    shell.openExternal(url).catch((err) => console.error('openExternal failed', err))
  })

  // While the tray is active and app is not quitting, intercept close → hide.
  // isQuitting is set in before-quit so Cmd+Q / app-menu Quit work normally.
  win.on('close', (e) => {
    if (tray && !isQuitting) {
      e.preventDefault()
      win.hide()
    }
  })

  if (isDev) {
    void win.loadURL(DEV_SERVER_URL)
    win.webContents.openDevTools({ mode: 'detach' })
  } else {
    void win.loadFile(path.join(__dirname, '../renderer/index.html'))
  }

  return win
}

// Safe show-or-recreate: always uses the current mainWin reference.
function showOrCreateWindow(): void {
  if (!mainWin || mainWin.isDestroyed()) {
    mainWin = createMainWindow()
  } else if (mainWin.isMinimized()) {
    mainWin.restore()
  } else {
    mainWin.show()
  }
  if (process.platform === 'darwin') app.focus()
}

process.on('uncaughtException', (err) => {
  console.error('[main] uncaughtException', err)
})
process.on('unhandledRejection', (reason) => {
  console.error('[main] unhandledRejection', reason)
})

// One desktop per user. Its daemon runs in capability mode, so a second copy
// could neither share that daemon nor start its own while the first holds the
// daemon's singleton lock; a second launch brings the first window forward.
const isPrimaryInstance = app.requestSingleInstanceLock()
if (!isPrimaryInstance) app.quit()
// Until whenReady below has created the first window (after the CSP hook and
// IPC handlers are in place), a second launch has nothing to bring forward and
// must not create a window of its own.
app.on('second-instance', () => {
  if (mainWin) showOrCreateWindow()
})

app.whenReady().then(async () => {
  startupTiming.mark('whenReady')
  if (app.isPackaged && process.platform === 'darwin') {
    process.env['AGENT24_IDORIS_BUNDLE'] = path.join(process.resourcesPath, 'idoris-component')
  }
  if (!isPrimaryInstance) return
  // UI language for the tray and native dialogs: English unless the user chose
  // otherwise (the renderer reports its setting; the system locale is ignored).
  initMainLocale(app.getPath('userData'))
  onMainLocaleChange(() => refreshTray())

  session.defaultSession.webRequest.onHeadersReceived((details, callback) => {
    callback({
      responseHeaders: {
        ...details.responseHeaders,
        'Content-Security-Policy': [
          "default-src 'self'; " +
          "script-src 'self'" + (isDev ? ` 'unsafe-inline' 'unsafe-eval' ${DEV_SERVER_ORIGIN}` : "") + "; " +
          "style-src 'self' 'unsafe-inline'; " +
          "img-src 'self' data:; " +
          "connect-src 'self'" + (isDev ? ` ${DEV_SERVER_ORIGIN} ${DEV_SERVER_WS_ORIGIN} http://localhost:8765` : "") + "; " +
          "font-src 'self'",
        ],
      },
    })
  })

  onChatHistoryChange(summary => { if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.ChatHistoryChanged, summary) })

  const bundledDeps = (resourceName: string): BundledModuleDeps => ({
    bundleDir: app.isPackaged && process.platform === 'darwin'
      ? path.join(process.resourcesPath, resourceName)
      : null,
    // Contents/Resources → the .app whose signature sets the rule.
    appBundle: app.isPackaged ? path.resolve(process.resourcesPath, '..', '..') : null,
    codesign: execCli(CODESIGN),
    packagesRoot: packagesRootFor(process.env, tryDataDir()),
    userDataDir: app.getPath('userData'),
    runCli: execCli(cliBinary()),
    warn: (message) => console.warn(message),
    info: (message) => console.log(message),
    daemonDataDir: tryDataDir(),
    installBundled: requestBundledInstall,
  })
  const documentsDeps = bundledDeps('documents-module')
  const sin90Deps = bundledDeps('sin90-module')
  // The shell calls these before the first paint. Objects built later are read
  // through getters; the bundled-module gate still holds the daemon start.
  let bundledGate: Promise<BundledModuleOutcome[]> | null = null
  let knowledgeRepair: KnowledgeRepair | null = null
  let knowledgeOnboard: ReturnType<typeof knowledgeOnboarding> | null = null
  let knowledgeUpload: ReturnType<typeof knowledgeUploads> | null = null

  const documentsModuleAction = async (run: () => Promise<ModuleActionResult>): Promise<ModuleActionResult> => {
    const gate = bundledGate
    if (gate === null) return { ok: false, code: 'daemon_running', message: 'bundled modules have not started' }
    await gate
    const external = backendManager.isExternalDaemon()
    let result: ModuleActionResult
    try {
      result = await backendManager.whileStopped(run)
    } catch (error) {
      result = { ok: false, code: 'daemon_running', message: error instanceof Error ? error.message : String(error) }
    }
    if (!external && backendManager.status() !== 'stopped') await daemonReady(30_000)
    return result
  }
  const firstFrame = createFirstFrameWait()
  firstFrameWait = firstFrame
  // Installed only after holdStartUntil. Until then restart() would spawn
  // ahead of the bundled-module gate (gateOpen still defaults to open).
  const daemonRetry = createDaemonRetry({
    restart: () => backendManager.restart(),
    refreshTray: () => refreshTray(),
  })
  app.on('before-quit', () => knowledgeUpload?.dispose())
  registerIpcHandlers({
    guard,
    knowledge: () => knowledge,
    knowledgeLite: () => knowledgeLite,
    knowledgeRepair: () => { const repair = knowledgeRepair; return repair && ((manual) => repair.run(manual)) },
    knowledgeOnboard: () => knowledgeOnboard,
    knowledgeUpload: () => knowledgeUpload,
    scheduleConversation: (scheduleId) => scheduleConversations().conversationOf(scheduleId),
    backendRefusal: () => enrolRefusal(backendManager.statusDetail()),
    // T1-1/T1-2: what is on disk now. A daemon reads installed packages only
    // when it starts, so the pages compare this with what it serves (§9 Q2).
    documentsModule: () => ({
      ...documentsModuleOnDisk(documentsDeps.bundleDir, documentsDeps.packagesRoot),
      externalDaemon: backendManager.externalDaemonPid() !== null,
    }),
    // T1-2: after the launch check, never alongside it. The daemon this app
    // spawned is stopped around the CLI run (it holds the database lock the
    // CLI needs to revoke consent) and comes back with the change applied;
    // the page reloads once it is ready again.
    documentsModuleActions: {
      uninstall: () => documentsModuleAction(() => uninstallDocumentsModule({ ...documentsDeps, now: () => new Date() })),
      install: async () => {
        const prepared = bundledGate
        if (!prepared) return { ok: false, code: 'daemon_running', message: 'bundled modules have not started' }
        await prepared
        return (
        capabilityConnectionReady()
          ? installBundledDocumentsModule(documentsDeps)
          : documentsModuleAction(() => installBundledDocumentsModule(documentsDeps))
      )
      },
    },
    // OSI-1: a child daemon is stopped around `os install` (the documents
    // path). An enrolled LaunchAgent daemon is shut down, then kickstarted,
    // and whileServiceRestarts keeps this app from spawning its own child
    // so it enrols with the service again. Any other daemon is left running.
    osPackageLatest: (id) => fetchOsPackageRelease(id, process.arch),
    osPackageInstall: (id, confirm, onProgress) => performOsPackageInstall(id, {
      platform: process.platform,
      arch: process.arch,
      userDataDir: app.getPath('userData'),
      packagesRoot: packagesRootFor(process.env, tryDataDir()),
      runCli: execCli(cliBinary(), 120_000),
      confirm,
      onProgress,
      leavesDaemonRunning: () => {
        const service = serviceDaemonOf(backendManager)
        return backendManager.isExternalDaemon() || (process.platform === 'darwin' && launchAgentPlistExists() && service === null)
      },
      withDaemonStopped: async <T>(work: () => Promise<T>): Promise<T> => {
        const service = serviceDaemonOf(backendManager)
        if (process.platform === 'darwin' && launchAgentPlistExists() && service) {
          const paused = await backendManager.whileServiceRestarts(() => runWhileServiceStopped(realOsServicePause(service.pid), work))
          if (!paused.ok) {
            throw new OsInstallPauseError(
              paused.stage === 'shutdown' ? 'service_shutdown' : 'daemon_running',
              paused.code,
            )
          }
          return paused.value
        }
        if (backendManager.isExternalDaemon() || (process.platform === 'darwin' && launchAgentPlistExists())) return work()
        return backendManager.whileStopped(work)
      },
    }),
    retryDaemon: () => daemonRetry.retry(),
  })
  app.on('activate', () => showOrCreateWindow())
  mainWin = createMainWindow()
  await firstFrame.released

  // Owner decision 2026-10-05: Open Design is downloaded on demand (see
  // open-design-component.ts) instead of being bundled in the installer.
  // CreativeServeWeb only ever reads this accessor's current status — it
  // never triggers a download itself.
  //
  // PR #670 review (L1): the installer's own manifest loading already
  // degrades a corrupt baked manifest to `unavailable` instead of throwing,
  // but this constructor call is still wrapped — nothing here runs inside a
  // try/catch of its own caller (`app.whenReady().then()`), and an uncaught
  // throw at this point would have skipped registering every IPC handler
  // below it, not just the Open Design ones.
  try {
    openDesignComponent = new OpenDesignComponentInstaller({ resourcesPath: process.resourcesPath })
  } catch (error) {
    console.error('[main] failed to construct the Open Design component installer', error)
    openDesignComponent = null
  }
  if (process.platform === 'darwin') {
    try {
      ark = new ArkComponent({
        root: joinLiteral(dataDir(), 'components', 'ark'),
        openWindow: openArkWindow,
      })
    } catch (error) {
      console.error('[main] failed to construct Ark', error)
      ark = null
    }
  }
  creativeServeWeb = new CreativeServeWeb({
    resourcesPath: process.resourcesPath,
    stateRoot: path.join(app.getPath('userData'), 'creative', 'open-design'),
    runtimeExecutable: resolveNodeRuntimeExecutable(),
    pinVersion: OPEN_DESIGN_PIN_VERSION,
    component: openDesignComponent ?? undefined,
  })
  // Loop 9 3c: one installer per process (PR-Daemon #2104); the embedding is the
  // daemon's embed-only iDoris key, asked for at every launch and kept in memory.
  const weknoraLiteInstaller = new WeknoraLiteInstaller()
  let liteEmbeddingProblem: string | null = null
  weknoraLite = new WeknoraLiteHost({
    program: installedWeknoraLiteProgram,
    pageDir: () => knowledgePageDir(app.isPackaged, process.resourcesPath, app.getAppPath()),
    embedding: async () => {
      try {
        const embedding = await fetchLiteEmbedding(daemonConnection())
        liteEmbeddingProblem = null
        return embedding
      } catch (error) {
        liteEmbeddingProblem = error instanceof Error ? error.message : 'unavailable'
        throw error
      }
    },
  })
  knowledgeLite = new LiteKnowledge({
    installer: weknoraLiteInstaller,
    host: weknoraLite,
    embeddingProblem: () => liteEmbeddingProblem,
  })
  // ADR-038 C3b: main owns the ProductHost credential and reports Open Design.
  // The renderer never receives this client or the report route.
  openDesignReporter = new OpenDesignStatusReporter({
    snapshot: () => {
      const install = openDesignComponent?.status()
      return mapOpenDesignReport({
        installState: install?.state ?? 'unavailable',
        reason: install?.reason ?? install?.error,
        version: openDesignComponent?.reportedVersion() ?? null,
        sidecar: creativeServeWeb?.headlessPhaseForReport(install?.state ?? 'unavailable') ?? null,
      })
    },
    connection: daemonConnection,
    authMode: daemonAuthMode,
    send: postOpenDesignReport,
  })
  creativeServeWeb.onStatus(() => openDesignReporter?.notify())
  openDesignReporter.start()
  // Ark is desktop-owned too. Same report path: snapshot now, again on each
  // status change, and again when a new daemon is ready.
  const arkComponent = ark
  if (arkComponent) {
    const runtimeVersion = arkRuntimeVersion(process.arch)
    arkReporter = new ArkStatusReporter({
      snapshot: () => mapArkReport(arkComponent.status(), runtimeVersion),
      connection: daemonConnection,
      authMode: daemonAuthMode,
      send: postArkReport,
    })
    arkComponent.onProgress(() => arkReporter?.notify())
    arkReporter.start()
  }
  // Ready lands after start(), and a restarted daemon has not seen the last
  // payload. reportNow skips dedupe and ends a 403/404 suspension.
  let historyUploadStarted = false
  stopDaemonReady = onDaemonReady(() => {
    const connection = daemonConnection()
    if (connection && !historyUploadStarted) {
      historyUploadStarted = true
      void uploadChatHistory(app.getPath('userData'), body =>
        proxyRequest(connection, { method: 'POST', path: '/api/v1/sessions/import', body }, { host: '127.0.0.1' }),
      ).then(({ imported, existing, failed }) => {
        if (imported + existing + failed === 0) return
        return dialog.showMessageBox({
          type: failed ? 'warning' : 'info',
          message: mt('chatHistory.importResult', { imported, existing, failed }),
        })
      }).catch(() => dialog.showMessageBox({ type: 'warning', message: mt('chatHistory.importError') }))
    }
    startupTiming.mark('backend-ready')
    if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.BackendReady)
    openDesignReporter?.reportNow()
    arkReporter?.reportNow()
  })
  // Dev-only: show the real app icon in the dock immediately, without
  // waiting for an electron-builder packaged build (which is where mac.icon
  // in package.json normally takes effect).
  if (isDev && process.platform === 'darwin' && app.dock) {
    const devIcon = nativeImage.createFromPath(path.join(__dirname, '../../assets/icon.png'))
    if (!devIcon.isEmpty()) app.dock.setIcon(devIcon)
  }

  // DEP-A5: async (it probes daemon.json + does one health check before
  // deciding to reuse vs. spawn) — nothing here awaits it; tray/IPC callers
  // read `backendManager.status()` / `getBackendEndpoint()` live, so this
  // resolving a beat later than the old synchronous spawn is harmless.
  //
  // A fresh packaged Mac installs through the running daemon. If a package
  // needs replacement, an owned child waits until the offline work finishes.
  // A service already holding the store can still be attached immediately.
  const warmupQueue = bundledWarmupQueue({
    sin90: { spec: SIN90_OS, deps: sin90Deps },
    documents: { spec: DOCUMENTS_OS, deps: documentsDeps },
  })
  // The packaged Mac starts a capability-mode Rust daemon. An upgrade still
  // needs the old package quiescent. A new package can wait for this child.
  const canInstallWhileRunning = app.isPackaged && process.platform === 'darwin'
  const holdForPackages = shouldHoldDaemonFor(warmupQueue, canInstallWhileRunning)
  const initialQueue = canInstallWhileRunning && !holdForPackages
    ? warmupQueue.map((item) => ({
      ...item, deps: { ...item.deps, installBundled: (name: string) => requestBundledInstall(name, true) },
    }))
    : warmupQueue
  const bundledModulesReady = ensureBundledOsModules(initialQueue)
  bundledGate = bundledModulesReady
  if (holdForPackages) backendManager.holdStartUntil(bundledModulesReady)
  daemonRetry.install()
  onDaemonReady(() => {
    void bundledModulesReady.then(async (outcomes) => {
      const host = { host: '127.0.0.1' }
      const auth = { connection: daemonConnection, elevation: daemonElevation }
      const catalogue = await sendElevating({ method: 'GET', path: '/api/v1/os' }, host, auth)
      if (catalogue.status !== 200) return
      await adoptInstalledModules(
        modulesNeedingAdopt(warmupQueue, catalogue.data, outcomes),
        (req) => sendElevating(req, host, auth),
        (message) => console.warn(message),
      )
    }).catch((error: unknown) => {
      console.warn('[bundled-warmup] adopt failed:', error instanceof Error ? error.message : String(error))
    })
  })
  // Service mode: the LaunchAgent's daemon holds the store, so a newer bundled
  // module could not replace the installed one above. Once enrolled with that
  // daemon, stop it (the presence box once), replace every module that failed,
  // and start it again. This is the upgrade fallback, not how a fresh install
  // becomes visible.
  void bundledModulesReady.then(async (outcomes) => {
    const failed = modulesToReplaceWhileStopped(warmupQueue, outcomes)
    if (failed.length === 0) return
    if (!launchAgentPlistExists()) {
      const again = await replaceAfterDaemonStart(failed, {
        ready: () => daemonReady(60_000),
        whileStopped: (work) => backendManager.whileStopped(work),
        external: () => backendManager.isExternalDaemon(),
      }).catch((error: unknown) => { console.warn('[bundled-modules] replacing after the daemon started failed:', error); return null })
      if (again) console.log('[bundled-modules] replaced after the daemon migrated the store:', again.join(', '))
      return
    }
    moduleNeedsServiceStop = () => ensureBundledOsModules(failed).finally(() => { moduleNeedsServiceStop = null })
    // Enrolled, and the presence connection up: the shutdown asks the box through it.
    for (let i = 0; i < 90 && !(serviceDaemonOf(backendManager) && presenceConnection?.ready === true); i++) await new Promise((r) => setTimeout(r, 1000))
    // U1: an upgrade of the service daemon is due: the module rides along in its stop.
    await new Promise((r) => setTimeout(r, 5_000))
    if (serviceUpgrader.due() || moduleNeedsServiceStop === null) return
    const service = serviceDaemonOf(backendManager)
    const dataDir = tryDataDir()
    if (!service || dataDir === null) return
    const hold = <T>(work: () => Promise<T>) => backendManager.whileServiceRestarts(work)
    const deps = serviceUpgradeDeps({ bin: resolveRustBinary(app.isPackaged), dataDir, pid: service.pid, hold })
    const done = await whileServiceStopped(deps, () => moduleNeedsServiceStop?.() ?? Promise.resolve('up_to_date'))
    console.log('[bundled-modules] replaced with the service daemon stopped:', done.ok ? done.value : done.code)
  })
  void backendManager.start()
  // CORE-2 AgentEar S3: native confirmation for elevated operations. Idle until
  // the daemon runs in capabilities mode (main then holds the ProductHost
  // token); a daemon without the routes answers 404 and is re-checked rarely.
  const showBox = (opts: Parameters<typeof showPresenceDialog>[1], signal: AbortSignal) => {
    if (!mainWin || mainWin.isDestroyed()) mainWin = createMainWindow()
    return showPresenceDialog(mainWin, opts, signal, (parent, options) => dialog.showMessageBox(parent, options))
  }
  presencePoller = new PresencePoller(defaultPresenceDeps({
    // Enrolled with the service daemon, main holds no host token to poll as:
    // the presence connection below asks instead.
    connection: () => (backendManager.presenceTarget() ? null : daemonConnection()),
    showDialog: showBox,
  }))
  presencePoller.start()
  // M5 B3: idle until enrolled with the daemon the LaunchAgent runs.
  presenceConnection = new PresenceConnection({
    target: () => backendManager.presenceTarget(),
    ask: async (challenge, signal) => ((await showBox(presenceDialogOptions(challenge, mt), signal)).response === 0 ? 'allow' : 'deny'),
  })
  presenceConnection.start()
  // safeStorage needs the app ready. The logins load once, here, before
  // anything can change them; the reason is logged, never the contents.
  const loginStore = new KnowledgeLoginStore(app.getPath('userData'), safeStorage)
  knowledgeHost = new KnowledgeHost(loginStore, {
    // K1: an app restart does not ask the service daemon's presence box again
    // for a binding it already has as wanted.
    applied: fileAppliedStore(path.join(app.getPath('userData'), 'knowledge-applied.json')),
    daemonIdentity: () => {
      const daemon = serviceDaemonOf(backendManager)
      return daemon ? `${daemon.pid}:${daemon.generation}` : null
    },
  })
  const knowledgeLogins = knowledgeHost.start()
  if (!knowledgeLogins.ok) console.warn(`[knowledge] logins unavailable: ${knowledgeLogins.reason}`)
  // The user's Knowledge settings drive the one binding; Off keeps it inactive.
  knowledge = new KnowledgeController(knowledgeHost, loginStore, new KnowledgeSettingsStore(app.getPath('userData')), {
    ...(weknoraLite ? { local: weknoraLite } : {}),
  })
  void knowledge.apply()
  // Loop 9 3c: the local knowledge base comes back with the app when it is the source in use.
  if (knowledgeLite) {
    const s = knowledge.status()
    if (s.enabled && s.source === 'local') void knowledgeLite.enable()
  }
  // K2: is the bound Knowledge server answering? Checked every minute while On.
  {
    const controller = knowledge
    const reachability = new KnowledgeReachability({ inputs: () => controller.probeInputs(), fetch: (url, init) => net.fetch(url, init) })
    controller.attachReachability(reachability)
    reachability.start()
  }
  // The knowledge page did not open: find out why and fix what the App can.
  knowledgeRepair = new KnowledgeRepair({
    controller: () => knowledge,
    lite: () => knowledgeLite,
    fetch: (url, init) => net.fetch(url, init),
  })
  knowledgeOnboard = knowledgeOnboarding({
    dir: app.getPath('userData'),
    controller: () => knowledge,
    lite: () => knowledgeLite,
    fetch: (url, init) => net.fetch(url, init),
  })
  // L7-K2 A3: same origin and credential as the entry submission, for the default base.
  knowledgeUpload = knowledgeUploads({
    provider: () => {
      if (!knowledge) return null
      const binding = knowledge.viewBinding()
      const inputs = binding === null ? null : knowledge.uiSessionInputs(binding)
      const origin = settingsKnowledgeViewTarget(knowledge.activeTarget()?.endpoint)?.origin
      if (!inputs || !origin || binding === null) return null
      return {
        binding,
        local: knowledge.status().source === 'local',
        origin,
        // Asked again at each request: a key changed meanwhile is not used for the old binding.
        credential: () => (knowledge?.uiSessionInputs(binding as string)?.credential ?? null),
        fetch: (url, init) => net.fetch(url, init),
        newRequestId: () => newUlid(),
      }
    },
    knowledgeBaseId: () => {
      const id = knowledge?.activeTarget()?.knowledgeBaseIds[0]
      return typeof id === 'string' && id.length > 0 ? id : null
    },
    readFile: (filePath) => fs.promises.readFile(filePath),
    stat: async (filePath) => {
      const info = await fs.promises.stat(filePath)
      return { size: info.size, isFile: info.isFile() }
    },
    onChange: (uploads) => {
      if (mainWin && !mainWin.isDestroyed()) {
        mainWin.webContents.send(IpcChannels.KnowledgeUploadChanged, uploads)
      }
    },
  })
  cliTool = registerCliTool({
    guard, executable: process.execPath, resources: process.resourcesPath, packaged: app.isPackaged,
    changed: refreshTray,
    openSettings: () => {
      showOrCreateWindow()
      const contents = mainWin?.webContents
      if (contents?.isLoading()) contents.once('did-finish-load', () => contents.send(IpcChannels.CliToolOpenSettings))
      else contents?.send(IpcChannels.CliToolOpenSettings)
    },
  })
  void cliTool.refresh()
  // M5 B4c2: Settings → General → background service.
  const residentAvailable = () => process.platform === 'darwin' && upgradesFromBundle(app.isPackaged, process.env)
  registerResidentService({
    guard,
    status: () => ({ available: residentAvailable(), installed: launchAgentPlistExists() }),
    set: async (on) => {
      if (!residentAvailable()) return { ok: false, stage: 'unavailable', code: 'unavailable' }
      const result = await setResident(on, {
        installed: launchAgentPlistExists,
        install: () => residentInstall(bundledModulesReady),
        stop: () => residentStop(),
        record: recordConsent,
      })
      refreshTray()
      return result
    },
  })
  registerOfficeEngine({
    guard,
    engine: new OfficeEngine(realOfficeEngineDeps(() => tryDataDir())),
    windows: () => BrowserWindow.getAllWindows(),
  })
  registerPdfWordEngine({
    guard,
    engine: new PdfWordEngine(realPdfWordEngineDeps(() => tryDataDir())),
    windows: () => BrowserWindow.getAllWindows(),
  })
  registerReplyExport({ guard, downloadsDir: () => app.getPath('downloads') })
  registerTranslationExport({
    guard,
    deps: {
      dataDir: () => tryDataDir(),
      downloadsDir: () => app.getPath('downloads'),
      importAndConvert: importAndConvertTranslation,
      fetchContent: async (documentId, revision) => {
        const req = revision === undefined ? { op: 'content', documentId } : { op: 'content', documentId, revision }
        const res = await withDocumentsDelegation(() => documentsCall(req, daemonCliEndpoint))
        if (!res.ok) return { ok: false, code: res.error.code, message: res.error.message }
        const file = res.data as DocumentsResults['content']
        return { ok: true, data: file.data, mediaType: file.media_type }
      },
    },
  })
  // L8 DOC-4: the delivery card's button; the save dialog is this window's.
  registerDocDeliver({
    guard,
    deliver: (req) => deliverDocument({
      showSaveDialog: (options) => {
        const win = BrowserWindow.getFocusedWindow()
        return win ? dialog.showSaveDialog(win, options) : dialog.showSaveDialog(options)
      },
      call: (r) => withDocumentsDelegation(() => documentsCall(r, daemonCliEndpoint)),
      jobEnd: documentsJobEnd,
      desktopDir: () => app.getPath('desktop'),
      exists: (p) => fs.existsSync(p),
      // `wx`: never over a file that appeared after the check (PR-Daemon style: no overwrite).
      writeFile: (p, bytes) => fs.writeFileSync(p, bytes, { flag: 'wx' }),
      remove: (p) => fs.rmSync(p, { force: true }),
    }, req),
  })
  registerDocAgentAccess({
    guard,
    deps: {
      dataDir: tryDataDir,
      send: (req) => sendElevating(req, { host: '127.0.0.1' }, { connection: daemonConnection, elevation: daemonElevation }),
      documentIds: async () => {
        const ids: string[] = []
        let cursor: string | undefined
        while (ids.length < 256) {
          const res = await documentsCall(
            cursor === undefined ? { op: 'list', limit: 200 } : { op: 'list', limit: 200, cursor },
            daemonCliEndpoint,
          )
          if (!res.ok) throw new Error(res.error.code)
          const page = res.data as DocumentsResults['list']
          for (const doc of page.documents) {
            if (ids.length >= 256) break
            ids.push(doc.document_id)
          }
          if (!page.next_cursor || page.documents.length === 0) break
          cursor = page.next_cursor
        }
        return ids
      },
    },
    confirm: async () => {
      const opts: Electron.MessageBoxOptions = {
        type: 'warning',
        buttons: [mt('dialog.confirm'), mt('dialog.cancel')],
        defaultId: 1,
        cancelId: 1,
        message: mt('docAgent.confirm.message'),
        detail: mt('docAgent.confirm.detail'),
        noLink: true,
      }
      try {
        const win = mainWin && !mainWin.isDestroyed() ? mainWin : BrowserWindow.getFocusedWindow()
        const result = win ? await dialog.showMessageBox(win, opts) : await dialog.showMessageBox(opts)
        return result.response === 0
      } catch {
        return false
      }
    },
  })
  void autoInstallResidentService(bundledModulesReady).catch((err) => console.error('[main] resident service auto-install', err))
  // KB-C2-04a: main is the UI session's Provider in M2 (design §6).
  const knowledgeBindingTag = bindingTag(knowledgeAppInstanceId(app.getPath('userData')), KNOWLEDGE_BINDING)
  // M4 A7: Knowledge's dialogs and drafts in their conversations' pending[].
  const knowledgeWaiting = knowledgePending(() => createChatHistoryStore(app.getPath('userData')))
  knowledgeView = new KnowledgeViewHost({
    pending: knowledgeWaiting,
    window: () => mainWin,
    createView: (webPreferences) => new WebContentsView({ webPreferences }),
    sessionFor: (partition) => session.fromPartition(partition, { cache: false }),
    target: () => resolveKnowledgeViewTarget(process.env, app.isPackaged, knowledge?.activeTarget()?.endpoint),
    binding: () => knowledge?.viewBinding() ?? null,
    packaged: app.isPackaged,
    ui: (context) => {
      const inputs = () => knowledge?.uiSessionInputs(context.binding) ?? null
      return new KnowledgeUiInstance({
        client: new KnowledgeUiClient((url, init) => net.fetch(url, init), context.origin),
        bindingTag: knowledgeBindingTag,
        partition: context.partition,
        origin: context.origin,
        routes: KNOWLEDGE_UI_ROUTES,
        ledger: context.ledger,
        credential: () => inputs()?.credential ?? null,
        generation: () => inputs()?.generation ?? -1,
        servable: () => inputs() !== null,
        now: () => performance.now(),
        sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        setTimer: (fn, ms) => setTimeout(fn, ms),
        clearTimer: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
        onEvent: context.onEvent,
        selected: () => knowledge?.activeTarget()?.knowledgeBaseIds ?? [],
        fetch: (url, init) => net.fetch(url, init),
      })
    },
    locale: () => app.getLocale(),
    onState: (state) => {
      if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.KnowledgeViewState, state)
    },
  })
  knowledge.onChange(() => knowledgeView?.bindingChanged())
  registerKnowledgeViewIpc(ipcMain, guard, {
    show: IpcChannels.KnowledgeViewShow,
    bounds: IpcChannels.KnowledgeViewBounds,
    hide: IpcChannels.KnowledgeViewHide,
    reload: IpcChannels.KnowledgeViewReload,
  }, () => knowledgeView)
  const entryDrafts = createEntryDraftStore(app.getPath('userData'))
  const entryTargetNow = (): string | null => {
    if (!knowledge || knowledge.bindingForRun() === null) return null
    const s = knowledge.activeTarget()
    return s && entryTarget(s.endpoint, s.knowledgeBaseIds)
  }
  // KB-SOP-01b (#1670): the Provider's candidate.propose, with C and the
  // generation of the binding in effect (the same ones the UI session uses).
  const entryCandidates = createCandidateStore(app.getPath('userData'))
  const entrySubmission = knowledgeEntrySubmission({
    drafts: entryDrafts,
    candidates: entryCandidates,
    target: entryTargetNow,
    knowledgeBaseIds: () => knowledge?.activeTarget()?.knowledgeBaseIds ?? [],
    provider: () => {
      if (!knowledge) return null
      const binding = knowledge.viewBinding()
      const inputs = binding === null ? null : knowledge.uiSessionInputs(binding)
      const origin = settingsKnowledgeViewTarget(knowledge.activeTarget()?.endpoint)?.origin
      if (!inputs || !origin) return null
      return {
        generation: inputs.generation,
        deps: {
          origin,
          // Asked again at each request: a key changed meanwhile is not used for the old binding.
          credential: () => (knowledge?.uiSessionInputs(binding as string)?.credential ?? null),
          fetch: (url, init) => net.fetch(url, init),
          newRequestId: () => newUlid(),
        },
      }
    },
  })
  registerKnowledgeEntryIpc(ipcMain, guard, {
    conversation: (id) => createChatHistoryStore(app.getPath('userData')).get(id),
    reader: daemonFloorReader(),
    confirm: async (event, ask) => {
      const win = BrowserWindow.fromWebContents(event.sender)
      const options: Electron.MessageBoxOptions = {
        type: 'question', buttons: [ask.confirm, ask.cancel], defaultId: 1, cancelId: 1, message: ask.message, detail: ask.detail, noLink: true,
      }
      const result = win ? await dialog.showMessageBox(win, options) : await dialog.showMessageBox(options)
      return result.response === 0
    },
    locale: getMainLocale,
    bound: () => knowledge?.status().active === true,
  }, {
    // KB-SOP-01b-2: local drafts, drafted by the local model (no session_id: LocalOnly, no memory, no tools).
    store: entryDrafts,
    chat: (body) => {
      const conn = daemonConnection()
      if (!conn) return Promise.resolve(proxyError('backend_not_ready', 'Backend daemon is not ready'))
      return proxyRequest(conn, { method: 'POST', path: '/api/v1/chat', body }, { host: '127.0.0.1', timeoutMs: CHAT_TIMEOUT_MS })
    },
    target: entryTargetNow,
    locale: getMainLocale,
    pending: knowledgeWaiting,
    knowledgeBaseIds: () => knowledge?.activeTarget()?.knowledgeBaseIds ?? [],
    submission: (id, draft) => entrySubmission.view(id, draft),
  }, entrySubmission)
  ipcMain.handle(IpcChannels.CreativeShow, guard((_event, bounds: CreativeViewBounds) => showCreativeView(bounds)))
  ipcMain.handle(IpcChannels.CreativeRestart, guard((_event, bounds: CreativeViewBounds) => restartCreativeView(bounds)))
  ipcMain.handle(IpcChannels.CreativeBounds, guard((_event, bounds: CreativeViewBounds) => {
    if (creativeViewFence.wantsVisible() && creativeOrigin && creativeView && !creativeView.webContents.isDestroyed()) {
      creativeView.setBounds(normalizedBounds(bounds))
    }
  }))
  ipcMain.handle(IpcChannels.CreativeHide, guard(() => hideCreativeView()))
  appUpdater = new AppUpdater({
    version: app.getVersion(), platform: process.platform, arch: process.arch, packaged: app.isPackaged,
    execPath: process.execPath, userData: app.getPath('userData'), pid: process.pid,
    fetch: (url, init) => net.fetch(url, init), run: (bin) => execCli(bin, 5 * 60_000),
    onChange: (state) => { if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.AppUpdateChanged, state) },
    quit: () => { tray = null; app.quit() },
  })
  const updater = appUpdater
  ipcMain.handle(IpcChannels.AppUpdateStatus, guard(() => updater.status()))
  ipcMain.handle(IpcChannels.AppUpdateCheck, guard(async () => { await updater.check(); return updater.status() }))
  ipcMain.handle(IpcChannels.AppUpdateRestart, guard(() => updater.restart()))
  ipcMain.handle(IpcChannels.AppUpdateDismissUpdated, guard(() => updater.dismissUpdated()))
  updater.start()
  ipcMain.handle(IpcChannels.OpenDesignComponentStatus, guard(() => openDesignComponent?.status()
    ?? { state: 'unavailable', reason: 'Open Design component installer is unavailable' }))
  ipcMain.handle(IpcChannels.OpenDesignComponentInstall, guard(() => openDesignComponent?.install()
    ?? Promise.resolve({ state: 'unavailable', reason: 'Open Design component installer is unavailable' })))
  ipcMain.handle(IpcChannels.OpenDesignComponentPause, guard(() => {
    openDesignComponent?.pause()
    return openDesignComponent?.status() ?? { state: 'unavailable', reason: 'Open Design component installer is unavailable' }
  }))
  openDesignComponent?.onProgress((status) => {
    openDesignReporter?.notify()
    if (mainWin && !mainWin.isDestroyed()) {
      mainWin.webContents.send(IpcChannels.OpenDesignComponentProgress, status)
    }
  })
  const arkMissing = () => process.platform === 'darwin' ? unavailableArkStatus('Ark is unavailable') : unsupportedArkStatus()
  ipcMain.handle(IpcChannels.ArkStatus, guard(() => ark?.status() ?? arkMissing()))
  ipcMain.handle(IpcChannels.ArkInstallDefault, guard(() => ark?.installDefault() ?? arkMissing()))
  ipcMain.handle(IpcChannels.ArkInstallPack, guard((_event, id: unknown) => {
    if (typeof id !== 'string' || !ARK_PACKS.some((pack) => pack.id === id)) throw new Error('unknown ark pack')
    return ark?.installPack(id) ?? arkMissing()
  }))
  ipcMain.handle(IpcChannels.ArkCancel, guard(() => ark?.cancel() ?? arkMissing()))
  ipcMain.handle(IpcChannels.ArkOpen, guard(() => ark?.open() ?? arkMissing()))
  ark?.onProgress((status) => {
    if (mainWin && !mainWin.isDestroyed()) mainWin.webContents.send(IpcChannels.ArkProgress, status)
  })
  agentEarBridge.start()

  // A3-4 review M5: pull (snapshot on mount) + push (ongoing) for the voice
  // panel's log. Registered once here — the log itself is process-lifetime,
  // not per-window, so no cleanup needed on window recreation.
  ipcMain.handle(IpcChannels.AgentEarSnapshot, guard(() => agentEarLog.snapshot()))
  agentEarLog.subscribe((envelope) => {
    if (mainWin && !mainWin.isDestroyed()) {
      mainWin.webContents.send(IpcChannels.AgentEarEvent, envelope)
    }
  })

  // ME4-desktop-model-ui: same pull+push pair, for model-call-log.ts.
  ipcMain.handle(IpcChannels.ModelCallSnapshot, guard(() => modelCallLog.snapshot()))
  modelCallLog.subscribe((call) => {
    if (mainWin && !mainWin.isDestroyed()) {
      mainWin.webContents.send(IpcChannels.ModelCallEvent, call)
    }
  })

  // ── System tray (M2 base; F1b: live daemon status + start/stop/restart) ────
  // The VI's single-colour symbol (tray-icon.ts picks the file; made by
  // tools/vi/render_icons.py). macOS: a Template Image next to the status title,
  // coloured by the system; Windows: light or dark to match the taskbar; Linux:
  // the warm-white one.
  tray = new Tray(trayIcon())
  tray.on('double-click', () => showOrCreateWindow())
  refreshTray()
  // Poll so the menu-bar title/tooltip and menu track the daemon as it starts,
  // crashes, or is toggled from the menu itself.
  trayTimer = setInterval(() => {
    serviceUpgrader.tick()
    void crashLoop.sample()
    refreshTray()
    if (++cliCheckTicks % 15 === 0) void cliTool?.refresh()
    // Replays the wanted Knowledge bindings on a restarted daemon and retries
    // changes that did not land.
    knowledgeHost?.sync()
    void knowledge?.tick()
  }, 4_000)
  // ─────────────────────────────────────────────────────────────────────────
})

// M5 B4b/B4c: the install and the stop, shared by the first-launch box, the
// Settings switch and the tray's 「完全退出」, one at a time (B4c3).
const residentOp = residentOps()

function residentInstall(documentsReady: Promise<unknown>): Promise<InstallOutcome> {
  return residentOp('install', () => installedAndEnrolled(() => installService(serviceInstallDeps({
    cli: resolveBundledRustBinary('agent24', app.isPackaged),
    daemonBin: resolveRustBinary(app.isPackaged),
    ready: documentsReady,
    hold: (work) => backendManager.whileStopped(work),
    spawned: (pid) => backendManager.spawned(pid),
    installed: launchAgentPlistExists,
  })),
  // Enrolled at the next tick (≤ 5 s), the presence connection up at its next
  // look (≤ 5 s more): then a stop can ask (Codex B4c3 R2 C1).
  () => backendManager.presenceTarget() !== null && presenceConnection?.ready === true, 15_000))
}

/** `once`: 「完全退出」, the answer untouched, so the next launch installs the
 * service again. Otherwise the Settings switch: kept as declined. */
function residentStop(once = false): Promise<StopOutcome> {
  return residentOp('stop', () => stopService(serviceStopDeps({
    cli: resolveBundledRustBinary('agent24', app.isPackaged),
    pid: serviceDaemonOf(backendManager)?.pid ?? null,
    spawned: (pid) => backendManager.spawned(pid),
    hold: (work) => backendManager.whileServiceRestarts(work),
    record: () => { if (!once) recordConsent('declined') },
    keepConsent: once,
    refused: (pid) => refusedThisApp(backendManager.statusDetail(), pid),
  })))
}

function recordConsent(answer: ConsentAnswer): void {
  const dataDir = tryDataDir()
  if (dataDir !== null) writeConsent(consentPath(dataDir), answer, new Date())
}

// Install the bundled LaunchAgent automatically after the documents module's
// launch install, with this app's daemon stopped meanwhile. Failures are
// retried on the next launch and do not change the stored answer.
async function autoInstallResidentService(documentsReady: Promise<unknown>): Promise<void> {
  const dataDir = tryDataDir()
  if (dataDir === null) return
  const file = consentPath(dataDir)
  const fromBundle = upgradesFromBundle(app.isPackaged, process.env)
  if (!shouldAutoInstall({ platform: process.platform, fromBundle, installed: launchAgentPlistExists(), consent: readConsent(file) })) return
  const outcome = await autoInstallService({
    install: () => residentInstall(documentsReady),
    record: () => writeConsent(file, 'allow', new Date()),
  })
  if (typeof outcome === 'object') {
    console.warn('[main] resident service not installed:', outcome.failed)
  }
  refreshTray()
}

// M5 B4c: 「完全退出」: the service stopped (the presence box while enrolled),
// its LaunchAgent removed for this once, then quit. The answer is not
// touched, so the next launch installs the service again (jason 12-26). A
// refused or timed-out box changes nothing and says so (PM r1 ①).
let quittingService = false
async function quitStoppingService(): Promise<void> {
  if (quittingService) return
  quittingService = true
  try {
    const outcome = await residentStop(true)
    if (outcome.ok) {
      // Nothing spawned while the quit runs (Open Design's stop can take
      // seconds): the hold ended with the uninstall (Codex B4c1 C2).
      backendManager.stop()
      tray = null
      app.quit()
      return
    }
    console.warn('[main] background service not stopped:', outcome.stage, outcome.code)
    void dialog.showMessageBox({ type: 'warning', message: mt(stopFailureKey(outcome), { code: outcome.code }) })
  } finally {
    quittingService = false
  }
}

function trayIcon(): Electron.NativeImage {
  const pick = trayImageFor(process.platform, process.platform === 'win32' && windowsTaskbarIsLight())
  const icon = nativeImage.createFromPath(path.join(__dirname, '../../assets', pick.file))
  if (pick.template) icon.setTemplateImage(true)
  return icon
}

// Rebuild the tray title, tooltip, and context menu from the live daemon status
// and the current UI language. Cheap and idempotent — safe to call on a timer,
// and called again whenever the language changes.
function refreshTray(): void {
  if (!tray) return
  const view = buildTrayView({
    status: backendManager.status(),
    detail: backendManager.statusDetail(),
    external: backendManager.isExternalDaemon(),
    enrolled: backendManager.presenceTarget() !== null,
    externalPid: backendManager.externalDaemonPid() ?? null,
    foreignPid: backendManager.foreignDaemonPid(),
    backendKind: backendManager.backendKind(),
    cliTool: cliTool?.status(),
    upgrade: serviceUpgrader.hint(),
    crashLoop: crashLoop.looping(),
    serviceWaitMs: backendManager.serviceWaitMs(),
    serviceInstalled: process.platform === 'darwin' && launchAgentPlistExists(),
  })
  if (process.platform === 'darwin') tray.setTitle(view.title)
  tray.setToolTip(view.tooltip)

  const actions: Record<TrayAction, () => void> = {
    'cli-settings': () => cliTool?.openSettings(),
    start: () => { backendManager.startDaemon(); refreshTray() },
    disconnect: () => { backendManager.stopDaemon(); refreshTray() },
    restart: () => { backendManager.restart(); refreshTray() },
    stop: () => { backendManager.stopDaemon(); refreshTray() },
    show: () => showOrCreateWindow(),
    quit: () => {
      // Clear tray ref so win.on('close') guard is skipped and app can quit
      tray = null
      app.quit()
    },
    'quit-service': () => { void quitStoppingService() },
  }
  tray.setContextMenu(Menu.buildFromTemplate([{ label: `Agent24 v${app.getVersion()}`, enabled: false }, ...view.items.map((item): MenuItemConstructorOptions =>
    'type' in item ? { type: 'separator' }
      : 'action' in item ? { label: item.label, click: actions[item.action] }
        : { label: item.label, enabled: false })]))
}

const shutdown = createCreativeShutdown({
  prepare: () => {
    isQuitting = true
    openDesignComponent?.abort('Agent24 is quitting')
    ark?.shutdown()
    void presencePoller?.stop()
    void presenceConnection?.stop()
    try {
      hideCreativeView()
      if (creativeView && !creativeView.webContents.isDestroyed()) {
        mainWin?.contentView.removeChildView(creativeView)
        creativeView.webContents.close()
      }
      creativeView = null
      creativeLoadedInstanceId = null
    } catch (error) {
      console.error('[main] failed to tear down the Creative view before quit', error)
    }
  },
  stop: async () => {
    await Promise.all([
      creativeServeWeb?.shutdown(),
      weknoraLite?.shutdown(),
    ])
  },
  cleanup: () => {
    if (trayTimer) { clearInterval(trayTimer); trayTimer = null }
    stopDaemonReady?.()
    stopDaemonReady = null
    openDesignReporter?.stop()
    arkReporter?.stop()
    agentEarBridge.stop()
    agentEarLog.stop()
    backendManager.stop()
  },
  quit: () => app.quit(),
})
app.on('before-quit', shutdown.beforeQuit)
// KB-C2-03: app quit is binding-level destruction for the KnowledgeView (U4.8);
// from here on it refuses to open again (ADR §4: stop new calls, then destroy).
app.on('before-quit', () => knowledgeView?.shutdown())
app.on('will-quit', shutdown.willQuit)
// 准备好的新版本在这里交给换包脚本；退出被取消时不会走到。
app.on('quit', () => appUpdater?.onQuit())

// window-all-closed fires only if tray is null (i.e., user chose Quit from
// tray menu), because win.on('close') hides and prevents close while tray active.
app.on('window-all-closed', () => {
  if (!tray) app.quit()
})
