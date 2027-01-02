import http from 'node:http'
import fs from 'node:fs'
import path from 'node:path'
import type { AddressInfo } from 'node:net'
import { afterEach, describe, expect, it } from 'vitest'
import {
  ALLOWED_PROXY_ROUTES,
  CHAT_TIMEOUT_MS,
  MODEL_SWITCH_TIMEOUT_MS,
  PROXY_MAX_BODY_BYTES,
  PROXY_TIMEOUT_MS,
  findAllowedRoute,
  isAllowedProxyRoute,
  matchTemplate,
  proxyRequest,
  withKnowledgeBinding,
  admitProxyRequest,
} from './backend-proxy'
import { createModuleOperations, type ModuleOperations } from './module-operations'
import { osBody } from './__fixtures__/sin90-0.13.1-operations'

function operationsFrom(body: unknown, ok = true): ModuleOperations {
  return createModuleOperations(async () => ({ ok, status: ok ? 200 : 503, data: body }))
}

const SIN90_OPS = operationsFrom(osBody())

async function allowed(method: string, path: string, ops: ModuleOperations = SIN90_OPS): Promise<boolean> {
  return (await admitProxyRequest(method, path, ops)).ok
}

describe('A1 template matching ({param} = one safe segment)', () => {
  it('binds exactly one non-empty segment', () => {
    expect(matchTemplate('/api/v1/runs/{id}', '/api/v1/runs/r1')).toBe(true)
    expect(matchTemplate('/api/v1/runs/{id}', '/api/v1/runs/')).toBe(false)
    expect(matchTemplate('/api/v1/runs/{id}', '/api/v1/runs/a/b')).toBe(false)
    expect(matchTemplate('/api/v1/runs/{id}', '/api/v1/runs')).toBe(false)
  })
  it('refuses traversal and separator smuggling inside a param', () => {
    for (const bad of ['..', '.', '%2e%2e', '%2E', 'a%2Fb', 'a%5Cb', 'a%00b', '%zz']) {
      expect(matchTemplate('/api/v1/runs/{id}', `/api/v1/runs/${bad}`)).toBe(false)
    }
  })
  it('accepts percent-encoded ordinary values (renderer uses encodeURIComponent)', () => {
    expect(matchTemplate('/api/v1/os/{name}/commands/{command}', '/api/v1/os/my%20mod/commands/speak')).toBe(true)
  })
})

