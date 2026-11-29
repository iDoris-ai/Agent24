// Human actor key for Sin90 writes. Read in the main process only.
// The key never goes to the renderer and must not be logged.

import fs from 'node:fs'
import { joinLiteral, tryDataDir } from './data-dir'
import { packagesRootFor } from './documents-module'

const KEY_FILE = 'actor-keys.json'

export type HumanKey = { ok: true; human: string } | { ok: false }

export interface KeyFiles {
  moduleDir: string
  uid: number
  stat: (file: string) => { mode: number; uid: number } | null
  readFile: (file: string) => string | null
}

function headerSafe(value: string): boolean {
  return value.length >= 32 && [...value].every((ch) => {
    const code = ch.charCodeAt(0)
    return code >= 0x21 && code <= 0x7e
  })
}

export function humanKey(files: KeyFiles): HumanKey {
  const file = joinLiteral(files.moduleDir, KEY_FILE)
  const info = files.stat(file)
  if (!info || (info.mode & 0o777) !== 0o600 || info.uid !== files.uid) return { ok: false }
  const raw = files.readFile(file)
  if (raw === null) return { ok: false }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch {
    return { ok: false }
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return { ok: false }
  const human = (parsed as { human?: unknown }).human
  if (typeof human !== 'string' || !headerSafe(human)) return { ok: false }
  return { ok: true, human }
}

function readText(file: string): string | null {
  try {
    return fs.readFileSync(file, 'utf8')
  } catch {
    return null
  }
}

function readStat(file: string): { mode: number; uid: number } | null {
  try {
    const info = fs.statSync(file)
    return { mode: info.mode, uid: info.uid }
  } catch {
    return null
  }
}

/** The daemon mounts Sin90 under its active data directory (domain::data_dir_under). */
export function readInstalledHumanKey(env: NodeJS.ProcessEnv = process.env): HumanKey {
  const root = tryDataDir()
  const packages = packagesRootFor(env, root)
  const uid = typeof process.getuid === 'function' ? process.getuid() : null
  if (!root || !packages || uid === null || !fs.existsSync(joinLiteral(packages, 'sin90', 'domain-os.yml'))) return { ok: false }
  return humanKey({
    moduleDir: joinLiteral(root, 'os', 'sin90'),
    uid,
    stat: readStat,
    readFile: readText,
  })
}
