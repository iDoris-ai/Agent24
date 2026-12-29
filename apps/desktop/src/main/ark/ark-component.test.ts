import { describe, expect, it, vi } from 'vitest'
import type { ArkStatus } from '../../shared/ark-types'
import type { BackendProxyRequest } from '../../shared/ipc-types'
import { ArkComponent, classifyArkUrl } from './ark-component'

const endpoint = { port: 1234, authHeaders: {} }
const ok = (data: unknown) => ({ ok: true, status: 200, data })
const collection = '/api/v1/components/ark/content'
const defaults = ['zh-medicine', 'post-disaster', 'medicine', 'water', 'survivors']

const ensurePath = '/api/v1/components/ark/ensure'

/** `install`: how the kernel's background install ends (default: installed at once, as a 200). */
function harness(opts: { state?: string; hold?: boolean; failOnce?: boolean; active?: string; slow?: number; install?: 'installed' | 'failed' | 'stuck' } = {}) {
  const installed = new Set<string>()
  const calls: string[] = []
  const posts: string[] = []
  /** 每次 ensure 的请求体与回答的状态。 */
  const ensures: Array<{ body: unknown; state: string }> = []
  let lease = 0
  let pending = 0
  const openWindow = vi.fn()
  let fail = opts.failOnce
  let active = opts.active
  let state = opts.state ?? 'absent'
  let port = 52810
  let changed = false
  let installPolls = 0
  const catalog = () => ({
    items: [...defaults, 'extra'].map(id => ({
      id, file: `${id}.zim`, default: defaults.includes(id), bytes: 123, installed: installed.has(id),
      name: { zh: `${id}-名`, en: `${id}-name`, th: `${id}-th` },
      summary: { zh: `${id}-说明`, en: `${id}-summary`, th: `${id}-th` },
      ...(id === 'water' ? { lang: 'en' } : {}),
    })),
    needs_restart: changed,
    download: active ? { item: active, received_bytes: 42, total_bytes: 123 } : undefined,
  })
  const send = vi.fn(async (_conn: typeof endpoint, req: BackendProxyRequest) => {
    if (req.path === collection && req.method === 'GET') return ok(catalog())
    if (req.path.startsWith(collection + '/')) {
      const [id, action] = req.path.slice(collection.length + 1).split('/')
      if (action === 'download' && req.method === 'POST') {
        calls.push(id)
        if (fail) {
          fail = false
          return ok({ ...catalog(), last_error: { item: id, message: 'HTTP 500' } })
        }
        if (opts.hold) active = id
        else { installed.add(id); changed = true }
      } else if (action === 'cancel' && req.method === 'POST') {
        expect(id).toBe(active)
        active = undefined
      } else if (req.method === 'DELETE') {
        installed.delete(id)
        changed = true
      } else throw new Error(req.path)
      return ok(catalog())
    }
    if (req.method === 'GET') {
      expect(req.path).toBe('/api/v1/components')
      // 后台安装：第一次查还在下载，第二次查已结束。
      let progress: Record<string, unknown> | undefined
      if (state === 'installing') {
        if (installPolls++ === 0 || opts.install === 'stuck') progress = { phase: 'downloading', received_bytes: 60, total_bytes: 120 }
        else state = opts.install ?? 'installed'
      }
      return ok({ components: [{
        id: 'ark', form: 'resident', state, detail: { port },
        ...(progress ? { progress } : {}),
        ...(state === 'failed' ? { reason: 'hash_mismatch' } : {}),
        ...(state === 'ready' ? { ui: { url: `http://127.0.0.1:${port}/` } } : {}),
      }] })
    }
    expect(req.method).toBe('POST')
    if (req.path === ensurePath) {
      // 内核的 ensure：不等就绪；没装就说没装；没在跑就去起，过 `slow` 次询问后就绪。
      const body = (req.body ?? {}) as { lease?: string; release?: boolean }
      let answer: Record<string, unknown>
      if (body.release) {
        answer = { id: 'ark', state: state === 'ready' ? 'ready' : 'not_running', started: false }
      } else if (state === 'absent') {
        answer = { id: 'ark', state: 'not_installed', started: false }
      } else {
        let started = false
        if (state === 'installed' || state === 'stopped' || state === 'stopping') {
          state = 'starting'; started = true; pending = opts.slow ?? 0; port++; changed = false
        } else if (state === 'starting' && pending-- <= 0) state = 'ready'
        answer = {
          id: 'ark', state, started, lease: body.lease ?? `lease-${++lease}`, lease_ttl_seconds: 150,
          ...(state === 'ready' ? { ui: { url: `http://127.0.0.1:${port}/` } } : {}),
        }
      }
      ensures.push({ body: req.body, state: answer.state as string })
      return ok(answer)
    }
    posts.push(req.path)
    switch (req.path) {
      case '/api/v1/components/ark/install':
        state = opts.install ? 'installing' : 'installed'
        return { ok: true, status: opts.install ? 202 : 200, data: { id: 'ark', state, ...(opts.install ? { progress: { phase: 'downloading' } } : {}) } }
      case '/api/v1/components/ark/stop': state = 'stopped'; break
      default: throw new Error(req.path)
    }
    return ok({ id: 'ark', state })
  })
  const comp = new ArkComponent({
    connection: () => endpoint, elevation: () => null, send, openWindow,
  })
  return { installed, comp, calls, posts, ensures, openWindow, send, catalog }
}

