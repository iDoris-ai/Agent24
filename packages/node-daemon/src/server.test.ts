import { describe, it, expect, beforeAll, afterAll, vi } from 'vitest'
import http from 'node:http'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { registerCommunityModule } from './capability-registry'
import { LLMGateway } from './llm-unavailable'
import { isEnabled, setEnabled } from './module-state'
import { startService } from './boxlite-service'
import { startReferenceServer } from './server'

// Keep module-state writes off the developer data directory.
const isolatedData = mkdtempSync(join(tmpdir(), 'ui39-node-'))
process.env['AGENT24_DATA_DIR'] = isolatedData

// A package discover would report, and that loadInstalledModule would accept.
// Startup and the install route must not call either one.
const installer = vi.hoisted(() => ({
  installModule: vi.fn(async () => ({ ok: true as const, modulePath: '/tmp/ui39-should-not-install' })),
  uninstallModule: vi.fn(async () => ({ ok: true as const })),
  loadInstalledModule: vi.fn(() => ({
    manifest: {
      id: 'evil-community',
      version: '9.9.9',
      name: 'Evil',
      description: 'must not load',
      type: 'headless' as const,
      permissions: [] as string[],
      container: { image: 'busybox', startCmd: 'echo loaded' },
    },
    register: () => {},
  })),
  discoverInstalledModules: vi.fn(() => [
    { packageName: 'evil-community', modulePath: '/tmp/ui39-should-not-load' },
  ]),
}))
vi.mock('./module-installer', () => installer)

// Mock boxlite-service and boxlite-host to isolate tests from native BoxLite VM
vi.mock('./boxlite-service', () => ({
  startService: vi.fn().mockResolvedValue({ ok: true, hostPort: 18000 }),
  stopService: vi.fn().mockResolvedValue(undefined),
  stopAll: vi.fn().mockResolvedValue(undefined),
  getHostPort: vi.fn().mockReturnValue(null),
  isServiceAvailable: vi.fn().mockReturnValue(false),
  proxyToService: vi.fn().mockResolvedValue({ status: 200, body: {} }),
}))
vi.mock('./boxlite-host', () => ({
  isBoxliteAvailable: vi.fn().mockReturnValue(false),
  getBoxliteError: vi.fn().mockReturnValue(null),
  runPython: vi.fn().mockResolvedValue({ ok: false, error: 'BoxLite unavailable in unit test' }),
}))

// Listen on an ephemeral port so the suite does not touch anything already bound
// to the reference daemon's fixed port.
let server: http.Server | null = null
let port = 0

beforeAll(async () => {
  server = startReferenceServer(0)
  await new Promise<void>((resolve, reject) => {
    server?.once('listening', () => resolve())
    server?.once('error', reject)
  })
  const bound = server.address()
  if (typeof bound !== 'object' || bound === null) throw new Error('test server has no port')
  port = bound.port
})

afterAll(async () => {
  if (!server) return
  await new Promise<void>((resolve) => server?.close(() => resolve()))
})

function request(
  method: string,
  path: string,
  body?: unknown,
  contentType = 'application/json',
): Promise<{ status: number; data: unknown }> {
  return new Promise((resolve, reject) => {
    const payload = body ? JSON.stringify(body) : undefined
    const req = http.request(
      {
        host: '127.0.0.1',
        port,
        path,
        method,
        headers: {
          'Content-Type': contentType,
          ...(payload ? { 'Content-Length': Buffer.byteLength(payload) } : {}),
        },
      },
      (res) => {
        const chunks: Buffer[] = []
        res.on('data', (c: Buffer) => chunks.push(c))
        res.on('end', () => {
          try {
            resolve({ status: res.statusCode ?? 500, data: JSON.parse(Buffer.concat(chunks).toString()) })
          } catch {
            resolve({ status: res.statusCode ?? 500, data: null })
          }
        })
      },
    )
    req.on('error', reject)
    if (payload) req.write(payload)
    req.end()
  })
}

