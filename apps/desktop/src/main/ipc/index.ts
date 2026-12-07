// IPC handler registry. M0/M1 starter handlers; capability modules will
// register their own handlers here via the module loader (later M1 task).

import fs from 'node:fs'
import { homedir } from 'node:os'
import path from 'node:path'
import { randomBytes } from 'node:crypto'
import { execFile, type ChildProcess } from 'node:child_process'
import { app, BrowserWindow, clipboard, dialog, ipcMain, nativeTheme, shell, type IpcMainInvokeEvent } from 'electron'
import { themeSourceOf } from '../window-glass'
import { createNavPrefsStore } from '../nav-prefs'
import { createChatHistoryStore } from '../chat-history'
import { withDocumentsDelegation } from '../documents-delegation'
import { daemonCliEndpoint, daemonConnection, daemonElevation, getBackendEndpoint, getDaemonStartupFailure } from '../backend-manager'
import { tryDataDir } from '../data-dir'
import { revealDaemonLog } from '../startup-log'
import { startupSnapshot } from '../../shared/startup-gate'
import { findAllowedRoute, proxyError, timeoutFor, withKnowledgeBinding } from '../backend-proxy'
import { openChatStream } from '../chat-stream'
import { daemonFloorReader } from '../knowledge-entry-floor'
import { defaultPublicWebExec, installedAgentReach, parsePublicWebSearchInput, searchPublicWeb } from '../public-web-search'
import { approvalConfirmShown } from '../elevated-request'
import { sendModuleWrite } from '../module-delegation'
import type { KnowledgeController } from '../knowledge-settings'
import { OMLX_DEFAULT_PORT, omlxListenPortOccupied } from '../omlx-kept'
import { parsePort } from '../omlx-validate'
import { backupFileStem, isGroupChatId, isSafeBackupPassword, isSafeMessage, isSafeName, isValidNpub, normalizeRelayUrl, parseRelayList } from '../comm-validate'
import { readBackupFile } from '../backup-file'
import {
  promptBackupPassword as openBackupPasswordWindow,
  promptRestorePassword as openRestorePasswordWindow,
  promptUnlockPassword as openUnlockPasswordWindow,
  promptHomeImportPassword as openHomeImportPasswordWindow,
} from '../backup-password-window'
import { mt, setMainLocale, isMainLocale } from '../main-i18n'
import { handleSkillActivate } from '../skill-activate'
import { stopWithin } from '../creative-serve-web'
import type { IpcGuard } from './guard'
import { documentsCall } from '../documents'
import { approvalDialog, wholeLibrary, type DocumentLookups } from '../approval-dialog'
import { desktopSin90ExportToFile, desktopSin90ImportFromFile, desktopSin90Write, sin90KeyAvailable } from '../sin90-write'
import { importFile } from '../documents-import'
import type { ModuleActionResult } from '../documents-module'
import { formatBytes, type OsPackageResult } from '../os-package-install'
import { isRegisteredOsPackage } from '../../shared/os-package-registry'
import { IpcChannels } from '../../shared/ipc-types'
import type {
  CommImportPickResult,
  DocumentsModuleStatus,
  OsPackageProgress,
  KnowledgeOnboardPreflight,
  KnowledgeOnboardResult,
  KnowledgeUpload,
  KnowledgeRepairReport,
  KnowledgeSettingsResult,
  KnowledgeStatus,
  LiteKnowledgeStatus,
  BackendEndpointResult,
  BackendRefusalResult,
  BackendStartupResult,
  BackendProxyRequest,
  BackendProxyResponse,
  OmlxStartResult,
  OmlxStopResult,
} from '../../shared/ipc-types'

const BACKEND_HOST = '127.0.0.1'

// 过渡：ID-3 后由 iDoris 接管并删除。
// oMLX server management. Only the child this app spawned; never a server the
// user started themselves (FU-114). The start path may look at process/port
// occupancy to avoid a second launch. It does not list or call models.
let omlxProcess: ChildProcess | null = null
/** In-flight stop. start and stop both await it so they cannot overlap. */
let omlxStopping: Promise<void> | null = null
/** Quit latch so before-quit and the shutdown wait share one bounded stop. */
let ownedOmlxQuit: Promise<boolean> | null = null
/** Whether quitting leaves the oMLX this app started running; set by registerIpcHandlers. */
let keepOwnedOmlxOnQuit: () => boolean = () => false
/** Port of the child `OmlxStart` actually spawned; null once that child has exited. */
let omlxPort: number | null = null
/** Records the pid and port of an oMLX a quit leaves running. Set by registerIpcHandlers. */
let rememberKept: (k: { pid: number; port: number }) => void = () => {}
/** The child already handed to `rememberKept`, so a later keep-quit does not record it again. */
let keptRemembered: ChildProcess | null = null
/** Stops what earlier quits left running and recorded (omlx-kept.ts). Set by registerIpcHandlers. */
let stopKept: () => Promise<void> = () => Promise.resolve()
/** Its run in this process: a quit enters ensureOwnedOmlxQuit again after the
 *  latch cleared (app.quit() fires before-quit again), and a record that could
 *  not be read is left on file; it is looked at once per process. */
let keptStopRun: Promise<void> | null = null

/** SIGTERM grace before SIGKILL. Same 5s as creative-serve-web checkout
 *  (`CHECKOUT_STOP_TIMEOUT_MS`). Single PID only: a process-group kill needs
 *  `detached` plus a PGID-reuse check this call site does not have. */
const OMLX_STOP_GRACE_MS = 5_000
/** After SIGKILL, give up waiting for `exit` so stop cannot hang forever. */
const OMLX_KILL_FALLBACK_MS = 2_000
/** before-quit waits at most grace + SIGKILL fallback + a little slack. */
export const OMLX_QUIT_STOP_BUDGET_MS = OMLX_STOP_GRACE_MS + OMLX_KILL_FALLBACK_MS + 1_000
let omlxStopGraceMs = OMLX_STOP_GRACE_MS
let omlxKillFallbackMs = OMLX_KILL_FALLBACK_MS
/** Whether `port` already has a listener. Not a model probe. */
let omlxPortOccupied: (port: number) => Promise<boolean> = omlxListenPortOccupied

export function setOmlxStopGraceMsForTests(ms: number): void {
  omlxStopGraceMs = ms
}

export function setOmlxKillFallbackMsForTests(ms: number): void {
  omlxKillFallbackMs = ms
}

/** Drop the owned handle without signalling it. */
export function resetOmlxProcessForTests(): void {
  omlxProcess = null
  omlxStopping = null
  ownedOmlxQuit = null
  omlxPort = null
  keptRemembered = null
  keptStopRun = null
  omlxStopGraceMs = OMLX_STOP_GRACE_MS
  omlxKillFallbackMs = OMLX_KILL_FALLBACK_MS
  omlxPortOccupied = omlxListenPortOccupied
}

/** Test seam: replace the loopback port check. Null restores the real one. */
export function setOmlxPortOccupiedForTests(fn: ((port: number) => Promise<boolean>) | null): void {
  omlxPortOccupied = fn ?? omlxListenPortOccupied
}

function omlxExited(child: ChildProcess): boolean {
  return child.exitCode != null || child.signalCode != null
}

/** SIGTERM, then SIGKILL after the grace. Resolves on `exit`, when `kill`
 *  reports the pid is already gone, or when `exit` never follows SIGKILL.
 *  The caller's slot must already have released `child`. */
function terminateOwnedOmlx(child: ChildProcess): Promise<void> {
  if (omlxExited(child)) return Promise.resolve()
  return new Promise((resolve) => {
    let settled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const finish = (): void => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      child.removeListener('exit', onExit)
      child.removeListener('error', onError)
      resolve()
    }
    const onExit = (): void => finish()
    // Spawn failure emits `error` and may never emit `exit`.
    const onError = (): void => {
      if (child.pid == null || omlxExited(child)) finish()
    }
    const signal = (name: NodeJS.Signals): void => {
      // ChildProcess.kill returns false on ESRCH (pid already gone). It does
      // not throw for that. A throw here is a bad signal, not a missing pid;
      // leave the grace timer to escalate.
      let delivered = false
      try {
        delivered = child.kill(name)
      } catch {
        return
      }
      if (!delivered) finish()
    }
    const escalate = (): void => {
      if (settled) return
      signal('SIGKILL')
      if (settled) return
      timer = setTimeout(finish, omlxKillFallbackMs)
      timer.unref?.()
    }
    timer = setTimeout(escalate, omlxStopGraceMs)
    timer.unref?.()
    child.on('exit', onExit)
    child.on('error', onError)
    if (omlxExited(child)) {
      finish()
      return
    }
    signal('SIGTERM')
  })
}

/** Stop the child this app spawned. False when the slot was empty or a stop
 *  was already in flight (that stop owns the child). SIGTERM is sent before
 *  the first await when this call owns the child. */
export async function stopOwnedOmlx(): Promise<boolean> {
  if (omlxStopping) {
    await omlxStopping
    return false
  }
  const child = omlxProcess
  if (!child) return false
  omlxProcess = null
  const stopping = terminateOwnedOmlx(child).finally(() => {
    if (omlxStopping === stopping) omlxStopping = null
  })
  omlxStopping = stopping
  await stopping
  return true
}

/** A quit that leaves the child running: record it once (pid and the port it
 *  was started on), so a later quit with the service not installed can stop
 *  it (omlx-kept.ts). */
function keepOwnedOmlx(): Promise<boolean> {
  const child = omlxProcess
  const port = omlxPort
  if (child && child.pid != null && port !== null && keptRemembered !== child) {
    keptRemembered = child
    try {
      rememberKept({ pid: child.pid, port })
    } catch (e) {
      console.warn('[omlx] failed to record the oMLX a quit left running', e)
    }
  }
  return Promise.resolve(false)
}

/** A quit that stops: what earlier quits left running goes too, inside the
 *  same budget. Never throws, never rejects. */
function stopKeptOnQuit(): Promise<void> {
  keptStopRun ??= runKeptStop()
  return keptStopRun
}

function runKeptStop(): Promise<void> {
  try {
    return stopKept().catch((e: unknown) => { console.warn('[omlx] failed to stop the oMLX an earlier quit left running', e) })
  } catch (e) {
    console.warn('[omlx] failed to stop the oMLX an earlier quit left running', e)
    return Promise.resolve()
  }
}

/** before-quit entry. The first call sends SIGTERM before it returns, then
 *  waits at most {@link OMLX_QUIT_STOP_BUDGET_MS} (same shape as
 *  `creative-serve-web`'s `stopWithin`). Later calls share that wait. When it
 *  stops, what earlier quits left running is stopped in the same wait; that
 *  stop's identity checks (ps, lsof) run synchronously before the budget
 *  starts, at most about 4 s in the worst case (omlx-kept.ts stopKeptOmlx). */
