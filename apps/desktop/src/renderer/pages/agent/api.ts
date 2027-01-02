// Thin typed wrappers over window.agent24.backendProxy for the v1 agent
// endpoints (runs / schedules / approvals). The renderer is sandboxed, so
// every call goes through the IPC proxy — never a direct fetch.

import type { components } from '@agent24/api-client'
import type { ApprovalDecisionInput, DocumentsModuleStatus } from '../../../shared/ipc-types'

export type RunStatus =
  | 'queued'
  | 'running'
  | 'awaiting_approval'
  | 'completed'
  | 'failed'
  | 'cancelled'

export interface Run {
  id: string
  session_id: string | null
  status: RunStatus
  input: Pick<components['schemas']['RunInput'], 'prompt'> & Partial<Omit<components['schemas']['RunInput'], 'prompt'>>
  output?: { text: string } | null
  error?: { code: string; message: string } | null
  usage: { total_tokens: number }
  schedule_id?: string | null
  created_at: string
  started_at?: string | null
  ended_at?: string | null
}

export type ScheduleSpec =
  | { type: 'cron'; expr: string; tz?: string | null }
  | { type: 'every'; secs: number }
  | { type: 'at'; ts: string }

export interface ScheduleAction {
  type: 'agent_run'
  prompt: string
  session_id?: string | null
  model_override?: string | null
}

export interface ScheduleOwner {
  module: string
  key: string
}

/** Which layer is holding a schedule from firing, or `null` when
 *  `effective_enabled` is true (ME4-S1-scheduler-callback §8.1). */
export type DisabledBy = 'module' | 'user' | 'system' | null

export interface Schedule {
  id: string
  name: string
  enabled: boolean
  spec: ScheduleSpec
  // `null` exactly when `owner` is non-null: module rows carry no AgentRun
  // action (design §8.1). Older daemons never send `owner`, so this stays a
  // real `ScheduleAction` for them.
  action: ScheduleAction | null
  delivery: unknown[]
  last_run_at: string | null
  next_run_at: string | null
  consecutive_failures: number
  completed?: components['schemas']['Schedule']['completed']
  // The next five fields are new in daemon protocol v3 (ME4-1.2.2). They are
  // optional here — not because the current daemon omits them, but so this
  // desktop build keeps working against an older daemon that predates them
  // (design §13 1.2.2d: "?? enabled" / "?? fire_id" forward compat).
  owner?: ScheduleOwner | null
  user_suspended?: boolean
  system_disabled_reason?: string | null
  effective_enabled?: boolean
  disabled_by?: DisabledBy
}

export interface Approval {
  id: string
  run_id: string
  tool_call_id: string
  kind: string
  summary: string
  payload: Record<string, unknown>
  available_decisions: string[]
  status: string
  expires_at: string
  created_at: string
}

export interface Decision {
  type: string
  reason?: string
}

/** Envelope-aware error message extractor for a failed proxy response.
 *  Handles the v1 `{error:{message}}` shape and the desktop IPC fallback's
 *  `{error: "string"}` (connection/proxy failures) before defaulting to the
 *  HTTP status. */
export function errorMessage(res: { status: number; data: unknown }): string {
  const err = (res.data as { error?: unknown } | null)?.error
  if (typeof err === 'string' && err) return err
  const msg = (err as { message?: string } | undefined)?.message
  return msg ?? `HTTP ${res.status}`
}

async function get<T>(path: string, pick: string): Promise<T> {
  const res = await window.agent24.backendProxy({ method: 'GET', path })
  if (!res.ok) throw new Error(errorMessage(res))
  return (res.data as Record<string, T>)[pick]
}

export const listRuns = (): Promise<Run[]> => get<Run[]>('/api/v1/runs', 'runs')

export const createRun = async (body: components['schemas']['RunCreate']): Promise<Run> => {
  const res = await window.agent24.backendProxy({ method: 'POST', path: '/api/v1/runs', body })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as Run
}

export const getRun = async (id: string): Promise<Run> => {
  const res = await window.agent24.backendProxy({ method: 'GET', path: `/api/v1/runs/${id}` })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as Run
}

export const cancelRun = async (id: string): Promise<void> => {
  const res = await window.agent24.backendProxy({
    method: 'POST',
    path: `/api/v1/runs/${id}/cancel`,
  })
  if (!res.ok) throw new Error(errorMessage(res))
}

