import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import zlib from 'node:zlib'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ArkStatus } from '../../shared/ark-types'
import { ArkComponent, classifyArkUrl, type ArkChild } from './ark-component'
import { ArkDownloadError, type DownloadVerifiedOptions } from './ark-download'
import { ARK_PACKS, ARK_RUNTIMES } from './ark-manifest'

const roots: string[] = []
const servers: http.Server[] = []

afterEach(async () => {
  await Promise.all(servers.splice(0).map((server) => new Promise<void>((resolve) => server.close(() => resolve()))))
  for (const root of roots.splice(0)) fs.rmSync(root, { recursive: true, force: true })
})

function makeTar(dir: string, folder: string): string {
  const stage = path.join(dir, 'stage', folder)
  fs.mkdirSync(stage, { recursive: true })
  fs.writeFileSync(path.join(stage, 'kiwix-serve'), '#!/bin/sh\necho kiwix\n', { mode: 0o644 })
  const tarPath = path.join(dir, `${folder}.tar.gz`)
  execFileSync('tar', ['-czf', tarPath, '-C', path.join(dir, 'stage'), folder])
  return tarPath
}

function writeSized(file: string, bytes: number): void {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  const fd = fs.openSync(file, 'w')
  try { fs.ftruncateSync(fd, bytes) } finally { fs.closeSync(fd) }
}

/** ustar member with an arbitrary name, so the listing check can see `..` and absolute paths. */
function unsafeTarGz(name: string): Buffer {
  const header = Buffer.alloc(512, 0)
  header.write(name)
  header.write('0000644\0', 100)
  header.write('0000000\0', 108)
  header.write('0000000\0', 116)
  header.write('00000000000\0', 124)
  header.write('00000000000\0', 136)
  header[156] = 0x30
  header.write('ustar', 257)
  header.write('00', 263)
  for (let i = 148; i < 156; i++) header[i] = 0x20
  let sum = 0
  for (let i = 0; i < 512; i++) sum += header[i]
  header.write(sum.toString(8).padStart(6, '0'), 148)
  header[154] = 0
  header[155] = 0x20
  return zlib.gzipSync(Buffer.concat([header, Buffer.alloc(1024)]))
}

class FakeChild implements ArkChild {
  killed = false
  private exits: Array<(code: number | null, signal: NodeJS.Signals | null) => void> = []
  private errors: Array<(err: Error) => void> = []
  constructor(private server: http.Server | null) {}
  kill(): boolean {
    if (this.killed) return true
    this.killed = true
    this.server?.close()
    for (const cb of this.exits) cb(null, 'SIGTERM')
    return true
  }
  on(event: 'exit' | 'error', listener: ((code: number | null, signal: NodeJS.Signals | null) => void) | ((err: Error) => void)): void {
    if (event === 'exit') this.exits.push(listener as (code: number | null, signal: NodeJS.Signals | null) => void)
    else this.errors.push(listener as (err: Error) => void)
  }
}

interface HarnessOpts {
  arch?: 'arm64' | 'x64'
  /** When false, the spawned process never listens. */
  serve?: boolean
  readyTimeoutMs?: number
  /** First download throws; later ones write the file. */
  failOnce?: boolean
  /** Downloads wait until the returned release, or until abort. */
  hold?: boolean
  /** Runtime tarball bytes. Default is a real tiny archive. Pass a buffer to test rejection. */
  runtimeTar?: Buffer
}

function harness(opts: HarnessOpts = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ark-b-'))
  roots.push(root)
  const arch = opts.arch ?? 'arm64'
  const folder = arch === 'arm64' ? 'kiwix-tools_macos-arm64-4.0.0' : 'kiwix-tools_macos-x86_64-4.0.0'
  const tarPath = makeTar(root, folder)
  const runtimeTar = opts.runtimeTar ?? fs.readFileSync(tarPath)
  const calls: DownloadVerifiedOptions[] = []
  const spawned: Array<{ command: string; args: readonly string[]; child: FakeChild }> = []
  const openWindow = vi.fn()
  let fail = opts.failOnce === true

  const comp = new ArkComponent({
    root,
    arch,
    readyTimeoutMs: opts.readyTimeoutMs,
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
      if (req.url.includes('/kiwix-tools/')) fs.writeFileSync(req.dest, runtimeTar)
      else writeSized(req.dest, req.bytes)
      req.onProgress?.(req.bytes, req.bytes)
    },
    spawn: (command, args) => {
      const portArg = args.find((arg) => arg.startsWith('--port='))
      const port = Number(portArg?.slice('--port='.length))
      let server: http.Server | null = null
      if (opts.serve !== false) {
        server = http.createServer((_req, res) => { res.writeHead(200); res.end('ok') })
        servers.push(server)
        server.listen(port, '127.0.0.1')
      }
      const child = new FakeChild(server)
      spawned.push({ command, args, child })
      return child
    },
  })

  return {
    root,
    comp,
    calls,
    spawned,
    openWindow,
  }
}