export function ensureOwnedOmlxQuit(): Promise<boolean> {
  if (ownedOmlxQuit) return ownedOmlxQuit
  // The resident service daemon uses it after the app is gone (M5 B4).
  if (keepOwnedOmlxOnQuit()) return keepOwnedOmlx()
  const stopping = stopOwnedOmlx()
  const kept = stopKeptOnQuit()
  const bounded = stopWithin({ stop: () => Promise.all([stopping, kept]) }, OMLX_QUIT_STOP_BUDGET_MS)
  ownedOmlxQuit = bounded
  void bounded.finally(() => {
    if (ownedOmlxQuit === bounded) ownedOmlxQuit = null
  })
  return bounded
}

// Allowlist of URL prefixes permitted for shell.openExternal. Anything
// not matching is rejected silently — prevents IPC injection opening
// file:// or other dangerous schemes.
const EXTERNAL_URL_ALLOWLIST = ['https://', 'http://'] as const

// The daemon's private host interface (`/api/v1/host/…`, KB-HOST-01) belongs
// to main alone: the renderer's generic proxy never reaches it, or the page
// would act with the product host's authority (UI-BRIDGE U1.5). The daemon
// routes on the raw path, so that is what decides; a decoded and normalized
// form that lands there is refused as well, and one that does not decode
// falls back to the raw verdict.
const HOST_INTERFACE = /^\/api\/v1\/host(\/|$)/i

export function reachesHostInterface(requestPath: string): boolean {
  return reachesPrefix(HOST_INTERFACE, requestPath)
}

// CORE-2 AgentEar S3: the daemon's desktop confirmation channel
// (`/api/v1/presence/challenges/…`) belongs to main alone. If the renderer
// could read or answer a challenge it could approve its own elevation, so the
// proxy refuses the whole `/presence` subtree on top of the allowlist, by the
// same raw / decoded / normalized rule as the host interface.
const PRESENCE_CHANNEL = /^(\/api\/v1)?\/presence(\/|$)/i

export function reachesPresenceChannel(requestPath: string): boolean {
  return reachesPrefix(PRESENCE_CHANNEL, requestPath)
}

function reachesPrefix(prefix: RegExp, requestPath: string): boolean {
  const raw = requestPath.split(/[?#]/, 1)[0] ?? ''
  const hits = (path: string) => prefix.test(path.replace(/\/{2,}/g, '/'))
  if (hits(raw)) return true
  try {
    return hits(new URL(decodeURIComponent(raw), 'http://daemon').pathname)
  } catch {
    return false
  }
}

/** How long the Documents page waits for the daemon's module list. */
const DOCUMENTS_STATUS_TIMEOUT_MS = 5_000

/** The documents entry of `GET /api/v1/os` (os.json as the daemon sees it), or
 * undefined when the daemon does not list it or did not answer. */
async function documentsOsEntry(timeoutMs?: number): Promise<{ name?: unknown; enabled?: unknown } | undefined> {
  const list = await proxyToBackend({ method: 'GET', path: '/api/v1/os' }, timeoutMs)
  const mods = (list.data as { modules?: { name?: unknown; enabled?: unknown }[] } | null)?.modules
  return list.ok && Array.isArray(mods) ? mods.find((m) => m.name === 'documents') : undefined
}

/** Ready-to-use daemon access for main-process code (not allowlisted: callers
 *  here build their own fixed paths). */
function proxyToBackend(req: BackendProxyRequest, timeoutMs?: number): Promise<BackendProxyResponse> {
  // Port and credential come from the backend's ready line (dynamic port +
  // token for agent24d; fixed 8765 and no credential for the node mock).
  // Without a usable credential nothing is sent. With the service daemon an
  // elevated route is confirmed once and retried (M5 B3, elevated-request.ts).
  // Module writes that come back `module_delegation_required` are delegated
  // once and retried here, the same path Sin90's `sin90:write` uses.
  return sendModuleWrite(req, { host: BACKEND_HOST, ...(timeoutMs === undefined ? {} : { timeoutMs }) }, {
    connection: daemonConnection,
    elevation: daemonElevation,
  })
}

function isBackendProxyRequest(req: unknown): req is BackendProxyRequest {
  if (typeof req !== 'object' || req === null) return false

  const candidate = req as Record<string, unknown>
  const method = candidate['method']
  const requestPath = candidate['path']
  const allowedMethods = new Set(['GET', 'POST', 'PUT', 'PATCH', 'DELETE'])

  return (
    typeof method === 'string' &&
    allowedMethods.has(method) &&
    typeof requestPath === 'string' &&
    requestPath.startsWith('/') &&
    !requestPath.startsWith('//')
  )
}

/** The daemon's whole export budget is 30 s for Hyphae's run plus one in-daemon scrypt check; this stays well above it. */
const EXPORT_TIMEOUT_MS = 90_000

/**
 * The daemon call is the ONLY step of an export with a deadline. The human steps
 * (confirm, password window, save dialog) have none: a person may take minutes,
 * and a timer over them only desynchronises the UI from what main is doing.
 * They are made to settle by the windows themselves (see backup-password-window).
 *
 * The caller is told at {@link EXPORT_TIMEOUT_MS}; the request itself is
 * aborted a little later, and the exclusive slot is held until it has.
 */
const DAEMON_ABORT_GRACE_MS = 30_000

class OperationTimeout extends Error {
  constructor() { super('timeout') }
}

/** Rejects with {@link OperationTimeout} after `ms` while `work` keeps running; `work` itself is never cut short. */
function deadline<T>(ms: number, work: Promise<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new OperationTimeout()), ms)
    work.then(
      (value) => { clearTimeout(timer); resolve(value) },
      (error: unknown) => { clearTimeout(timer); reject(error instanceof Error ? error : new Error(String(error))) },
    )
  })
}

/**
 * Restore: the one pending backup selection, an opaque ticket standing for a
 * backup the user picked. The file is read and validated once, when picked
 * (backup-file.ts), and its ciphertext is held here in memory: the ticket binds
 * to those bytes, not to a path, so nothing can be swapped in afterwards. It is consumed when used. After a result that is not a
 * success it is re-armed (same ticket, SAME expiry: the TTL is never extended)
 * at most IMPORT_MAX_ATTEMPTS times in total, and only if the user has not
 * picked a different file in the meantime (a newer pick replaces it, so an older
 * flow can never put its own ticket back).
 */
interface PendingBackup { id: string; ncryptsec: string; expires: number; attemptsLeft: number }
let pendingBackup: PendingBackup | null = null
/**
 * The path the daemon confirmed for the last successful key backup.
 * `CommRevealExport` accepts only this exact string, so the renderer cannot
 * point `showItemInFolder` at an arbitrary file.
 */
let lastExportedPath: string | null = null
let lastExportedAt = 0
/** A reveal target is good for this long after the export. */
const REVEAL_TTL_MS = 10 * 60_000

function clearLastExport(): void {
  lastExportedPath = null
  lastExportedAt = 0
}

/** Set by `before-quit`: no new native step may start once the app is going away. */
let quitting = false

/** Test-only: forget the reveal target so cases do not leak into each other. */
export function resetLastCommExportForTests(): void {
  clearLastExport()
  quitting = false
}

function exportResultPath(response: BackendProxyResponse): string | null {
  const body = response.data
  if (!response.ok || typeof body !== 'object' || body === null) return null
  const record = body as { ok?: unknown; data?: unknown }
  if (record.ok !== true || typeof record.data !== 'object' || record.data === null) return null
  const reported = (record.data as { path?: unknown }).path
  return typeof reported === 'string' && reported.length > 0 ? reported : null
}
/** Bumped by every new pick: flows started under an older one can never put their ticket back. */
let backupEpoch = 0
const IMPORT_TICKET_TTL_MS = 5 * 60_000
const IMPORT_MAX_ATTEMPTS = 3

/** True if anything (file, dir, even a dangling symlink) is at `p`. */
function pathExists(p: string): boolean {
  try { fs.lstatSync(p); return true } catch { return false }
}

const SAFE_ID = /^[A-Za-z0-9_.:-]{1,128}$/

/**
 * Parent for the export save sheet. Called only after the password window has
 * settled, so a parent that sheet left disabled is ours to turn back on.
 * A minimized or hidden parent is restored and shown, then focused, and hosts
 * the sheet. Omitting it (app-modal) is only for a parent that is already
 * gone: on macOS that dialog can sit behind other windows or the Dock, and
 * the export IPC never settles.
 */
function saveDialogParent(win: BrowserWindow | null): BrowserWindow | null {
  if (!win) return null
  try {
    if (win.isDestroyed()) return null
    if (win.isMinimized()) win.restore()
    if (!win.isVisible()) win.show()
    if (!win.isEnabled()) win.setEnabled(true)
    app.focus({ steal: true })
    win.focus()
    if (win.isDestroyed()) return null
    return win
  } catch {
    return null
  }
}

/**
 * The save sheet has no deadline (it is a human step). It still has to settle:
 * if its parent closes, or the app starts to quit, treat that as a cancel.
 * Listeners come off either way, and a dialog that rejects afterwards is
 * swallowed here so it cannot escape as an unhandled rejection.
 */
function showSaveDialogUntilGone(
  anchor: BrowserWindow | null,
  options: Electron.SaveDialogOptions,
): Promise<Electron.SaveDialogReturnValue | 'abandoned'> {
  let detach = (): void => {}
  let markAbandoned = (): void => {}
  const abandoned = new Promise<'abandoned'>((resolve) => {
    markAbandoned = () => resolve('abandoned')
    const onParentClosed = (): void => resolve('abandoned')
    const onQuit = (): void => resolve('abandoned')
    let watchingParent = false
    if (anchor) {
      try {
        if (!anchor.isDestroyed()) {
          anchor.on('closed', onParentClosed)
          watchingParent = true
        }
      } catch { /* this parent cannot be watched */ }
    }
    app.on('before-quit', onQuit)
    detach = () => {
      if (watchingParent && anchor) {
        try { anchor.removeListener('closed', onParentClosed) } catch { /* already gone */ }
      }
      app.removeListener('before-quit', onQuit)
    }
  })
  const dialogOutcome = Promise.resolve()
    .then(() => (anchor === null ? dialog.showSaveDialog(options) : dialog.showSaveDialog(anchor, options)))
    .then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => ({ ok: false as const, error }),
    )
  return Promise.race([
    dialogOutcome.then((outcome) => ({ source: 'dialog' as const, outcome })),
    abandoned.then(() => ({ source: 'abandoned' as const })),
  ]).then((winner) => {
    markAbandoned()
    detach()
    if (winner.source === 'abandoned') return 'abandoned'
    if (!winner.outcome.ok) throw winner.outcome.error
    return winner.outcome.value
  })
}

