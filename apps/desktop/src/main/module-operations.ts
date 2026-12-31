// Declared module operations (COMPONENT-SPEC-v1 甲.6 #8), as the desktop reads
// them from `GET /api/v1/os`. Which module request may be sent, and at which
// access level, comes from the module's own manifest here. The one table left
// in the desktop is the six player writes in backend-proxy.ts, and each of
// those also needs the module to declare it.
//
// The match is a port of the kernel's: `find_operation` and `is_reserved_path`
// in rust/crates/agent24-domain/src/operation.rs, `canonical_segments` and
// `segment_key` in rust/crates/agent24-domain/src/path_segment.rs, and the
// namespace strip in `decide_with_operations`
// (rust/apps/agent24d/src/capabilities/route_policy.rs). If the two read a
// path differently, the desktop could pick a different level than the kernel.
//
// Fail closed: no module list, a module that is not mounted, a module without
// an `operations` list, or a request outside the list is refused.

import type { BackendProxyResponse } from '../shared/ipc-types'

export type OperationAccess = 'read' | 'write' | 'confirm'

export interface DeclaredOperation {
  name: string
  method: string
  /** Relative to the module namespace; `{param}` is one segment. */
  path: string
  access: OperationAccess
  summary?: string
}

export interface DeclaredModule {
  name: string
  /** `/api/v1/<name>`. */
  namespace: string
  /** Only `mounted` modules serve requests. */
  mounted: boolean
  /** What `os.json` says. Absent on the wire counts as off. */
  enabled: boolean
  /** `null` when the module declares none. */
  operations: DeclaredOperation[] | null
}

export type OperationRefusal =
  | 'unavailable' // no module list
  | 'no_module' // no module owns the path
  | 'not_mounted'
  | 'undeclared_module' // the module has no `operations` list
  | 'reserved' // `/_a24/*`
  | 'not_declared'

export type ResolvedOperation =
  | { ok: true; module: string; namespace: string; operation: DeclaredOperation }
  | { ok: false; reason: OperationRefusal }

const ACCESS: ReadonlySet<string> = new Set(['read', 'write', 'confirm'])
const RESERVED_SEGMENT = '_a24'
const EXTRA_DECODE_ROUNDS = 3

// ---- path reading (path_segment.rs) ----

function hexDigit(b: number): number | null {
  if (b >= 0x30 && b <= 0x39) return b - 0x30
  if (b >= 0x61 && b <= 0x66) return b - 0x61 + 10
  if (b >= 0x41 && b <= 0x46) return b - 0x41 + 10
  return null
}

const utf8 = new TextDecoder('utf-8', { fatal: true })

/** `decode_percent`: strict rejects a `%` without two hex digits; the result must be UTF-8. */
export function decodePercent(s: string, strict: boolean): string | null {
  const bytes = new TextEncoder().encode(s)
  const out: number[] = []
  for (let i = 0; i < bytes.length; i += 1) {
    const b = bytes[i] as number
    if (b === 0x25) {
      const h = i + 1 < bytes.length ? hexDigit(bytes[i + 1] as number) : null
      const l = i + 2 < bytes.length ? hexDigit(bytes[i + 2] as number) : null
      if (h !== null && l !== null) {
        out.push(h * 16 + l)
        i += 2
        continue
      }
      if (strict) return null
    }
    out.push(b)
  }
  try {
    return utf8.decode(new Uint8Array(out))
  } catch {
    return null
  }
}

/** Rust `char::is_control`: Unicode Cc. */
function structural(s: string): boolean {
  for (const ch of s) {
    const c = ch.codePointAt(0) as number
    if (ch === '/' || ch === '\\' || c <= 0x1f || (c >= 0x7f && c <= 0x9f)) return true
  }
  return false
}

