import { describe, expect, it, vi } from 'vitest'
import type { ArkStatus } from '../../shared/ark-types'
import type { BackendProxyRequest } from '../../shared/ipc-types'
import { ArkComponent, classifyArkUrl } from './ark-component'

const endpoint = { port: 1234, authHeaders: {} }
const ok = (data: unknown) => ({ ok: true, status: 200, data })
const collection = '/api/v1/components/ark/content'
const defaults = ['zh-medicine', 'post-disaster', 'medicine', 'water', 'survivors']

function harness(opts: { state?: string; hold?: boolean; failOnce?: boolean; active?: string } = {}) {
  const installed = new Set<string>()
  const calls: string[] = []
  const posts: string[] = []
  const openWindow = vi.fn()
  let fail = opts.failOnce
  let active = opts.active
  let state = opts.state ?? 'absent'
  let port = 52810
  let changed = false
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
      return ok({ components: [{ id: 'ark', form: 'resident', state, detail: { port } }] })
    }
    expect(req.method).toBe('POST')
    posts.push(req.path)
    switch (req.path) {
      case '/api/v1/components/ark/install': state = 'installed'; break
      case '/api/v1/components/ark/start': state = 'ready'; port++; changed = false; break
      case '/api/v1/components/ark/stop': state = 'stopped'; break
      default: throw new Error(req.path)
    }
    return ok({ id: 'ark', state, port })
  })
  const comp = new ArkComponent({
    connection: () => endpoint, elevation: () => null, send, openWindow,
  })
  return { installed, comp, calls, posts, openWindow, send, catalog }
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
    expect(posts).toEqual(['/api/v1/components/ark/start'])
  })

  it('accepts the redacted service catalog and obtains the port from a confirmed start', async () => {
    const { installed, send, openWindow, posts } = harness({ state: 'ready' })
    installed.add('water')
    const turn = vi.fn()
    const comp = new ArkComponent({
      connection: () => endpoint, elevation: () => turn, send, openWindow,
    })
    const redacted = ok({ components: [{ id: 'ark', state: 'ready' }] })
    send.mockResolvedValueOnce(redacted)
    expect((await comp.status()).state).toBe('ready')
    expect(posts).toEqual([])
    send.mockResolvedValueOnce(redacted)
    await comp.open()
    expect(posts).toEqual(['/api/v1/components/ark/stop', '/api/v1/components/ark/start'])
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52811/')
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

  it.each([0, 65536, 1.5, '80@example.org', undefined])('rejects an invalid reader port %s', async (port) => {
    const { installed, comp, openWindow, send } = harness()
    installed.add('water')
    send.mockResolvedValueOnce(ok({
      components: [{ id: 'ark', form: 'resident', state: 'ready', detail: { port } }],
    }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
  })

  it.each([['other', 'ready'], ['ark', 'starting']])('rejects a start reply for %s in state %s', async (id, state) => {
    const { installed, comp, openWindow, send, catalog } = harness()
    installed.add('water')
    send.mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'stopped' }] }))
      .mockResolvedValueOnce(ok(catalog()))
      .mockResolvedValueOnce(ok({ id, state, port: 52811 }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
  })

  it.each(['absent', 'installed'])('does not start with the runtime or library missing (%s)', async (state) => {
    const { installed, comp, posts, openWindow } = harness({ state })
    if (state === 'absent') installed.add('water')
    expect(await comp.open()).toMatchObject({ state: 'error', error: 'Ark is not ready' })
    expect(posts).toHaveLength(0)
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
    expect(posts).toEqual(['/api/v1/components/ark/stop', '/api/v1/components/ark/start'])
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
