// The renderer's window onto the daemon (`backendProxy` IPC), hardened for the
// pre-release review (R1 / C-01 / S-02):
//   - A1: only (method, path-template) pairs in ALLOWED_PROXY_ROUTES, and a
//         mounted module's declared `read` operations, are forwarded. Elevated operations are NOT here; they have dedicated IPC
//         channels that ask the user through a native dialog (ipc/index.ts).
//   - A2: 30 s deadline, 8 MiB response cap, one error shape for all failures.
// Pure of Electron imports so the whole thing is unit tested against a real
// loopback http server (backend-proxy.test.ts).

import http from 'node:http'
import type { BackendProxyRequest, BackendProxyResponse, HttpMethod } from '../shared/ipc-types'
import { refusalMessage, type ModuleOperations } from './module-operations'

export const PROXY_TIMEOUT_MS = 30_000
export const PROXY_MAX_BODY_BYTES = 8 * 1024 * 1024
/** `POST /api/v1/chat` is one blocking call today (no streaming); a local model
 *  can legitimately take minutes, so it gets its own, longer deadline. */
export const CHAT_TIMEOUT_MS = 10 * 60_000

/** Changing the default chat model waits for iDoris to load it. A 15B model
 *  took about 90 s on an M1 Max; the daemon itself waits up to 300 s. */
export const MODEL_SWITCH_TIMEOUT_MS = 6 * 60_000

/** Starting a component waits until it is ready, which can include loading a
 *  large model; give it the same generous deadline as a model switch. */
export const COMPONENT_START_TIMEOUT_MS = 6 * 60_000

export interface ProxyRoute {
  method: HttpMethod
  /** Same syntax as the daemon's axum `MatchedPath` templates in
   *  `rust/apps/agent24d/src/capabilities/route_policy.rs` (POLICIES; that file lives on the `ab/core` branch and is not in main yet): one
   *  `{param}` = exactly one non-empty path segment. */
  template: string
  timeoutMs?: number
  /** A module route: forwarded only while the owning module declares it as
   *  `write` (module-operations.ts). */
  declared?: true
}

const r = (method: HttpMethod, template: string, timeoutMs?: number, declared?: true): ProxyRoute => ({
  method,
  template,
  ...(timeoutMs === undefined ? {} : { timeoutMs }),
  ...(declared ? { declared } : {}),
})

/**
 * Allowlist = every route the renderer actually calls through `backendProxy`
 * (reads and low-risk writes). Templates and method spellings are copied from
 * the `POLICIES` table in route_policy.rs; the renderer-side call sites are
 * pages/agent/api.ts, pages/comm/api.ts, pages/voice/api.ts, pages/Chat.tsx,
 * pages/Models.tsx and App.tsx.
 *
 * Deliberately ABSENT (elevated in route_policy.rs; renderer must use a
 * dedicated IPC with a native confirmation, or has no business calling them):
 *   POST   /api/v1/approvals/{id}            -> IpcChannels.ApprovalDecide
 *   POST   /api/v1/module-approvals/{id}     -> (no renderer caller yet)
 *   POST   /api/v1/shutdown
 *   PUT|DELETE /api/v1/tool-overrides/{pattern}
 *   DELETE /api/v1/standing-grants/{id}
 *   POST   /api/v1/capabilities/*
 *   POST   /api/v1/attached
 *   PATCH  /api/v1/attached/{name}           -> IpcChannels.AgentEarSetEnabled (agentear only)
 *   DELETE /api/v1/attached/{name}           -> IpcChannels.AgentEarUnpair (agentear only)
 *   PATCH  /api/v1/os/{name}                 -> IpcChannels.OsModuleSetEnabled
 *   POST   /api/v1/os/{name}/stop
 *   PUT    /api/v1/modules/{name}/read-dir  -> IpcChannels.ModulesGrantReadDir
 *   DELETE /api/v1/modules/{name}/read-dir  -> IpcChannels.ModulesRevokeReadDir
 *   POST   /api/v1/comm/import               -> IpcChannels.CommHomeImport
 *   PUT    /api/v1/comm/relay                -> IpcChannels.CommRelaySet
 *   POST   /api/v1/comm/unlock               -> IpcChannels.CommUnlock
 *   POST   /api/v1/components/{id}/report    -> never proxied (the desktop no longer reports; Open Design is kernel-hosted)
 *   POST   /api/v1/skills/{id}/activate      -> IpcChannels.SkillsActivate / SkillsRollback (skill-loader §4.9):
 *                                                主进程读 daemon 自己的修订记录、自己出确认摘要，渲染进程不经代理调用。
 */
