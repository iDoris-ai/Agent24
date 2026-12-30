// Loop 9 3c: the local knowledge base (WeKnora Lite) as the user turns it on
// in the Knowledge settings. Install (3a) when it is not there yet, then launch
// (3b); the binding follows the running Lite on its own (knowledge-settings.ts,
// `local`). Main-process only: the renderer sees `LiteKnowledgeStatus`, never a
// path, a port or a key.
//
// No upgrade, migration or backup (David 11-26): one pinned Lite, installed
// once. The Lite embeds through the kernel's generic, OpenAI-compatible
// embeddings forward (SW-4b, POST /api/v1/models/embeddings): the desktop asks
// the kernel for a token that may call only that forward and hands it to the
// Lite. The kernel's own token and the model gateway's key never reach the Lite.

import http from 'node:http'
import type { DaemonConnection } from './backend-manager'
import type { WeknoraLiteEmbedding } from './weknora-lite-sidecar'
import type { WeknoraLiteHostStatus } from './weknora-lite-host'
import type { WeknoraLiteStatus } from './weknora-lite-component'
import type { LiteKnowledgeStatus } from '../shared/ipc-types'

/** Thrown when the daemon cannot give the Lite an embedding. The message is a
 *  code, never a key. */
export class LiteEmbeddingUnavailable extends Error {}

/** Where the Lite asks for a token, and the OpenAI base it then calls (`/embeddings` under it). */
export const EMBEDDING_TOKEN_PATH = '/api/v1/models/embeddings/tokens'
export const EMBEDDING_BASE_PATH = '/api/v1/models'
const MAX_RESPONSE_BYTES = 16 * 1024

/** Asks the daemon for an embedding-only token. `connection` carries the
 *  desktop's host credential; the answer stays in main. A daemon that cannot
 *  embed now (gateway starting, stopped, or no embedding model bound) is
 *  `embedding_unavailable`. */
export function fetchLiteEmbedding(connection: DaemonConnection | null, timeoutMs = 15_000): Promise<WeknoraLiteEmbedding> {
  if (!connection) return Promise.reject(new LiteEmbeddingUnavailable('daemon_unavailable'))
  return new Promise((resolve, reject) => {
    const req = http.request({
      host: '127.0.0.1',
      port: connection.port,
      method: 'POST',
      path: EMBEDDING_TOKEN_PATH,
      headers: { ...connection.authHeaders, 'Content-Length': 0 },
      timeout: timeoutMs,
    }, (res) => {
      const chunks: Buffer[] = []
      let size = 0
      res.on('data', (chunk: Buffer) => {
        size += chunk.length
        if (size > MAX_RESPONSE_BYTES) req.destroy(new LiteEmbeddingUnavailable('invalid_response'))
        else chunks.push(chunk)
      })
      res.on('error', () => reject(new LiteEmbeddingUnavailable('daemon_unavailable')))
      res.on('end', () => {
        if (res.statusCode !== 201) {
          reject(new LiteEmbeddingUnavailable('embedding_unavailable'))
          return
        }
        try {
          const body = JSON.parse(Buffer.concat(chunks).toString('utf8')) as Record<string, unknown>
          const { token, model, dimension } = body
          if (typeof token !== 'string' || typeof model !== 'string' || typeof dimension !== 'number') {
            throw new Error('shape')
          }
          resolve({ baseUrl: `http://127.0.0.1:${connection.port}${EMBEDDING_BASE_PATH}`, apiKey: token, model, dimension })
        } catch {
          reject(new LiteEmbeddingUnavailable('invalid_response'))
        }
      })
    })
    req.on('error', (error) => reject(error instanceof LiteEmbeddingUnavailable ? error : new LiteEmbeddingUnavailable('daemon_unavailable')))
    req.on('timeout', () => req.destroy(new LiteEmbeddingUnavailable('daemon_unavailable')))
    req.end()
  })
}

export interface LiteKnowledgeDeps {
  installer: {
    status(): WeknoraLiteStatus
    install(): Promise<WeknoraLiteStatus>
    onProgress(listener: (status: WeknoraLiteStatus) => void): () => void
  }
  host: {
    status(): WeknoraLiteHostStatus
    start(): Promise<WeknoraLiteHostStatus>
    stop(): Promise<WeknoraLiteHostStatus>
    onStatus(listener: (status: WeknoraLiteHostStatus) => void): () => void
  }
  /** Why the last embedding request failed, if it did (set by the embedding source). */
  embeddingProblem?: () => string | null
}

/** The local knowledge base's lifecycle as the settings page sees it. */
export class LiteKnowledge {
  /** Between enable() and disable(): the Lite should be installed and running. */
  private wanted = false
  /** The run of install-then-start under way, so a second click joins it. */
  private running: Promise<void> | null = null
  /** Bumped by disable(): a run started before it has been stopped and is not joined. */
  private epoch = 0
  private runningEpoch = -1

  constructor(private readonly deps: LiteKnowledgeDeps) {}

  status(): LiteKnowledgeStatus {
    if (!this.wanted) return { phase: 'off' }
    const install = this.deps.installer.status()
    switch (install.state) {
      case 'unavailable':
        return { phase: 'unavailable' }
      case 'not-installed':
        return { phase: 'not_installed', total: install.total }
      case 'downloading':
        return { phase: 'downloading', received: install.received ?? 0, total: install.total }
      case 'verifying':
        return { phase: 'verifying' }
      case 'failed':
        return { phase: 'install_failed', failure: install.failure ?? 'other' }
      case 'installed':
        break
    }
    const host = this.deps.host.status()
    if (host.state === 'healthy' || host.state === 'ready' || host.state === 'degraded') return { phase: 'ready' }
    if (host.gaveUp || host.state === 'failed') {
      const problem = this.deps.embeddingProblem?.() ?? null
      return { phase: 'failed', reason: problem ? 'embedding_unavailable' : 'start_failed' }
    }
    return { phase: 'starting' }
  }

  /** L11-1: this build can have the Lite: it has a download source, or the Lite is already installed.
   * False exactly when the installer reports 'unavailable'. Does not depend on enable()/disable(). */
  offered(): boolean {
    return this.deps.installer.status().state !== 'unavailable'
  }

  /** Turn the local knowledge base on: install if needed, then launch. Also
   * the retry after an install failed or the Lite gave up. Never throws. */
  enable(): Promise<void> {
    this.wanted = true
    if (this.running && this.runningEpoch === this.epoch) return this.running
    // A run from before a disable() was told to stop: start again once it is over (Codex C2).
    const previous = this.running ?? Promise.resolve()
    const run = previous.then(() => this.installThenStart()).finally(() => {
      if (this.running === run) this.running = null
    })
    this.running = run
    this.runningEpoch = this.epoch
    return run
  }

  /** Back to the remote source: the Lite stops; what it installed and stored stays. */
  async disable(): Promise<void> {
    this.wanted = false
    this.epoch++
    await this.deps.host.stop()
  }

  /** Stop and launch again (self-repair): a new process, a new key. */
  async restart(): Promise<void> {
    const stopped = this.disable()
    const epoch = this.epoch
    await stopped
    // Turned off while it was stopping: that stands.
    if (this.epoch === epoch) await this.enable()
  }

  private async installThenStart(): Promise<void> {
    try {
      let install = this.deps.installer.status()
      if (install.state !== 'installed') install = await this.deps.installer.install()
      if (install.state !== 'installed' || !this.wanted) return
      await this.deps.host.start()
    } catch (error) {
      // install() and start() report through their status; this is only a guard.
      console.warn('[knowledge-lite] enable failed', error instanceof Error ? error.message : String(error))
    }
  }
}
