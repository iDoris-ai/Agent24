import { createHash } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

// better-sqlite3 12.10.0 as pinned by Open Design f5beffcb. The bytes are the
// upstream sources. Electron 45's V8 15 removed GetPrototypeV2, HolderV2, and
// the untagged External API. This patch is applied only to the temporary
// build copy; the Open Design checkout and its node_modules stay untouched.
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

function parseUnifiedDiff(diffText) {
  const lines = diffText.split('\n')
  if (lines.at(-1) === '') lines.pop()
  const files = []
  let index = 0
  while (index < lines.length) {
    const header = lines[index]
    if (!header.startsWith('--- a/')) throw new Error(`V8 patch header is not a source path: ${header}`)
    const source = header.slice(6).split('\t')[0]
    const plus = lines[index + 1]
    if (plus == null || !plus.startsWith('+++ b/')) throw new Error(`V8 patch is missing the target path for ${source}`)
    const target = plus.slice(6).split('\t')[0]
    if (target !== source) throw new Error(`V8 patch renames ${source} to ${target}`)
    index += 2
    const hunks = []
    while (index < lines.length && lines[index].startsWith('@@')) {
      const marker = lines[index]
      const match = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(marker)
      if (match == null) throw new Error(`V8 patch hunk cannot be read: ${marker}`)
      index += 1
      const body = []
      while (index < lines.length && !lines[index].startsWith('@@') && !lines[index].startsWith('--- a/')) {
        const line = lines[index]
        const kind = line[0]
        if (kind !== ' ' && kind !== '+' && kind !== '-') {
          throw new Error(`V8 patch line is not a hunk: ${line}`)
        }
        body.push(line)
        index += 1
      }
      hunks.push({
        oldStart: Number(match[1]),
        oldCount: match[2] == null ? 1 : Number(match[2]),
        lines: body,
      })
    }
    if (hunks.length === 0) throw new Error(`V8 patch has no hunks for ${source}`)
    files.push({ source, hunks })
  }
  return files
}

function applyHunks(originalText, hunks) {
  const newline = originalText.endsWith('\n')
  const lines = originalText.split('\n')
  if (newline) lines.pop()
  const ordered = [...hunks].sort((left, right) => right.oldStart - left.oldStart)
  for (const hunk of ordered) {
    const oldLines = []
    const newLines = []
    for (const line of hunk.lines) {
      const kind = line[0]
      const text = line.slice(1)
      if (kind === ' ' || kind === '-') oldLines.push(text)
      if (kind === ' ' || kind === '+') newLines.push(text)
    }
    if (oldLines.length !== hunk.oldCount) {
      throw new Error(`V8 patch hunk at line ${hunk.oldStart} does not match its header`)
    }
    const start = hunk.oldStart - 1
    const actual = lines.slice(start, start + oldLines.length)
    if (actual.join('\n') !== oldLines.join('\n')) {
      throw new Error(`V8 patch context does not match at line ${hunk.oldStart}`)
    }
    lines.splice(start, oldLines.length, ...newLines)
  }
  return `${lines.join('\n')}${newline ? '\n' : ''}`
}

// Already-patched bytes are left as they are, so a second apply of this same
// adapter does not reject or rewrite the temporary tree.
export function applyBetterSqlite3V8Adapter(buildSource) {
  const entries = Object.entries(BETTER_SQLITE3_V8_FILES).map(([relative, sums]) => {
    const filePath = path.join(buildSource, relative)
    const sum = sha256(filePath)
    let state = null
    if (sum === sums.original) state = 'original'
    else if (sum === sums.patched) state = 'patched'
    return { relative, filePath, sums, sum, state }
  })
  if (entries.some((entry) => entry.state == null)) {
    const mismatch = entries.find((entry) => entry.state == null)
    throw new Error(
      `better-sqlite3 ${mismatch.relative} is not the pinned 12.10.0 source (${mismatch.sum})`,
    )
  }
  if (entries.every((entry) => entry.state === 'patched')) return { applied: false }
  if (!entries.every((entry) => entry.state === 'original')) {
    throw new Error('better-sqlite3 V8 adapter found a mix of original and patched files')
  }

  const parsed = parseUnifiedDiff(fs.readFileSync(BETTER_SQLITE3_V8_PATCH, 'utf8'))
  const expected = new Set(Object.keys(BETTER_SQLITE3_V8_FILES))
  if (parsed.length !== expected.size || parsed.some((file) => !expected.has(file.source))) {
    throw new Error('V8 patch does not cover the pinned better-sqlite3 files')
  }
  for (const file of parsed) {
    const target = path.join(buildSource, file.source)
    const next = applyHunks(fs.readFileSync(target, 'utf8'), file.hunks)
    fs.writeFileSync(target, next)
    const sum = sha256(target)
    if (sum !== BETTER_SQLITE3_V8_FILES[file.source].patched) {
      throw new Error(`V8 patch result for ${file.source} is ${sum}`)
    }
  }
  return { applied: true }
}