export const ALLOWED_PROXY_ROUTES: readonly ProxyRoute[] = [
  // ADR-038 C3b: read-only component list. The report POST is never proxied.
  r('GET', '/api/v1/components'),
  // SW-5: generic component lifecycle, replacing the removed per-component
  // iDoris routes. Same exposure the old iDoris lifecycle rows had: routine,
  // user-initiated page actions (install / start / stop a component).
  r('POST', '/api/v1/components/{id}/install'),
  r('POST', '/api/v1/components/{id}/start', COMPONENT_START_TIMEOUT_MS),
  r('POST', '/api/v1/components/{id}/stop'),
  // Skill list and detail are Everyday reads. Install is Everyday too: the page
  // posts markdown and one eval file, the same body as `POST /api/v1/skills`.
  // Activation stays on the IPC below. Rescan is not a page action.
  r('GET', '/api/v1/skills'),
  r('GET', '/api/v1/skills/{id}'),
  r('POST', '/api/v1/skills'),
  r('GET', '/api/v1/health'),
  // Optional UI manifests; daemons without this endpoint keep the static registry.
  r('GET', '/api/modules'),
  r('GET', '/api/v1/models'),
  r('GET', '/api/v1/models/local'),
  r('GET', '/api/v1/models/recommendation'),
  r('PUT', '/api/v1/models/default', MODEL_SWITCH_TIMEOUT_MS), // [E] ProductHost writes the default chat model
  r('POST', '/api/v1/chat', CHAT_TIMEOUT_MS),
  // A real session for the main chat, so its turns can go to /runs too
  // (Knowledge on; Everyday in route_policy.rs).
  r('POST', '/api/v1/sessions'),
  r('GET', '/api/v1/usage'),
  // runs
  r('GET', '/api/v1/runs'),
  r('POST', '/api/v1/runs'),
  r('GET', '/api/v1/runs/{id}'),
  // S2: the page tells a completed run's document writes from its trajectory
  // (the daemon no longer computes them on `GET /runs/{id}`).
  r('GET', '/api/v1/runs/{id}/trajectory'),
  r('GET', '/api/v1/runs/{id}/outcome'),
  r('PUT', '/api/v1/runs/{id}/outcome'),
  r('POST', '/api/v1/runs/{id}/cancel'),
  // schedules
  r('GET', '/api/v1/schedules'),
  // ELEVATED in route_policy.rs but deliberately still proxied (rows marked
  // [E] below): these are routine, user-initiated page actions, and a native
  // dialog per click would make the schedule / communication pages unusable.
  // Presence proof for elevated operations is done once, from the policy's
  // level metadata, by CORE-2d + CORE-7c; these rows are closed there.
  r('POST', '/api/v1/schedules'), // [E]
  r('PATCH', '/api/v1/schedules/{id}'), // [E]
  r('DELETE', '/api/v1/schedules/{id}'), // [E]
  r('POST', '/api/v1/schedules/{id}/run_now'), // [E]
  // approvals: read only (the decision goes through ApprovalDecide)
  r('GET', '/api/v1/approvals'),
  // domain OS / attached modules: read, plus module commands (speak, stop_playback)
  r('GET', '/api/v1/os'),
  r('GET', '/api/v1/modules/{name}/read-dir'),
  r('GET', '/api/v1/os/{name}/kernel-consent'),
  // [E] The handler confirms in the native dialog before it writes. The
  // renderer only sends the checked set; it cannot store consent itself.
  r('POST', '/api/v1/os/{name}/kernel-consent'),
  r('DELETE', '/api/v1/os/{name}/kernel-consent'),
  r('POST', '/api/v1/os/{name}/commands/{command}'), // [E]
  r('GET', '/api/v1/attached'),
  // memory
  r('GET', '/api/v1/memory/assertions'),
  r('DELETE', '/api/v1/memory/assertions/{id}'),
  r('GET', '/api/v1/memory/settings'),
  r('PUT', '/api/v1/memory/settings'), // [E]
  // communication (Hyphae)
  r('GET', '/api/v1/comm/identity'),
  r('POST', '/api/v1/comm/identity'), // [E]
  r('POST', '/api/v1/comm/relay/probe'), // [E]
  r('GET', '/api/v1/comm/contact'),
  r('GET', '/api/v1/comm/history'),
  r('GET', '/api/v1/comm/history/conversation'),
  r('GET', '/api/v1/comm/groupchat'),
  r('GET', '/api/v1/comm/groupchat/{group_id}/members'),
  r('GET', '/api/v1/comm/groupchat/{group_id}/invites'),
  r('GET', '/api/v1/comm/groupchat/{group_id}/messages'),
  r('GET', '/api/v1/comm/groupchat/{group_id}/messages/{logical_id}'),
  // NOT here on purpose, each has its own validated IPC in main:
  //   POST /api/v1/comm/identity/export  (CommIdentityExport: native confirm, own password window, save dialog)
  //   POST /api/v1/comm/identity/import  (CommImportPick + CommIdentityImport: native open dialog, own password window)
  //   POST /api/v1/comm/contact          (CommContactAdd)
  //   PATCH/DELETE /api/v1/comm/contact/{name} (CommContactRename/Remove)
  //   POST /api/v1/comm/send             (CommSend)
  //   POST /api/v1/comm/import           (CommHomeImport: native folder picker + confirm, own password window)
  //   PUT  /api/v1/comm/relay            (CommRelaySet: validated ws(s):// list, native confirm when it changes)
  //   POST /api/v1/comm/unlock           (CommUnlock: own password window)
  // The proxy forwards with the host's ProductHost credential, which the
  // daemon's presence check does not constrain, so an Elevated write must not
  // be reachable here with a body of the page's choosing.
  r('GET', '/api/v1/comm/relay'),
  r('GET', '/api/v1/comm/daemon'),
  r('POST', '/api/v1/comm/daemon/start'), // [E]
  r('POST', '/api/v1/comm/daemon/stop'), // [E]
  // Module routes. Reads come from each module's own `operations` declaration
  // (GET /api/v1/os; `admitProxyRequest` below), not from this table. These
  // rows are Sin90 player writes, which the page sends directly without the
  // human key; every other Sin90 write stays on the main-process Sin90 IPC,
  // which validates the body and attaches the key. The declaration has no
  // field that tells the two kinds of `write` apart, so these rows remain;
  // `declared` makes each also need the module to declare it as `write`.
  r('POST', '/api/v1/sin90/player/library', undefined, true),
  r('POST', '/api/v1/sin90/player/play', undefined, true),
  r('POST', '/api/v1/sin90/player/pause', undefined, true),
  r('POST', '/api/v1/sin90/player/next', undefined, true),
  r('POST', '/api/v1/sin90/player/mode', undefined, true),
  r('POST', '/api/v1/sin90/player/play-track', undefined, true),
]

