import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

// Open Design f5beffcb pins better-sqlite3 12.10.0. Electron 45's V8 15 removed
// GetPrototypeV2, HolderV2, and the untagged External API. Apply only in tmp.
const scriptDir = path.dirname(fileURLToPath(import.meta.url))
export const BETTER_SQLITE3_V8_PATCH = path.join(
  scriptDir,
  'fixtures/better-sqlite3-12.10.0-v8-15.patch',
)

export const BETTER_SQLITE3_V8_FILES = {
  'src/util/macros.cpp': {
    original: 'c27bbcf3ac17bc0d729684bd06dbde2880e4f6e662b360e1bcd8ede8d373b9a0',
    patched: 'c14a10f33344ceba3e5fa3ff0871d7c388f68a8cbedbb821800e9244a593c114',
  },
  'src/better_sqlite3.cpp': {
    original: 'c343ae9a8c876ed62d620562ffe9acedcdb105f49ba196b4e79f9aab8ffe16fa',
    patched: '8e70d6eba28a74322a15a6985a87387b3ce803e599db7252f70105e814294fea',
  },
}

function sha256(filePath) {
  return createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

function underTemporaryDirectory(directory) {
  const resolved = fs.realpathSync(directory)
  const temporary = fs.realpathSync(os.tmpdir())
  if (resolved !== temporary && !resolved.startsWith(`${temporary}${path.sep}`)) {
    throw new Error(`V8 patch refuses to run outside the temporary directory (${resolved})`)
  }
  return resolved
}

function sourceStates(packageRoot) {
  return Object.entries(BETTER_SQLITE3_V8_FILES).map(([relative, sums]) => {
    const sum = sha256(path.join(packageRoot, relative))
    const state = sum === sums.original ? 'original' : sum === sums.patched ? 'patched' : null
    return { relative, sum, state }
  })
}

export function assertOriginalSqliteSources(packageRoot) {
  for (const entry of sourceStates(packageRoot)) {
    if (entry.state !== 'original') {
      throw new Error(`Open Design better-sqlite3 ${entry.relative} is not the pinned 12.10.0 source`)
    }
  }
}

// --no-index writes the working tree only. GIT_DIR is a missing path inside
// this temp tree, so git cannot discover a parent repository and patch it.
export function applyGitPatch(directory, patchPath) {
  const resolved = underTemporaryDirectory(directory)
  execFileSync('git', ['apply', '--no-index', '--whitespace=nowarn', patchPath], {
    cwd: resolved,
    env: {
      PATH: process.env.PATH ?? '',
      HOME: resolved,
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_CONFIG_SYSTEM: '/dev/null',
      GIT_DIR: path.join(resolved, '.a24-not-a-repo'),
      GIT_WORK_TREE: resolved,
      GIT_CEILING_DIRECTORIES: resolved,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
}

// A second apply of the same adapter leaves already-patched bytes unchanged.
export function applyBetterSqlite3V8Adapter(buildSource) {
  const root = underTemporaryDirectory(buildSource)
  const entries = sourceStates(root)
  const mismatch = entries.find((entry) => entry.state == null)
  if (mismatch != null) {
    throw new Error(
      `better-sqlite3 ${mismatch.relative} is not the pinned 12.10.0 source (${mismatch.sum})`,
    )
  }
  if (entries.every((entry) => entry.state === 'patched')) return { applied: false }
  if (!entries.every((entry) => entry.state === 'original')) {
    throw new Error('better-sqlite3 V8 adapter found a mix of original and patched files')
  }
  applyGitPatch(root, BETTER_SQLITE3_V8_PATCH)
  for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
    const sum = sha256(path.join(root, relative))
    if (sum !== sums.patched) throw new Error(`V8 patch result for ${relative} is ${sum}`)
  }
  return { applied: true }
}