describe('A1 findAllowedRoute', () => {
  it('carries no per-component iDoris route anymore (SW-5)', () => {
    expect(ALLOWED_PROXY_ROUTES.some((route) => route.template.includes('idoris'))).toBe(false)
  })
  it('allows the generic component lifecycle (SW-5)', () => {
    expect(isAllowedProxyRoute('GET', '/api/v1/components')).toBe(true)
    for (const action of ['install', 'start', 'stop']) {
      expect(isAllowedProxyRoute('POST', `/api/v1/components/gw-1/${action}`), action).toBe(true)
      expect(isAllowedProxyRoute('GET', `/api/v1/components/gw-1/${action}`), action).toBe(false)
    }
    expect(isAllowedProxyRoute('POST', '/api/v1/components/a/b/start')).toBe(false)
    expect(isAllowedProxyRoute('POST', '/api/v1/components/%2e%2e/start')).toBe(false)
  })
  it('allows only GET and PUT for one run outcome', () => {
    const path = '/api/v1/runs/run_1/outcome'
    expect(isAllowedProxyRoute('GET', path)).toBe(true)
    expect(isAllowedProxyRoute('PUT', path)).toBe(true)
    for (const method of ['POST', 'PATCH', 'DELETE']) expect(isAllowedProxyRoute(method, path)).toBe(false)
    expect(isAllowedProxyRoute('PUT', '/api/v1/runs/run_1/other')).toBe(false)
    expect(isAllowedProxyRoute('GET', '/api/v1/runs/a/b/outcome')).toBe(false)
  })
  it('allows creating a confirmed rerun through the backend proxy', () => {
    expect(isAllowedProxyRoute('POST', '/api/v1/runs')).toBe(true)
  })
  it('ignores the query string and requires the exact method', () => {
    expect(isAllowedProxyRoute('GET', '/api/v1/approvals?status=pending')).toBe(true)
    expect(isAllowedProxyRoute('GET', '/api/v1/usage?module=agentear')).toBe(true)
    expect(isAllowedProxyRoute('POST', '/api/v1/approvals?status=pending')).toBe(false)
    expect(isAllowedProxyRoute('get', '/api/v1/models')).toBe(false)
  })
  it.each(['/api/v1/models/local', '/api/v1/models/recommendation?role=chat'])('allows reading model guidance at %s', route => {
    expect(isAllowedProxyRoute('GET', route)).toBe(true)
    expect(isAllowedProxyRoute('POST', route)).toBe(false)
    expect(isAllowedProxyRoute('PUT', route)).toBe(false)
  })
  it('lets the desktop save the default chat model', () => {
    expect(isAllowedProxyRoute('PUT', '/api/v1/models/default')).toBe(true)
    expect(isAllowedProxyRoute('POST', '/api/v1/models/default')).toBe(false)
    expect(isAllowedProxyRoute('GET', '/api/v1/models/default')).toBe(false)
  })
  it('rejects control characters anywhere in path or query (header/request-line smuggling)', () => {
    for (const bad of ['\n', '\r', '\0', '\t', '\u001f', '\u007f']) {
      expect(isAllowedProxyRoute('GET', `/api/v1/runs?x=1${bad}Host: evil`), JSON.stringify(bad)).toBe(false)
      expect(isAllowedProxyRoute('GET', `/api/v1/runs/a${bad}b`), JSON.stringify(bad)).toBe(false)
    }
    expect(isAllowedProxyRoute('GET', '/api/v1/runs?x=1&y=%0d%0a')).toBe(true)
  })
  it('rejects fragments and non-absolute paths', () => {
    expect(isAllowedProxyRoute('GET', '/api/v1/models#x')).toBe(false)
    expect(isAllowedProxyRoute('GET', 'api/v1/models')).toBe(false)
    expect(isAllowedProxyRoute('GET', '//api/v1/models')).toBe(false)
  })
  it('allows only GET for one module read directory', () => {
    const route = '/api/v1/modules/sin90/read-dir'
    expect(isAllowedProxyRoute('GET', route)).toBe(true)
    expect(isAllowedProxyRoute('PUT', route)).toBe(false)
    expect(isAllowedProxyRoute('DELETE', route)).toBe(false)
    expect(isAllowedProxyRoute('POST', route)).toBe(false)
    expect(isAllowedProxyRoute('PUT', '/api/v1/modules/a/b/read-dir')).toBe(false)
  })
  it('proxies kernel consent and lets the handler confirm the write', () => {
    expect(isAllowedProxyRoute('GET', '/api/v1/os/widget/kernel-consent')).toBe(true)
    expect(isAllowedProxyRoute('POST', '/api/v1/os/widget/kernel-consent')).toBe(true)
    expect(isAllowedProxyRoute('DELETE', '/api/v1/os/widget/kernel-consent')).toBe(true)
  })
  it('never contains an elevated route', () => {
    const forbidden: [string, string][] = [
      ['POST', '/api/v1/approvals/x'], ['POST', '/api/v1/module-approvals/x'], ['POST', '/api/v1/shutdown'],
      ['PUT', '/api/v1/tool-overrides/x'], ['DELETE', '/api/v1/tool-overrides/x'], ['DELETE', '/api/v1/standing-grants/x'],
      ['POST', '/api/v1/capabilities/creative'], ['POST', '/api/v1/capabilities/x/revoke'],
      ['POST', '/api/v1/attached'], ['PATCH', '/api/v1/attached/x'], ['DELETE', '/api/v1/attached/x'],
      ['PATCH', '/api/v1/os/x'], ['POST', '/api/v1/os/x/stop'],
      ['POST', '/api/v1/components/open-design/report'],
      ['PUT', '/api/v1/components/open-design/report'],
      ['GET', '/api/v1/components/open-design/report'],
    ]
    for (const [m, p] of forbidden) expect(isAllowedProxyRoute(m, p), `${m} ${p}`).toBe(false)
    for (const rt of ALLOWED_PROXY_ROUTES) {
      expect(rt.template).not.toMatch(/approvals\/\{|shutdown|tool-overrides|standing-grants|capabilities|\/os\/\{name\}\/stop$/)
    }
  })
  it('does not expose the retired communication lifecycle', () => {
    for (const path of ['install', 'daemon/start', 'daemon/stop']) {
      expect(isAllowedProxyRoute('POST', `/api/v1/comm/${path}`)).toBe(false)
    }
    expect(isAllowedProxyRoute('GET', '/api/v1/comm/daemon')).toBe(false)
  })
  it('allows the exact HY-2 setup methods through the proxy', () => {
    for (const [method, route] of [
      ['POST', 'identity'], ['POST', 'relay/probe'], ['GET', 'relay'],
    ]) expect(isAllowedProxyRoute(method, `/api/v1/comm/${route}`)).toBe(true)
    expect(isAllowedProxyRoute('DELETE', '/api/v1/comm/identity')).toBe(false)
  })
  it('keeps the Elevated comm writes (contact add, send, key export/restore, home import, unlock) off the proxy; history stays', () => {
    for (const route of ['contact', 'send', 'identity/export', 'identity/import', 'import', 'unlock']) {
      expect(isAllowedProxyRoute('POST', `/api/v1/comm/${route}`), route).toBe(false)
    }
    expect(isAllowedProxyRoute('PATCH', '/api/v1/comm/contact/bob')).toBe(false)
    expect(isAllowedProxyRoute('DELETE', '/api/v1/comm/contact/bob')).toBe(false)
    expect(isAllowedProxyRoute('PUT', '/api/v1/comm/relay')).toBe(false)
    expect(isAllowedProxyRoute('GET', '/api/v1/comm/history?limit=20')).toBe(true)
    expect(isAllowedProxyRoute('GET', '/api/v1/comm/history/conversation?with=bob')).toBe(true)
  })
  // SL-4. Mutation: add ('POST', '/api/v1/skills/{id}/activate') to ALLOWED_PROXY_ROUTES and this goes red.
  it('keeps skill activation and rollback off the proxy (main-process IPC only)', () => {
    expect(isAllowedProxyRoute('POST', '/api/v1/skills/demo/activate')).toBe(false)
    expect(isAllowedProxyRoute('POST', '/api/v1/skills/{id}/activate')).toBe(false)
    expect(findAllowedRoute('POST', '/api/v1/skills/demo/activate')).toBeNull()
    expect(ALLOWED_PROXY_ROUTES.some((route) => route.template.includes('/activate'))).toBe(false)
    expect(isAllowedProxyRoute('GET', '/api/v1/skills')).toBe(true)
    expect(isAllowedProxyRoute('GET', '/api/v1/skills/demo')).toBe(true)
    // Everyday install. The page posts markdown and evals; it still cannot scan or activate.
    expect(isAllowedProxyRoute('POST', '/api/v1/skills')).toBe(true)
    expect(isAllowedProxyRoute('POST', '/api/v1/skills/scans')).toBe(false)
  })
  it('lets the renderer read the component list and keeps the host report off the proxy', () => {
    expect(isAllowedProxyRoute('GET', '/api/v1/components')).toBe(true)
    expect(isAllowedProxyRoute('GET', '/api/v1/components?audience=host')).toBe(true)
    expect(isAllowedProxyRoute('POST', '/api/v1/components/open-design/report')).toBe(false)
    expect(isAllowedProxyRoute('POST', '/api/v1/components/{id}/report')).toBe(false)
    expect(ALLOWED_PROXY_ROUTES.some((route) => route.template.includes('/report'))).toBe(false)
  })
  it('forwards what Sin90 declares as read and keeps its other writes off the proxy', async () => {
    expect(await allowed('GET', '/api/v1/sin90/tasks/t1/priority')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/tasks/t1/completion-evidence')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/review/weekly/draft?week=2026-W48')).toBe(true)
    expect(await allowed('PUT', '/api/v1/sin90/tasks/t1/priority/override')).toBe(false)
    expect(await allowed('DELETE', '/api/v1/sin90/tasks/t1/priority/override')).toBe(false)
    expect(await allowed('PUT', '/api/v1/sin90/tasks/t1/completion-note')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/ai/priority/evaluate')).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/today')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/reminders')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/reminders')).toBe(false)
    expect(await allowed('PATCH', '/api/v1/sin90/reminders/r1')).toBe(false)
    expect(await allowed('DELETE', '/api/v1/sin90/reminders/r1')).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/briefings/progress')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/briefings/progress')).toBe(false)
    // The kernel's own briefing routes are no longer used by the page (R-19).
    expect(await allowed('GET', '/api/v1/briefings/progress')).toBe(false)
    // Generate and cancel need the human key, so they stay on the Sin90 write IPC.
    expect(await allowed('POST', '/api/v1/sin90/briefings/generate')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/briefings/cancel')).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/directions')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/tasks?direction_id=d1')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/areas')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/period-plans')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/progress?direction_id=d1')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/settings/review')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/weeks')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/weeks/w1/attention')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/schedule-blocks')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/routines')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/rhythms')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/proposals')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/reviews')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/data/status')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/templates')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/data/export')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/data/import')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/data/reset')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/data/restore-backup')).toBe(false)
    const sin90Writes = ALLOWED_PROXY_ROUTES.filter((route) => route.template.startsWith('/api/v1/sin90') && route.method !== 'GET')
    expect(sin90Writes.map((route) => `${route.method} ${route.template}`).sort()).toEqual([
      'POST /api/v1/sin90/player/library',
      'POST /api/v1/sin90/player/mode',
      'POST /api/v1/sin90/player/next',
      'POST /api/v1/sin90/player/pause',
      'POST /api/v1/sin90/player/play',
      'POST /api/v1/sin90/player/play-track',
    ])
    expect(await allowed('POST', '/api/v1/sin90/packs/install')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/proposals/p1/accept')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/ai/classify')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/weeks')).toBe(false)
    expect(await allowed('PATCH', '/api/v1/sin90/schedule-blocks/b1')).toBe(false)
    for (const [method, path] of [['POST','/api/v1/sin90/period-plans'],['PATCH','/api/v1/sin90/period-plans/p1'],['PATCH','/api/v1/sin90/areas/a1'],['PATCH','/api/v1/sin90/directions/d1'],['PUT','/api/v1/sin90/settings/review']]) expect(await allowed(method, path)).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/directions')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/tasks')).toBe(false)
    expect(await allowed('PATCH', '/api/v1/sin90/tasks/t1')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/capture')).toBe(false)
  })
  it('allows the eight Sin90 player routes and nothing beside them', async () => {
    expect(await allowed('GET', '/api/v1/sin90/player')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/library')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/play')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/pause')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/next')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/mode')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/player/tracks')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player/play-track')).toBe(true)
    expect(await allowed('POST', '/api/v1/sin90/player')).toBe(false)
    expect(await allowed('PUT', '/api/v1/sin90/player')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/player/tracks')).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/player/play-track')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/player/volume')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/player/play/extra')).toBe(false)
  })
  it('no longer lists Sin90 reads itself: they come from the declaration', () => {
    expect(ALLOWED_PROXY_ROUTES.some((route) => route.template.startsWith('/api/v1/sin90') && route.method === 'GET')).toBe(false)
    expect(ALLOWED_PROXY_ROUTES.filter((route) => route.template.startsWith('/api/v1/sin90')).every((route) => route.declared)).toBe(true)
    expect(isAllowedProxyRoute('GET', '/api/v1/sin90/today')).toBe(false)
  })
  it('forwards a declared read the old table did not list, and refuses confirm and undeclared paths', async () => {
    expect(await allowed('GET', '/api/v1/sin90/events')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/rhythms/r1')).toBe(true)
    expect(await allowed('GET', '/api/v1/sin90/nope')).toBe(false)
    expect(await allowed('POST', '/api/v1/sin90/data/export')).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/_a24/scheduler/fired')).toBe(false)
    const out = await admitProxyRequest('POST', '/api/v1/sin90/data/reset', SIN90_OPS)
    expect(out.ok ? null : out.response.status).toBe(403)
  })
  it('refuses module requests when the declaration is missing (fail closed)', async () => {
    for (const ops of [
      operationsFrom(null, false), // module list unavailable
      operationsFrom({ modules: [] }), // not installed
      operationsFrom(osBody({ state: 'disabled' })),
      operationsFrom(osBody({ state: 'refused' })),
      operationsFrom(osBody({ operations: null })), // open namespace: the desktop has no grounds
      operationsFrom(osBody({ operations: [{ name: 'x', method: 'GET', path: '/today', access: 'bogus' }] })),
    ]) {
      expect(await allowed('GET', '/api/v1/sin90/today', ops)).toBe(false)
      expect(await allowed('POST', '/api/v1/sin90/player/play', ops)).toBe(false)
      // Kernel routes in the table do not depend on the module list.
      expect(await allowed('GET', '/api/v1/health', ops)).toBe(true)
    }
  })
  it('player writes also need the module to declare them as write', async () => {
    const ops = operationsFrom(osBody({ operations: [{ name: 'player.play', method: 'POST', path: '/player/play', access: 'read' }] }))
    expect(await allowed('POST', '/api/v1/sin90/player/play', ops)).toBe(true)
    const confirm = operationsFrom(osBody({ operations: [{ name: 'player.play', method: 'POST', path: '/player/play', access: 'confirm', summary: 'x' }] }))
    expect(await allowed('POST', '/api/v1/sin90/player/play', confirm)).toBe(false)
    const none = operationsFrom(osBody({ operations: [] }))
    expect(await allowed('POST', '/api/v1/sin90/player/play', none)).toBe(false)
  })
  it('reads any module by its own declaration, not by name', async () => {
    const notes = operationsFrom({ modules: [{ name: 'notes', namespace: '/api/v1/notes', state: 'mounted', operations: [
      { name: 'notes.list', method: 'GET', path: '/notes', access: 'read' },
      { name: 'notes.create', method: 'POST', path: '/notes', access: 'write' },
    ] }] })
    expect(await allowed('GET', '/api/v1/notes/notes?x=1', notes)).toBe(true)
    expect(await allowed('POST', '/api/v1/notes/notes', notes)).toBe(false)
    expect(await allowed('GET', '/api/v1/sin90/today', notes)).toBe(false)
  })
  it('gives chat a longer deadline than the default', () => {
    expect(findAllowedRoute('POST', '/api/v1/chat')?.timeoutMs).toBe(CHAT_TIMEOUT_MS)
    expect(CHAT_TIMEOUT_MS).toBeGreaterThan(PROXY_TIMEOUT_MS)
    expect(findAllowedRoute('PUT', '/api/v1/models/default')?.timeoutMs).toBe(MODEL_SWITCH_TIMEOUT_MS)
    expect(MODEL_SWITCH_TIMEOUT_MS).toBeGreaterThan(300_000)
    expect(findAllowedRoute('GET', '/api/v1/runs')?.timeoutMs).toBeUndefined()
  })
})