async function settled(comp: ArkComponent): Promise<ArkStatus> {
  for (let i = 0; i < 100; i++) {
    const status = await comp.status()
    if (status.state !== 'downloading') return status
    await new Promise((resolve) => setTimeout(resolve, 20))
  }
  throw new Error(`still downloading: ${JSON.stringify((await comp.status()).progress)}`)
}

describe('ArkComponent', () => {
  it.each(['download', 'cancel', 'remove'])('only removal can request elevation for %s', async action => {
    const { send, openWindow } = harness({ state: 'installed', active: action === 'cancel' ? 'water' : undefined })
    const turn = vi.fn().mockRejectedValue(new Error('denied'))
    const path = collection + '/water' + (action === 'remove' ? '' : '/' + action)
    const comp = new ArkComponent({
      connection: () => endpoint, elevation: () => turn, openWindow,
      send: async (conn, req) => req.path === path
        ? { ok: false, status: 403, data: { error: { code: 'presence_required', message: 'refused' } } }
        : send(conn, req),
    })
    if (action === 'remove') {
      await comp.removePack('water')
      expect(turn).toHaveBeenCalledOnce()
      return
    }
    if (action === 'cancel') {
      await comp.status()
      expect((await comp.cancel()).error).toBe('refused')
    } else {
      await comp.installPack('water')
      expect((await settled(comp)).error).toBe('refused')
    }
    expect(turn).not.toHaveBeenCalled()
  })

  it('maps the kernel content items to the pack view the page reads', async () => {
    const { comp, send } = harness({ state: 'installed' })
    const packs = (await comp.status()).packs
    expect(packs.find(pack => pack.id === 'water')).toEqual({
      id: 'water', lang: 'en', bytes: 123, default: true, installed: false,
      title: { zh: 'water-名', en: 'water-name', th: 'water-th' },
      summary: { zh: 'water-说明', en: 'water-summary', th: 'water-th' },
    })
    expect(packs.find(pack => pack.id === 'extra')?.lang).toBe('')
    expect(send.mock.calls.map(([, req]) => req.path)).toEqual(['/api/v1/components', collection])
  })

  it('U-6 opens a desktop library adopted by the kernel without reinstalling or downloading', async () => {
    const { installed, comp, calls, posts, openWindow } = harness({ state: 'installed' })
    installed.add('water')
    expect(await comp.status()).toMatchObject({ state: 'ready', runtimeInstalled: true })
    expect((await comp.installPack('water')).state).toBe('ready')
    await comp.open()
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52811/')
    expect(calls).toHaveLength(0)
    // 启动只经 ensure：不再调提权的 start，也不自己拼地址。
    expect(posts).toEqual([])
  })

  it('accepts the redacted service catalog and takes the reader address from its ui.url', async () => {
    const { installed, send, openWindow, posts } = harness({ state: 'ready' })
    installed.add('water')
    const turn = vi.fn()
    const comp = new ArkComponent({
      connection: () => endpoint, elevation: () => turn, send, openWindow,
    })
    // 服务模式的行：没有 form、没有 detail.port，只有内核给的 ui.url。
    const redacted = ok({ components: [{ id: 'ark', state: 'ready', ui: { url: 'http://127.0.0.1:52810/' } }] })
    send.mockResolvedValueOnce(redacted)
    expect(await comp.status()).toMatchObject({ state: 'ready', serverUrl: 'http://127.0.0.1:52810/' })
    send.mockResolvedValueOnce(redacted)
    await comp.open()
    expect(posts).toEqual([])
    expect(turn).not.toHaveBeenCalled()
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52810/')
    comp.shutdown()
  })

  it('page open asks the kernel to start the reader, shows starting, renews the lease and releases it on close', async () => {
    vi.useFakeTimers()
    try {
      const { installed, comp, ensures, posts } = harness({ state: 'installed', slow: 2 })
      installed.add('water')
      const seen: ArkStatus[] = []
      comp.onProgress((status) => seen.push(status))
      await comp.enter('page')
      await vi.waitFor(() => expect(seen.some((status) => status.starting)).toBe(true))
      await vi.advanceTimersByTimeAsync(2_000)
      expect(ensures.map((e) => e.state)).toEqual(['starting', 'starting', 'starting', 'ready'])
      expect(seen.at(-1)).toMatchObject({ starting: false, serverUrl: 'http://127.0.0.1:52811/', error: null })
      // 第一次不带租约，之后一直带着内核发的那一个。
      expect(ensures.map((e) => e.body)).toEqual([{}, { lease: 'lease-1' }, { lease: 'lease-1' }, { lease: 'lease-1' }])
      // 页面开着：每 60 秒续一次。
      await vi.advanceTimersByTimeAsync(125_000)
      expect(ensures.slice(4).map((e) => e.body)).toEqual([{ lease: 'lease-1' }, { lease: 'lease-1' }])
      // 页面关了：还租约，之后不再续。
      await comp.leave('page')
      expect(ensures.at(-1)?.body).toEqual({ lease: 'lease-1', release: true })
      const count = ensures.length
      await vi.advanceTimersByTimeAsync(300_000)
      expect(ensures).toHaveLength(count)
      // 全程没有提权的启动或停止。
      expect(posts).toEqual([])
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps the lease while the reader window is open after the page closes', async () => {
    const { installed, comp, ensures, openWindow } = harness({ state: 'installed' })
    installed.add('water')
    await comp.enter('page')
    await comp.open()
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52811/')
    await comp.leave('page')
    expect(ensures.some((e) => (e.body as { release?: boolean }).release)).toBe(false)
    await comp.readerClosed()
    expect(ensures.at(-1)?.body).toEqual({ lease: 'lease-1', release: true })
    comp.shutdown()
  })

  /** 一个 harness，外加一道闸：闸放下时 ensure 的回答悬着不回。 */
  function gated(state: string) {
    const h = harness({ state })
    h.installed.add('water')
    let open: (() => void) | null = null
    let hold = false
    const comp = new ArkComponent({
      connection: () => endpoint, elevation: () => null, openWindow: h.openWindow,
      send: async (conn, req) => {
        const reply = await h.send(conn, req)
        if (req.path === ensurePath && open === null && hold) await new Promise<void>((resolve) => { open = resolve })
        return reply
      },
    })
    return { ...h, comp, close: () => { hold = true }, release: () => { hold = false; open?.(); open = null } }
  }
  const released = (ensures: Array<{ body: unknown }>) => ensures.filter((e) => (e.body as { release?: boolean }).release)

  it('shutdown on quit releases the lease and stops renewing', async () => {
    vi.useFakeTimers()
    try {
      const { installed, comp, ensures } = harness({ state: 'ready' })
      installed.add('water')
      await comp.enter('page')
      await vi.waitFor(() => expect(ensures.length).toBeGreaterThan(0))
      await comp.shutdown()
      expect(ensures.at(-1)?.body).toEqual({ lease: 'lease-1', release: true })
      const count = ensures.length
      await vi.advanceTimersByTimeAsync(300_000)
      expect(ensures).toHaveLength(count)
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  it('an ensure still in flight at shutdown has its lease released when it returns; nothing is kept or renewed', async () => {
    vi.useFakeTimers()
    try {
      const { comp, ensures, close, release } = gated('installed')
      close()
      const entering = comp.enter('page').catch(() => undefined)
      await vi.waitFor(() => expect(ensures).toHaveLength(1))
      // The first ensure is out (the kernel already handed out lease-1) but has not answered yet.
      await comp.shutdown()
      expect(released(ensures)).toEqual([])
      release()
      await entering
      await vi.waitFor(() => expect(released(ensures).map((e) => e.body)).toEqual([{ lease: 'lease-1', release: true }]))
      const count = ensures.length
      await vi.advanceTimersByTimeAsync(300_000)
      expect(ensures).toHaveLength(count)
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  it('B1: a reader that joins while the page is leaving keeps the lease and keeps renewing it', async () => {
    vi.useFakeTimers()
    try {
      const { comp, ensures, openWindow, close, release } = gated('ready')
      close()
      await comp.enter('page')
      await vi.advanceTimersByTimeAsync(0)
      // ready 的回答还悬着：页面（最后一个持有者）离开，随后阅读器加入。
      const leaving = comp.leave('page')
      const opening = comp.open()
      await vi.advanceTimersByTimeAsync(0)
      release()
      await Promise.all([leaving, opening])
      expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52810/')
      expect(released(ensures)).toEqual([])
      // 下一次定时续期仍带原来那个租约。
      const before = ensures.length
      await vi.advanceTimersByTimeAsync(61_000)
      expect(ensures.slice(before).map((e) => e.body)).toEqual([{ lease: 'lease-1' }])
      comp.shutdown()
    } finally {
      vi.useRealTimers()
    }
  })

  it('M2: a window opened while the old one closes holds the lease after the page closes', async () => {
    const { comp, ensures, openWindow, close, release } = gated('ready')
    await comp.enter('page')
    await comp.open()
    expect(openWindow).toHaveBeenCalledTimes(1)
    // 再开一次，等就绪时旧窗口关掉了。
    close()
    const opening = comp.open()
    await vi.waitFor(() => expect(ensures.length).toBeGreaterThanOrEqual(3))
    await comp.readerClosed()
    release()
    await opening
    expect(openWindow).toHaveBeenCalledTimes(2)
    // 页面关了：新窗口还开着，租约不能还。
    await comp.leave('page')
    expect(released(ensures)).toEqual([])
    await comp.readerClosed()
    expect(released(ensures).map((e) => e.body)).toEqual([{ lease: 'lease-1', release: true }])
    comp.shutdown()
  })

  it('M3: a reader the kernel is stopping counts as installed, and ensure restarts it', async () => {
    const { installed, comp, ensures, openWindow, posts } = harness({ state: 'stopping' })
    installed.add('water')
    expect(await comp.status()).toMatchObject({ state: 'ready', runtimeInstalled: true })
    await comp.enter('page')
    await vi.waitFor(() => expect(ensures.map((e) => e.state)).toContain('starting'))
    expect(await comp.open()).toMatchObject({ error: null, serverUrl: 'http://127.0.0.1:52811/' })
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52811/')
    expect(posts).toEqual([])
    await comp.leave('page')
    comp.shutdown()
  })

  it('page open starts nothing when the runtime or the library is missing', async () => {
    for (const state of ['absent', 'installed']) {
      const { installed, comp, ensures } = harness({ state })
      if (state === 'absent') installed.add('water')
      expect((await comp.enter('page')).starting).toBe(false)
      await comp.leave('page')
      expect(ensures).toEqual([])
    }
  })

  it('follows a background runtime install until the kernel reports it installed', async () => {
    const { comp, calls, posts } = harness({ install: 'installed' })
    const seen: ArkStatus[] = []
    comp.onProgress((status) => seen.push(status))
    await comp.installDefault()
    const done = await settled(comp)
    expect(done).toMatchObject({ state: 'ready', runtimeInstalled: true, error: null })
    expect(posts).toEqual(['/api/v1/components/ark/install'])
    expect(calls).toEqual(defaults)
    expect(seen.some((status) => status.progress?.item === 'runtime' && status.progress.receivedBytes === 60 && status.progress.totalBytes === 120)).toBe(true)
  })

  it('stops following a background install whose progress stays the same for 10 minutes', async () => {
    vi.useFakeTimers()
    try {
      const { comp, calls } = harness({ install: 'stuck' })
      await comp.installDefault()
      await vi.advanceTimersByTimeAsync(9 * 60_000)
      expect((await comp.status()).state).toBe('downloading')
      await vi.advanceTimersByTimeAsync(2 * 60_000)
      const done = await comp.status()
      expect(done.state).toBe('error')
      expect(done.error).toContain('may still be running in the background')
      expect(calls).toEqual([])
    } finally {
      vi.useRealTimers()
    }
  })

  it('reports a failed background runtime install with the kernel reason and downloads no pack', async () => {
    const { comp, calls } = harness({ install: 'failed' })
    await comp.installDefault()
    const done = await settled(comp)
    expect(done).toMatchObject({ state: 'error', runtimeInstalled: false, error: 'Ark install failed: hash_mismatch' })
    expect(calls).toEqual([])
  })

  it('starts absent, then installDefault installs the runtime and only the default packs', async () => {
    const { comp, calls, posts } = harness()
    expect(await comp.status()).toMatchObject({ state: 'absent', runtimeInstalled: false, progress: null, error: null, serverUrl: null })
    expect((await comp.status()).packs.every((pack) => !pack.installed)).toBe(true)

    const seen: ArkStatus[] = []
    comp.onProgress((status) => seen.push(status))
    const started = await comp.installDefault()
    expect(started.state).toBe('downloading')
    expect(started.error).toBeNull()
    expect(started.progress).toMatchObject({ item: 'runtime', index: 1, count: 6 })

    const done = await settled(comp)
    expect(done.state).toBe('ready')
    expect(done.runtimeInstalled).toBe(true)
    expect(done.progress).toBeNull()
    expect(done.error).toBeNull()
    expect(done.packs.filter((pack) => pack.installed).map((pack) => pack.id)).toEqual(defaults)
    expect(calls).toEqual(defaults)
    expect(posts).toEqual(['/api/v1/components/ark/install'])
    expect(seen.some((status) => status.progress?.item === 'water' && status.progress.index === 5 && status.progress.count === 6)).toBe(true)

    const before = calls.length
    expect((await comp.installDefault()).state).toBe('ready')
    expect(calls.length).toBe(before)
  })

  it('installPack fetches the runtime once, then only that pack', async () => {
    const { comp, calls, posts } = harness()
    const started = await comp.installPack('water')
    expect(started.progress).toMatchObject({ item: 'runtime', count: 2 })
    const done = await settled(comp)
    expect(done.state).toBe('ready')
    expect(done.packs.filter((pack) => pack.installed).map((pack) => pack.id)).toEqual(['water'])
    expect(posts).toEqual(['/api/v1/components/ark/install'])
    expect(calls).toEqual(['water'])
  })

  it('skips a default pack whose file is already the pinned size', async () => {
    const { installed, comp, calls } = harness()
    installed.add('water')
    await comp.installDefault()
    const done = await settled(comp)
    expect(done.packs.find((pack) => pack.id === 'water')?.installed).toBe(true)
    expect(calls).not.toContain('water')
    expect(calls).toHaveLength(4)
  })

  it('does not adopt a partial ZIM', async () => {
    const { comp, calls } = harness({ state: 'installed' })
    expect((await comp.status()).state).toBe('absent')
    await comp.installPack('water')
    await settled(comp)
    expect(calls).toEqual(['water'])
  })

  it('shutdown during runtime installation skips queued packs', async () => {
    const { comp, calls } = harness()
    await comp.installDefault()
    comp.shutdown()
    await settled(comp)
    expect(calls).toHaveLength(0)
  })

  it('a second install while busy does not start another download', async () => {
    const { comp, calls } = harness({ hold: true })
    expect((await comp.installDefault()).state).toBe('downloading')
    await vi.waitFor(() => expect(calls.length).toBe(1))
    expect((await comp.installPack('water')).state).toBe('downloading')
    expect((await comp.installDefault()).state).toBe('downloading')
    expect(calls).toHaveLength(1)
    await comp.cancel()
  })

  it('cancel asks the daemon to stop and returns without an error', async () => {
    const { send, comp, calls } = harness({ hold: true, state: 'installed' })
    await comp.installDefault()
    await vi.waitFor(() => expect(calls).toHaveLength(1))
    const cancelled = await comp.cancel()
    expect(cancelled.state).toBe('absent')
    expect(cancelled.error).toBeNull()
    expect(send).toHaveBeenCalledWith(endpoint, { method: 'POST', path: collection + '/zh-medicine/cancel' }, expect.anything())
  })

  it('observes and cancels a transfer already running in the daemon', async () => {
    const { comp, calls } = harness({ active: 'water', state: 'installed' })
    expect((await comp.status()).progress).toMatchObject({ item: 'water', receivedBytes: 42, totalBytes: 123 })
    expect((await comp.cancel()).state).toBe('absent')
    expect(calls).toEqual([])
  })

  it('removes a pack through the daemon and uses the returned installed flags', async () => {
    const { comp, installed, send } = harness({ state: 'installed' })
    installed.add('water')
    expect((await comp.status()).state).toBe('ready')
    expect((await comp.removePack('water')).state).toBe('absent')
    expect(send).toHaveBeenCalledWith(endpoint, { method: 'DELETE', path: collection + '/water' }, expect.anything())
  })

  it('a failed download is an error, and the next task clears it', async () => {
    const { comp } = harness({ failOnce: true })
    await comp.installDefault()
    const failed = await settled(comp)
    expect(failed.state).toBe('error')
    expect(failed.error).toBe('HTTP 500')
    expect(failed.runtimeInstalled).toBe(true)
    await comp.installDefault()
    const done = await settled(comp)
    expect(done.state).toBe('ready')
    expect(done.error).toBeNull()
  })

  it('rejects an unknown pack id without downloading', async () => {
    const { comp, calls } = harness()
    expect(await comp.installPack('nope')).toMatchObject({ state: 'error', error: 'unknown ark pack: nope' })
    expect(calls).toHaveLength(0)
  })

  it('does not download packs after a refused install', async () => {
    const { comp, calls, send, catalog } = harness()
    send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'absent' }] }))
      .mockResolvedValueOnce(ok(catalog()))
      .mockResolvedValueOnce({ ok: false, status: 403, data: { error: { message: 'refused' } } })
    await comp.installDefault()
    expect(await settled(comp)).toMatchObject({ state: 'error', error: 'refused' })
    expect(calls).toHaveLength(0)
  })

  it('does not contact a daemon when disconnected', async () => {
    const comp = new ArkComponent({ connection: () => null, elevation: () => null, openWindow: vi.fn() })
    expect((await comp.installDefault()).state).toBe('error')
  })

  it.each([
    { components: [] },
    { components: [{ id: 'ark', form: 'sidecar', state: 'installed' }] },
    { components: [{ id: 'other', form: 'resident', state: 'installed' }] },
  ])('rejects a list without an Ark resident %#', async (list) => {
    const { comp, posts, send } = harness()
    send.mockResolvedValueOnce(ok(list))
    expect(await comp.installDefault()).toMatchObject({ state: 'error', error: 'Ark is unavailable' })
    expect(posts).toHaveLength(0)
  })

  it.each([
    'https://127.0.0.1:52811/', 'http://example.org:52811/', 'http://127.0.0.1/', 'http://user@127.0.0.1:52811/', 'file:///etc/passwd', 52811, undefined,
  ])('rejects a reader address that is not loopback http: %s', async (url) => {
    const { installed, comp, openWindow, send, catalog } = harness({ state: 'installed' })
    installed.add('water')
    send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'installed' }] }))
      .mockResolvedValueOnce(ok(catalog()))
      .mockResolvedValueOnce(ok({ id: 'ark', state: 'ready', started: false, lease: 'lease-9', ...(url === undefined ? {} : { ui: { url } }) }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
    comp.shutdown()
  })

  it('reports a reader that does not come up instead of retrying for ever', async () => {
    const { installed, comp, openWindow, send, catalog } = harness({ state: 'installed' })
    installed.add('water')
    const starting = ok({ id: 'ark', state: 'starting', started: true, lease: 'lease-9' })
    send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'installed' }] }))
      .mockResolvedValueOnce(ok(catalog()))
      .mockResolvedValueOnce(starting)
      .mockResolvedValueOnce(starting)
    expect(await comp.open()).toMatchObject({ state: 'error', error: 'Ark failed to start', starting: false })
    expect(openWindow).not.toHaveBeenCalled()
    comp.shutdown()
  })

  it('rejects an ensure reply for another component', async () => {
    const { installed, comp, openWindow, send, catalog } = harness({ state: 'installed' })
    installed.add('water')
    send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'installed' }] }))
      .mockResolvedValueOnce(ok(catalog()))
      .mockResolvedValueOnce(ok({ id: 'other', state: 'ready', started: false, ui: { url: 'http://127.0.0.1:52811/' } }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
    comp.shutdown()
  })

  it.each(['http://example.com:8080/', 'https://127.0.0.1:52811/', 'http://user@127.0.0.1:52811/', 'file:///etc/hosts'])(
    'refuses a reader address that is not loopback http (%s)', async (url) => {
      const { installed, comp, openWindow, send, catalog } = harness({ state: 'installed' })
      installed.add('water')
      send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'installed' }] }))
        .mockResolvedValueOnce(ok(catalog()))
        .mockResolvedValueOnce(ok({ id: 'ark', state: 'ready', started: false, lease: 'lease-9', ui: { url } }))
      expect(await comp.open()).toMatchObject({ state: 'error', error: 'Invalid Ark reader address' })
      expect(openWindow).not.toHaveBeenCalled()
      comp.shutdown()
    })

  it.each(['absent', 'installed'])('does not start with the runtime or library missing (%s)', async (state) => {
    const { installed, comp, posts, ensures, openWindow } = harness({ state })
    if (state === 'absent') installed.add('water')
    expect(await comp.open()).toMatchObject({ state: 'error', error: 'Ark is not ready' })
    expect(posts).toHaveLength(0)
    expect(ensures).toHaveLength(0)
    expect(openWindow).not.toHaveBeenCalled()
  })

  it('reuses the running reader, restarting through the kernel only after adding a pack', async () => {
    const { installed, comp, posts, openWindow } = harness({ state: 'ready' })
    installed.add('water')
    await comp.open()
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52810/')
    expect(posts).toHaveLength(0)
    await comp.installPack('medicine')
    await settled(comp)
    await comp.open()
    await comp.open()
    comp.shutdown()
    // 加了资料要重启：停走提权的 stop，再起只经 ensure。
    expect(posts).toEqual(['/api/v1/components/ark/stop'])
    expect(openWindow).toHaveBeenLastCalledWith('http://127.0.0.1:52811/')
    expect(openWindow).toHaveBeenCalledTimes(3)
  })

  it('shutdown aborts a pending pack download', async () => {
    const { comp, send } = harness({ hold: true, state: 'installed' })
    await comp.installDefault()
    comp.shutdown()
    expect((await settled(comp)).state).toBe('absent')
    expect(send).toHaveBeenCalledWith(endpoint, { method: 'POST', path: collection + '/zh-medicine/cancel' }, expect.anything())
  })
})

describe('classifyArkUrl', () => {
  const server = 'http://127.0.0.1:52811/'

  it('keeps the reader origin inside the window', () => {
    expect(classifyArkUrl(server, 'http://127.0.0.1:52811/viewer#x')).toBe('in-app')
  })

  it('hands other http(s) links to the system browser', () => {
    expect(classifyArkUrl(server, 'https://example.com/a')).toBe('external')
    expect(classifyArkUrl(server, 'http://127.0.0.1:9/')).toBe('external')
  })

  it('drops anything that is not http(s)', () => {
    expect(classifyArkUrl(server, 'file:///etc/passwd')).toBe('drop')
    expect(classifyArkUrl(server, 'javascript:alert(1)')).toBe('drop')
    expect(classifyArkUrl('not a url', server)).toBe('drop')
  })
})
