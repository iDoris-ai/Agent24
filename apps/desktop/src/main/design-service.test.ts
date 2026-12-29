import { describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../shared/ipc-types'
import type { DesignStatus } from '../shared/design-types'
import { DesignService } from './design-service'

const endpoint = { port: 1234, authHeaders: {} }
const ok = (data: unknown, status = 200) => ({ ok: true, status, data })
const ensurePath = '/api/v1/components/open-design/ensure'
const installPath = '/api/v1/components/open-design/install'
const FAST = { renewMs: 60_000, readyPollMs: 5, readyWaitMs: 2_000, installPollMs: 5 }

interface KernelOpts {
  /** Row state at the start. */
  state?: string
  reason?: string
  /** Progress rows the background install reports before it ends. */
  progress?: Array<Record<string, unknown>>
  /** How the install ends. */
  end?: 'installed' | 'failed' | 'stuck'
  endReason?: string
  /** Service-mode rows: no form, no reason. */
  redacted?: boolean
  /** Ensure answers starting this many times before ready. */
  slow?: number
}

/** A fake kernel for the generic component routes, for id `open-design`. */
function kernel(opts: KernelOpts = {}) {
  let state = opts.state ?? 'absent'
  let reason = opts.reason
  const progress = [...(opts.progress ?? [])]
  const posts: Array<{ path: string; body: unknown }> = []
  let lease = 0
  let pending = opts.slow ?? 0
  let current: Record<string, unknown> | undefined
  const send = vi.fn(async (_conn: typeof endpoint, req: BackendProxyRequest) => {
    if (req.method === 'GET') {
      expect(req.path).toBe('/api/v1/components')
      if (state === 'installing') {
        current = opts.end === 'stuck' ? { phase: 'downloading', received_bytes: 60, total_bytes: 120 } : progress.shift()
        if (!current) {
          state = opts.end ?? 'installed'
          reason = state === 'failed' ? opts.endReason : undefined
        }
      }
      const row: Record<string, unknown> = { id: 'open-design', version: 'v0.26.1', state, provides: [], isolation: { class: 'not_isolated' } }
      if (!opts.redacted) {
        row.form = 'resident'
        if (reason) row.reason = reason
      }
      if (state === 'installing' && current) row.progress = current
      return ok({ components: [row] })
    }
    posts.push({ path: req.path, body: req.body })
    if (req.path === installPath) {
      state = 'installing'
      return ok({ id: 'open-design', version: 'v0.26.1', state: 'installing', progress: { phase: 'downloading' } }, 202)
    }
    expect(req.path).toBe(ensurePath)
    const body = (req.body ?? {}) as { lease?: string; release?: boolean }
    if (body.release) return ok({ id: 'open-design', state: 'not_running', started: false })
    if (!['installed', 'stopped', 'starting', 'ready'].includes(state)) return ok({ id: 'open-design', state: 'not_installed', started: false })
    const held = body.lease ?? `l${++lease}`
    if (state === 'ready') return ok({ id: 'open-design', state: 'ready', started: false, lease: held, ui: { url: 'http://127.0.0.1:52811/' } })
    const started = state !== 'starting'
    state = 'starting'
    if (pending-- <= 0) state = 'ready'
    return ok({ id: 'open-design', state: 'starting', started, lease: held })
  })
  return { send, posts, setState: (s: string) => { state = s } }
}

function service(k: ReturnType<typeof kernel>, elevation = false, timing = FAST) {
  const svc = new DesignService({ connection: () => endpoint, elevation: () => (elevation ? (async () => { throw new Error('no') }) as never : null), send: k.send }, timing)
  const seen: DesignStatus[] = []
  svc.onStatus((s) => seen.push(s))
  return { svc, seen }
}

const settled = (svc: DesignService, state: DesignStatus['state']) => vi.waitFor(() => expect(svc.status().state).toBe(state), { timeout: 3_000 })

describe('DesignService', () => {
  it('not installed: enter shows the install entry and installs nothing', async () => {
    const k = kernel()
    const { svc } = service(k)
    expect(await svc.enter()).toMatchObject({ state: 'absent', url: null })
    expect(k.posts.map((p) => p.path)).toEqual([ensurePath])
  })

  it('install follows the row progress, then ensures and opens the kernel address', async () => {
    const k = kernel({ progress: [
      { phase: 'downloading', received_bytes: 100, total_bytes: 400 },
      { phase: 'downloading', received_bytes: 300, total_bytes: 400 },
      { phase: 'unpacking' },
      { phase: 'verifying' },
    ], slow: 1 })
    const { svc, seen } = service(k)
    await svc.enter()
    expect(svc.install()).toMatchObject({ state: 'installing', progress: null })
    await settled(svc, 'ready')
    expect(svc.status().url).toBe('http://127.0.0.1:52811/')
    const progress = seen.filter((s) => s.state === 'installing').map((s) => s.progress)
    expect(progress).toEqual([
      null,
      { phase: 'downloading', receivedBytes: 100, totalBytes: 400 },
      { phase: 'downloading', receivedBytes: 300, totalBytes: 400 },
      { phase: 'unpacking', receivedBytes: null, totalBytes: null },
      { phase: 'verifying', receivedBytes: null, totalBytes: null },
    ])
    expect(seen.map((s) => s.state)).toContain('starting')
    expect(k.posts.filter((p) => p.path === installPath)).toHaveLength(1)
  })

  it('a failed install carries the kernel fixed code, and can be retried', async () => {
    const k = kernel({ end: 'failed', endReason: 'hash_mismatch' })
    const { svc } = service(k)
    await svc.enter()
    svc.install()
    await settled(svc, 'failed')
    expect(svc.status()).toMatchObject({ state: 'failed', failure: 'hash_mismatch' })
    k.setState('absent')
    expect(svc.install().state).toBe('installing')
  })

  it('a failed install without a reason (service-mode redacted row) has failure null', async () => {
    const k = kernel({ end: 'failed', endReason: 'download_failed', redacted: true })
    const { svc } = service(k, true)
    await svc.enter()
    svc.install()
    await settled(svc, 'failed')
    expect(svc.status()).toMatchObject({ state: 'failed', failure: null })
  })

  it('installed: enter ensures until ready and gives the kernel address, never one it builds', async () => {
    const k = kernel({ state: 'installed', slow: 2 })
    const { svc } = service(k)
    await svc.enter()
    await settled(svc, 'ready')
    expect(svc.status().url).toBe('http://127.0.0.1:52811/')
    expect(k.posts.every((p) => p.path === ensurePath)).toBe(true)
  })

  it('leave releases the lease it holds', async () => {
    const k = kernel({ state: 'ready' })
    const { svc } = service(k)
    await svc.enter()
    expect(svc.status().state).toBe('ready')
    await svc.leave()
    expect(k.posts.at(-1)).toEqual({ path: ensurePath, body: { lease: 'l1', release: true } })
  })

  it('shutdown on quit releases the lease and stops renewing', async () => {
    vi.useFakeTimers()
    try {
      const k = kernel({ state: 'ready' })
      const { svc } = service(k)
      await svc.enter()
      await svc.shutdown()
      expect(k.posts.at(-1)).toEqual({ path: ensurePath, body: { lease: 'l1', release: true } })
      const sent = k.posts.length
      await vi.advanceTimersByTimeAsync(10 * 60_000)
      expect(k.posts).toHaveLength(sent)
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shutdown on quit gives up on a release the kernel never answers after 3 s', async () => {
    vi.useFakeTimers()
    try {
      const k = kernel({ state: 'ready' })
      const { svc } = service(k)
      await svc.enter()
      k.send.mockImplementation(() => new Promise(() => {}))
      let done = false
      void svc.shutdown().then(() => { done = true })
      await vi.advanceTimersByTimeAsync(2_900)
      expect(done).toBe(false)
      await vi.advanceTimersByTimeAsync(200)
      expect(done).toBe(true)
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  it('stops following an install whose progress stays the same for 10 minutes (it may still run in the background)', async () => {
    vi.useFakeTimers()
    try {
      const k = kernel({ end: 'stuck' })
      // A coarse poll keeps the fake-timer run short; the limit is on unchanged time, not on polls.
      const { svc } = service(k, false, { ...FAST, installPollMs: 30_000 })
      await svc.enter()
      svc.install()
      await vi.advanceTimersByTimeAsync(9 * 60_000)
      expect(svc.status().state).toBe('installing')
      await vi.advanceTimersByTimeAsync(2 * 60_000)
      expect(svc.status()).toMatchObject({ state: 'failed', failure: 'stalled' })
      // Retry joins the kernel's install again (the kernel answers 202 installing).
      expect(svc.install().state).toBe('installing')
    } finally {
      vi.useRealTimers()
    }
  })

  it('platform_unsupported: unsupported, and install does nothing', async () => {
    const k = kernel({ state: 'absent', reason: 'platform_unsupported' })
    const { svc } = service(k)
    expect((await svc.enter()).state).toBe('unsupported')
    expect(svc.install().state).toBe('unsupported')
    expect(k.posts.some((p) => p.path === installPath)).toBe(false)
  })

  it('an install already running elsewhere is followed, not started again', async () => {
    const k = kernel({ state: 'installing', progress: [{ phase: 'downloading', received_bytes: 5, total_bytes: 10 }] })
    const { svc } = service(k)
    expect((await svc.enter()).state).toBe('installing')
    await settled(svc, 'ready')
    expect(k.posts.some((p) => p.path === installPath)).toBe(false)
  })

  it('rejects an address that is not loopback http', async () => {
    const k = kernel({ state: 'ready' })
    const send = k.send.getMockImplementation()!
    k.send.mockImplementation(async (conn, req) => {
      const res = await send(conn, req)
      const data = res.data as { ui?: { url: string } }
      if (data.ui) data.ui.url = 'http://example.com:52811/'
      return res
    })
    const { svc } = service(k)
    expect(await svc.enter()).toMatchObject({ state: 'error', error: 'Invalid Open Design address', url: null })
  })
})
