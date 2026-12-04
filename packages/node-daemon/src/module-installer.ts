// Community packages on disk are listed for read-only discovery. This reference
// process does not download, install, uninstall, or load them (UI-39 / S-01 / S-03).

import fs from 'node:fs'
import { dataDir, joinLiteral } from '@agent24/data-dir'
import type { CapabilityModule } from './capabilities/base'

const REFUSED = 'Reference backend does not install, uninstall, or load external community packages'

/** `<data_dir>/modules`. Resolved on each call (ADR-037). */
export function modulesDir(): string {
  return joinLiteral(dataDir(), 'modules')
}

/** joinLiteral, but `/` inside a scoped package name stays a separator.
 * Does not fold `..` in the data dir (unlike path.join). */
function under(dir: string, ...parts: string[]): string {
  return joinLiteral(dir, ...parts.flatMap((part) => part.split('/').filter((segment) => segment !== '')))
}

export async function installModule(_packageName: string): Promise<{ ok: boolean; modulePath?: string; error?: string }> {
  return { ok: false, error: REFUSED }
}

export async function uninstallModule(_packageName: string): Promise<{ ok: boolean; error?: string }> {
  return { ok: false, error: REFUSED }
}

// External package entry points are not loaded. Built-in modules are imported
// statically by the registry; nothing here calls require().
export function loadInstalledModule(_modulePath: string): CapabilityModule | null {
  return null
}

// Scan <data_dir>/modules/node_modules for previously installed modules.
export function discoverInstalledModules(): { packageName: string; modulePath: string }[] {
  const dir = modulesDir()
  const nmDir = joinLiteral(dir, 'node_modules')
  if (!fs.existsSync(nmDir)) return []

  const result: { packageName: string; modulePath: string }[] = []

  try {
    const entries = fs.readdirSync(nmDir)
    for (const entry of entries) {
      if (entry.startsWith('.')) continue

      if (entry.startsWith('@')) {
        // Scoped packages: @scope/name
        const scopeDir = under(dir, 'node_modules', entry)
        const scoped = fs.readdirSync(scopeDir)
        for (const pkg of scoped) {
          result.push({
            packageName: `${entry}/${pkg}`,
            modulePath: under(dir, 'node_modules', entry, pkg),
          })
        }
      } else {
        result.push({ packageName: entry, modulePath: under(dir, 'node_modules', entry) })
      }
    }
  } catch { /* best-effort */ }

  return result
}