export const listSchedules = (): Promise<Schedule[]> =>
  get<Schedule[]>('/api/v1/schedules', 'schedules')

export const createSchedule = async (body: {
  name: string
  spec: ScheduleSpec
  action: ScheduleAction
  enabled?: boolean
}): Promise<Schedule> => {
  const res = await window.agent24.backendProxy({ method: 'POST', path: '/api/v1/schedules', body })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as Schedule
}

export class ScheduleDeleteError extends Error {
  constructor(readonly status: number, message: string) {
    super(message)
  }
}

export const deleteSchedule = async (id: string, options?: { onlyIfCompleted: boolean }): Promise<void> => {
  const res = await window.agent24.backendProxy({
    method: 'DELETE',
    path: `/api/v1/schedules/${id}${options?.onlyIfCompleted ? '?only_if_completed=true' : ''}`,
  })
  if (!res.ok) throw new ScheduleDeleteError(res.status, errorMessage(res))
}

export const updateSchedule = async (
  id: string,
  patch: Partial<{ name: string; enabled: boolean; spec: ScheduleSpec; action: ScheduleAction }>,
): Promise<Schedule> => {
  const res = await window.agent24.backendProxy({
    method: 'PATCH',
    path: `/api/v1/schedules/${id}`,
    body: patch,
  })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as Schedule
}

// Module rows get `202 {"fire_id": "fire_…"}` instead of `{"run_id"}` (design
// §4.7/§8.2). The caller tells them apart by the `fire_` prefix (design
// §8.2's exact contract) to pick the right notice text.
export const runScheduleNow = async (id: string): Promise<string> => {
  const res = await window.agent24.backendProxy({
    method: 'POST',
    path: `/api/v1/schedules/${id}/run_now`,
  })
  if (!res.ok) throw new Error(errorMessage(res))
  const data = res.data as { run_id?: string; fire_id?: string }
  return data.run_id ?? data.fire_id ?? ''
}

export const listDormantDrafts = async (): Promise<Approval[]> => {
  const list = await get<Approval[]>('/api/v1/approvals?dormant=true', 'approvals')
  return list.filter(a => a.kind === 'scheduled_draft' && a.status === 'pending')
}

export const listPendingApprovals = (): Promise<Approval[]> =>
  get<Approval[]>('/api/v1/approvals?status=pending', 'approvals')

/** Resolves `true` once the decision was sent, `false` if the user declined
 *  the native confirmation dialog (nothing was sent). */
/** The approval asked for was decided already (409). */
export class AlreadyDecided extends Error {}

export const decideApproval = async (
  id: string,
  decision: Decision,
  /** `throw`: an approval already decided is an error the caller shows
   *  (「这条已处理」), not a quiet success (PR-Daemon #1987 Medium 1). */
  opts: { alreadyDecided?: 'ignore' | 'throw' } = {},
): Promise<boolean> => {
  // Fail-closed at the API boundary: SPEC-002 requires a non-empty reason for
  // deny, and the daemon 400s an empty one. Enforce here so no caller (not
  // just the current UI) can send an invalid deny.
  if (decision.type === 'deny' && (decision.reason ?? '').trim() === '') {
    throw new Error('拒绝需要填写原因')
  }
  // A1: the decision is an elevated operation, no longer on the generic proxy.
  // The main process asks the user in a native dialog before it sends.
  const res = await window.agent24.approvalDecide(id, decision as ApprovalDecisionInput)
  if ((res.data as { error?: { code?: string } } | null)?.error?.code === 'cancelled') return false
  // 409 (already resolved) is not fatal — a concurrent resolution won —
  // unless the caller decided a specific one and must say it was not this.
  if (!res.ok && res.status === 409 && opts.alreadyDecided === 'throw') throw new AlreadyDecided(errorMessage(res))
  if (!res.ok && res.status !== 409) throw new Error(errorMessage(res))
  return true
}

// ── FU-90: domain-OS modules (`GET`/`PATCH /api/v1/os`) ─────────────────────
// These are kernel-mounted out-of-process domain OS entries (e.g. Sin90),
// shown on the matching card in Capabilities.
// Mirrors agent24-protocol's DomainOsView/DomainOsList (rust/crates/agent24-protocol/src/types.rs).