/** A path segment value a `{param}` may bind: no traversal, no separators,
 *  even after one round of percent-decoding. */
function isSafeParam(raw: string): boolean {
  if (raw === '') return false
  let decoded: string
  try {
    decoded = decodeURIComponent(raw)
  } catch {
    return false
  }
  return decoded !== '.' && decoded !== '..' && !/[/\\\0]/.test(decoded)
}

/** Does `pathname` (no query) match `template`? `{param}` = one safe segment. */
export function matchTemplate(template: string, pathname: string): boolean {
  const want = template.split('/')
  const got = pathname.split('/')
  if (want.length !== got.length) return false
  for (let i = 0; i < want.length; i += 1) {
    const w = want[i] as string
    const g = got[i] as string
    if (w.startsWith('{') && w.endsWith('}')) {
      if (!isSafeParam(g)) return false
    } else if (w !== g) {
      return false
    }
  }
  return true
}

/** The matching allowlist entry, or null. The query string is not matched. */
export function findAllowedRoute(method: string, requestPath: string): ProxyRoute | null {
  // Control characters (CR/LF/NUL...) must never reach the request line.
  // eslint-disable-next-line no-control-regex
  const hasControl = /[\u0000-\u001f\u007f]/.test(requestPath)
  if (!requestPath.startsWith('/') || requestPath.includes('#') || hasControl) return null
  const q = requestPath.indexOf('?')
  const pathname = q === -1 ? requestPath : requestPath.slice(0, q)
  return (
    ALLOWED_PROXY_ROUTES.find(
      (rt) => rt.method === method && matchTemplate(rt.template, pathname),
    ) ?? null
  )
}