export function canonicalSegment(raw: string): string | null {
  if (raw.includes('\\')) return null
  let cur = decodePercent(raw, true)
  if (cur === null || structural(cur)) return null
  for (let round = 0; round < EXTRA_DECODE_ROUNDS; round += 1) {
    const next = decodePercent(cur, false)
    if (next === null) return null
    if (next === cur) return cur
    if (structural(next)) return null
    cur = next
  }
  return decodePercent(cur, false) === cur ? cur : null
}

function beforeDelimiter(segment: string): string {
  const cut = segment.search(/[;?#]/)
  return cut === -1 ? segment : segment.slice(0, cut)
}

/** `canonical_segments`: null when the kernel's proxy refuses the path. */
export function canonicalSegments(rest: string): string[] | null {
  const out: string[] = []
  for (const raw of rest.split('/')) {
    const seg = canonicalSegment(raw)
    if (seg === null) return null
    const base = beforeDelimiter(seg)
    if (base !== '' && /^[. ]+$/.test(base)) return null
    if (base === '') continue
    out.push(seg)
  }
  return out
}

/** `segment_key`. */
export function segmentKey(segment: string): string {
  return beforeDelimiter(segment).replace(/[. ]+$/, '')
}

function asciiLower(s: string): string {
  return s.replace(/[A-Z]/g, (c) => c.toLowerCase())
}

function literalEq(a: string, b: string): boolean {
  return asciiLower(segmentKey(a)) === asciiLower(segmentKey(b))
}

function isParam(segment: string): boolean {
  return /^\{[a-z_][a-z0-9_]*\}$/.test(segment)
}

// ---- operation match (operation.rs) ----

function score(op: DeclaredOperation, method: string, have: readonly string[]): number | null {
  if (!(op.method === method || (method === 'HEAD' && op.method === 'GET'))) return null
  const want = op.path.split('/').filter((s) => s !== '')
  if (want.length !== have.length) return null
  let literal = 0
  for (let i = 0; i < want.length; i += 1) {
    const w = want[i] as string
    if (isParam(w)) continue
    if (!literalEq(w, have[i] as string)) return null
    literal += 1
  }
  return literal
}

/** `find_operation`: the entry with the most literal segments. `relative` is
 *  the raw path with the namespace removed (empty means `/`), no query. */
export function findOperation(
  operations: readonly DeclaredOperation[],
  method: string,
  relative: string,
): DeclaredOperation | null {
  const have = canonicalSegments(relative)
  if (have === null) return null
  let best: { score: number; op: DeclaredOperation } | null = null
  for (const op of operations) {
    const s = score(op, method, have)
    if (s !== null && (best === null || s > best.score)) best = { score: s, op }
  }
  return best?.op ?? null
}

/** `is_reserved_path`. */
export function isReservedPath(relative: string): boolean {
  const first = canonicalSegments(relative)?.[0]
  return first !== undefined && asciiLower(segmentKey(first)) === RESERVED_SEGMENT
}

// ---- `GET /api/v1/os` ----

function parseOperation(value: unknown): DeclaredOperation | null {
  if (typeof value !== 'object' || value === null) return null
  const row = value as Record<string, unknown>
  const { name, method, path, access, summary } = row
  if (typeof name !== 'string' || typeof method !== 'string' || typeof path !== 'string' || !path.startsWith('/')) return null
  if (typeof access !== 'string' || !ACCESS.has(access)) return null
  const op: DeclaredOperation = { name, method, path, access: access as OperationAccess }
  if (typeof summary === 'string') op.summary = summary
  return op
}

/** The modules of a `GET /api/v1/os` body. A module whose `operations` has
 *  an entry this cannot read is listed with none: closed, not open. */
export function parseOsModules(data: unknown): DeclaredModule[] | null {
  if (typeof data !== 'object' || data === null) return null
  const modules = (data as { modules?: unknown }).modules
  if (!Array.isArray(modules)) return null
  const out: DeclaredModule[] = []
  for (const value of modules) {
    if (typeof value !== 'object' || value === null) continue
    const row = value as Record<string, unknown>
    const { name, namespace, state, enabled, operations } = row
    if (typeof name !== 'string' || typeof namespace !== 'string') continue
    let ops: DeclaredOperation[] | null = null
    if (Array.isArray(operations)) {
      const parsed = operations.map(parseOperation)
      ops = parsed.every((op): op is DeclaredOperation => op !== null) ? parsed : null
    }
    out.push({ name, namespace, mounted: state === 'mounted', enabled: enabled === true, operations: ops })
  }
  return out
}

/** The declared operation `method requestPath` is, read the way the kernel reads it. */
export function resolveOperation(
  modules: readonly DeclaredModule[],
  method: string,
  requestPath: string,
): ResolvedOperation {
  // eslint-disable-next-line no-control-regex
  if (!requestPath.startsWith('/') || requestPath.includes('#') || /[\u0000-\u001f\u007f]/.test(requestPath)) {
    return { ok: false, reason: 'no_module' }
  }
  const q = requestPath.indexOf('?')
  const path = q === -1 ? requestPath : requestPath.slice(0, q)
  let owner: DeclaredModule | null = null
  for (const mod of modules) {
    if (!mod.namespace.startsWith('/')) continue
    if (!path.startsWith(mod.namespace)) continue
    const rest = path.slice(mod.namespace.length)
    if (rest !== '' && !rest.startsWith('/')) continue
    if (!owner || mod.namespace.length > owner.namespace.length) owner = mod
  }
  if (!owner) return { ok: false, reason: 'no_module' }
  if (!owner.mounted) return { ok: false, reason: 'not_mounted' }
  if (!owner.operations) return { ok: false, reason: 'undeclared_module' }
  const relative = path.slice(owner.namespace.length)
  if (isReservedPath(relative)) return { ok: false, reason: 'reserved' }
  const operation = findOperation(owner.operations, method, relative)
  if (!operation) return { ok: false, reason: 'not_declared' }
  return { ok: true, module: owner.name, namespace: owner.namespace, operation }
}

export function refusalMessage(reason: OperationRefusal): string {
  switch (reason) {
    case 'unavailable': return 'The module list is unavailable'
    case 'no_module': return 'No installed module owns this request'
    case 'not_mounted': return 'The module is not running'
    case 'undeclared_module': return 'The module does not declare its operations'
    case 'reserved': return 'This path is reserved for the kernel'
    case 'not_declared': return 'The module does not declare this operation'
  }
}

// ---- cache ----

export const OPERATIONS_TTL_MS = 5_000

export interface ModuleOperations {
  resolve: (method: string, requestPath: string) => Promise<ResolvedOperation>
  /** The cached module list, or null when this read failed. Same cache as `resolve`. */
  list: () => Promise<DeclaredModule[] | null>
  invalidate: () => void
}

/** `GET /api/v1/os`, kept for `ttlMs`. A failed fetch is not kept, and
 *  resolves as `unavailable`. Concurrent misses share one fetch. */
export function createModuleOperations(
  fetchOs: () => Promise<BackendProxyResponse>,
  opts: { ttlMs?: number; now?: () => number } = {},
): ModuleOperations {
  const ttl = opts.ttlMs ?? OPERATIONS_TTL_MS
  const now = opts.now ?? Date.now
  let cached: { at: number; modules: DeclaredModule[] } | null = null
  let pending: Promise<DeclaredModule[] | null> | null = null

  const load = (): Promise<DeclaredModule[] | null> => {
    if (cached && now() - cached.at < ttl) return Promise.resolve(cached.modules)
    if (pending) return pending
    pending = fetchOs()
      .then((res) => {
        const modules = res.ok ? parseOsModules(res.data) : null
        if (modules) cached = { at: now(), modules }
        return modules
      })
      .catch(() => null)
      .finally(() => { pending = null })
    return pending
  }

  return {
    resolve: async (method, requestPath) => {
      const modules = await load()
      if (!modules) return { ok: false, reason: 'unavailable' }
      return resolveOperation(modules, method, requestPath)
    },
    list: () => load(),
    invalidate: () => { cached = null },
  }
}
