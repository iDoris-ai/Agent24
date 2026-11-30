// The knowledge page's self-repair (self-repair.ts). Checked in order: is
// Knowledge on, is the local Lite up, does the service answer, does it serve
// the page. The renderer gets codes only: no address, key or server text.

import { KNOWLEDGE_VIEW_EMBED_PATH } from './knowledge-view'
import { runSelfRepair } from './self-repair'
import type { KnowledgeController } from './knowledge-settings'
import type { LiteKnowledge } from './knowledge-lite'
import type { KnowledgeRepairCause, KnowledgeRepairReport } from '../shared/ipc-types'

/** CONTRACT-UI-BRIDGE-v1 §9.2: the App reopens a closed page on its own at most once per binding in this window. */
export const REOPEN_WINDOW_MS = 10 * 60_000
const LITE_WAIT_MS = 60_000
const LITE_POLL_MS = 500
const REMOTE_RETRY_MS = 2_000
const PAGE_TIMEOUT_MS = 5_000

export interface KnowledgeRepairDeps {
  controller: () => Pick<KnowledgeController, 'status' | 'checkReachability' | 'viewBinding' | 'activeTarget'> | null
  lite: () => Pick<LiteKnowledge, 'status' | 'enable' | 'restart'> | null
  fetch: (url: string, init: RequestInit) => Promise<Response>
  now?: () => number
  sleep?: (ms: number) => Promise<void>
}

export class KnowledgeRepair {
  private running: Promise<KnowledgeRepairReport> | null = null
  private reopened: { binding: string; at: number } | null = null
  private readonly now: () => number
  private readonly sleep: (ms: number) => Promise<void>

  constructor(private readonly deps: KnowledgeRepairDeps) {
    this.now = deps.now ?? Date.now
    this.sleep = deps.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)))
  }

  /** `manual`: the user asked; the reopen limit is for the App's own attempts. One run at a time. */
  run(manual: boolean): Promise<KnowledgeRepairReport> {
    this.running ??= this.repair(manual).finally(() => { this.running = null })
    return this.running
  }

  private async repair(manual: boolean): Promise<KnowledgeRepairReport> {
    const local = this.local()
    const { cause, tried } = await runSelfRepair<KnowledgeRepairCause>({
      diagnose: () => this.diagnose(),
      fixes: {
        local_install_failed: () => this.startLite(),
        local_embedding: () => this.startLite(),
        local_start_failed: () => this.startLite(),
        local_downloading: () => this.waitLite(),
        local_starting: () => this.waitLite(),
        unreachable: () => (this.local() ? this.restartLite() : this.sleep(REMOTE_RETRY_MS)),
        // The Lite's key is made at launch: a new launch is a new key. A remote key is the user's.
        ...(local ? { unauthorized: () => this.restartLite() } : {}),
      },
    })
    // The source may have been switched on the way.
    if (cause !== null) return { cause, tried, local: this.local(), reopen: false }
    const binding = this.deps.controller()?.viewBinding() ?? null
    const last = this.reopened
    const reopen = binding !== null && (manual || last === null || last.binding !== binding || this.now() - last.at >= REOPEN_WINDOW_MS)
    if (reopen && !manual) this.reopened = { binding, at: this.now() }
    return { cause: null, tried, local: this.local(), reopen }
  }

  private local(): boolean {
    return this.deps.controller()?.status().source === 'local'
  }

  /** Asked again before every start: the user may have turned Knowledge off or switched the source meanwhile. */
  private wantsLite(): boolean {
    return this.local() && this.deps.controller()?.status().enabled === true
  }

  private async diagnose(): Promise<KnowledgeRepairCause | null> {
    const controller = this.deps.controller()
    const status = controller?.status()
    if (!controller || !status?.enabled) return 'off'
    const local = status.source === 'local'
    if (local) {
      const lite = this.deps.lite()?.status()
      switch (lite?.phase) {
        case undefined:
        case 'unavailable': return 'local_unavailable'
        case 'install_failed': return 'local_install_failed'
        case 'failed': return lite.reason === 'embedding_unavailable' ? 'local_embedding' : 'local_start_failed'
        case 'not_installed':
        case 'off': return 'local_start_failed'
        case 'downloading':
        case 'verifying': return 'local_downloading'
        case 'starting': return 'local_starting'
        case 'ready': break
      }
    }
    if (controller.viewBinding() === null) return local ? 'local_starting' : 'off'
    const reach = (await controller.checkReachability()).reachability?.state
    if (reach === 'unauthorized' || reach === 'not_found' || reach === 'unreachable') return reach
    return this.page()
  }

  /** The page and its session route, without a credential: 404 means this service has neither. */
  private async page(): Promise<KnowledgeRepairCause | null> {
    const endpoint = this.deps.controller()?.activeTarget()?.endpoint
    if (!endpoint) return this.local() ? 'local_starting' : 'off'
    const origin = new URL(endpoint).origin
    for (const path of [KNOWLEDGE_VIEW_EMBED_PATH, '/api/v1/agent24/knowledge/ui/session']) {
      try {
        const res = await this.deps.fetch(origin + path, { method: 'GET', redirect: 'error', signal: AbortSignal.timeout(PAGE_TIMEOUT_MS) })
        void res.body?.cancel().catch(() => {})
        if (res.status === 404) return 'page_missing'
        if (res.status >= 500) return 'page_failed'
      } catch {
        return 'unreachable'
      }
    }
    return null
  }

  private async startLite(): Promise<void> {
    if (!this.wantsLite()) return
    await this.deps.lite()?.enable()
    await this.waitLite()
  }

  private async restartLite(): Promise<void> {
    if (!this.wantsLite()) return
    await this.deps.lite()?.restart()
    await this.waitLite()
  }

  /** Until the Lite is neither downloading nor starting, bounded; what it is then is the next diagnosis's to say. */
  private async waitLite(): Promise<void> {
    const until = this.now() + LITE_WAIT_MS
    while (this.now() < until) {
      const phase = this.deps.lite()?.status().phase
      const settled = phase !== 'downloading' && phase !== 'verifying' && phase !== 'starting'
      if (settled && (phase !== 'ready' || this.deps.controller()?.viewBinding() != null)) return
      await this.sleep(LITE_POLL_MS)
    }
  }
}
