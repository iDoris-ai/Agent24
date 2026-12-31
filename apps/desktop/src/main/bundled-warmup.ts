// Hot install of the bundled domain OS packages.
// Order is Sin90, then Documents, then Email and Forms only when the app
// carries that package and a provider is connected. Install still goes through
// `ensureBundledOsModules` (signature, integrity, user-uninstalled marker).
// After the daemon is ready, main asks it to adopt each name. The body is
// empty: the daemon only looks at `packages_root/<name>`.

import fs from 'node:fs'
import type { BackendProxyResponse } from '../shared/ipc-types'
import type { UpgradeDeps } from './resident-service'
import { joinLiteral } from './data-dir'
import {
  ensureBundledOsModules,
  mightNeedBundledInstall,
  modulesToReplaceWhileStopped,
  userUninstalled,
  type BundledModuleDeps,
  type BundledModuleOutcome,
  type BundledOsSpec,
} from './documents-module'

export const WARMUP_ORDER = ['sin90', 'documents', 'email', 'forms'] as const

export interface WarmupModule {
  spec: BundledOsSpec
  deps: BundledModuleDeps
  /** Email and Forms preheat only when this is true. Sin90 and Documents ignore it. */
  providerReady?: boolean
}

/** The same pending list is used during a launchd upgrade and a user-requested restart. */
export class ServiceModuleUpdates {
  /** null until warmup finishes. An empty list lets the service upgrade on its own. */
  pending: WarmupModule[] | null = null

  async replace(): Promise<boolean> {
    if (!this.pending?.length) return true
    const outcomes = await ensureBundledOsModules(this.pending)
    this.pending = modulesToReplaceWhileStopped(this.pending, outcomes)
    return this.pending.length === 0
  }

  upgradeDeps(deps: UpgradeDeps): UpgradeDeps {
    return this.pending?.length ? { ...deps, between: () => this.replace() } : deps
  }
}

export function bundledWarmupQueue(input: {
  sin90: WarmupModule
  documents: WarmupModule
  email?: WarmupModule | null
  forms?: WarmupModule | null
}): WarmupModule[] {
  const queue: WarmupModule[] = [input.sin90, input.documents]
  for (const extra of [input.email, input.forms]) {
    if (extra && extra.deps.bundleDir !== null && extra.providerReady === true) queue.push(extra)
  }
  return queue
}

/** Hold the daemon only when some queued package might still be installed or upgraded. */
export function shouldHoldDaemonFor(queue: readonly WarmupModule[], canInstallWhileRunning = false): boolean {
  return queue.some(({ spec, deps }) =>
    mightNeedBundledInstall(spec, deps) && (
      !canInstallWhileRunning || (deps.packagesRoot !== null && installedDirExists(deps.packagesRoot, spec.id))
    ),
  )
}

function installedDirExists(packagesRoot: string, id: string): boolean {
  try {
    fs.lstatSync(joinLiteral(packagesRoot, id))
    return true
  } catch {
    return false
  }
}

/** Only packages absent from the live catalogue need an elevated adopt request. */
export function missingFromDaemon(queue: readonly WarmupModule[], data: unknown): WarmupModule[] {
  if (typeof data !== 'object' || data === null || !('modules' in data) || !Array.isArray(data.modules)) return []
  const known = new Set(data.modules.flatMap((row: unknown) =>
    typeof row === 'object' && row !== null && 'name' in row && typeof row.name === 'string' ? [row.name] : [],
  ))
  return queue.filter(({ spec }) => !known.has(spec.id))
}

/**
 * Packages the catalogue does not list, plus one this launch installed with
 * `activation: retryable` even when the catalogue already shows it.
 * The follow-up is adopt, not bundled-install: the package is already on
 * disk, so this does not revoke consent again.
 */
export function modulesNeedingAdopt(
  queue: readonly Pick<WarmupModule, 'spec' | 'deps'>[],
  data: unknown,
  outcomes: readonly BundledModuleOutcome[],
): Pick<WarmupModule, 'spec' | 'deps'>[] {
  const missing = new Set(missingFromDaemon(queue, data).map((item) => item.spec.id))
  return queue.filter((item, index) => (
    outcomes[index] === 'installed_activation_retryable' || missing.has(item.spec.id)
  ))
}

export interface AdoptCall {
  method: 'POST'
  path: string
  body: Record<string, never>
}

/** POST body for one allowlisted package. Any other name is not a route this app calls. */
export function bundledInstallCall(name: string): AdoptCall | null {
  if (!(WARMUP_ORDER as readonly string[]).includes(name)) return null
  return { method: 'POST', path: `/api/v1/os/${name}/bundled-install`, body: {} }
}

export type AdoptSend = (req: AdoptCall) => Promise<Pick<BackendProxyResponse, 'status' | 'data'>>

export interface AdoptResult {
  name: string
  /** HTTP status, or null when this name was not sent. */
  status: number | null
  skipped: 'user_uninstalled' | 'not_installed' | null
}

/**
 * POST `/api/v1/os/{name}/adopt` with `{}` for each installed name the user
 * did not uninstall. A 404 means this daemon has no adopt route: log it and
 * leave the daemon running. This function does not stop launchd or the child.
 */
export async function adoptInstalledModules(
  queue: readonly Pick<WarmupModule, 'spec' | 'deps'>[],
  send: AdoptSend,
  log: (message: string) => void,
): Promise<AdoptResult[]> {
  const results: AdoptResult[] = []
  for (const item of queue) {
    const name = item.spec.id
    if (userUninstalled(item.deps.userDataDir, item.spec.markerFile)) {
      results.push({ name, status: null, skipped: 'user_uninstalled' })
      continue
    }
    if (item.deps.packagesRoot === null || !installedDirExists(item.deps.packagesRoot, name)) {
      results.push({ name, status: null, skipped: 'not_installed' })
      continue
    }
    const req: AdoptCall = { method: 'POST', path: `/api/v1/os/${name}/adopt`, body: {} }
    const res = await send(req)
    if (res.status === 404) {
      log(`[bundled-warmup] ${name}: this daemon has no adopt route; leaving it for a daemon that does`)
    } else if (res.status !== 200) {
      const code = (res.data as { error?: { code?: unknown } } | null)?.error?.code
      log(`[bundled-warmup] ${name}: adopt answered ${res.status}${typeof code === 'string' ? ` ${code}` : ''}`)
    }
    results.push({ name, status: res.status, skipped: null })
  }
  return results
}
