// Backend daemon — Node.js built-in http server (M2 zero-dependency approach).
// Reference / contract process only. It does not download, install, enable, or
// load external community packages (UI-39 / S-01 / S-03). Model calls belong to
// the Rust daemon. M4: BoxLite service container proxy (/api/svc/:moduleId/*).

import http from 'node:http'
import path from 'node:path'
import { URL } from 'node:url'
import { LLMGateway } from './llm-unavailable'
import {
  MODULES,
  registerAll,
  getAllModules,
  loadCommunityModules,
  startModuleServices,
} from './capability-registry'
import { loadState, isEnabled, setEnabled } from './module-state'
import { discoverInstalledModules } from './module-installer'
import {
  discoverModules,
  filterModules,
  parseTrustTier,
  parseInstalledFilter,
} from './module-discovery'
import { proxyToService, getHostPort, stopAll, stopService } from './boxlite-service'
import { EventsHub } from './v1/events-hub'
import { createV1Handler } from './v1/routes'
import type { SimpleRouter, RouteContext, RouteHandler } from './capabilities/base'
import type { LLMRequest } from './types'

const PORT = 8765
const HOST = '127.0.0.1'

type RouteKey = `${'GET' | 'POST'} ${string}`

interface RouteEntry {
  handler: RouteHandler
  moduleId: string
}

const routes = new Map<RouteKey, RouteEntry>()

const gateway = new LLMGateway()
const eventsHub = new EventsHub()
const handleV1 = createV1Handler(gateway, eventsHub)

function buildRouter(moduleId: string): SimpleRouter {
  return {
    get(path: string, handler: RouteHandler) {
      routes.set(`GET ${path}`, { handler, moduleId })
    },
    post(path: string, handler: RouteHandler) {
      routes.set(`POST ${path}`, { handler, moduleId })
    },
  }
}

function parseQuery(search: string): Record<string, string> {
  const params: Record<string, string> = {}
  new URLSearchParams(search).forEach((v, k) => { params[k] = v })
  return params
}

function readBody(req: http.IncomingMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = []
    req.on('data', (chunk: Buffer) => chunks.push(chunk))
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString()
      if (!raw) { resolve({}); return }
      try { resolve(JSON.parse(raw)) } catch { resolve({}) }
    })
    req.on('error', reject)
  })
}

function send(res: http.ServerResponse, status: number, body: unknown): void {
  const payload = JSON.stringify(body)
  res.writeHead(status, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(payload) })
  res.end(payload)
}