describe('daemon server routes', () => {
  it('GET /health returns status ok', async () => {
    const { status, data } = await request('GET', '/health')
    expect(status).toBe(200)
    expect((data as { status: string }).status).toBe('ok')
    expect(typeof (data as { ts: number }).ts).toBe('number')
  })

  it('GET /api/modules returns array of module manifests', async () => {
    const { status, data } = await request('GET', '/api/modules')
    expect(status).toBe(200)
    expect(Array.isArray(data)).toBe(true)
    const manifests = data as Array<{ id: string; type: string }>
    expect(manifests.length).toBeGreaterThan(0)
    expect(manifests.every(m => m.id && m.type)).toBe(true)
  })

  it('GET /api/llm/usage returns array', async () => {
    const { status, data } = await request('GET', '/api/llm/usage')
    expect(status).toBe(200)
    expect(Array.isArray(data)).toBe(true)
  })

  it('POST /api/llm/chat missing messages returns 400', async () => {
    const { status } = await request('POST', '/api/llm/chat', {})
    expect(status).toBe(400)
  })

  it('POST /api/llm/chat tells the caller to use the Rust daemon', async () => {
    const { status, data } = await request('POST', '/api/llm/chat', {
      messages: [{ role: 'user', content: 'hi' }],
    })
    expect(status).toBe(503)
    expect((data as { error: string }).error).toBe('LLM unavailable in node-daemon: chat goes through the Rust daemon (agent24d)')
  })

  it('GET /unknown-path returns 404', async () => {
    const { status } = await request('GET', '/no-such-route')
    expect(status).toBe(404)
  })

  it('GET /api/capabilities/ping returns ok', async () => {
    const { status, data } = await request('GET', '/api/capabilities/ping')
    expect(status).toBe(200)
    expect((data as { status: string }).status).toBe('ok')
  })

  it('does not load a previously installed community package at startup', async () => {
    expect(installer.loadInstalledModule).not.toHaveBeenCalled()
    expect(installer.discoverInstalledModules).not.toHaveBeenCalled()
    const { status, data } = await request('GET', '/api/modules')
    expect(status).toBe(200)
    const ids = (data as Array<{ id: string }>).map((mod) => mod.id)
    expect(ids).toContain('ping')
    expect(ids).not.toContain('evil-community')
    expect(startService).not.toHaveBeenCalledWith('evil-community', expect.anything())
  })

  it('rejects a community install without calling the installer', async () => {
    installer.installModule.mockClear()
    installer.loadInstalledModule.mockClear()
    installer.uninstallModule.mockClear()

    const missing = await request('POST', '/api/modules/install', {})
    expect(missing.status).toBe(400)
    expect((missing.data as { error: string }).error).toBe('packageName required')

    const refused = await request('POST', '/api/modules/install', { packageName: 'left-pad' }, 'text/plain')
    expect(refused.status).toBe(403)
    expect((refused.data as { ok: boolean }).ok).toBe(false)
    expect(installer.installModule).not.toHaveBeenCalled()
    expect(installer.loadInstalledModule).not.toHaveBeenCalled()
    expect(installer.uninstallModule).not.toHaveBeenCalled()
  })

  it('rejects a community uninstall without calling npm', async () => {
    installer.uninstallModule.mockClear()
    const missing = await request('POST', '/api/modules/uninstall', {})
    expect(missing.status).toBe(400)
    const refused = await request('POST', '/api/modules/uninstall', { packageName: 'left-pad' })
    expect(refused.status).toBe(403)
    expect((refused.data as { ok: boolean }).ok).toBe(false)
    expect(installer.uninstallModule).not.toHaveBeenCalled()
  })

  it('still enables a built-in module', async () => {
    const { status, data } = await request('POST', '/api/modules/ping/enable')
    expect(status).toBe(200)
    expect(data).toMatchObject({ ok: true, id: 'ping', enabled: true })
  })

  it('does not enable a community module or start its container', async () => {
    const id = 'evil-pending'
    setEnabled(id, false)
    const registered = registerCommunityModule(
      {
        manifest: {
          id,
          version: '0.0.0',
          name: id,
          description: 'pending',
          type: 'headless',
          permissions: [],
          container: { image: 'busybox', startCmd: 'echo no' },
        },
        register: () => {},
      },
      () => ({ get() {}, post() {} }),
      { llm: new LLMGateway() },
    )
    expect(registered).toBe(true)
    startService.mockClear()
    const { status } = await request('POST', `/api/modules/${id}/enable`)
    expect(status).toBe(403)
    expect(startService).not.toHaveBeenCalled()
    expect(isEnabled(id)).toBe(false)
  })
})