/** One domain OS, as `GET /api/v1/os` sees it. */
export interface DomainOsView {
  name: string
  namespace: string
  version: string
  /** What os.json says right now. */
  enabled: boolean
  /** What the running daemon is doing with it — open enum: mounted | disabled | degraded | refused. */
  state: string
  detail?: string | null
  /** Kernel capabilities the module actually got. */
  granted: string[]
  /** Declared models the daemon could not find. */
  missing_models: string[]
  /** Open enum: ok | missing | unknown | not_checked. */
  resources: string
  /** The config says something the running daemon has not applied yet. */
  restart_required: boolean
}

export interface DomainOsList {
  modules: DomainOsView[]
  bundled_resources?: components['schemas']['BundledResources']
  /** A problem with the registry itself, not with any one module. */
  registry_error?: string | null
}

export const listOsModules = async (): Promise<DomainOsList> => {
  const res = await window.agent24.backendProxy({ method: 'GET', path: '/api/v1/os' })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as DomainOsList
}

// PATCH returns the whole refreshed list (server.rs `patch_os`), not just the
// one module, so the caller sees the new `restart_required` state too.
export const setOsModuleEnabled = async (name: string, enabled: boolean): Promise<DomainOsList> => {
  // A1: elevated; dedicated IPC with a native confirmation in main.
  const res = await window.agent24.osModuleSetEnabled(name, enabled)
  if ((res.data as { error?: { code?: string } } | null)?.error?.code === 'cancelled') return listOsModules()
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as DomainOsList
}

// T1-2: the documents module the app carries. Each is elevated: main asks in a
// native dialog. Resolves false if the user cancelled, true once done.
const moduleAction = async (call: () => Promise<{ ok: boolean; status: number; data: unknown }>): Promise<boolean> => {
  const res = await call()
  if ((res.data as { error?: { code?: string } } | null)?.error?.code === 'cancelled') return false
  if (!res.ok) throw new Error(errorMessage(res))
  return true
}
export const uninstallDocumentsModule = (): Promise<boolean> => moduleAction(() => window.agent24.osModuleUninstall())
export const installBundledDocumentsModule = (): Promise<boolean> => moduleAction(() => window.agent24.osModuleInstallBundled())
// async: a build without the bridge rejects, never throws in the caller.
export const documentsModuleStatus = async (): Promise<DocumentsModuleStatus> => window.agent24.documents.moduleStatus()

// ── M1-T10/T11: personal memory (generated api-client types) ───────────────
// Mirrors `rust/apps/agent24d/src/memory_routes.rs`'s `MemoryAssertion`/
// `MemorySettings` JSON exactly (`protocol/openapi.yaml`); using the
// generated schema types directly, rather than hand-rolled duplicates, so
// drift is a type error.

export type MemoryAssertion = components['schemas']['MemoryAssertion']
export type MemorySettings = components['schemas']['MemorySettings']

export const listMemoryAssertions = async (q?: string): Promise<MemoryAssertion[]> => {
  const query = q && q.trim() !== '' ? `?q=${encodeURIComponent(q.trim())}` : ''
  const res = await window.agent24.backendProxy({
    method: 'GET',
    path: `/api/v1/memory/assertions${query}`,
  })
  if (!res.ok) throw new Error(errorMessage(res))
  return (res.data as { assertions: MemoryAssertion[] }).assertions
}

export const forgetMemoryAssertion = async (id: string): Promise<void> => {
  const res = await window.agent24.backendProxy({
    method: 'DELETE',
    path: `/api/v1/memory/assertions/${encodeURIComponent(id)}`,
  })
  if (!res.ok) throw new Error(errorMessage(res))
}

export const getMemorySettings = async (): Promise<MemorySettings> => {
  const res = await window.agent24.backendProxy({ method: 'GET', path: '/api/v1/memory/settings' })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as MemorySettings
}

export const putMemorySettings = async (enabled: boolean): Promise<MemorySettings> => {
  const res = await window.agent24.backendProxy({
    method: 'PUT',
    path: '/api/v1/memory/settings',
    body: { enabled },
  })
  if (!res.ok) throw new Error(errorMessage(res))
  return res.data as MemorySettings
}