async function handleRequest(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
  const base = `http://${HOST}`
  const url = new URL(req.url ?? '/', base)
  const method = (req.method ?? 'GET').toUpperCase() as 'GET' | 'POST'

  // A5: v1 protocol adapter — own dispatch + v1 error envelope; a thrown error
  // inside v1 must NEVER surface as the legacy flat { error: string } shape.
  if (url.pathname === '/api/v1' || url.pathname.startsWith('/api/v1/')) {
    try {
      await handleV1(req, res, url.pathname, method)
    } catch (err) {
      if (!res.headersSent) {
        const statusCode = (err as { statusCode?: number }).statusCode ?? 500
        const code = statusCode === 413 ? 'payload_too_large' : 'internal'
        const message = err instanceof Error ? err.message : 'Internal error'
        send(res, statusCode, { error: { code, message } })
      }
    }
    return
  }

  // M4: service container proxy — prefix match /api/svc/:moduleId/*
  if (url.pathname.startsWith('/api/svc/')) {
    const parts = url.pathname.split('/')           // ['', 'api', 'svc', moduleId, ...rest]
    let moduleId: string
    try { moduleId = decodeURIComponent(parts[3] ?? '') } catch { send(res, 400, { error: 'Invalid moduleId encoding' }); return }
    const subPath = '/' + parts.slice(4).join('/')
    if (!moduleId) { send(res, 400, { error: 'moduleId required' }); return }
    // M3: reject path traversal / encoded slashes / CRLF injection
    if (/(^|\/)\.\.($|\/)|\r|\n|%2f|%5c/i.test(subPath)) { send(res, 400, { error: 'Invalid service path' }); return }
    // H3: respect module enabled state
    if (!isEnabled(moduleId)) { send(res, 503, { error: 'Module disabled', id: moduleId }); return }
    if (getHostPort(moduleId) === null) { send(res, 503, { error: `Service ${moduleId} not running` }); return }
    const body = method === 'POST' ? await readBody(req) : undefined
    try {
      const result = await proxyToService(moduleId, method, subPath, url.search, body)
      // L2: forward container response headers and raw body without re-encoding
      res.writeHead(result.status, { ...result.headers, 'Content-Length': result.rawBody.length })
      res.end(result.rawBody)
    } catch (err) {
      send(res, 502, { error: err instanceof Error ? err.message : 'Proxy error' })
    }
    return
  }

  // Special: module enable/disable (parameterised — not in the routes Map)
  const enableMatch = url.pathname.match(/^\/api\/modules\/([^/]+)\/(enable|disable)$/)
  if (enableMatch && method === 'POST') {
    let id: string
    try {
      id = decodeURIComponent(enableMatch[1])
    } catch {
      send(res, 400, { error: 'Invalid module id encoding' })
      return
    }
    if (!getAllModules().some((m) => m.manifest.id === id)) {
      send(res, 404, { error: 'Unknown module', id })
      return
    }
    const enabling = enableMatch[2] === 'enable'
    // Built-ins stay toggleable. A community module is not started from this
    // process, even if one was registered in memory.
    if (enabling && !MODULES.some((m) => m.manifest.id === id)) {
      send(res, 403, {
        ok: false,
        id,
        error: 'Reference backend does not enable external community packages',
      })
      return
    }
    if (!setEnabled(id, enabling)) {
      send(res, 500, { error: 'Could not persist module state', id })
      return
    }
    // H10: the module's side effects (container/models) follow consent, not
    // registration — start them on enable, stop them on disable. This makes the
    // gate and its teardown symmetric: enabling is where the container's startCmd
    // actually runs, and disabling stops the container it started.
    const mod = getAllModules().find((m) => m.manifest.id === id)
    if (enabling) {
      if (mod) startModuleServices(mod, { llm: gateway })
    } else {
      void stopService(id)
    }
    send(res, 200, { ok: true, id, enabled: enabling })
    return
  }

  // POST /api/modules/install — refused. Missing packageName stays 400 so the
  // pre-v1 contract still holds. A package name never reaches npm or require,
  // and no request field can opt in.
  if (url.pathname === '/api/modules/install' && method === 'POST') {
    const body = await readBody(req) as { packageName?: string }
    const packageName = body?.packageName
    if (typeof packageName !== 'string' || !packageName) {
      send(res, 400, { ok: false, error: 'packageName required' })
      return
    }
    send(res, 403, {
      ok: false,
      error: 'Reference backend does not install external community packages',
    })
    return
  }

  // POST /api/modules/uninstall — npm uninstall runs package scripts. Same refusal.
  if (url.pathname === '/api/modules/uninstall' && method === 'POST') {
    const body = await readBody(req) as { packageName?: string }
    const packageName = body?.packageName
    if (typeof packageName !== 'string' || !packageName) {
      send(res, 400, { ok: false, error: 'packageName required' })
      return
    }
    send(res, 403, {
      ok: false,
      error: 'Reference backend does not uninstall external community packages',
    })
    return
  }

  const entry = routes.get(`${method} ${url.pathname}` as RouteKey)
  if (!entry) {
    send(res, 404, { error: 'Not found', path: url.pathname })
    return
  }

  // Check module enabled state (system routes use moduleId 'system' — always pass)
  if (entry.moduleId !== 'system' && !isEnabled(entry.moduleId)) {
    send(res, 503, { error: 'Module disabled', id: entry.moduleId })
    return
  }

  const body = method === 'POST' ? await readBody(req) : {}
  const ctx: RouteContext = {
    params: {},
    query: parseQuery(url.search),
    body,
  }

  try {
    const result = await entry.handler(ctx)
    send(res, 200, result)
  } catch (err) {
    const statusCode = (err as { statusCode?: number }).statusCode ?? 500
    const message = err instanceof Error ? err.message : 'Internal error'
    send(res, statusCode, { error: message })
  }
}