// Positive control: every /api/v1 path the renderer sources mention must be
// reachable through the allowlist or a module's declaration (any method) -- or be one of the two paths
// that moved to a dedicated IPC. If someone adds a backendProxy call to a new
// route, this fails until the route is allowlisted on purpose.
describe('A1 renderer call sites are covered by the allowlist (positive control)', () => {
  const root = path.join(__dirname, '..', 'renderer')
  const files: string[] = []
  const walk = (dir: string): void => {
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, e.name)
      if (e.isDirectory()) walk(full)
      else if (/\.(ts|tsx)$/.test(e.name) && !/\.test\./.test(e.name)) files.push(full)
    }
  }
  walk(root)
  const dedicated = [/^\/api\/v1\/approvals\/\$?\{?id\}?$/, /^\/api\/v1\/os\/[^/]+$/]
  const found = new Map<string, string>()
  for (const f of files) {
    const src = fs.readFileSync(f, 'utf8')
    for (const m of src.matchAll(/[`'"](\/api\/v1\/[^`'"]*)[`'"]/g)) {
      // Template literals: a ${...} that is a whole segment -> a concrete safe
      // segment; one glued onto a word (a query suffix) is dropped. Then drop the query.
      const concrete = (m[1] as string)
        .replace(/(?<=\/)\$\{[^}]*\}(?=\/|$)/g, 'x')
        .replace(/\$\{[^}]*\}/g, '')
        .split('?')[0] as string
      found.set(concrete, path.relative(root, f))
    }
  }
  it('finds a sane number of call sites', () => {
    expect(found.size).toBeGreaterThan(15)
  })
  for (const [p, file] of found) {
    it(`${p} (${file})`, async () => {
      const methods = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE']
      // Module paths: as the module declares them (Sin90 0.13.1 here).
      const reachable = (await Promise.all(methods.map((m) => allowed(m, p)))).some(Boolean)
      const moved = p === '/api/v1/approvals/x' || p === '/api/v1/os/x'
      expect(reachable || moved).toBe(true)
      void dedicated
    })
  }
})