export function isAllowedProxyRoute(method: string, requestPath: string): boolean {
  return findAllowedRoute(method, requestPath) !== null
}

export type ProxyAdmission =
  | { ok: true; route: ProxyRoute }
  | { ok: false; response: BackendProxyResponse }

/** May the renderer proxy forward `method requestPath`? A kernel route in
 *  ALLOWED_PROXY_ROUTES is forwarded as before. A module request is forwarded
 *  when the owning module declares it: `read` always, `write` only on a
 *  `declared` row above, `confirm` never (each has its own IPC). No module
 *  list, a module that is not mounted or one without a declaration: refused. */
export async function admitProxyRequest(
  method: string,
  requestPath: string,
  operations: ModuleOperations,
): Promise<ProxyAdmission> {
  const route = findAllowedRoute(method, requestPath)
  if (route && !route.declared) return { ok: true, route }
  const shown = `${method} ${requestPath.split('?')[0]}`
  const refuse = (why: string): ProxyAdmission => ({
    ok: false,
    response: proxyError('forbidden', `${shown} is not available through the renderer proxy: ${why}`),
  })
  const resolved = await operations.resolve(method, requestPath)
  if (!resolved.ok) {
    return route || resolved.reason !== 'no_module'
      ? refuse(refusalMessage(resolved.reason))
      : { ok: false, response: proxyError('forbidden', `${shown} is not available through the renderer proxy`) }
  }
  const { access, path } = resolved.operation
  if (access === 'read') {
    return { ok: true, route: route ?? { method: method as HttpMethod, template: `${resolved.namespace}${path}` } }
  }
  if (access === 'write' && route) return { ok: true, route }
  return refuse(`the module declares it as ${access}`)
}

export type ProxyErrorCode =
  | 'invalid_request'
  | 'forbidden'
  | 'timeout'
  | 'payload_too_large'
  | 'proxy_failed'
  | 'backend_not_ready'

const ERROR_STATUS: Record<ProxyErrorCode, number> = {
  invalid_request: 400,
  forbidden: 403,
  timeout: 504,
  payload_too_large: 502,
  proxy_failed: 502,
  backend_not_ready: 503,
}

export function proxyError(code: ProxyErrorCode, message: string): BackendProxyResponse {
  return { ok: false, status: ERROR_STATUS[code], data: { error: { code, message } } }
}

/** The daemon's port and the headers that authenticate main to it (the shape
 *  of backend-manager's `DaemonConnection`; the credential never travels as a
 *  bare token). */
export interface ProxyEndpoint {
  port: number
  authHeaders: Record<string, string>
}

export interface ProxyOptions {
  host?: string
  timeoutMs?: number
  maxBytes?: number
  /** Sin90 human key. Main sets this; the renderer cannot. */
  actorKey?: string
}

export function validIdempotencyKey(value: unknown): value is string | undefined {
  return value === undefined || (typeof value === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(value))
}

/** Forwards one request to the daemon. Never rejects. No allowlist check here:
 *  callers (the generic handler, or a dedicated IPC) decide what may be sent. */