function registerCoreRoutes(): void {
  routes.set('GET /health', { handler: () => ({ status: 'ok', ts: Date.now() }), moduleId: 'system' })

  // Return manifests + enabled state for all registered capability modules
  routes.set('GET /api/modules', {
    handler: () => getAllModules().map((m) => ({ ...m.manifest, enabled: isEnabled(m.manifest.id) })),
    moduleId: 'system',
  })

  // Read-only marketplace metadata (registry search + local directory names).
  // It does not download a package tarball.
  // Browse filters (all optional, ANDed): ?q=<text>&tier=official|community|
  // third-party&installed=true|false — this is what the marketplace search box
  // and tier/installed toggles drive.
  routes.set('GET /api/modules/discover', {
    handler: async (ctx) => {
      const installed = new Set(discoverInstalledModules().map((m) => m.packageName))
      const all = await discoverModules({ installed })
      return filterModules(all, {
        query: ctx.query.q,
        trustTier: parseTrustTier(ctx.query.tier),
        installed: parseInstalledFilter(ctx.query.installed),
      })
    },
    moduleId: 'system',
  })

  routes.set('GET /api/llm/usage', { handler: () => gateway.getUsage(), moduleId: 'system' })

  // Model listing is the Rust daemon's job. This reference server returns none.
  routes.set('GET /api/llm/models', {
    handler: () => gateway.listModels(),
    moduleId: 'system',
  })

  routes.set('POST /api/llm/chat', {
    handler: async (ctx) => {
      const req = ctx.body as LLMRequest
      if (!req.messages || !Array.isArray(req.messages)) {
        throw Object.assign(new Error('messages array required'), { statusCode: 400 })
      }
      const message = await gateway.chat(req, 'direct')
      return { message }
    },
    moduleId: 'system',
  })
}

/** Boot built-ins and listen. `port` 0 picks a free port (unit tests). */
export function startReferenceServer(port: number = PORT): http.Server {
  loadState()
  loadCommunityModules()
  registerCoreRoutes()
  registerAll((moduleId) => buildRouter(moduleId), { llm: gateway })

  // M4: unhandled rejection safety net — always send 500 instead of hanging connection
  const server = http.createServer((req, res) => {
    handleRequest(req, res).catch(() => {
      if (!res.headersSent) send(res, 500, { error: 'Internal error' })
    })
  })

  eventsHub.attach(server)

  server.listen(port, HOST, () => {
    const bound = server.address()
    const readyPort = typeof bound === 'object' && bound !== null ? bound.port : port
    // SPEC-002 §4 ready line — mock daemon: empty token. There is no bearer
    // that would authorize community-package execution.
    // eslint-disable-next-line @typescript-eslint/no-require-imports, @typescript-eslint/no-var-requires
    const version = (require('../package.json') as { version: string }).version
    console.log(JSON.stringify({ type: 'ready', port: readyPort, token: '', version }))
    console.log(`[backend] listening on http://${HOST}:${readyPort}`)
  })

  server.on('error', (err) => {
    console.error('[backend] server error', err)
    process.exit(1)
  })

  // H2: stop all service containers before exiting so no orphan VMs remain.
  // SIGINT covers Ctrl+C in dev; SIGTERM covers production process managers.
  const shutdown = () => server.close(() => void stopAll().finally(() => process.exit(0)))
  process.on('SIGTERM', shutdown)
  process.on('SIGINT', shutdown)
  return server
}

function invokedAsDaemon(): boolean {
  const base = path.basename(process.argv[1] ?? '')
  return base === 'server.js' || base === 'server.ts'
}

if (invokedAsDaemon()) startReferenceServer()