describe('open-design report route stays out of renderer and preload source', () => {
  function productionSources(dir: string): string[] {
    const out: string[] = []
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name)
      if (entry.isDirectory()) out.push(...productionSources(full))
      else if (/\.(ts|tsx)$/.test(entry.name) && !/\.(test|spec)\./.test(entry.name)) out.push(full)
    }
    return out
  }

  it('does not mention components/open-design/report or /report', () => {
    const files = [
      ...productionSources(path.join(__dirname, '../renderer')),
      path.join(__dirname, 'preload.ts'),
      path.join(__dirname, 'backup-password-preload.ts'),
    ]
    expect(files.length).toBeGreaterThan(10)
    const hits = files.filter((file) => {
      const text = fs.readFileSync(file, 'utf8')
      return text.includes('components/open-design/report') || text.includes('/report')
    })
    expect(hits).toEqual([])
  })
})

describe('A2 proxyRequest', () => {
  const servers: http.Server[] = []
  afterEach(async () => {
    await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => { s.closeAllConnections(); s.close(() => r()) })))
  })
  async function serve(handler: http.RequestListener): Promise<{ port: number; authHeaders: Record<string, string> }> {
    const s = http.createServer(handler)
    servers.push(s)
    await new Promise<void>((r) => s.listen(0, '127.0.0.1', r))
    return { port: (s.address() as AddressInfo).port, authHeaders: { Authorization: 'Bearer t' } }
  }

  it('defaults are 30 s and 8 MiB', () => {
    expect(PROXY_TIMEOUT_MS).toBe(30_000)
    expect(PROXY_MAX_BODY_BYTES).toBe(8 * 1024 * 1024)
  })

  it('sends the Sin90 actor key as its own header and not in the error body', async () => {
    const key = 'h'.repeat(48)
    let seen: string | undefined
    const ep = await serve((q, res) => {
      seen = q.headers['x-sin90-actor-key'] as string | undefined
      res.end('{"ok":true}')
    })
    const out = await proxyRequest(ep, { method: 'POST', path: '/api/v1/sin90/capture' }, { actorKey: key })
    expect(seen).toBe(key)
    expect(JSON.stringify(out)).not.toContain(key)
    const refused = await proxyRequest(ep, { method: 'POST', path: '/x' }, { actorKey: 'bad key' })
    expect(refused.ok).toBe(false)
    expect(JSON.stringify(refused)).not.toContain('bad key')
  })

  it('passes a normal JSON response through', async () => {
    const ep = await serve((_q, res) => res.end('{"a":1}'))
    const out = await proxyRequest(ep, { method: 'GET', path: '/x' })
    expect(out).toEqual({ ok: true, status: 200, data: { a: 1 } })
  })

  it('a hung daemon yields a timeout error in the unified shape', async () => {
    const ep = await serve(() => { /* never answers */ })
    const started = Date.now()
    const out = await proxyRequest(ep, { method: 'GET', path: '/x' }, { timeoutMs: 150 })
    expect(Date.now() - started).toBeLessThan(2000)
    expect(out.ok).toBe(false)
    expect(out.status).toBe(504)
    expect(out.data).toEqual({ error: { code: 'timeout', message: expect.any(String) } })
  })

  it('a daemon that drips bytes forever still hits the overall deadline', async () => {
    const ep = await serve((_q, res) => {
      res.writeHead(200)
      const t = setInterval(() => res.write(' '), 20)
      res.on('close', () => clearInterval(t))
    })
    const out = await proxyRequest(ep, { method: 'GET', path: '/x' }, { timeoutMs: 200 })
    expect((out.data as { error: { code: string } }).error.code).toBe('timeout')
  })

  it('an oversize body is cut off with payload_too_large (streamed, no content-length)', async () => {
    const ep = await serve((_q, res) => {
      res.writeHead(200)
      res.write(Buffer.alloc(600))
      res.write(Buffer.alloc(600))
      res.end(Buffer.alloc(600))
    })
    const out = await proxyRequest(ep, { method: 'GET', path: '/x' }, { maxBytes: 1024 })
    expect(out.ok).toBe(false)
    expect((out.data as { error: { code: string } }).error.code).toBe('payload_too_large')
  })

  it('an oversize body is refused up front when content-length says so', async () => {
    const ep = await serve((_q, res) => res.end(Buffer.alloc(5000, 0x20)))
    const out = await proxyRequest(ep, { method: 'GET', path: '/x' }, { maxBytes: 1024 })
    expect((out.data as { error: { code: string } }).error.code).toBe('payload_too_large')
  })

  it('a refused connection becomes proxy_failed in the same shape', async () => {
    const s = http.createServer()
    await new Promise<void>((r) => s.listen(0, '127.0.0.1', r))
    const port = (s.address() as AddressInfo).port
    await new Promise<void>((r) => s.close(() => r()))
    const out = await proxyRequest({ port, authHeaders: {} }, { method: 'GET', path: '/x' })
    expect(out.ok).toBe(false)
    expect((out.data as { error: { code: string; message: string } }).error.code).toBe('proxy_failed')
  })

  it('a synchronous http.request throw becomes proxy_failed, with no stray timer error', async () => {
    const ep = await serve((_q, res) => res.end('{}'))
    // A space in the path makes node throw ERR_UNESCAPED_CHARACTERS synchronously.
    const out = await proxyRequest(ep, { method: 'GET', path: '/bad path' }, { timeoutMs: 50 })
    expect(out.ok).toBe(false)
    expect((out.data as { error: { code: string } }).error.code).toBe('proxy_failed')
    // Outlive the (cleared) deadline: a leftover timer would throw here.
    await new Promise((r) => setTimeout(r, 120))
  })

  it('an invalid method also stays inside the unified error shape', async () => {
    const ep = await serve((_q, res) => res.end('{}'))
    const out = await proxyRequest(ep, { method: 'BAD METHOD' as never, path: '/x' }, { timeoutMs: 50 })
    expect((out.data as { error: { code: string } }).error.code).toBe('proxy_failed')
    await new Promise((r) => setTimeout(r, 120))
  })

  it('a body JSON cannot serialize (BigInt, cycle) resolves invalid_request instead of rejecting', async () => {
    const ep = await serve((_q, res) => res.end('{}'))
    const cyc: Record<string, unknown> = {}
    cyc['self'] = cyc
    for (const body of [{ x: 1n }, cyc]) {
      const out = await proxyRequest(ep, { method: 'POST', path: '/x', body })
      expect(out.ok).toBe(false)
      expect(out.status).toBe(400)
      expect((out.data as { error: { code: string } }).error.code).toBe('invalid_request')
    }
  })

  it('sends the bearer token and JSON body', async () => {
    let seen: { auth?: string; body: string } = { body: '' }
    const ep = await serve((req, res) => {
      const c: Buffer[] = []
      req.on('data', (d: Buffer) => c.push(d))
      req.on('end', () => { seen = { auth: req.headers.authorization, body: Buffer.concat(c).toString() }; res.end('{}') })
    })
    await proxyRequest(ep, { method: 'POST', path: '/x', body: { k: 1 } })
    expect(seen.auth).toBe('Bearer t')
    expect(JSON.parse(seen.body)).toEqual({ k: 1 })
  })

  it('forwards Idempotency-Key over HTTP without allowing renderer authentication headers', async () => {
    let key: string | string[] | undefined
    let authorization: string | undefined
    const ep = await serve((req, res) => { key = req.headers['idempotency-key']; authorization = req.headers.authorization; res.end('{}') })
    await proxyRequest(ep, { method: 'POST', path: '/api/v1/components/gw-1/install', body: {}, idempotencyKey: 'sw5-test-key' })
    expect(key).toBe('sw5-test-key')
    expect(authorization).toBe('Bearer t')
  })

  it.each(['', 'a\r\nAuthorization: injected', 'a'.repeat(129), 'with space', 123, null])('rejects invalid idempotency key %j before any socket is created', async idempotencyKey => {
    const request = { method: 'POST', path: '/api/v1/components/gw-1/start', idempotencyKey }
    // IPC input is untrusted even when the TypeScript caller lies about it.
    const result = await proxyRequest({ port: 1, authHeaders: {} }, request as never)
    expect(result).toMatchObject({ ok: false, status: 400, data: { error: { code: 'invalid_request' } } })
  })
})