/** Native yes/no for an elevated operation. The text is built here, in main,
 *  so a compromised renderer cannot dress the prompt up. */
async function confirmNative(event: IpcMainInvokeEvent, message: string, detail: string): Promise<boolean> {
  const win = BrowserWindow.fromWebContents(event.sender)
  const opts: Electron.MessageBoxOptions = {
    type: 'warning',
    buttons: [mt('dialog.confirm'), mt('dialog.cancel')],
    defaultId: 1,
    cancelId: 1,
    message,
    detail,
    noLink: true,
  }
  try {
    const result = win ? await dialog.showMessageBox(win, opts) : await dialog.showMessageBox(opts)
    return result.response === 0
  } catch {
    return false
  }
}

/** What the approval box reads of a document, by main itself; slow or failed => null. */
const readDocument = async <T>(req: unknown, pick: (data: unknown) => T | null): Promise<T | null> => {
  let timer: NodeJS.Timeout | undefined
  const late = new Promise<null>((resolve) => { timer = setTimeout(() => resolve(null), 5_000) })
  const res = await Promise.race([documentsCall(req, daemonCliEndpoint).catch(() => null), late]).finally(() => clearTimeout(timer))
  return res && res.ok ? pick(res.data) : null
}
const approvalDocumentLookups: DocumentLookups = {
  title: (id) => readDocument({ op: 'get', documentId: id }, (data) => {
    const title = (data as { title?: unknown } | null)?.title
    return typeof title === 'string' && title ? title : null
  }),
  list: () => readDocument({ op: 'list', limit: 200 }, wholeLibrary),
  detail: (id) => readDocument({ op: 'get', documentId: id }, (data) => {
    const d = data as { title?: unknown; created_at?: unknown; pages?: unknown } | null
    if (typeof d?.title !== 'string' || !d.title || typeof d.created_at !== 'string') return null
    return { title: d.title, pages: typeof d.pages === 'number' ? d.pages : null, importedAt: d.created_at }
  }),
  head: (id) => readDocument({ op: 'get', documentId: id }, (data) => {
    const head = (data as { head_revision?: unknown } | null)?.head_revision
    return typeof head === 'number' && head >= 1 ? head : null
  }),
  fillPreview: (template, source, values, userSaid) => readDocument(
    { op: 'fillPreview', documentId: template, sourceDocumentId: source, values, userSaid },
    (data) => {
      const d = data as { source_title?: unknown; from_material?: unknown; material_read?: unknown } | null
      if (!d || !Array.isArray(d.from_material)) return null
      return {
        sourceTitle: typeof d.source_title === 'string' ? d.source_title : '',
        read: d.material_read !== false,
        values: d.from_material.flatMap((v: { field?: unknown; value?: unknown }) =>
          typeof v?.field === 'string' && typeof v.value === 'string' ? [[v.field, v.value] as [string, string]] : []),
      }
    },
  ),
  paragraphs: (id) => readDocument({ op: 'paragraphs', documentId: id }, (data) => {
    const list = (data as { paragraphs?: unknown } | null)?.paragraphs
    if (!Array.isArray(list)) return null
    return new Map(list.flatMap((p: { index?: unknown; text?: unknown }) =>
      typeof p?.index === 'number' && typeof p.text === 'string' ? [[p.index, p.text] as [number, string]] : []))
  }),
}

/** Shortens text for the native dialog, and says so (with the full length) when it did. */
const clip = (text: string, max: number): string =>
  text.length > max ? `${text.slice(0, max)}${mt('clip.truncated', { length: text.length })}` : text

// eslint-disable-next-line no-control-regex
const hasControlChars = (text: string): boolean => /[\u0000-\u001f\u007f]/.test(text)
const DECISION_SHAPE = /^[a-z_]{1,64}$/

// Sensitive IPCs share one in-flight slot: a script that fires them in a loop
// must not be able to stack native dialogs. Busy => immediate refusal, no queue.
let sensitiveBusy = false
/** Lets a flow keep the slot after it has already answered (a timed-out daemon call still running). */
type Hold = (work: Promise<unknown>) => void
async function exclusive(fn: (hold: Hold) => Promise<BackendProxyResponse>): Promise<BackendProxyResponse> {
  if (sensitiveBusy) {
    return { ok: false, status: 429, data: { error: { code: 'busy', message: mt('err.busy') } } }
  }
  sensitiveBusy = true
  const holds: Promise<unknown>[] = []
  try {
    return await fn((work) => { holds.push(work.catch(() => undefined)) })
  } finally {
    if (holds.length === 0) sensitiveBusy = false
    else void Promise.allSettled(holds).then(() => { sensitiveBusy = false })
  }
}

// A-3: the one attached module the desktop may disable or unpair. Fixed here,
// never taken from the renderer.
const AGENTEAR = 'agentear'
const AGENTEAR_PATH = `/api/v1/attached/${AGENTEAR}`

/** Error codes the AgentEar IPCs promise the renderer. Anything else the
 *  daemon or transport says is folded into one of these. */
export type AgentEarErrorCode =
  | 'invalid_request' | 'busy' | 'cancelled' | 'not_paired' | 'forbidden' | 'daemon_error'
  | 'backend_not_ready' | 'timeout' | 'proxy_failed'

const agentearError = (status: number, code: AgentEarErrorCode, message: string): BackendProxyResponse =>
  ({ ok: false, status, data: { error: { code, message } } })

/** Maps a failed daemon/proxy response onto the stable AgentEar codes. */
function agentearFailure(res: BackendProxyResponse): BackendProxyResponse {
  const code = (res.data as { error?: { code?: unknown } } | null)?.error?.code
  // Transport failures produced by backend-proxy keep their own code.
  if (code === 'backend_not_ready' || code === 'timeout' || code === 'proxy_failed') return res
  if (res.status === 404) return agentearError(404, 'not_paired', mt('err.agentearNotPaired'))
  if (res.status === 401 || res.status === 403) return agentearError(403, 'forbidden', mt('err.agentearForbidden'))
  return agentearError(502, 'daemon_error', mt('err.agentearDaemon'))
}

/** Confirms from the daemon's own list (never from the page) that AgentEar
 *  is paired. Null = go ahead; otherwise the failure to return as is. */
async function agentearPairedOrFailure(): Promise<BackendProxyResponse | null> {
  const list = await proxyToBackend({ method: 'GET', path: '/api/v1/attached' })
  if (!list.ok) return agentearFailure(list)
  const mods = (list.data as { modules?: unknown } | null)?.modules
  const paired = Array.isArray(mods) && mods.some((m) => (m as { name?: unknown } | null)?.name === AGENTEAR)
  return paired ? null : agentearError(404, 'not_paired', mt('err.agentearNotPaired'))
}

const cancelled = (): BackendProxyResponse =>
  ({ ok: false, status: 499, data: { error: { code: 'cancelled', message: mt('err.cancelled') } } })
const invalidRequest = (message: string): BackendProxyResponse =>
  ({ ok: false, status: 400, data: { error: { code: 'invalid_request', message } } })

const moduleActionUnavailable = (): BackendProxyResponse =>
  ({ ok: false, status: 404, data: { error: { code: 'no_bundle', message: mt('err.docmodNoBundle') } } })
/** A T1-2 action's result as the page reads any IPC answer; the code is passed through. */
function moduleActionResponse(result: ModuleActionResult, externalDaemon: boolean): BackendProxyResponse {
  if (result.ok) return { ok: true, status: 200, data: { ok: true } }
  const status = result.code === 'already_installed' ? 409 : result.code === 'no_bundle' ? 404 : 500
  // A daemon started outside the app is not ours to stop; one that holds the
  // database lock makes the CLI fail, and stopping it is the user's call.
  const hint = externalDaemon && result.code === 'cli_failed' ? `\n${mt('err.docmodExternal')}` : ''
  return { ok: false, status, data: { error: { code: result.code, message: `${mt('err.docmodFailed', { reason: clip(result.message, 300) })}${hint}` } } }
}

/** The renderer may send only `{ localOnly: boolean }`. */
function isKnowledgeOnboardRun(input: unknown): input is { localOnly: boolean } {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) return false
  const keys = Object.keys(input)
  return keys.length === 1 && keys[0] === 'localOnly' && typeof (input as { localOnly?: unknown }).localOnly === 'boolean'
}

