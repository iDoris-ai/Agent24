// Loop 9 3c: install-then-launch of the local Lite, and the embedding the daemon hands it.
import { describe, expect, it } from 'vitest'
import { LiteKnowledge, fetchLiteEmbedding } from './knowledge-lite'
import type { WeknoraLiteStatus } from './weknora-lite-component'
import type { WeknoraLiteHostStatus } from './weknora-lite-host'

class FakeInstaller {
  current: WeknoraLiteStatus = { state: 'not-installed', total: 100 }
  installs = 0
  next: WeknoraLiteStatus[] = []
  gate: Promise<void> | null = null
  status() { return { ...this.current } }
  onProgress() { return () => {} }
  async install() {
    this.installs++
    this.current = { state: 'downloading', received: 40, total: 100 }
    if (this.gate) await this.gate
    this.current = this.next.shift() ?? { state: 'installed', dir: '/x' }
    return this.status()
  }
}

class FakeHost {
  current: WeknoraLiteHostStatus = { state: 'stopped', gaveUp: false }
  starts = 0
  stops = 0
  status() { return this.current }
  onStatus() { return () => {} }
  async start() { this.starts++; this.current = { state: 'healthy', gaveUp: false }; return this.current }
  async stop() { this.stops++; this.current = { state: 'stopped', gaveUp: false }; return this.current }
}

describe('LiteKnowledge', () => {
  it('is off until enabled; then installs, launches and reads ready', async () => {
    const installer = new FakeInstaller()
    const host = new FakeHost()
    const lite = new LiteKnowledge({ installer, host })
    expect(lite.status()).toEqual({ phase: 'off' })
    await lite.enable()
    expect([installer.installs, host.starts]).toEqual([1, 1])
    expect(lite.status()).toEqual({ phase: 'ready' })
    // Installed already: a second enable only launches.
    await lite.enable()
    expect([installer.installs, host.starts]).toEqual([1, 2])
  })

  it('shows download progress, and a failed download until retried', async () => {
    const installer = new FakeInstaller()
    const host = new FakeHost()
    const lite = new LiteKnowledge({ installer, host })
    let open = () => {}
    installer.gate = new Promise((resolve) => { open = resolve })
    installer.next = [{ state: 'failed', failure: 'network' }]
    const run = lite.enable()
    await new Promise((resolve) => setImmediate(resolve))
    expect(lite.status()).toEqual({ phase: 'downloading', received: 40, total: 100 })
    // A second click joins the same run.
    expect(lite.enable()).toBe(run)
    open()
    await run
    expect(lite.status()).toEqual({ phase: 'install_failed', failure: 'network' })
    expect(host.starts).toBe(0)
    installer.gate = null
    await lite.enable()
    expect(lite.status()).toEqual({ phase: 'ready' })
    expect(installer.installs).toBe(2)
  })

  it('switching away while it installs does not launch, and stops a running Lite', async () => {
    const installer = new FakeInstaller()
    const host = new FakeHost()
    const lite = new LiteKnowledge({ installer, host })
    let open = () => {}
    installer.gate = new Promise((resolve) => { open = resolve })
    const run = lite.enable()
    await lite.disable()
    open()
    await run
    expect(host.starts).toBe(0)
    expect(lite.status()).toEqual({ phase: 'off' })
    await lite.enable()
    await lite.disable()
    expect(host.stops).toBe(2)
  })

  it('Codex C2: switched away and back while it was starting, it starts again instead of joining the stopped start', async () => {
    const installer = new FakeInstaller()
    installer.current = { state: 'installed', dir: '/x' }
    const host = new FakeHost()
    let open = () => {}
    const gate = new Promise<void>((resolve) => { open = resolve })
    host.start = async () => { host.starts++; await gate; if (host.stops === 0) host.current = { state: 'healthy', gaveUp: false }; return host.current }
    const lite = new LiteKnowledge({ installer, host })
    const first = lite.enable()
    await new Promise((resolve) => setImmediate(resolve))
    expect(host.starts).toBe(1)
    await lite.disable()
    const second = lite.enable()
    expect(second).not.toBe(first)
    open()
    await second
    expect(host.starts).toBe(2)
  })

  it('restart stops and launches again; turned off while it is stopping, it stays off', async () => {
    const installer = new FakeInstaller()
    installer.current = { state: 'installed', dir: '/x' }
    const host = new FakeHost()
    const lite = new LiteKnowledge({ installer, host })
    await lite.enable()
    await lite.restart()
    expect(host.starts).toBe(2)
    const again = lite.restart()
    await lite.disable()
    await again
    expect(host.starts).toBe(2)
    expect(lite.status()).toEqual({ phase: 'off' })
  })

  it('says when it gave up, and whether the embedding (iDoris) was the reason', async () => {
    const installer = new FakeInstaller()
    installer.current = { state: 'installed', dir: '/x' }
    const host = new FakeHost()
    let problem: string | null = 'embedding_unavailable'
    const lite = new LiteKnowledge({ installer, host, embeddingProblem: () => problem })
    await lite.enable()
    host.current = { state: 'stopped', gaveUp: true }
    expect(lite.status()).toEqual({ phase: 'failed', reason: 'embedding_unavailable' })
    problem = null
    expect(lite.status()).toEqual({ phase: 'failed', reason: 'start_failed' })
    host.current = { state: 'starting', gaveUp: false }
    expect(lite.status()).toEqual({ phase: 'starting' })
  })
})

describe('fetchLiteEmbedding', () => {
  it('is explicitly unavailable until the kernel\'s generic embedding forward lands (SW-4b)', async () => {
    await expect(fetchLiteEmbedding()).rejects.toThrow('embedding_unavailable')
  })
})
