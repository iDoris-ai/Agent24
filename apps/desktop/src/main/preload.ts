// Preload script — runs in the renderer's process before any renderer code,
// with access to Node APIs. Exposes a tightly scoped bridge to renderer via
// contextBridge. Capability modules will extend this surface in M1+.

import { contextBridge, ipcRenderer } from 'electron'
import type { NavPrefs } from '../renderer/capabilities/types'
import type { PublicWebSearchResult } from '../shared/public-web-answer'
import type { ChatHistoryHit } from '../shared/chat-search'
import type { ChatGroupsState, ChatHistoryOrganize, ChatHistoryRecord, ChatHistorySummary } from '../shared/chat-history'
import {
  IpcChannels,
  type BackendEndpointResult,
  type BackendRefusalResult,
  type BackendStartupResult,
  type CommImportPickResult,
  type ModuleReadDirResult,
  type CliToolStatus,
  type CliInstallResult,
  type ResidentServiceResult,
  type ResidentServiceStatus,
  type DocumentsEvent,
  type DocumentsModuleStatus,
  type OsPackageProgress,
  type KnowledgeConfigureInput,
  type KnowledgeOnboardPreflight,
  type KnowledgeOnboardResult,
  type KnowledgeUpload,
  type KnowledgeSettingsResult,
  type KnowledgeRepairReport,
  type KnowledgeStatus,
  type KnowledgeViewBounds,
  type KnowledgeViewResult,
  type KnowledgeViewCitation,
  type KnowledgeViewConfirmAsk,
  type KnowledgeDraftEntry,
  type KnowledgeEntryAdmitAnswer,
  type KnowledgeEntryDraftCreated,
  type KnowledgeEntryDraftSaved,
  type KnowledgeEntrySubmitAnswer,
  type KnowledgeEntryDraftSummary,
  type KnowledgeEntryDraftView,
  type KnowledgeEntryKind,
  type KnowledgeViewState,
  type KnowledgeViewTheme,
  type DocumentsImportProgress,
  type DocumentsRequest,
  type DocumentsResponse,
  type DocAgentAccess,
  type OfficeEngineStatus,
  type ReplyExportRequest,
  type ReplyExportResult,
  type TranslationExportResult,
  type DeliverRequest,
  type DeliverResult,
  type BackendProxyRequest,
  type BackendProxyResponse,
  type ChatStreamEvent,
  type ChatStreamStartResult,
  type ApprovalDecisionInput,
  type CreativeViewBounds,
  type CreativeViewResult,
  type ModelCallEnvelope,
  type RunEvent,
  type AppUpdateState,
  type OpenDesignComponentStatusResult,
} from '../shared/ipc-types'
import type { ArkStatus } from '../shared/ark-types'