export function registerIpcHandlers(options: {
  /** A3: every handler below is registered through this (sender validation). */
  guard: IpcGuard
  /** The Knowledge settings, once main has built them. */
  knowledge?: () => KnowledgeController | null
  /** Loop 9 3c: the local knowledge base (WeKnora Lite): install, launch, stop.
   *  Read at call time: the shell's IPC is registered before this exists. */
  knowledgeLite?: () => {
    status: () => LiteKnowledgeStatus
    enable: () => Promise<void>
    disable: () => Promise<void>
  } | null
  /** The knowledge page's self-repair; null until main has built it. */
  knowledgeRepair?: () => ((manual: boolean) => Promise<KnowledgeRepairReport>) | null
  /** L7-K2: mock onboarding, built in main with the userData dir and net.fetch. */
  knowledgeOnboard?: () => {
    preflight: () => Promise<KnowledgeOnboardPreflight>
    run: (input: { localOnly: boolean }) => Promise<KnowledgeOnboardResult>
  } | null
  /** L7-K2 A3: uploads into the default knowledge base. Paths stay in main. */
  knowledgeUpload?: () => {
    add: (paths: string[]) => Promise<KnowledgeUpload[]>
    list: () => KnowledgeUpload[]
    cancel: (uploadId: string) => Promise<KnowledgeUpload | null>
  } | null
  /** QA 0.6.1 §3c: why the service daemon did not enrol this app, if it did not. */
  backendRefusal?: () => BackendRefusalResult | null
  /** M4 A6: the conversation a schedule's runs go to (schedule-conversations.ts). */
  scheduleConversation?: (scheduleId: string) => string | null
  /** T1-1/T1-2: the documents module as it is on disk now. */
  documentsModule?: () => DocumentsModuleStatus
  /** T1-2: uninstall it / install the one the app carries (the app's CLI). */
  documentsModuleActions?: {
    uninstall: () => Promise<ModuleActionResult>
    install: () => Promise<ModuleActionResult>
  }
  /** OSI-1: install a registered domain OS. `id` is checked before this runs. */
  osPackageInstall?: (
    id: string,
    confirm: (info: { name: string; version: string; bytes: number }) => Promise<boolean>,
    onProgress: (progress: OsPackageProgress) => void,
  ) => Promise<OsPackageResult>
  osPackageLatest?: (id: string) => Promise<OsPackageResult>
  /** Test seam: the main-owned backup-password window. */
  promptBackupPassword?: (parent: BrowserWindow | null) => Promise<string | null>
  /** Test seam: the main-owned restore-password window. */
  promptRestorePassword?: typeof openRestorePasswordWindow
  /** Test seam: the main-owned unlock-password window. */
  promptUnlockPassword?: typeof openUnlockPasswordWindow
  /** Test seam: the main-owned password window for importing a Hyphae folder. */
  promptHomeImportPassword?: typeof openHomeImportPasswordWindow
  /**
   * Live budget for the export IPC (password window, save dialog, daemon).
   * Tests shrink `current`; production leaves it at {@link EXPORT_TIMEOUT_MS}.
   */
  exportTimeoutMs?: { current: number }
  /** Whether quitting leaves the oMLX this app started running (the resident
   * service daemon uses it); default: never. */
  keepOwnedOmlxOnQuit?: () => boolean
  /** Records the pid and port of the oMLX a quit leaves running, so a later
   * quit with the service not installed can stop that process when its
   * identity still matches.
   * Default: do nothing. */
  rememberKeptOmlx?: (k: { pid: number; port: number }) => void
  /** At a quit that stops (the resident service not installed): stops what
   * earlier quits left running and recorded, when its identity still matches.
   * Default: nothing. */
  stopKeptOmlx?: () => Promise<void>
  /** Sidebar "retry start": the same restart the tray uses. */
  retryDaemon?: () => void
}): void {
  const promptBackupPassword = options.promptBackupPassword ?? openBackupPasswordWindow
  const promptRestorePassword = options.promptRestorePassword ?? openRestorePasswordWindow
  const promptUnlockPassword = options.promptUnlockPassword ?? openUnlockPasswordWindow
  const promptHomeImportPassword = options.promptHomeImportPassword ?? openHomeImportPasswordWindow
  const exportTimeout = options.exportTimeoutMs ?? { current: EXPORT_TIMEOUT_MS }
  const knowledge = options.knowledge ?? (() => null)
  const knowledgeOnboard = () => options.knowledgeOnboard?.() ?? null
  const knowledgeUpload = () => options.knowledgeUpload?.() ?? null
  const knowledgeLite = () => options.knowledgeLite?.() ?? null
  const documentsModule = options.documentsModule
    ?? ((): DocumentsModuleStatus => ({ bundled: false, installed: false, externalDaemon: false }))
  const documentsModuleActions = options.documentsModuleActions ?? null
  const osPackageInstall = options.osPackageInstall ?? null
  const osPackageLatest = options.osPackageLatest ?? null
  keepOwnedOmlxOnQuit = options.keepOwnedOmlxOnQuit ?? (() => false)
  rememberKept = options.rememberKeptOmlx ?? (() => {})
  stopKept = options.stopKeptOmlx ?? (() => Promise.resolve())
  app.on('before-quit', () => {
    quitting = true
    // SIGTERM goes out before this listener returns when we own the child.
    void ensureOwnedOmlxQuit()
  })
  const handle: typeof ipcMain.handle = (channel, listener) => ipcMain.handle(channel, options.guard(listener))
  handle(IpcChannels.Sin90KeyStatus, () => sin90KeyAvailable())
  handle(IpcChannels.ClipboardWriteText, async (_event, text: unknown) => {
    if (typeof text !== 'string' || text.length === 0 || text.length > 4096) return false
    // Electron 44+ clipboard.writeText returns a promise. Await it so a failed
    // write is an IPC rejection instead of an unhandled rejection after `true`.
    await clipboard.writeText(text)
    return true
  })
  handle(IpcChannels.Sin90Write, (_event, req: unknown) => desktopSin90Write(req))
  handle(IpcChannels.Sin90ExportToFile, () => desktopSin90ExportToFile())
  handle(IpcChannels.Sin90ImportFromFile, () => desktopSin90ImportFromFile())
  // 过渡：ID-3 后由 iDoris 接管并删除。不探测模型；端口已有监听或本进程已拉起就不重复启动。
  handle(IpcChannels.OmlxStart, async (_event, port: unknown, apiKey: unknown): Promise<OmlxStartResult> => {
    if (omlxStopping) await omlxStopping
    const p = port === undefined ? OMLX_DEFAULT_PORT : parsePort(port)
    if (p === null) return { ok: false, url: '', error: 'invalid port (integer 1-65535)' }
    const url = `http://127.0.0.1:${omlxProcess ? (omlxPort ?? p) : p}`
    if (omlxProcess || await omlxPortOccupied(p)) return { ok: true, url }
    // The key goes to the child through its environment, never argv (argv is
    // world-readable via `ps`). oMLX reads OMLX_API_KEY — verified in
    // oMLX.app/Contents/Resources/omlx/settings.py (`os.getenv("OMLX_API_KEY")`
    // -> auth.api_key), so no `--api-key` flag is needed.
    const env: NodeJS.ProcessEnv = { ...process.env }
    if (typeof apiKey === 'string' && apiKey) env['OMLX_API_KEY'] = apiKey
    const child = execFile('omlx', ['serve', '--port', String(p)], { env })
    omlxProcess = child
    omlxPort = p
    // Identity check: this child's exit must not clear a newer start (FU-114).
    child.on('exit', () => {
      if (omlxProcess === child) {
        omlxProcess = null
        omlxPort = null
      }
    })
    return { ok: true, url }
  })

  // oMLX: stop the server this app spawned. An empty slot means we did not
  // start one — do not signal anything else (FU-114). `stopped` is false then
  // so the renderer does not pretend the external server disconnected.
  handle(IpcChannels.OmlxStop, async (): Promise<OmlxStopResult> => {
    const stopped = await stopOwnedOmlx()
    return { ok: true, stopped }
  })

  // The renderer reports its UI language so the tray and native dialogs follow it.
  handle(IpcChannels.AppSetLocale, (_event, locale: unknown): void => {
    if (isMainLocale(locale)) setMainLocale(locale)
  })

  const navPrefs = () => createNavPrefsStore(app.getPath('userData'))
  handle(IpcChannels.NavPrefsGet, () => navPrefs().get())
  handle(IpcChannels.NavPrefsSet, (_event, value: unknown) => navPrefs().set(value))
  const chatHistory = () => createChatHistoryStore(app.getPath('userData'))
  handle(IpcChannels.ChatHistoryList, () => chatHistory().list())
  handle(IpcChannels.ChatHistoryGet, (_event, id: unknown) => chatHistory().get(id))
  handle(IpcChannels.ChatHistorySearch, (_event, query: unknown) => chatHistory().search(query))
  handle(IpcChannels.ChatHistorySave, (_event, record: unknown) => chatHistory().save(record))
  handle(IpcChannels.ChatHistoryDelete, (_event, id: unknown) => chatHistory().delete(id))
  handle(IpcChannels.ChatHistoryClear, () => chatHistory().clear())
  handle(IpcChannels.ChatHistorySetTitle, (_event, id: unknown, title: unknown, source: unknown) =>
    chatHistory().setTitle(id, title, source))
  handle(IpcChannels.ChatHistoryOrganize, (_event, id: unknown, patch: unknown) => chatHistory().organize(id, patch))
  handle(IpcChannels.ChatHistoryPromoteRun, (_event, id: unknown, runId: unknown) => chatHistory().promoteRun(id, runId))
  handle(IpcChannels.ChatHistoryMarkSeen, (_event, id: unknown) => chatHistory().markSeen(id))
  handle(IpcChannels.ScheduleConversation, (_event, scheduleId: unknown) =>
    (typeof scheduleId === 'string' ? options.scheduleConversation?.(scheduleId) ?? null : null))
  handle(IpcChannels.ChatGroupsGet, () => chatHistory().groups())
  handle(IpcChannels.ChatGroupsCreate, (_event, name: unknown) => chatHistory().createGroup(name))
  handle(IpcChannels.ChatGroupsRename, (_event, id: unknown, name: unknown) => chatHistory().renameGroup(id, name))
  handle(IpcChannels.ChatGroupsDelete, (_event, id: unknown) => chatHistory().deleteGroup(id))
  handle(IpcChannels.ChatGroupsSetCollapsed, (_event, target: unknown, collapsed: unknown) =>
    chatHistory().setCollapsed(target, collapsed))

  handle(IpcChannels.AppPing, () => 'pong')
  handle(IpcChannels.AppVersion, () => app.getVersion())
  handle(IpcChannels.AppSetTheme, (_event, theme: unknown): void => {
    const source = themeSourceOf(theme)
    if (source) nativeTheme.themeSource = source
  })
  handle(IpcChannels.ShellOpenExternal, (_event, url: unknown) => {
    if (typeof url !== 'string') return
    const allowed = EXTERNAL_URL_ALLOWLIST.some((prefix) => url.startsWith(prefix))
    if (allowed) {
      shell.openExternal(url).catch((err) => console.error('openExternal failed', err))
    }
  })
  // backend:endpoint — the daemon's actual port (FU-93: the sidebar used to
  // show a hardcoded `:8765`, but agent24d is spawned with `--port 0` and
  // gets whatever the OS hands it).
  handle(IpcChannels.BackendEndpoint, (_event, action: unknown): BackendEndpointResult | null => {
    if (action === 'retry') options.retryDaemon?.()
    const endpoint = getBackendEndpoint()
    const startupFailure = getDaemonStartupFailure()
    if (!endpoint && !startupFailure) return null
    const port = endpoint?.port ?? null
    return startupFailure ? { port, startupFailure } : { port }
  })
  handle(IpcChannels.BackendRefusal, (): BackendRefusalResult | null => options.backendRefusal?.() ?? null)
  handle(IpcChannels.BackendStartup, (): BackendStartupResult => startupSnapshot({
    connection: daemonConnection(),
    startupFailure: getDaemonStartupFailure(),
    refusal: options.backendRefusal?.() ?? null,
  }))
  handle(IpcChannels.BackendRevealLog, (): boolean => revealDaemonLog({
    dataDir: tryDataDir,
    stat: (file) => {
      const info = fs.statSync(file, { throwIfNoEntry: false })
      return info ? { mtimeMs: info.mtimeMs, isFile: info.isFile() } : null
    },
    show: (file) => { shell.showItemInFolder(file) },
  }))
  handle(IpcChannels.DocumentsRequest, (_event, req: unknown) =>
    withDocumentsDelegation(() => documentsCall(req, daemonCliEndpoint)),
  )
  handle(IpcChannels.DocumentsModuleStatus, async (): Promise<DocumentsModuleStatus> => {
    const status = documentsModule()
    const mod = await documentsOsEntry(DOCUMENTS_STATUS_TIMEOUT_MS)
    return mod ? { ...status, turnedOff: mod.enabled === false } : status
  })
  handle(IpcChannels.DocumentsImportFile, async (event) => {
    const window = BrowserWindow.fromWebContents(event.sender)
    const options: Electron.OpenDialogOptions = {
      properties: ['openFile'],
      filters: [{ name: 'PDF, JPEG, PNG, Word, Excel, PowerPoint', extensions: ['pdf', 'jpg', 'jpeg', 'png', 'docx', 'xlsx', 'pptx'] }],
    }
    let picked: Electron.OpenDialogReturnValue
    try {
      picked = window ? await dialog.showOpenDialog(window, options) : await dialog.showOpenDialog(options)
    } catch {
      return { ok: false, status: 500, error: { code: 'dialog_failed', message: 'the file dialog could not open' } }
    }
    const path = picked.filePaths[0]
    if (picked.canceled || !path) return null
    return withDocumentsDelegation(() => importFile(path, daemonCliEndpoint, (p) => {
      if (!event.sender.isDestroyed()) event.sender.send(IpcChannels.DocumentsImportProgress, p)
    }))
  })
  handle(IpcChannels.PublicWebSearch, async (_event, input: unknown) => {
    const parsed = parsePublicWebSearchInput(input)
    if (!parsed) return { ok: false, reason: 'no-query' as const }
    const started = performance.now()
    const result = await searchPublicWeb(parsed, {
      executable: installedAgentReach(homedir()),
      history: (sessionId) => {
        try {
          return chatHistory().get(sessionId)
        } catch {
          return null
        }
      },
      reader: daemonFloorReader(),
      execFile: defaultPublicWebExec(),
    })
    console.info('[public-web-search]', { elapsed_ms: Math.round(performance.now() - started), result: result.ok ? 'ok' : result.reason })
    return result
  })
  handle(IpcChannels.BackendProxy, (_event, req: unknown) => {
    if (!isBackendProxyRequest(req)) {
      return proxyError('forbidden', 'valid method and absolute path required')
    }
    if (reachesHostInterface(req.path)) {
      return {
        ok: false,
        status: 403,
        data: { error: { code: 'host_interface_private', message: 'The host interface is not reachable from the renderer' } },
      }
    }
    if (reachesPresenceChannel(req.path)) {
      return {
        ok: false,
        status: 403,
        data: { error: { code: 'presence_channel_private', message: 'The presence channel is not reachable from the renderer' } },
      }
    }
    // A1: only allowlisted (method, path-template) pairs are forwarded.
    const route = findAllowedRoute(req.method, req.path)
    if (!route) {
      return proxyError('forbidden', `${req.method} ${req.path.split('?')[0]} is not available through the renderer proxy`)
    }
    // M1: starting or stopping the service while a backup, restore or unlock is
    // in flight would pull the daemon from under it.
    if (sensitiveBusy && req.method === 'POST' && /^\/api\/v1\/comm\/daemon\/(start|stop)$/.test(route.template)) {
      return { ok: false, status: 429, data: { error: { code: 'busy', message: mt('err.commWriteBusy') } } }
    }
    const forwarded = withKnowledgeBinding(route, req, knowledge()?.bindingForRun() ?? null)
    if (!forwarded) return proxyError('invalid_request', 'A run is created from a JSON object')
    return proxyToBackend(forwarded, timeoutFor(route))
  })

  // UI-59: one streamed POST /api/v1/chat per id. The renderer cannot name a path.
  const chatStreams = new Map<string, { cancel: () => void }>()
  handle(IpcChannels.ChatStreamStart, (event, body: unknown) => {
    const conn = daemonConnection()
    if (!conn) return proxyError('backend_not_ready', 'Backend daemon is not ready (no announced port or credential)')
    const id = randomBytes(8).toString('hex')
    const sender = event.sender
    const opened = openChatStream(conn, body, (notice) => {
      if (!sender.isDestroyed()) sender.send(IpcChannels.ChatStreamEvent, { id, ...notice })
    })
    chatStreams.set(id, opened)
    const drop = (): void => {
      const row = chatStreams.get(id)
      if (!row) return
      chatStreams.delete(id)
      row.cancel()
    }
    sender.once('destroyed', drop)
    void opened.settled.finally(() => {
      chatStreams.delete(id)
      try { sender.removeListener('destroyed', drop) } catch { /* window already gone */ }
    })
    return { id }
  })
  handle(IpcChannels.ChatStreamCancel, (_event, id: unknown) => {
    if (typeof id !== 'string') return
    const row = chatStreams.get(id)
    if (!row) return
    chatStreams.delete(id)
    row.cancel()
  })

  const withLocal = (status: KnowledgeStatus | null): KnowledgeStatus | null => {
    const lite = knowledgeLite()
    return status && lite ? { ...status, local: lite.status() } : status
  }
  handle(IpcChannels.KnowledgeStatus, (): KnowledgeStatus | null => withLocal(knowledge()?.status() ?? null))
  handle(IpcChannels.KnowledgeCheck, async (): Promise<KnowledgeStatus | null> => withLocal(await (knowledge()?.checkReachability() ?? Promise.resolve(null))))
  handle(IpcChannels.KnowledgeSetSource, async (_event, source: unknown): Promise<KnowledgeSettingsResult> => {
    const controller = knowledge()
    const lite = knowledgeLite()
    if (!controller || !lite || (source !== 'remote' && source !== 'local')) {
      return { ok: false, reason: controller && lite ? 'invalid' : 'unavailable' }
    }
    const result = await controller.setSource(source)
    // Saved or not, the Lite follows what is in effect: the local one runs only while it is the source.
    if (controller.status().source === 'local') void lite.enable()
    else void lite.disable()
    return result
  })
  handle(IpcChannels.KnowledgeLiteRetry, async (): Promise<void> => {
    const lite = knowledgeLite()
    if (lite && knowledge()?.status().source === 'local') await lite.enable()
  })
  handle(IpcChannels.KnowledgeRepair, (_event, manual: unknown): Promise<KnowledgeRepairReport | null> =>
    options.knowledgeRepair?.()?.(manual === true) ?? Promise.resolve(null))
  handle(IpcChannels.KnowledgeConfigure, (_event, input: unknown): Promise<KnowledgeSettingsResult> => {
    const controller = knowledge()
    if (!controller || typeof input !== 'object' || input === null) {
      return Promise.resolve({ ok: false, reason: controller ? 'invalid' : 'unavailable' })
    }
    const { endpoint, knowledgeBaseIds, apiKey } = input as Record<string, unknown>
    return controller.configure({ endpoint, knowledgeBaseIds, apiKey })
  })
  handle(IpcChannels.KnowledgeSetEnabled, (_event, enabled: unknown): Promise<KnowledgeSettingsResult> => {
    const controller = knowledge()
    if (!controller || typeof enabled !== 'boolean') {
      return Promise.resolve({ ok: false, reason: controller ? 'invalid' : 'unavailable' })
    }
    const result = controller.setEnabled(enabled)
    // Loop 9 3c: the local Lite runs only while Knowledge is On with it as the source.
    void result.then(() => {
      const lite = knowledgeLite()
      if (!lite || controller.status().source !== 'local') return
      if (controller.status().enabled) void lite.enable()
      else void lite.disable()
    })
    return result
  })
  handle(IpcChannels.KnowledgeOnboardPreflight, (): Promise<KnowledgeOnboardPreflight> => (
    knowledgeOnboard()?.preflight() ?? Promise.resolve({
      activated: false,
      invalidActivation: false,
      alreadyBound: false,
      localOffered: false,
      reachable: null,
      formats: ['md', 'markdown', 'txt'] as const,
      maxBytes: 10_485_760,
    })
  ))
  handle(IpcChannels.KnowledgeOnboardRun, (_event, input: unknown): Promise<KnowledgeOnboardResult> => {
    const onboard = knowledgeOnboard()
    if (!onboard || !isKnowledgeOnboardRun(input)) return Promise.resolve({ ok: false, code: 'unavailable' })
    return onboard.run(input)
  })
  // The dialog stays in main. The renderer gets statuses, never the paths.
  handle(IpcChannels.KnowledgeUploadPick, async (event): Promise<KnowledgeUpload[]> => {
    const uploads = knowledgeUpload()
    if (!uploads) return []
    const win = BrowserWindow.fromWebContents(event.sender)
    const options: Electron.OpenDialogOptions = { properties: ['openFile', 'multiSelections'] }
    let picked: Electron.OpenDialogReturnValue
    try {
      picked = win ? await dialog.showOpenDialog(win, options) : await dialog.showOpenDialog(options)
    } catch {
      return []
    }
    if (picked.canceled || picked.filePaths.length === 0) return []
    return uploads.add(picked.filePaths)
  })
  handle(IpcChannels.KnowledgeUploadList, (): KnowledgeUpload[] => knowledgeUpload()?.list() ?? [])
  handle(IpcChannels.KnowledgeUploadCancel, (_event, uploadId: unknown): Promise<KnowledgeUpload | null> => {
    const uploads = knowledgeUpload()
    if (!uploads || typeof uploadId !== 'string' || uploadId.length < 1 || uploadId.length > 64) {
      return Promise.resolve(null)
    }
    return uploads.cancel(uploadId)
  })

  // Executable installation is elevated and must never use the generic proxy.
  handle(IpcChannels.CommInstall, (event): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      const ok = await confirmNative(event, mt('comm.install'), mt('comm.installDetail'))
      if (!ok) return cancelled()
      return proxyToBackend({ method: 'POST', path: '/api/v1/comm/install' }, 360_000)
    }),
  )

  // Private-key backup. Not on the generic proxy: the destination is chosen
  // here with a native save dialog (never by the page) and the daemon creates
  // the file itself (0600, exclusive create, never overwriting). What is
  // written is Hyphae's password-encrypted NIP-49 backup, so no plaintext key
  // exists in this process or the renderer; the page only learns
  // {nickname, npub, path}.
  handle(IpcChannels.CommIdentityExport, (event, nickname: unknown): Promise<BackendProxyResponse> =>
    exclusive(async (hold) => {
      // The page asks only for "export this identity". The backup password is
      // collected below by a window main owns, never by or through the page.
      //
      // Only the daemon call has a deadline. The human steps (confirm, password
      // window, save dialog) have none; instead each one is made to settle by
      // the thing that owns it, and the native windows are shown one at a time:
      // the save dialog opens only after the password window is destroyed.
      if (!isSafeName(nickname, 128)) return invalidRequest('invalid nickname')
      clearLastExport()
      // 1. The identity must exist before the user is asked anything.
      const listed = await proxyToBackend({ method: 'GET', path: '/api/v1/comm/identity' })
      const identities = (listed.data as { data?: unknown } | null)?.data
      if (!listed.ok || !Array.isArray(identities) ||
          !identities.some((i) => (i as { nickname?: unknown } | null)?.nickname === nickname)) {
        return { ok: false, status: 404, data: { error: { code: 'identity_not_found', message: mt('err.identityNotFound') } } }
      }
      // 2. Risk confirmation.
      const win = BrowserWindow.fromWebContents(event.sender)
      const parent = win && !win.isDestroyed() ? win : null
      if (!(await confirmNative(event, mt('comm.export', { name: clip(nickname, 80) }), mt('comm.exportDetail')))) return cancelled()
      if (quitting || (parent && parent.isDestroyed())) return cancelled()
      // 3. Backup password, in main's own isolated window. Resolves only once
      // that window is gone.
      let backupPassword: string | null
      try {
        backupPassword = await promptBackupPassword(parent)
      } catch {
        return proxyError('proxy_failed', 'the backup password window failed')
      }
      if (backupPassword === null) return cancelled()
      try {
        if (!isSafeBackupPassword(backupPassword)) return invalidRequest('invalid backup password')
        // The window the user started from went away while they typed: do not
        // open a detached dialog and carry on for nobody.
        if (quitting || (parent && parent.isDestroyed())) return cancelled()
        // 4. Where to save. The password window is already gone. A parent that
        // is still here is brought forward and hosts the sheet; a missing one
        // is app-modal. The sheet has no deadline. Parent `closed` or
        // `before-quit` ends it as a cancel so the lock cannot stick.
        const saveOptions: Electron.SaveDialogOptions = {
          title: mt('comm.exportSave'),
          // Downloads, not Documents (which is often iCloud-synced).
          defaultPath: path.join(app.getPath('downloads'), `${backupFileStem(nickname)}.ncryptsec`),
          filters: [{ name: 'NIP-49 ncryptsec', extensions: ['ncryptsec'] }],
        }
        const anchor = saveDialogParent(parent)
        // Destroyed while being brought forward: same rule as above, cancel.
        if (parent && !anchor) return cancelled()
        let picked: Electron.SaveDialogReturnValue
        try {
          const raced = await showSaveDialogUntilGone(anchor, saveOptions)
          if (raced === 'abandoned') return cancelled()
          picked = raced
        } catch {
          return { ok: false, status: 500, data: { error: { code: 'dialog_failed', message: 'the file dialog could not open' } } }
        }
        if (picked.canceled || !picked.filePath || quitting) return cancelled()
        // The daemon never overwrites (O_EXCL) and says so; checking here too
        // gives the user the reason before any key material is touched.
        if (pathExists(picked.filePath)) {
          return { ok: false, status: 409, data: { error: { code: 'target_exists', message: mt('err.targetExists') } } }
        }
        // 5. The daemon: the one deadline-bounded step. The caller is answered
        // at the deadline, but the slot stays held until the request has really
        // ended, so a second export cannot overlap the first.
        const call = proxyToBackend({
          method: 'POST', path: '/api/v1/comm/identity/export',
          body: { nickname, path: picked.filePath, backup_password: backupPassword },
        }, exportTimeout.current + DAEMON_ABORT_GRACE_MS)
        hold(call)
        let response: BackendProxyResponse
        try {
          response = await deadline(exportTimeout.current, call)
        } catch (error) {
          if (error instanceof OperationTimeout) return proxyError('timeout', 'the daemon did not answer the export in time')
          return proxyError('proxy_failed', 'the export request failed')
        }
        const reported = exportResultPath(response)
        if (reported !== null && reported === picked.filePath) {
          lastExportedPath = reported
          lastExportedAt = Date.now()
        }
        return response
      } finally {
        // Best effort (JS strings are immutable): drop main's only reference.
        backupPassword = null
      }
    }),
  )

  // The page learns the saved path from the export result and may ask to reveal
  // it. Anything other than that exact path is refused: a compromised renderer
  // must not be able to open an arbitrary location. The target expires.
  handle(IpcChannels.CommRevealExport, (_event, requested: unknown): BackendProxyResponse => {
    if (lastExportedPath !== null && Date.now() - lastExportedAt > REVEAL_TTL_MS) clearLastExport()
    if (typeof requested !== 'string' || lastExportedPath === null || requested !== lastExportedPath) {
      return { ok: false, status: 403, data: { error: { code: 'forbidden', message: mt('err.revealForbidden') } } }
    }
    shell.showItemInFolder(lastExportedPath)
    return { ok: true, status: 200, data: { ok: true, data: { path: lastExportedPath } } }
  })

  // Restore from an encrypted backup. Step 1 (native open dialog) reads the
  // file at once and hands the page only a file NAME and a single-use ticket;
  // the path and the contents never leave main. Step 2 takes the ticket, the nickname the page collected and
  // whether it should become the default; main then asks for the backup
  // password in its own window (with an in-window "decrypting…" state and
  // retry on a wrong password) and calls the daemon.
  handle(IpcChannels.CommImportPick, async (event): Promise<CommImportPickResult> => {
    // Starting a new pick ends the old selection at once, whatever this pick
    // turns out to be (cancelled, unreadable, not a backup).
    const epoch = ++backupEpoch
    pendingBackup = null
    const win = BrowserWindow.fromWebContents(event.sender)
    const options: Electron.OpenDialogOptions = {
      title: mt('comm.restoreOpen'),
      properties: ['openFile'],
      filters: [{ name: 'NIP-49 ncryptsec', extensions: ['ncryptsec', 'txt'] }],
    }
    let picked: Electron.OpenDialogReturnValue
    try {
      picked = win ? await dialog.showOpenDialog(win, options) : await dialog.showOpenDialog(options)
    } catch {
      return { ok: false, cancelled: true }
    }
    const file = picked.filePaths[0]
    if (picked.canceled || !file) return { ok: false, cancelled: true }
    // Read ONCE, here: from now on only these bytes are used, never the path.
    const read = readBackupFile(file)
    if (!read.ok) return { ok: false, cancelled: false, message: mt('err.invalidBackupFile') }
    // Another pick started while the dialog was open: this one is stale.
    if (epoch !== backupEpoch) return { ok: false, cancelled: true }
    const ticket = randomBytes(16).toString('hex')
    pendingBackup = { id: ticket, ncryptsec: read.ncryptsec, expires: Date.now() + IMPORT_TICKET_TTL_MS, attemptsLeft: IMPORT_MAX_ATTEMPTS }
    return { ok: true, ticket, fileName: path.basename(file) }
  })
  handle(IpcChannels.CommIdentityImport, (event, ticket: unknown, nickname: unknown, makeDefault: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (typeof ticket !== 'string' || !isSafeName(nickname) || typeof makeDefault !== 'boolean') {
        return invalidRequest('invalid restore request')
      }
      const entry = pendingBackup
      if (entry && entry.expires < Date.now()) pendingBackup = null // expired: drop the bytes
      if (!entry || entry.id !== ticket || entry.expires < Date.now()) {
        return { ok: false, status: 410, data: { error: { code: 'ticket_expired', message: mt('err.noBackupTicket') } } }
      }
      pendingBackup = null // consumed: re-armed below only on a non-success
      const epoch = backupEpoch
      const win = BrowserWindow.fromWebContents(event.sender)
      // This flow itself uses one attempt; every further try inside the open
      // window uses another, so the window cannot be used to bypass the limit
      // or the expiry.
      let budget = entry.attemptsLeft - 1
      let submits = 0
      // Main decides whether to warn that the restored identity becomes the
      // default (the page's flag is not trusted for that): it does when the
      // request asks for it OR the keystore has no default identity.
      const listed = await proxyToBackend({ method: 'GET', path: '/api/v1/comm/identity' })
      const known = (listed.data as { data?: unknown } | null)?.data
      const hasDefault = listed.ok && Array.isArray(known) &&
        known.some((i) => (i as { default?: unknown } | null)?.default === true)
      // If the list could not be read, do not guess "no": say it MAY become the default.
      const willBeDefault = makeDefault || (listed.ok && !hasDefault)
      const mayBeDefault = !willBeDefault && !listed.ok
      const result = await promptRestorePassword<BackendProxyResponse>(win, async (backupPassword) => {
        submits += 1
        // A newer pick (even a cancelled one) ended this selection: this window
        // must not submit the old backup, on the first try or on a retry.
        if (epoch !== backupEpoch) {
          return { done: true, value: { ok: false, status: 409, data: { error: { code: 'superseded', message: mt('err.backupSuperseded') } } } }
        }
        if (entry.expires < Date.now()) {
          return { done: true, value: { ok: false, status: 410, data: { error: { code: 'ticket_expired', message: mt('err.noBackupTicket') } } } }
        }
        let charged = false
        if (submits > 1) {
          if (budget <= 0) {
            return { done: true, value: { ok: false, status: 429, data: { error: { code: 'too_many_attempts', message: mt('err.restoreAttempts') } } } }
          }
          budget -= 1
          charged = true
        }
        const response = await proxyToBackend({
          method: 'POST', path: '/api/v1/comm/identity/import',
          body: { nickname, ncryptsec: entry.ncryptsec, backup_password: backupPassword, default: makeDefault },
        }, EXPORT_TIMEOUT_MS)
        // A wrong password, or input the daemon found unusable (`invalid`), is
        // handled inside the window so the user can fix it; everything else ends it.
        const body = response.data as { error?: unknown; message?: unknown } | null
        if (body?.error === 'bad_backup_password') return { done: false, error: mt('backupPw.badPassword') }
        if (body?.error === 'invalid') {
          // Input the daemon refused before trying the backup at all (an empty
          // or blank nickname or password): not a failed attempt.
          if (charged) budget += 1
          return { done: false, error: typeof body.message === 'string' ? clip(body.message, 200) : mt('backupPw.restoreInvalid') }
        }
        return { done: true, value: response }
      }, { willBeDefault, mayBeDefault })
      // Not finished (cancelled, or the daemon said no): keep the selection so
      // the user can fix the nickname or try again without re-choosing the file,
      // but only a few times, never past the original expiry, and never over a
      // newer pick.
      const finished = result !== null && result.ok
      if (!finished && epoch === backupEpoch && pendingBackup === null && budget > 0 && entry.expires > Date.now()) {
        pendingBackup = { ...entry, attemptsLeft: budget }
      }
      return result ?? cancelled()
    }),
  )

  // Elevated comm writes that no longer ride the generic proxy. Everything the
  // page supplies is validated here (checksum-valid npub, names without
  // control characters, bounded content) and the daemon route is fixed.
  // NOTE: no presence proof is attached. The daemon's resolve_target has no
  // CommWrite support yet (CORE-2d / CORE-7c), and the host credential is not
  // subject to the presence check. Contact add is therefore confirmed natively;
  // SEND is NOT (accepted residual risk until CORE-7c/2d), so a compromised page
  // can still send a validated message to a valid recipient.
  // Adding a contact is confirmed in a native dialog that shows the nickname and
  // the FULL address, so a compromised page cannot silently plant a contact.
  handle(IpcChannels.CommContactAdd, (event, nickname: unknown, npub: unknown, role: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (!isSafeName(nickname)) return invalidRequest('invalid nickname')
      if (!isValidNpub(npub)) return invalidRequest('invalid npub')
      if (role !== undefined && role !== '' && !isSafeName(role)) return invalidRequest('invalid role')
      const ok = await confirmNative(event, mt('comm.contactAdd', { name: clip(nickname, 64), npub }), mt('comm.contactAddDetail'))
      if (!ok) return cancelled()
      return proxyToBackend({
        method: 'POST', path: '/api/v1/comm/contact',
        body: { nickname, npub, ...(typeof role === 'string' && role ? { role } : {}) },
      })
    }),
  )
  const isContactTarget = (value: unknown): value is string =>
    typeof value === 'string' && (value.startsWith('npub1') ? isValidNpub(value) : isSafeName(value, 512))
  handle(IpcChannels.CommContactRename, (event, name: unknown, nickname: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (!isContactTarget(name) || !isSafeName(nickname, 128)) return invalidRequest('invalid contact name or nickname')
      if (!await confirmNative(event, mt('comm.contactRename', { name: clip(name, 128), nickname: clip(nickname, 128) }), '')) return cancelled()
      return proxyToBackend({ method: 'PATCH', path: `/api/v1/comm/contact/${encodeURIComponent(name)}`, body: { nickname } })
    }),
  )
  handle(IpcChannels.CommContactRemove, (event, name: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (!isContactTarget(name)) return invalidRequest('invalid contact name')
      if (!await confirmNative(event, mt('comm.contactRemove', { name: clip(name, 128) }), mt('comm.contactRemoveDetail'))) return cancelled()
      return proxyToBackend({ method: 'DELETE', path: `/api/v1/comm/contact/${encodeURIComponent(name)}` })
    }),
  )
  handle(IpcChannels.CommSend, (_event, to: unknown, content: unknown): Promise<BackendProxyResponse> => {
    if (!(typeof to === 'string' && to.startsWith('npub1') ? isValidNpub(to) : isSafeName(to))) return Promise.resolve(invalidRequest('invalid recipient'))
    if (!isSafeMessage(content)) return Promise.resolve(invalidRequest('invalid message'))
    // The daemon allows 5 s per relay + 10 s (8 relays max).
    return proxyToBackend({ method: 'POST', path: '/api/v1/comm/send', body: { to, content, encrypt: true } }, 90_000)
  })

  handle(IpcChannels.CommGroupCreate, (_event, name: unknown, invitees: unknown): Promise<BackendProxyResponse> => {
    if (!isSafeName(name, 256) || Buffer.byteLength(name, 'utf8') > 256) return Promise.resolve(invalidRequest('invalid group name'))
    if (!Array.isArray(invitees) || invitees.length < 1 || invitees.length > 100 || !invitees.every(isValidNpub)) return Promise.resolve(invalidRequest('invalid invitees'))
    return proxyToBackend({ method: 'POST', path: '/api/v1/comm/groupchat', body: { name, invitees } }, 90_000)
  })
  handle(IpcChannels.CommGroupSend, (_event, groupId: unknown, body: unknown, logicalId: unknown): Promise<BackendProxyResponse> => {
    if (!isGroupChatId(groupId) || !isGroupChatId(logicalId) || !isSafeMessage(body, 32 * 1024)) return Promise.resolve(invalidRequest('invalid group message'))
    return proxyToBackend({ method: 'POST', path: `/api/v1/comm/groupchat/${groupId}/messages`, body: { body, logical_id: logicalId } }, 90_000)
  })
  handle(IpcChannels.CommGroupAccept, (_event, inviteId: unknown): Promise<BackendProxyResponse> => {
    if (!isGroupChatId(inviteId)) return Promise.resolve(invalidRequest('invalid invite id'))
    return proxyToBackend({ method: 'POST', path: `/api/v1/comm/groupchat/invites/${inviteId}/accept`, body: {} }, 90_000)
  })
  handle(IpcChannels.CommGroupRetry, (_event, groupId: unknown, logicalId: unknown): Promise<BackendProxyResponse> => {
    if (!isGroupChatId(groupId) || !isGroupChatId(logicalId)) return Promise.resolve(invalidRequest('invalid group message id'))
    return proxyToBackend({ method: 'POST', path: `/api/v1/comm/groupchat/${groupId}/messages/${logicalId}/retry`, body: {} }, 90_000)
  })

  // The other elevated comm routes that used to ride the generic proxy (L4):
  // importing a whole Hyphae HOME, replacing the relay list, and unlock. The
  // page supplies no path and no password; main picks the folder, validates the
  // list and collects the password in its own isolated window.
  //
  // Whole-HOME import copies private keys, so main shows the folder picker
  // (the page never names the path) and a native confirm that shows the folder.
  handle(IpcChannels.CommHomeImport, (event): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      const win = BrowserWindow.fromWebContents(event.sender)
      const options: Electron.OpenDialogOptions = { title: mt('comm.homePick'), properties: ['openDirectory'] }
      let picked: Electron.OpenDialogReturnValue
      try {
        picked = win ? await dialog.showOpenDialog(win, options) : await dialog.showOpenDialog(options)
      } catch {
        return { ok: false, status: 500, data: { error: { code: 'dialog_failed', message: 'the file dialog could not open' } } }
      }
      const dir = picked.filePaths[0]
      if (picked.canceled || !dir) return cancelled()
      let usable = false
      try { usable = path.isAbsolute(dir) && !hasControlChars(dir) && fs.statSync(dir).isDirectory() } catch { /* not usable */ }
      if (!usable) return invalidRequest(mt('err.invalidHomeDir'))
      const ok = await confirmNative(event, mt('comm.homeImport', { dir: clip(dir, 200) }), mt('comm.homeImportDetail'))
      if (!ok) return cancelled()
      const result = await promptHomeImportPassword<BackendProxyResponse>(win, async (password) => {
        const response = await proxyToBackend({
          method: 'POST', path: '/api/v1/comm/import',
          body: { from: dir, password, confirm: true },
        }, EXPORT_TIMEOUT_MS)
        const body = response.data as { error?: unknown; message?: unknown } | null
        // A wrong keystore password is retried inside the window.
        if (body?.error === 'locked' && !(typeof body.message === 'string' && body.message.includes('keychain_unavailable'))) {
          return { done: false, error: mt('backupPw.unlockWrong') }
        }
        return { done: true, value: response }
      })
      return result ?? cancelled()
    }),
  )

  // The relay list is replaced as a whole (the daemon restarts). Main validates
  // the URLs and asks natively when this would CHANGE the list (the current
  // list is read from the daemon here, not taken from the page).
  handle(IpcChannels.CommRelaySet, (event, relays: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      const list = parseRelayList(relays)
      if (!list) return invalidRequest('invalid relay list')
      const current = await proxyToBackend({ method: 'GET', path: '/api/v1/comm/relay' })
      const existing = (current.data as { data?: { relays?: unknown; configured?: unknown } } | null)?.data
      // Compared in normalized form (the daemon stores what main sent).
      const unchanged = current.ok && existing?.configured === true && Array.isArray(existing.relays) &&
        existing.relays.length === list.length && existing.relays.every((url, i) => normalizeRelayUrl(url) === list[i])
      // Nothing to change: no dialog, no PUT (a PUT restarts the daemon); the
      // current configuration is the answer.
      if (unchanged) return current
      // One line per relay, every URL in full and exactly as it will be sent
      // (parseRelayList bounds the whole list, so nothing is ever clipped).
      const ok = await confirmNative(event, mt('comm.relaySet', { count: list.length }), `${list.join('\n')}\n\n${mt('comm.relaySetDetail')}`)
      if (!ok) return cancelled()
      return proxyToBackend({ method: 'PUT', path: '/api/v1/comm/relay', body: { relays: list } })
    }),
  )

  // Skill activation and rollback (plan §4.9). The route is not on the generic
  // proxy. Main reads the daemon's own record of the revisions, builds the
  // four-item summary itself, asks natively, then posts once. No dialog and no
  // request when the record cannot be read.
  for (const [channel, form] of [
    [IpcChannels.SkillsActivate, 'activate'],
    [IpcChannels.SkillsRollback, 'rollback'],
  ] as const) {
    handle(channel, (event, raw: unknown): Promise<BackendProxyResponse> =>
      exclusive(() =>
        handleSkillActivate(
          { call: (req) => proxyToBackend(req), confirm: (message, detail) => confirmNative(event, message, detail) },
          form,
          raw,
        ),
      ),
    )
  }

  // Unlock: the keystore password is typed into main's own window and goes
  // straight to the daemon, so the page (which could be compromised) never sees
  // it. A wrong password is retried in the same window.
  handle(IpcChannels.CommUnlock, (event, remember: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (remember !== undefined && typeof remember !== 'boolean') return invalidRequest('invalid remember flag')
      const keep = remember === true
      const win = BrowserWindow.fromWebContents(event.sender)
      const result = await promptUnlockPassword<BackendProxyResponse>(win, async (password) => {
        const response = await proxyToBackend({
          method: 'POST', path: '/api/v1/comm/unlock', body: { password, remember: keep },
        })
        const body = response.data as { error?: unknown; message?: unknown } | null
        if (body?.error === 'locked' && !(typeof body.message === 'string' && body.message.includes('keychain_unavailable'))) {
          return { done: false, error: mt('backupPw.unlockWrong') }
        }
        return { done: true, value: response }
      }, { remember: keep })
      return result ?? cancelled()
    }),
  )

  // A1: POST /api/v1/approvals/{id} — an elevated operation, so it is not on
  // the generic proxy. The native dialog shows the daemon's OWN record of the
  // approval (read here, by id), never text supplied by the page; the page's
  // reason is shown only as a note. Unreadable record => refuse, no dialog.
  handle(IpcChannels.ApprovalDecide, (event, id: unknown, decision: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      const d = decision as { type?: unknown; reason?: unknown } | null
      if (typeof id !== 'string' || !SAFE_ID.test(id) || id === '.' || id === '..') return invalidRequest('invalid approval id')
      // Shape only: which decisions are valid is the daemon's call (it offers
      // approve_for_target etc. per approval); checked against the record below.
      if (typeof d !== 'object' || d === null || typeof d.type !== 'string' || !DECISION_SHAPE.test(d.type)) {
        return invalidRequest('invalid decision')
      }
      if (d.reason !== undefined && typeof d.reason !== 'string') return invalidRequest('invalid reason')

      const rec = await proxyToBackend({ method: 'GET', path: `/api/v1/approvals/${id}` })
      if (!rec.ok || typeof rec.data !== 'object' || rec.data === null) {
        return { ok: false, status: rec.status === 404 ? 404 : 502, data: { error: { code: 'approval_unavailable', message: mt('err.approvalUnavailable') } } }
      }
      const a = rec.data as {
        kind?: unknown; summary?: unknown; payload?: unknown; run_id?: unknown; status?: unknown; available_decisions?: unknown
      }
      if (a.status !== undefined && a.status !== 'pending') {
        return { ok: false, status: 409, data: { error: { code: 'not_pending', message: mt('err.notPending', { status: String(a.status) }) } } }
      }
      // The record's own decision list wins when it has one.
      if (Array.isArray(a.available_decisions) && !a.available_decisions.includes(d.type)) {
        return invalidRequest('decision not offered for this approval')
      }
      const decisionLabels: Record<string, string> = {
        approve: mt('approval.approve'), approve_for_session: mt('approval.approve_for_session'),
        deny: mt('approval.deny'), abort: mt('approval.abort'),
      }
      // UI polish 01: the box in the user's words, from the record above and
      // what main itself reads of the documents it names (approval-dialog.ts).
      const box = d.type === 'deny' ? null : await approvalDialog(a, d.type, decisionLabels[d.type] ?? d.type,
        typeof d.reason === 'string' ? d.reason : undefined, approvalDocumentLookups, clip)
      if (box && !box.ok) {
        return { ok: false, status: 409, data: { error: { code: 'approval_incomplete', message: mt('err.approvalIncomplete') } } }
      }
      // In service mode the daemon's presence box asks again (M5 B3); the switch is in elevated-request.ts.
      // M1 (0.6.89, General): a deny takes nothing anyone has not already
      // refused; it is how the card sends back a patch aimed at the wrong
      // paragraph without the user, so it is sent without a box of its own.
      if (box && approvalConfirmShown(daemonElevation() !== null)) {
        const ok = await confirmNative(event, box.message, box.detail)
        if (!ok) return cancelled()
      }
      return proxyToBackend({
        method: 'POST',
        path: `/api/v1/approvals/${id}`,
        body: { type: d.type, ...(typeof d.reason === 'string' ? { reason: d.reason } : {}) },
      })
    }),
  )

  // A1: PATCH /api/v1/os/{name} — enables/disables a domain OS module. The
  // dialog names the module as the daemon lists it, and the state it becomes.
  handle(IpcChannels.OsModuleSetEnabled, (event, name: unknown, enabled: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (typeof name !== 'string' || !SAFE_ID.test(name) || name === '.' || name === '..') return invalidRequest('invalid module name')
      if (typeof enabled !== 'boolean') return invalidRequest('enabled must be a boolean')
      // T1-2: documents uninstalled, but a daemon that has not restarted still
      // lists it. Turning it off now writes an os.json entry for a module that
      // is gone, and the next start degrades every module (unknown_disabled).
      if (name === 'documents' && !enabled && !documentsModule().installed) {
        return { ok: false, status: 409, data: { error: { code: 'not_installed', message: mt('err.docmodNotInstalled') } } }
      }
      const list = await proxyToBackend({ method: 'GET', path: '/api/v1/os' })
      const mods = (list.data as { modules?: { name?: unknown; enabled?: unknown; version?: unknown }[] } | null)?.modules
      const mod = list.ok && Array.isArray(mods) ? mods.find((m) => m.name === name) : undefined
      if (!mod) {
        return { ok: false, status: 404, data: { error: { code: 'module_unavailable', message: mt('err.moduleUnavailable') } } }
      }
      const ok = await confirmNative(
        event,
        mt('module.change', {
          name,
          from: mod.enabled === true ? mt('module.fromEnabled') : mod.enabled === false ? mt('module.fromDisabled') : '',
          to: enabled ? mt('module.enabled') : mt('module.disabled'),
        }),
        mt('module.detail', { version: clip(String(mod.version ?? '?'), 40) }),
      )
      if (!ok) return cancelled()
      return proxyToBackend({ method: 'PATCH', path: `/api/v1/os/${encodeURIComponent(name)}`, body: { enabled } })
    }),
  )

  // T1-2: uninstall the documents module, or install the one the app carries.
  // The page names nothing: the module is fixed here. Each is confirmed in a
  // native dialog, then runs the app's CLI (`agent24 os uninstall|install`),
  // the same code the CLI user runs; the daemon picks it up when it next
  // starts. Uninstall leaves the module's data; the app then stops
  // installing it at launch until the user installs it here again.
  handle(IpcChannels.OsModuleUninstall, (event): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (!documentsModuleActions) return moduleActionUnavailable()
      if (!documentsModule().installed) {
        return { ok: false, status: 404, data: { error: { code: 'not_installed', message: mt('err.docmodNotInstalled') } } }
      }
      // Only a module the daemon serves and has switched on. A turned-off one
      // leaves `documents: {enabled: false}` in os.json; once the package is
      // gone that entry names nothing, and at the next start the daemon
      // degrades EVERY module (domain.rs `unknown_disabled`). The daemon owns
      // os.json, so: turn it on here first, then uninstall.
      const mod = await documentsOsEntry()
      if (!mod) {
        return { ok: false, status: 404, data: { error: { code: 'module_unavailable', message: mt('err.moduleUnavailable') } } }
      }
      if (mod.enabled !== true) {
        return { ok: false, status: 409, data: { error: { code: 'module_disabled', message: mt('err.docmodDisabled') } } }
      }
      const ok = await confirmNative(event, mt('docmod.uninstall'), mt('docmod.uninstallDetail'))
      if (!ok) return cancelled()
      return moduleActionResponse(await documentsModuleActions.uninstall(), documentsModule().externalDaemon)
    }),
  )
  handle(IpcChannels.OsModuleInstallBundled, (event): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (!documentsModuleActions) return moduleActionUnavailable()
      const status = documentsModule()
      if (!status.bundled) return moduleActionUnavailable()
      if (status.installed) {
        return { ok: false, status: 409, data: { error: { code: 'already_installed', message: mt('err.docmodAlreadyInstalled') } } }
      }
      const ok = await confirmNative(event, mt('docmod.install'), mt('docmod.installDetail'))
      if (!ok) return cancelled()
      return moduleActionResponse(await documentsModuleActions.install(), documentsModule().externalDaemon)
    }),
  )

  // OSI-1: download a registered domain OS and install it with the app CLI.
  // An id that is not in the registry never reaches the downloader.
  const osPackageResponse = (result: OsPackageResult): BackendProxyResponse => {
    if (result.ok) return { ok: true, status: 200, data: { version: result.version, upgraded: result.upgraded } }
    const status = result.code === 'already_installed' ? 409
      : result.code === 'cancelled' ? 499
        : result.code === 'not_registered' ? 400
          : 500
    const message = result.code === 'already_installed' ? mt('err.osPkgAlready')
      : result.code === 'cancelled' ? mt('err.cancelled')
        : result.code === 'daemon_running' ? `${mt('err.osPkgFailed', { reason: clip(result.message, 300) })}\n${mt('err.osPkgExternal')}`
          : result.code === 'service_shutdown' ? mt('err.osPkgService')
            : mt('err.osPkgFailed', { reason: clip(result.message, 300) })
    return { ok: false, status, data: { error: { code: result.code, message } } }
  }
  handle(IpcChannels.OsPackageLatest, (_event, id: unknown): Promise<BackendProxyResponse> => exclusive(async () => {
    if (typeof id !== 'string' || !isRegisteredOsPackage(id)) {
      return { ok: false, status: 400, data: { error: { code: 'not_registered', message: mt('err.osPkgNotRegistered') } } }
    }
    if (!osPackageLatest) return { ok: false, status: 404, data: { error: { code: 'unavailable', message: mt('err.osPkgNotRegistered') } } }
    return osPackageResponse(await osPackageLatest(id))
  }))
  handle(IpcChannels.OsPackageInstall, (event, id: unknown): Promise<BackendProxyResponse> => exclusive(async () => {
    if (typeof id !== 'string' || !isRegisteredOsPackage(id)) {
      return { ok: false, status: 400, data: { error: { code: 'not_registered', message: mt('err.osPkgNotRegistered') } } }
    }
    if (!osPackageInstall) return { ok: false, status: 404, data: { error: { code: 'unavailable', message: mt('err.osPkgNotRegistered') } } }
    const result = await osPackageInstall(
      id,
      (info) => confirmNative(
        event,
        mt('osPkg.install', { name: info.name, version: info.version }),
        mt('osPkg.installDetail', { size: formatBytes(info.bytes) }),
      ),
      (progress) => {
        if (!event.sender.isDestroyed()) event.sender.send(IpcChannels.OsPackageProgress, progress)
      },
    )
    return osPackageResponse(result)
  }))

  // A-3: PATCH /api/v1/attached/agentear — disable / re-enable AgentEar.
  // Elevated in route_policy.rs; main sends it with the ProductHost credential,
  // which the daemon does not gate with a presence challenge, so this native
  // dialog is the human confirmation. Only `enabled` comes from the page; the
  // module name is fixed and any further arguments are ignored.
  handle(IpcChannels.AgentEarSetEnabled, (event, enabled: unknown): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      if (typeof enabled !== 'boolean') return invalidRequest('enabled must be a boolean')
      const refused = await agentearPairedOrFailure()
      if (refused) return refused
      const ok = await confirmNative(
        event,
        mt(enabled ? 'agentear.enableMessage' : 'agentear.disableMessage'),
        mt(enabled ? 'agentear.enableDetail' : 'agentear.disableDetail'),
      )
      if (!ok) return cancelled()
      const res = await proxyToBackend({ method: 'PATCH', path: AGENTEAR_PATH, body: { enabled } })
      return res.ok ? res : agentearFailure(res)
    }),
  )

  // A-3: DELETE /api/v1/attached/agentear — revoke the pairing. AgentEar must
  // pair again (its own menu bar + the presence dialog) to come back.
  handle(IpcChannels.AgentEarUnpair, (event): Promise<BackendProxyResponse> =>
    exclusive(async () => {
      const refused = await agentearPairedOrFailure()
      if (refused) return refused
      const ok = await confirmNative(event, mt('agentear.unpairMessage'), mt('agentear.unpairDetail'))
      if (!ok) return cancelled()
      const res = await proxyToBackend({ method: 'DELETE', path: AGENTEAR_PATH })
      return res.ok ? res : agentearFailure(res)
    }),
  )
}