export function proxyRequest(
  endpoint: ProxyEndpoint,
  req: BackendProxyRequest,
  opts: ProxyOptions = {},
): Promise<BackendProxyResponse> {
  if (!validIdempotencyKey(req.idempotencyKey)) {
    return Promise.resolve(proxyError('invalid_request', 'invalid idempotency key'))
  }
  if (opts.actorKey !== undefined && !/^[\x21-\x7e]+$/.test(opts.actorKey)) {
    return Promise.resolve(proxyError('invalid_request', 'invalid actor key'))
  }
  const timeoutMs = opts.timeoutMs ?? PROXY_TIMEOUT_MS
  const maxBytes = opts.maxBytes ?? PROXY_MAX_BODY_BYTES
  return new Promise((resolve) => {
    let body: string | undefined
    try {
      body = req.body !== undefined ? JSON.stringify(req.body) : undefined
    } catch (err) {
      // BigInt, cycles, throwing toJSON: refuse before any timer or socket exists.
      resolve(
        proxyError(
          'invalid_request',
          `request body is not JSON-serializable: ${(err as Error).message}`,
        ),
      )
      return
    }
    let settled = false
    // Hard overall deadline (a daemon dripping one byte at a time would defeat
    // a socket-idle timeout alone). `onTimeout` is hoisted; it only runs later.
    const deadline = setTimeout(() => onTimeout(), timeoutMs)
    const finish = (value: BackendProxyResponse): void => {
      if (settled) return
      settled = true
      clearTimeout(deadline)
      resolve(value)
    }

    let outReq: http.ClientRequest | undefined
    try {
      outReq = http.request(
        {
          host: opts.host ?? '127.0.0.1',
          port: endpoint.port,
          path: req.path,
          method: req.method,
          headers: {
            'Content-Type': 'application/json',
            ...endpoint.authHeaders,
            ...(req.idempotencyKey ? { 'Idempotency-Key': req.idempotencyKey } : {}),
            ...(opts.actorKey ? { 'x-sin90-actor-key': opts.actorKey } : {}),
            ...(body ? { 'Content-Length': Buffer.byteLength(body) } : {}),
          },
        },
        (res) => {
          const declared = Number(res.headers['content-length'])
          if (Number.isFinite(declared) && declared > maxBytes) {
            finish(proxyError('payload_too_large', `daemon response exceeds ${maxBytes} bytes`))
            outReq?.destroy()
            return
          }
          const chunks: Buffer[] = []
          let received = 0
          res.on('data', (chunk: Buffer) => {
            received += chunk.length
            if (received > maxBytes) {
              finish(proxyError('payload_too_large', `daemon response exceeds ${maxBytes} bytes`))
              outReq?.destroy()
              return
            }
            chunks.push(chunk)
          })
          res.on('end', () => {
            let data: unknown = null
            try {
              data = JSON.parse(Buffer.concat(chunks).toString())
            } catch {
              data = null
            }
            const status = res.statusCode ?? 500
            finish({ ok: status < 400, status, data })
          })
          res.on('error', (err) => finish(proxyError('proxy_failed', err.message)))
        },
      )
    } catch (err) {
      finish(proxyError('proxy_failed', (err as Error).message))
      return
    }

    function onTimeout(): void {
      finish(proxyError('timeout', `daemon did not answer within ${timeoutMs} ms`))
      outReq?.destroy()
    }
    const sent = outReq
    sent.setTimeout(timeoutMs, onTimeout)

    sent.on('error', (err) => finish(proxyError('proxy_failed', err.message)))
    if (body) sent.write(body)
    sent.end()
  })
}

/** Effective deadline for a request that already passed the allowlist. */
export function timeoutFor(route: ProxyRoute | null): number {
  return route?.timeoutMs ?? PROXY_TIMEOUT_MS
}

/** The run a renderer creates names the Knowledge binding main says, never
 * one of its own: on the route `POST /api/v1/runs` matched,
 * `knowledge_binding_id` is dropped and set to `binding` when there is one
 * (decision 2026-10-30-main-chat-knowledge-path). A body that is no JSON
 * object there is refused (null): the daemon would also read a positional
 * array, binding field included. */
export function withKnowledgeBinding(route: ProxyRoute, req: BackendProxyRequest, binding: string | null): BackendProxyRequest | null {
  const body = req.body
  const creates = route.method === 'POST' && route.template === '/api/v1/runs'
  if (!creates) return req
  if (typeof body !== 'object' || body === null || Array.isArray(body)) return null
  const rest = { ...(body as Record<string, unknown>) }
  delete rest['knowledge_binding_id']
  return { ...req, body: binding === null ? rest : { ...rest, knowledge_binding_id: binding } }
}