async function settled(comp: ArkComponent): Promise<ArkStatus> {
  for (let i = 0; i < 100; i++) {
    const status = comp.status()
    if (status.state !== 'downloading') return status
    await new Promise((resolve) => setTimeout(resolve, 20))
  }
  throw new Error(`still downloading: ${JSON.stringify(comp.status().progress)}`)
}

const arm = ARK_RUNTIMES.find((entry) => entry.arch === 'arm64')!

describe('ArkComponent', () => {
  it('starts absent, then installDefault installs the runtime and only the default packs', async () => {
    const { root, comp, calls } = harness()
    expect(comp.status()).toMatchObject({ state: 'absent', runtimeInstalled: false, progress: null, error: null, serverUrl: null })
    expect(comp.status().packs.every((pack) => !pack.installed)).toBe(true)

    const seen: ArkStatus[] = []
    comp.onProgress((status) => seen.push(status))
    const started = comp.installDefault()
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
    expect(calls.map((call) => call.url)).toEqual([
      arm.url,
      ...ARK_PACKS.filter((pack) => pack.default).map((pack) => pack.url),
    ])
    expect(calls[0]).toMatchObject({ sha256: arm.sha256, bytes: arm.bytes })
    expect(seen.some((status) => status.progress?.item === 'water' && status.progress.index === 5 && status.progress.count === 6)).toBe(true)

    const marker = JSON.parse(fs.readFileSync(path.join(root, 'runtime', '.installed.json'), 'utf8')) as { sha256: string }
    expect(marker.sha256).toBe(arm.sha256)
    const binary = path.join(root, 'runtime', arm.serveBinary)
    expect(fs.statSync(binary).isFile()).toBe(true)
    expect(fs.statSync(binary).mode & 0o777).toBe(0o755)
    for (const pack of ARK_PACKS.filter((item) => item.default)) {
      expect(fs.statSync(path.join(root, 'library', pack.file)).size).toBe(pack.bytes)
    }

    const before = calls.length
    expect(comp.installDefault().state).toBe('ready')
    expect(calls.length).toBe(before)
  })

  it('installPack fetches the runtime once, then only that pack', async () => {
    const { root, comp, calls } = harness({ arch: 'x64' })
    const x64 = ARK_RUNTIMES.find((entry) => entry.arch === 'x64')!
    const started = comp.installPack('water')
    expect(started.progress).toMatchObject({ item: 'runtime', count: 2 })
    const done = await settled(comp)
    expect(done.state).toBe('ready')
    expect(done.packs.find((pack) => pack.id === 'water')?.installed).toBe(true)
    expect(done.packs.filter((pack) => pack.installed)).toHaveLength(1)
    expect(calls.map((call) => call.url)).toEqual([x64.url, ARK_PACKS.find((pack) => pack.id === 'water')!.url])
    const marker = JSON.parse(fs.readFileSync(path.join(root, 'runtime', '.installed.json'), 'utf8')) as { sha256: string }
    expect(marker.sha256).toBe(x64.sha256)
  })

  it('skips a default pack whose file is already the pinned size', async () => {
    const { root, comp, calls } = harness()
    const water = ARK_PACKS.find((pack) => pack.id === 'water')!
    writeSized(path.join(root, 'library', water.file), water.bytes)
    comp.installDefault()
    const done = await settled(comp)
    expect(done.packs.find((pack) => pack.id === 'water')?.installed).toBe(true)
    expect(calls.map((call) => call.url)).not.toContain(water.url)
    expect(calls).toHaveLength(5)
  })

  it('a second install while busy does not start another download', async () => {
    const { comp, calls } = harness({ hold: true })
    expect(comp.installDefault().state).toBe('downloading')
    await vi.waitFor(() => expect(calls.length).toBe(1))
    expect(comp.installPack('water').state).toBe('downloading')
    expect(comp.installDefault().state).toBe('downloading')
    expect(calls).toHaveLength(1)
    await comp.cancel()
  })

  it('cancel stops the task without an error and keeps the partial', async () => {
    const { root, comp } = harness({ hold: true })
    comp.installDefault()
    const cancelled = await comp.cancel()
    expect(cancelled.state).toBe('absent')
    expect(cancelled.error).toBeNull()
    const parts = fs.readdirSync(path.join(root, '.dl')).filter((name) => name.endsWith('.part'))
    expect(parts).toHaveLength(1)
    expect(fs.readFileSync(path.join(root, '.dl', parts[0]!), 'utf8')).toBe('partial')
  })

  it('a failed download is an error, and the next task clears it', async () => {
    const { comp } = harness({ failOnce: true })
    comp.installDefault()
    const failed = await settled(comp)
    expect(failed.state).toBe('error')
    expect(failed.error).toBe('HTTP 500')
    expect(failed.runtimeInstalled).toBe(false)
    comp.installDefault()
    const done = await settled(comp)
    expect(done.state).toBe('ready')
    expect(done.error).toBeNull()
  })

  it('rejects an unknown pack id without downloading', () => {
    const { comp, calls } = harness()
    const status = comp.installPack('nope')
    expect(status.state).toBe('error')
    expect(status.error).toBe('unknown ark pack: nope')
    expect(calls).toHaveLength(0)
  })

  it('rejects a runtime archive whose member is absolute', async () => {
    const { root, comp } = harness({ runtimeTar: unsafeTarGz('/etc/passwd') })
    comp.installPack('water')
    const status = await settled(comp)
    expect(status.state).toBe('error')
    expect(status.error).toMatch(/unsafe path/)
    expect(fs.existsSync(path.join(root, 'runtime'))).toBe(false)
  })

  it('treats a mismatched runtime marker as not installed', async () => {
    const { root, comp } = harness()
    comp.installPack('water')
    expect((await settled(comp)).runtimeInstalled).toBe(true)
    fs.writeFileSync(path.join(root, 'runtime', '.installed.json'), JSON.stringify({ sha256: 'nope' }))
    const status = comp.status()
    expect(status.runtimeInstalled).toBe(false)
    expect(status.state).toBe('absent')
  })

  it('open without a pack does not spawn the reader', async () => {
    const { comp, spawned } = harness()
    const status = await comp.open()
    expect(status.state).toBe('error')
    expect(status.error).toBe('Ark is not ready')
    expect(spawned).toHaveLength(0)
  })

  it('open starts the reader and restarts it only when the installed pack set changes', async () => {
    const { root, comp, spawned, openWindow } = harness()
    comp.installPack('water')
    await settled(comp)
    const water = ARK_PACKS.find((pack) => pack.id === 'water')!
    const medicine = ARK_PACKS.find((pack) => pack.id === 'medicine')!

    const first = await comp.open()
    expect(first.state).toBe('ready')
    expect(first.serverUrl).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/$/)
    expect(openWindow).toHaveBeenCalledWith(first.serverUrl)
    expect(spawned).toHaveLength(1)
    expect(spawned[0]!.command).toBe(path.join(root, 'runtime', arm.serveBinary))
    expect(spawned[0]!.args).toEqual([
      '--address=127.0.0.1',
      `--port=${new URL(first.serverUrl!).port}`,
      path.join(root, 'library', water.file),
    ])

    await comp.open()
    expect(spawned).toHaveLength(1)
    expect(openWindow).toHaveBeenCalledTimes(2)
    expect(spawned[0]!.child.killed).toBe(false)

    comp.installPack('medicine')
    await settled(comp)
    const second = await comp.open()
    expect(spawned).toHaveLength(2)
    expect(spawned[0]!.child.killed).toBe(true)
    expect(spawned[1]!.child.killed).toBe(false)
    expect(spawned[1]!.args.slice(2)).toEqual([
      path.join(root, 'library', medicine.file),
      path.join(root, 'library', water.file),
    ])
    expect(second.serverUrl).not.toBe(first.serverUrl)
    expect(openWindow).toHaveBeenLastCalledWith(second.serverUrl)
  })

  it('kills the reader when it never responds', async () => {
    const { comp, spawned } = harness({ serve: false, readyTimeoutMs: 400 })
    comp.installPack('water')
    await settled(comp)
    const status = await comp.open()
    expect(status.state).toBe('error')
    expect(status.serverUrl).toBeNull()
    expect(status.error).toMatch(/did not respond/)
    expect(spawned[0]!.child.killed).toBe(true)
  })

  it('retry after a failed open clears the error when nothing is left to download', async () => {
    const { comp } = harness({ serve: false, readyTimeoutMs: 300 })
    comp.installDefault()
    await settled(comp)
    expect((await comp.open()).state).toBe('error')
    expect(comp.installDefault().state).toBe('ready')
  })

  it('shutdown aborts a download and kills the reader it spawned', async () => {
    const { comp } = harness({ hold: true })
    comp.installDefault()
    comp.shutdown()
    const stopped = await settled(comp)
    expect(stopped.state).not.toBe('error')
    expect(stopped.state).not.toBe('downloading')

    const again = harness()
    again.comp.installPack('water')
    await settled(again.comp)
    await again.comp.open()
    again.comp.shutdown()
    expect(again.spawned[0]!.child.killed).toBe(true)
    expect(again.comp.status().serverUrl).toBeNull()
    expect(again.comp.status().state).toBe('ready')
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