describe('withKnowledgeBinding (decision 2026-10-30-main-chat-knowledge-path)', () => {
  const runs = findAllowedRoute('POST', '/api/v1/runs')!
  const chat = findAllowedRoute('POST', '/api/v1/chat')!

  it('drops the renderer’s binding from a run it creates and sets main’s', () => {
    const req = { method: 'POST' as const, path: '/api/v1/runs', body: { prompt: 'q', knowledge_binding_id: 'evil' } }
    expect(withKnowledgeBinding(runs, req, 'default')?.body).toEqual({ prompt: 'q', knowledge_binding_id: 'default' })
    expect(withKnowledgeBinding(runs, req, null)?.body).toEqual({ prompt: 'q' })
  })

  it('leaves every other route as it is', () => {
    const other = { method: 'POST' as const, path: '/api/v1/chat', body: { knowledge_binding_id: 'x' } }
    expect(withKnowledgeBinding(chat, other, 'default')).toBe(other)
  })

  it('refuses a run whose body is no JSON object, which could name a binding by position', () => {
    for (const body of [[false, null, null, 'q', null, 'normal', 'default'], 'q', null, undefined]) {
      expect(withKnowledgeBinding(runs, { method: 'POST' as const, path: '/api/v1/runs', body }, null)).toBeNull()
    }
  })

  it('keeps transcript imports, appends and deletion off the renderer proxy', () => {
    expect(isAllowedProxyRoute('POST', '/api/v1/sessions/import')).toBe(false)
    expect(isAllowedProxyRoute('POST', '/api/v1/sessions/chat_a/messages')).toBe(false)
    expect(isAllowedProxyRoute('DELETE', '/api/v1/sessions/chat_a')).toBe(false)
  })

  it('lets the renderer create a session for the main chat', () => {
    expect(findAllowedRoute('POST', '/api/v1/sessions')).toBeTruthy()
  })
})

describe('group chat proxy boundary', () => {
  it('allows group reads and refuses all Elevated writes', () => {
    const root = '/api/v1/comm/groupchat'
    for (const suffix of ['', '/g/members', '/g/invites', '/g/messages?limit=200', '/g/messages/l']) {
      expect(isAllowedProxyRoute('GET', root + suffix), suffix).toBe(true)
    }
    for (const suffix of ['', '/g/messages', '/g/messages/l/retry', '/invites/i/accept']) {
      expect(isAllowedProxyRoute('POST', root + suffix), suffix).toBe(false)
    }
  })
})
