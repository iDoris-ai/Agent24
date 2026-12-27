import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ArkStatus } from '../../shared/ark-types'
import { proxyRequest } from '../backend-proxy'
import { ArkComponent, classifyArkUrl } from './ark-component'
import { ArkDownloadError, type DownloadVerifiedOptions } from './ark-download'
import { ARK_PACKS } from './ark-manifest'

vi.mock('../backend-proxy', () => ({ proxyRequest: vi.fn() }))

const roots: string[] = []

afterEach(() => {
  vi.resetAllMocks()
  for (const root of roots.splice(0)) fs.rmSync(root, { recursive: true, force: true })
})

function writeSized(file: string, bytes: number): void {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  const fd = fs.openSync(file, 'w')
  try { fs.ftruncateSync(fd, bytes) } finally { fs.closeSync(fd) }
}

const water = ARK_PACKS.find((p) => p.id === 'water')!
const endpoint = { port: 1234, authHeaders: {} }
const ok = (data: unknown) => ({ ok: true, status: 200, data })

function harness(opts: { state?: string; hold?: boolean; failOnce?: boolean } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ark-b-'))
  roots.push(root)
  const calls: DownloadVerifiedOptions[] = []
  const posts: string[] = []
  const openWindow = vi.fn()
  let fail = opts.failOnce
  let state = opts.state ?? 'absent'
  let port = 52810
  vi.mocked(proxyRequest).mockImplementation(async (connection, req) => {
    expect(connection).toBe(endpoint)
    if (req.method === 'GET') {
      expect(req.path).toBe('/api/v1/components')
      return ok({ components: [{ id: 'ark', form: 'resident', state, detail: { port } }] })
    }
    expect(req.method).toBe('POST')
    posts.push(req.path)
    switch (req.path) {
      case '/api/v1/components/ark/install': state = 'installed'; break
      case '/api/v1/components/ark/start': state = 'ready'; port++; break
      case '/api/v1/components/ark/stop': state = 'stopped'; break
      default: throw new Error(req.path)
    }
    return ok({ id: 'ark', state, port })
  })
  const comp = new ArkComponent({
    root,
    connection: () => endpoint,
    openWindow,
    download: async (req) => {
      calls.push(req)
      if (fail) {
        fail = false
        throw new ArkDownloadError('http', 'HTTP 500')
      }
      if (opts.hold) {
        await new Promise<void>((_resolve, reject) => {
          const abort = (): void => {
            fs.writeFileSync(`${req.dest}.part`, 'partial')
            reject(new ArkDownloadError('aborted', 'download aborted'))
          }
          if (req.signal?.aborted) { abort(); return }
          req.signal?.addEventListener('abort', abort, { once: true })
        })
      }
      if (req.signal?.aborted) throw new ArkDownloadError('aborted', 'download aborted')
      fs.mkdirSync(path.dirname(req.dest), { recursive: true })
      writeSized(req.dest, req.bytes)
      req.onProgress?.(req.bytes, req.bytes)
    },
  })
  return { root, comp, calls, posts, openWindow }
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
  it('U-6 opens a desktop library adopted by the kernel without reinstalling or downloading', async () => {
    const { root, comp, calls, posts, openWindow } = harness({ state: 'installed' })
    writeSized(path.join(root, 'library', water.file), water.bytes)
    expect(await comp.status()).toMatchObject({ state: 'ready', runtimeInstalled: true })
    expect((await comp.installPack('water')).state).toBe('ready')
    await comp.open()
    expect(openWindow).toHaveBeenCalledWith('http://127.0.0.1:52811/')
    expect(calls).toHaveLength(0)
    expect(posts).toEqual(['/api/v1/components/ark/start'])
  })

  it('starts absent, then installDefault installs the runtime and only the default packs', async () => {
    const { root, comp, calls, posts } = harness()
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
    const defaults = ARK_PACKS.filter((pack) => pack.default).map((pack) => pack.id)
    expect(done.packs.filter((pack) => pack.installed).map((pack) => pack.id)).toEqual(defaults)
    expect(calls.map((call) => call.url)).toEqual(ARK_PACKS.filter((pack) => pack.default).map((pack) => pack.url))
    expect(posts).toEqual(['/api/v1/components/ark/install'])
    expect(fs.existsSync(path.join(root, 'runtime'))).toBe(false)
    expect(seen.some((status) => status.progress?.item === 'water' && status.progress.index === 5 && status.progress.count === 6)).toBe(true)

    for (const pack of ARK_PACKS.filter((item) => item.default)) {
      expect(fs.statSync(path.join(root, 'library', pack.file)).size).toBe(pack.bytes)
    }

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
    expect(calls.map((call) => call.url)).toEqual([water.url])
  })

  it('skips a default pack whose file is already the pinned size', async () => {
    const { root, comp, calls } = harness()
    writeSized(path.join(root, 'library', water.file), water.bytes)
    await comp.installDefault()
    const done = await settled(comp)
    expect(done.packs.find((pack) => pack.id === 'water')?.installed).toBe(true)
    expect(calls.map((call) => call.url)).not.toContain(water.url)
    expect(calls).toHaveLength(4)
  })

  it('does not adopt a partial ZIM', async () => {
    const { root, comp, calls } = harness({ state: 'installed' })
    writeSized(path.join(root, 'library', water.file), 1)
    expect((await comp.status()).state).toBe('absent')
    await comp.installPack('water')
    await settled(comp)
    expect(calls.map((call) => call.url)).toEqual([water.url])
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

  it('cancel stops the task without an error and keeps the partial', async () => {
    const { root, comp, calls } = harness({ hold: true, state: 'installed' })
    await comp.installDefault()
    await vi.waitFor(() => expect(calls).toHaveLength(1))
    const cancelled = await comp.cancel()
    expect(cancelled.state).toBe('absent')
    expect(cancelled.error).toBeNull()
    const parts = fs.readdirSync(path.join(root, '.dl')).filter((name) => name.endsWith('.part'))
    expect(parts).toHaveLength(1)
    expect(fs.readFileSync(path.join(root, '.dl', parts[0]!), 'utf8')).toBe('partial')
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
    expect(proxyRequest).not.toHaveBeenCalled()
    expect(calls).toHaveLength(0)
  })

  it('does not download packs after a refused install', async () => {
    const { comp, calls } = harness()
    vi.mocked(proxyRequest).mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'absent' }] }))
      .mockResolvedValueOnce({ ok: false, status: 403, data: { error: { message: 'refused' } } })
    await comp.installDefault()
    expect(await settled(comp)).toMatchObject({ state: 'error', error: 'refused' })
    expect(calls).toHaveLength(0)
  })

  it('does not contact a daemon when disconnected', async () => {
    const comp = new ArkComponent({ root: '.', connection: () => null, openWindow: vi.fn() })
    expect((await comp.installDefault()).state).toBe('error')
    expect(proxyRequest).not.toHaveBeenCalled()
  })

  it.each([
    { components: [] },
    { components: [{ id: 'ark', form: 'sidecar', state: 'installed' }] },
    { components: [{ id: 'other', form: 'resident', state: 'installed' }] },
  ])('rejects a list without an Ark resident %#', async (list) => {
    const { comp, posts } = harness()
    vi.mocked(proxyRequest).mockResolvedValueOnce(ok(list))
    expect(await comp.installDefault()).toMatchObject({ state: 'error', error: 'Ark is unavailable' })
    expect(posts).toHaveLength(0)
  })

  it.each([0, 65536, 1.5, '80@example.org', undefined])('rejects an invalid reader port %s', async (port) => {
    const { root, comp, openWindow } = harness()
    writeSized(path.join(root, 'library', water.file), water.bytes)
    vi.mocked(proxyRequest).mockResolvedValueOnce(ok({
      components: [{ id: 'ark', form: 'resident', state: 'ready', detail: { port } }],
    }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
  })

  it.each([['other', 'ready'], ['ark', 'starting']])('rejects a start reply for %s in state %s', async (id, state) => {
    const { root, comp, openWindow } = harness()
    writeSized(path.join(root, 'library', water.file), water.bytes)
    vi.mocked(proxyRequest).mockResolvedValueOnce(ok({ components: [{ id: 'ark', form: 'resident', state: 'stopped' }] }))
      .mockResolvedValueOnce(ok({ id, state, port: 52811 }))
    expect((await comp.open()).state).toBe('error')
    expect(openWindow).not.toHaveBeenCalled()
  })

  it.each(['absent', 'installed'])('does not start with the runtime or library missing (%s)', async (state) => {
    const { root, comp, posts, openWindow } = harness({ state })
    if (state === 'absent') writeSized(path.join(root, 'library', water.file), water.bytes)
    expect(await comp.open()).toMatchObject({ state: 'error', error: 'Ark is not ready' })
    expect(posts).toHaveLength(0)
    expect(openWindow).not.toHaveBeenCalled()
  })

  it('reuses the running reader, restarting through the kernel only after adding a pack', async () => {
    const { root, comp, posts, openWindow } = harness({ state: 'ready' })
    writeSized(path.join(root, 'library', water.file), water.bytes)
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
    const { comp, calls } = harness({ hold: true, state: 'installed' })
    await comp.installDefault()
    comp.shutdown()
    expect((await settled(comp)).state).toBe('absent')
    expect(calls[0].signal?.aborted).toBe(true)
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