const api = {
  getNavPrefs: (): Promise<NavPrefs> => ipcRenderer.invoke(IpcChannels.NavPrefsGet),
  setNavPrefs: (prefs: NavPrefs): Promise<void> => ipcRenderer.invoke(IpcChannels.NavPrefsSet, prefs),
  /** UI-02: the main chat's history, kept on this machine. */
  chatHistory: {
    kernel: (): Promise<boolean> => ipcRenderer.invoke(IpcChannels.ChatHistoryKernel),
    list: (): Promise<ChatHistorySummary[]> => ipcRenderer.invoke(IpcChannels.ChatHistoryList),
    get: (id: string): Promise<ChatHistoryRecord | null> => ipcRenderer.invoke(IpcChannels.ChatHistoryGet, id),
    reconcile: (record: ChatHistoryRecord): Promise<void> => ipcRenderer.invoke(IpcChannels.ChatHistoryReconcile, record),
    mismatchCount: (): Promise<number> => ipcRenderer.invoke(IpcChannels.ChatHistoryMismatchCount),
    search: (query: string): Promise<ChatHistoryHit[]> => ipcRenderer.invoke(IpcChannels.ChatHistorySearch, query),
    append: (record: ChatHistoryRecord): Promise<void> => ipcRenderer.invoke(IpcChannels.ChatHistoryAppend, record),
    save: (record: ChatHistoryRecord): Promise<ChatHistorySummary> => ipcRenderer.invoke(IpcChannels.ChatHistorySave, record),
    delete: (id: string): Promise<void> => ipcRenderer.invoke(IpcChannels.ChatHistoryDelete, id),
    clear: (): Promise<void> => ipcRenderer.invoke(IpcChannels.ChatHistoryClear),
    setTitle: (id: string, title: string, source: 'user' | 'model' | 'prompt'): Promise<ChatHistorySummary | null> =>
      ipcRenderer.invoke(IpcChannels.ChatHistorySetTitle, id, title, source),
    organize: (id: string, patch: ChatHistoryOrganize): Promise<ChatHistorySummary | null> =>
      ipcRenderer.invoke(IpcChannels.ChatHistoryOrganize, id, patch),
    promoteRun: (id: string, runId: string): Promise<ChatHistorySummary | null> =>
      ipcRenderer.invoke(IpcChannels.ChatHistoryPromoteRun, id, runId),
    /** M6 C1: the conversation is open: nothing of it is unseen any more. */
    markSeen: (id: string): Promise<ChatHistorySummary | null> =>
      ipcRenderer.invoke(IpcChannels.ChatHistoryMarkSeen, id),
    /** M4 A6: the conversation a schedule's runs go to, if it has one yet. */
    ofSchedule: (scheduleId: string): Promise<string | null> =>
      ipcRenderer.invoke(IpcChannels.ScheduleConversation, scheduleId),
    onChanged: (cb: (summary: ChatHistorySummary) => void): (() => void) => {
      const listener = (_event: unknown, summary: ChatHistorySummary): void => cb(summary)
      ipcRenderer.on(IpcChannels.ChatHistoryChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.ChatHistoryChanged, listener)
    },
  },
  chatGroups: {
    get: (): Promise<ChatGroupsState> => ipcRenderer.invoke(IpcChannels.ChatGroupsGet),
    create: (name: string): Promise<ChatGroupsState> => ipcRenderer.invoke(IpcChannels.ChatGroupsCreate, name),
    rename: (id: string, name: string): Promise<ChatGroupsState> => ipcRenderer.invoke(IpcChannels.ChatGroupsRename, id, name),
    delete: (id: string): Promise<ChatGroupsState> => ipcRenderer.invoke(IpcChannels.ChatGroupsDelete, id),
    setCollapsed: (target: 'assistant' | 'archive' | string, collapsed: boolean): Promise<ChatGroupsState> =>
      ipcRenderer.invoke(IpcChannels.ChatGroupsSetCollapsed, target, collapsed),
  },
  onCliToolSettings: (cb: () => void): (() => void) => {
    ipcRenderer.on(IpcChannels.CliToolOpenSettings, cb)
    return () => ipcRenderer.removeListener(IpcChannels.CliToolOpenSettings, cb)
  },
  cliToolStatus: (): Promise<CliToolStatus> => ipcRenderer.invoke(IpcChannels.CliToolStatus),
  installCliTool: (): Promise<CliInstallResult> => ipcRenderer.invoke(IpcChannels.CliToolInstall),
  repairUserCli: (): Promise<CliInstallResult> => ipcRenderer.invoke(IpcChannels.CliToolRepairUser),
  residentServiceStatus: (): Promise<ResidentServiceStatus> => ipcRenderer.invoke(IpcChannels.ResidentServiceStatus),
  updateBundledModules: (): Promise<boolean> => ipcRenderer.invoke(IpcChannels.ResidentServiceUpdateModules),
  setResidentService: (on: boolean): Promise<ResidentServiceResult> => ipcRenderer.invoke(IpcChannels.ResidentServiceSet, on),

  setAppLocale: (locale: import('../shared/i18n').Locale): Promise<void> => ipcRenderer.invoke(IpcChannels.AppLocale, locale),
  ping: (): Promise<string> => ipcRenderer.invoke(IpcChannels.AppPing),
  setUiLocale: (locale: string): Promise<void> => ipcRenderer.invoke(IpcChannels.AppSetLocale, locale),
  setUiTheme: (theme: 'dark' | 'light'): Promise<void> => ipcRenderer.invoke(IpcChannels.AppSetTheme, theme),
  appUpdate: {
    status: (): Promise<AppUpdateState> => ipcRenderer.invoke(IpcChannels.AppUpdateStatus),
    check: (): Promise<AppUpdateState> => ipcRenderer.invoke(IpcChannels.AppUpdateCheck),
    restart: (): Promise<boolean> => ipcRenderer.invoke(IpcChannels.AppUpdateRestart),
    dismissUpdated: (): Promise<void> => ipcRenderer.invoke(IpcChannels.AppUpdateDismissUpdated),
    onChange: (cb: (state: AppUpdateState) => void): (() => void) => {
      const listener = (_event: unknown, state: AppUpdateState): void => cb(state)
      ipcRenderer.on(IpcChannels.AppUpdateChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.AppUpdateChanged, listener)
    },
  },
  getAppVersion: (): Promise<string> => ipcRenderer.invoke(IpcChannels.AppVersion),
  openExternal: (url: string): Promise<void> => ipcRenderer.invoke(IpcChannels.ShellOpenExternal, url),
  /** UI-43: one short public query. Main chooses the executable and classifies its own session history. `runIds` is accepted and ignored. */
  publicWebSearch: (input: { query: string; sessionId: string; runIds: string[] }): Promise<PublicWebSearchResult> =>
    ipcRenderer.invoke(IpcChannels.PublicWebSearch, input),
  backendProxy: (req: BackendProxyRequest): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.BackendProxy, req),
  /** UI-59: ordinary chat. `start` returns an id; events are that turn only. Cancel aborts the daemon call. */
  chatStream: {
    start: (body: unknown): Promise<ChatStreamStartResult> => ipcRenderer.invoke(IpcChannels.ChatStreamStart, body),
    cancel: (id: string): Promise<void> => ipcRenderer.invoke(IpcChannels.ChatStreamCancel, id),
    onEvent: (cb: (event: ChatStreamEvent) => void): (() => void) => {
      const listener = (_event: unknown, event: ChatStreamEvent): void => cb(event)
      ipcRenderer.on(IpcChannels.ChatStreamEvent, listener)
      return () => ipcRenderer.removeListener(IpcChannels.ChatStreamEvent, listener)
    },
  },
  /** Sin90 write. Main attaches the human key. The page never sees the key. */
  sin90Write: (req: unknown): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.Sin90Write, req),
  /** Plain text to the system clipboard (main process; works without page focus). */
  copyText: (text: string): Promise<boolean> => ipcRenderer.invoke(IpcChannels.ClipboardWriteText, text),
  /** D2: an assistant reply written to a file in Downloads. */
  saveReply: (req: ReplyExportRequest): Promise<ReplyExportResult> => ipcRenderer.invoke(IpcChannels.ChatSaveReply, req),
  sin90KeyStatus: (): Promise<{ available: boolean }> =>
    ipcRenderer.invoke(IpcChannels.Sin90KeyStatus),
  sin90ExportToFile: (): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.Sin90ExportToFile),
  sin90ImportFromFile: (): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.Sin90ImportFromFile),
  modulesGrantReadDir: (name: 'sin90'): Promise<ModuleReadDirResult> =>
    ipcRenderer.invoke(IpcChannels.ModulesGrantReadDir, name),
  modulesRevokeReadDir: (name: 'sin90'): Promise<ModuleReadDirResult> =>
    ipcRenderer.invoke(IpcChannels.ModulesRevokeReadDir, name),
  /** Sin90 hints from the existing events socket, including `{kind:'connected'}` on open. */
  onSin90Event: (cb: (event: { kind: string; payload: unknown }) => void): (() => void) => {
    const listener = (_event: unknown, event: { kind: string; payload: unknown }): void => cb(event)
    ipcRenderer.on(IpcChannels.Sin90Event, listener)
    return () => ipcRenderer.removeListener(IpcChannels.Sin90Event, listener)
  },
  /** A1: elevated; main asks the user in a native dialog before sending. */
  approvalDecide: (id: string, decision: ApprovalDecisionInput): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.ApprovalDecide, id, decision),
  /** A1: elevated; main asks the user in a native dialog before sending. */
  commInstall: (): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.CommInstall),
  /** Elevated; the page sends only the nickname. Main confirms natively, collects the backup password in its own isolated window, lets the user pick the file, and the daemon writes an NIP-49 encrypted backup there (0600, never overwriting). Resolves with `{nickname,npub,path,format}` only. */
  commIdentityExport: (nickname: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommIdentityExport, nickname),
  /** Reveal the file just exported. `filePath` must be exactly that path; main refuses any other. */
  commRevealExport: (filePath: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommRevealExport, filePath),
  /** Elevated comm write, validated in main (not on the generic proxy). */
  commContactRename: (name: string, nickname: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommContactRename, name, nickname),
  commContactRemove: (name: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommContactRemove, name),
  commContactAdd: (nickname: string, npub: string, role: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommContactAdd, nickname, npub, role),
  /** Elevated comm write, validated in main (not on the generic proxy). */
  commSend: (to: string, content: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommSend, to, content),

  commGroupCreate: (name: string, invitees: string[]): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommGroupCreate, name, invitees),
  commGroupSend: (groupId: string, body: string, logicalId: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommGroupSend, groupId, body, logicalId),
  commGroupAccept: (inviteId: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommGroupAccept, inviteId),
  commGroupRetry: (groupId: string, logicalId: string): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommGroupRetry, groupId, logicalId),

  /** Native open dialog for a `.ncryptsec` backup. Resolves with a file NAME and a single-use ticket (never the path or contents). */
  commImportPick: (): Promise<CommImportPickResult> => ipcRenderer.invoke(IpcChannels.CommImportPick),
  /** Restore the picked backup under `nickname`. Main asks for the backup password in its own window; the page never sees it. */
  commIdentityImport: (ticket: string, nickname: string, makeDefault: boolean): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.CommIdentityImport, ticket, nickname, makeDefault),

  /** Elevated: main shows a native folder picker and confirm, then asks for the keystore password in its own window. The page supplies nothing. */
  commHomeImport: (): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.CommHomeImport),
  /** Elevated: replaces the relay list. Main validates the URLs and confirms natively when the list changes. */
  commRelaySet: (relays: string[]): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.CommRelaySet, relays),
  /** Elevated: activates one body/evals pair. The page names the skill, the two revision ids and the failing case ids it accepts; main builds the confirmation from the daemon's record and ignores any summary or generation the page adds. */
  skillsActivate: (input: { skillId: string; bodyRevisionId: string; evalsRevisionId: string; accepted?: string[] }): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.SkillsActivate, input),
  /** Elevated: moves the pointer back to one recorded activation. */
  skillsRollback: (input: { skillId: string; rollbackActivationId: string }): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.SkillsRollback, input),
  /** Elevated: main asks for the keystore password in its own window; the page only says whether to remember it. */
  commUnlock: (remember: boolean): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.CommUnlock, remember),

  osModuleSetEnabled: (name: string, enabled: boolean): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.OsModuleSetEnabled, name, enabled),
  /** T1-2: elevated; uninstalls the documents module (fixed in main). Main asks first. */
  osModuleUninstall: (): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.OsModuleUninstall),
  /** T1-2: elevated; installs the documents module the app carries. Main asks first. */
  osModuleInstallBundled: (): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.OsModuleInstallBundled),
  /** OSI-1: latest registered release (version only). An unknown id is rejected in main. */
  osPackageLatest: (id: string): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.OsPackageLatest, id),
  /** OSI-1: native confirm, download, SHA256SUMS, then `agent24 os install`. */
  osPackageInstall: (id: string): Promise<BackendProxyResponse> => ipcRenderer.invoke(IpcChannels.OsPackageInstall, id),
  onOsPackageProgress: (cb: (progress: OsPackageProgress) => void): (() => void) => {
    const listener = (_event: unknown, progress: OsPackageProgress): void => cb(progress)
    ipcRenderer.on(IpcChannels.OsPackageProgress, listener)
    return () => ipcRenderer.removeListener(IpcChannels.OsPackageProgress, listener)
  },
  /** A-3: elevated; disables/enables AgentEar (the name is fixed in main).
   *  Main asks the user in a native dialog before sending. */
  agentearSetEnabled: (enabled: boolean): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.AgentEarSetEnabled, enabled),
  /** A-3: elevated; revokes AgentEar's pairing. Main asks first. */
  agentearUnpair: (): Promise<BackendProxyResponse> =>
    ipcRenderer.invoke(IpcChannels.AgentEarUnpair),
  backendEndpoint: (): Promise<BackendEndpointResult | null> =>
    ipcRenderer.invoke(IpcChannels.BackendEndpoint),
  /** Ask main to start the daemon again (the tray's restart). */
  retryBackend: (): Promise<BackendEndpointResult | null> =>
    ipcRenderer.invoke(IpcChannels.BackendEndpoint, 'retry'),
  /** Usable connection, start failure, and enrolment refusal. Not process liveness. */
  backendStartup: (): Promise<BackendStartupResult> =>
    ipcRenderer.invoke(IpcChannels.BackendStartup),
  onBackendReady: (listener: () => void): (() => void) => {
    const ready = (): void => listener()
    ipcRenderer.on(IpcChannels.BackendReady, ready)
    return () => ipcRenderer.removeListener(IpcChannels.BackendReady, ready)
  },
  /** Show the daemon log main already writes. No path crosses the bridge. */
  revealDaemonLog: (): Promise<boolean> =>
    ipcRenderer.invoke(IpcChannels.BackendRevealLog),
  backendRefusal: (): Promise<BackendRefusalResult | null> =>
    ipcRenderer.invoke(IpcChannels.BackendRefusal),
  creativeShow: (bounds: CreativeViewBounds): Promise<CreativeViewResult> =>
    ipcRenderer.invoke(IpcChannels.CreativeShow, bounds),
  creativeRestart: (bounds: CreativeViewBounds): Promise<CreativeViewResult> =>
    ipcRenderer.invoke(IpcChannels.CreativeRestart, bounds),
  creativeBounds: (bounds: CreativeViewBounds): Promise<void> =>
    ipcRenderer.invoke(IpcChannels.CreativeBounds, bounds),
  creativeHide: (): Promise<void> =>
    ipcRenderer.invoke(IpcChannels.CreativeHide),
  openDesignComponentStatus: (): Promise<OpenDesignComponentStatusResult> =>
    ipcRenderer.invoke(IpcChannels.OpenDesignComponentStatus),
  openDesignComponentInstall: (): Promise<OpenDesignComponentStatusResult> =>
    ipcRenderer.invoke(IpcChannels.OpenDesignComponentInstall),
  openDesignComponentPause: (): Promise<OpenDesignComponentStatusResult> =>
    ipcRenderer.invoke(IpcChannels.OpenDesignComponentPause),
  onOpenDesignComponentProgress: (cb: (status: OpenDesignComponentStatusResult) => void): (() => void) => {
    const listener = (_event: unknown, status: OpenDesignComponentStatusResult): void => cb(status)
    ipcRenderer.on(IpcChannels.OpenDesignComponentProgress, listener)
    return () => ipcRenderer.removeListener(IpcChannels.OpenDesignComponentProgress, listener)
  },
  arkStatus: (): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkStatus),
  arkInstallDefault: (): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkInstallDefault),
  arkInstallPack: (id: string): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkInstallPack, id),
  arkRemovePack: (id: string): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkRemovePack, id),
  arkCancel: (): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkCancel),
  arkOpen: (): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkOpen),
  arkEnter: (): Promise<ArkStatus> => ipcRenderer.invoke(IpcChannels.ArkEnter),
  arkLeave: (): Promise<void> => ipcRenderer.invoke(IpcChannels.ArkLeave),
  onArkProgress: (cb: (status: ArkStatus) => void): (() => void) => {
    const listener = (_event: unknown, status: ArkStatus): void => cb(status)
    ipcRenderer.on(IpcChannels.ArkProgress, listener)
    return () => ipcRenderer.removeListener(IpcChannels.ArkProgress, listener)
  },
  // A3-4: subscribe to agentear.event/1 envelopes pushed from main
  // (agentear-events.ts / agentear-log.ts). Returns an unsubscribe function
  // so React effects can clean up on unmount without leaking listeners
  // across page switches.
  onAgentEarEvent: (cb: (envelope: unknown) => void): (() => void) => {
    const listener = (_event: unknown, envelope: unknown): void => cb(envelope)
    ipcRenderer.on(IpcChannels.AgentEarEvent, listener)
    return () => ipcRenderer.removeListener(IpcChannels.AgentEarEvent, listener)
  },
  // A3-4 review M5: pull the main process's current log (agentear-log.ts) on
  // mount, so the panel doesn't start empty every time it's navigated back to.
  agentearSnapshot: (): Promise<unknown[]> =>
    ipcRenderer.invoke(IpcChannels.AgentEarSnapshot),
  // ME4-desktop-model-ui: same push/pull pair, for the kernel's `model.call`
  // WS events (main/model-call-log.ts) — mirrors onAgentEarEvent/agentearSnapshot.
  // M4 A3: runs' and approvals' changes, for the history list's filters.
  onRunEvent: (cb: (event: RunEvent) => void): (() => void) => {
    const listener = (_event: unknown, event: RunEvent): void => cb(event)
    ipcRenderer.on(IpcChannels.RunEvent, listener)
    return () => ipcRenderer.removeListener(IpcChannels.RunEvent, listener)
  },
  onModelCallEvent: (cb: (call: ModelCallEnvelope) => void): (() => void) => {
    const listener = (_event: unknown, call: ModelCallEnvelope): void => cb(call)
    ipcRenderer.on(IpcChannels.ModelCallEvent, listener)
    return () => ipcRenderer.removeListener(IpcChannels.ModelCallEvent, listener)
  },
  modelCallSnapshot: (): Promise<ModelCallEnvelope[]> =>
    ipcRenderer.invoke(IpcChannels.ModelCallSnapshot),
  // Knowledge settings: the key goes in, never comes back (main/knowledge-settings.ts).
  knowledge: {
    status: (): Promise<KnowledgeStatus> => ipcRenderer.invoke(IpcChannels.KnowledgeStatus),
    /** K2: check the server now. */
    check: (): Promise<KnowledgeStatus | null> => ipcRenderer.invoke(IpcChannels.KnowledgeCheck),
    configure: (input: KnowledgeConfigureInput): Promise<KnowledgeSettingsResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeConfigure, input),
    setEnabled: (enabled: boolean): Promise<KnowledgeSettingsResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeSetEnabled, enabled),
    /** Loop 9 3c: remote server or the local Lite. */
    setSource: (source: 'remote' | 'local'): Promise<KnowledgeSettingsResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeSetSource, source),
    /** Loop 9 3c: install or launch the local Lite again. */
    liteRetry: (): Promise<void> => ipcRenderer.invoke(IpcChannels.KnowledgeLiteRetry),
    /** The knowledge page did not open: main looks into it. `manual`: the user asked. */
    repair: (manual: boolean): Promise<KnowledgeRepairReport | null> => ipcRenderer.invoke(IpcChannels.KnowledgeRepair, manual),
    /** L7-K2: mock onboarding. The activation code and the key stay in main. */
    onboardPreflight: (): Promise<KnowledgeOnboardPreflight> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeOnboardPreflight),
    onboardRun: (input: { localOnly: boolean }): Promise<KnowledgeOnboardResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeOnboardRun, input),
    /** L7-K2 A3: pick files and upload them. Paths stay in main. */
    uploadPick: (): Promise<KnowledgeUpload[]> => ipcRenderer.invoke(IpcChannels.KnowledgeUploadPick),
    uploadList: (): Promise<KnowledgeUpload[]> => ipcRenderer.invoke(IpcChannels.KnowledgeUploadList),
    uploadCancel: (id: string): Promise<KnowledgeUpload | null> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeUploadCancel, id),
    onUploadChanged: (cb: (uploads: KnowledgeUpload[]) => void): (() => void) => {
      const listener = (_event: unknown, uploads: KnowledgeUpload[]): void => cb(uploads)
      ipcRenderer.on(IpcChannels.KnowledgeUploadChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.KnowledgeUploadChanged, listener)
    },
  },
  // KB-C2-03: where to draw the KnowledgeView; main owns everything else.
  knowledgeView: {
    show: (bounds: KnowledgeViewBounds, theme: KnowledgeViewTheme): Promise<KnowledgeViewResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeViewShow, bounds, theme),
    bounds: (bounds: KnowledgeViewBounds): Promise<void> => ipcRenderer.invoke(IpcChannels.KnowledgeViewBounds, bounds),
    hide: (): Promise<void> => ipcRenderer.invoke(IpcChannels.KnowledgeViewHide),
    reload: (bounds: KnowledgeViewBounds, theme: KnowledgeViewTheme): Promise<KnowledgeViewResult> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeViewReload, bounds, theme),
    onState: (cb: (state: KnowledgeViewState) => void): (() => void) => {
      const listener = (_event: unknown, state: KnowledgeViewState): void => cb(state)
      ipcRenderer.on(IpcChannels.KnowledgeViewState, listener)
      return () => ipcRenderer.removeListener(IpcChannels.KnowledgeViewState, listener)
    },
    onCitation: (cb: (citation: KnowledgeViewCitation) => void): (() => void) => {
      const listener = (_event: unknown, citation: KnowledgeViewCitation): void => cb(citation)
      ipcRenderer.on(IpcChannels.KnowledgeViewCitation, listener)
      return () => ipcRenderer.removeListener(IpcChannels.KnowledgeViewCitation, listener)
    },
    onConfirm: (cb: (ask: KnowledgeViewConfirmAsk) => void): (() => void) => {
      const listener = (_event: unknown, ask: KnowledgeViewConfirmAsk): void => cb(ask)
      ipcRenderer.on(IpcChannels.KnowledgeViewConfirm, listener)
      return () => ipcRenderer.removeListener(IpcChannels.KnowledgeViewConfirm, listener)
    },
    answer: (id: string, confirmed: boolean): Promise<void> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeViewAnswer, id, confirmed),
    /** M4 A7: dialog `id` is up; `activeId` is the conversation open in the main window, or null. */
    shown: (id: string, activeId: string | null): Promise<void> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeViewShown, id, activeId),
  },
  // KB-C2-04b-2 (U7.2): draft attachments the user confirmed into this chat.
  knowledgeDraft: {
    list: (): Promise<KnowledgeDraftEntry[]> => ipcRenderer.invoke(IpcChannels.KnowledgeDraftList),
    remove: (id: string): Promise<void> => ipcRenderer.invoke(IpcChannels.KnowledgeDraftRemove, id),
    onChanged: (cb: (entries: KnowledgeDraftEntry[]) => void): (() => void) => {
      const listener = (_event: unknown, entries: KnowledgeDraftEntry[]): void => cb(entries)
      ipcRenderer.on(IpcChannels.KnowledgeDraftChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.KnowledgeDraftChanged, listener)
    },
  },
  // KB-SOP-01a (#1669): main checks the conversation, then asks the user itself.
  knowledgeEntry: {
    admit: (conversationId: string): Promise<KnowledgeEntryAdmitAnswer> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryAdmit, conversationId),
    // KB-SOP-01b-2: drafting from the ticket main handed out, and the drafts.
    createDraft: (ticket: string, range: { from: number; to: number }): Promise<KnowledgeEntryDraftCreated> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftCreate, ticket, range),
    listDrafts: (): Promise<KnowledgeEntryDraftSummary[]> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftList),
    getDraft: (id: string): Promise<KnowledgeEntryDraftView | null> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftGet, id),
    updateDraft: (id: string, patch: { kind: KnowledgeEntryKind; title: string; body: string }): Promise<KnowledgeEntryDraftSaved> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftUpdate, id, patch),
    redactDraft: (id: string): Promise<KnowledgeEntryDraftSaved> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftRedact, id),
    withdrawDraft: (id: string): Promise<boolean> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntryDraftWithdraw, id),
    submit: (id: string, knowledgeBaseId: string): Promise<KnowledgeEntrySubmitAnswer> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntrySubmit, id, knowledgeBaseId),
    submitStatus: (id: string): Promise<KnowledgeEntrySubmitAnswer> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntrySubmitStatus, id),
    retractSubmission: (id: string): Promise<KnowledgeEntrySubmitAnswer> =>
      ipcRenderer.invoke(IpcChannels.KnowledgeEntrySubmitRetract, id),
  },
  // ADR-DOC-01 D5: the Documenting OS, by operation, never by path.
  documents: {
    request: <R extends DocumentsRequest>(req: R): Promise<DocumentsResponse<R['op']>> =>
      ipcRenderer.invoke(IpcChannels.DocumentsRequest, req),
    /** T1-1/T1-2: the documents module as it is on disk now. */
    moduleStatus: (): Promise<DocumentsModuleStatus> => ipcRenderer.invoke(IpcChannels.DocumentsModuleStatus),
    /** Picks a PDF, JPEG, PNG, DOCX, XLSX or PPTX and imports it; null if the user cancels. */
    importFile: (): Promise<DocumentsResponse<'job'> | null> =>
      ipcRenderer.invoke(IpcChannels.DocumentsImportFile),
    onImportProgress: (cb: (p: DocumentsImportProgress) => void): (() => void) => {
      const listener = (_event: unknown, p: DocumentsImportProgress): void => cb(p)
      ipcRenderer.on(IpcChannels.DocumentsImportProgress, listener)
      return () => ipcRenderer.removeListener(IpcChannels.DocumentsImportProgress, listener)
    },
    officeEngineStatus: (): Promise<OfficeEngineStatus> =>
      ipcRenderer.invoke(IpcChannels.DocumentsOfficeEngineStatus),
    installOfficeEngine: (): Promise<OfficeEngineStatus> =>
      ipcRenderer.invoke(IpcChannels.DocumentsOfficeEngineInstall),
    agentAccess: (action: 'state' | 'enable' | 'disable' | 'sync'): Promise<DocAgentAccess> =>
      ipcRenderer.invoke(IpcChannels.DocumentsAgentAccess, action),
    /** D4: write the translated HTML to a DOCX in Downloads and import its PDF. */
    revealDownload: (name: string): Promise<boolean> => ipcRenderer.invoke(IpcChannels.DocumentsRevealDownload, name),
    /** D5a: a library document saved to Downloads; `docxName` is the file's name. */
    saveDownload: (documentId: string, title: string, revision?: number): Promise<TranslationExportResult> =>
      revision === undefined
        ? ipcRenderer.invoke(IpcChannels.DocumentsSaveDownload, documentId, title)
        : ipcRenderer.invoke(IpcChannels.DocumentsSaveDownload, documentId, title, revision),
    /** L8 DOC-4: a clean copy saved where the user picks in the save dialog, then its receipt. */
    deliver: (req: DeliverRequest): Promise<DeliverResult> => ipcRenderer.invoke(IpcChannels.DocumentsDeliver, req),
    exportTranslation: (req: { title: string; paragraphs: Array<{ text: string; pageBreakBefore: boolean; level?: 1 | 2 | 3 }>; lang: 'en' | 'zh' }): Promise<TranslationExportResult> =>
      ipcRenderer.invoke(IpcChannels.DocumentsExportTranslation, req),
    onOfficeEngineChanged: (cb: (s: OfficeEngineStatus) => void): (() => void) => {
      const listener = (_event: unknown, s: OfficeEngineStatus): void => cb(s)
      ipcRenderer.on(IpcChannels.DocumentsOfficeEngineChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.DocumentsOfficeEngineChanged, listener)
    },
    pdfWordEngineStatus: (): Promise<OfficeEngineStatus> =>
      ipcRenderer.invoke(IpcChannels.DocumentsPdfWordEngineStatus),
    installPdfWordEngine: (): Promise<OfficeEngineStatus> =>
      ipcRenderer.invoke(IpcChannels.DocumentsPdfWordEngineInstall),
    onPdfWordEngineChanged: (cb: (s: OfficeEngineStatus) => void): (() => void) => {
      const listener = (_event: unknown, s: OfficeEngineStatus): void => cb(s)
      ipcRenderer.on(IpcChannels.DocumentsPdfWordEngineChanged, listener)
      return () => ipcRenderer.removeListener(IpcChannels.DocumentsPdfWordEngineChanged, listener)
    },
    /** The OS's job and document events (hints: read the job or list again). */
    onEvent: (cb: (e: DocumentsEvent) => void): (() => void) => {
      const listener = (_event: unknown, e: DocumentsEvent): void => cb(e)
      ipcRenderer.on(IpcChannels.DocumentsEvent, listener)
      return () => ipcRenderer.removeListener(IpcChannels.DocumentsEvent, listener)
    },
  },
} as const

contextBridge.exposeInMainWorld('agent24', api)

export type Agent24API = typeof api
