import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  applyBetterSqlite3V8Adapter,
  applyGitPatch,
  assertOriginalSqliteSources,
  BETTER_SQLITE3_V8_FILES,
  BETTER_SQLITE3_V8_PATCH,
} from './open-design-native-v8.mjs'
import {
  hostRuntimeCanProbe,
  openDesignNativeProbeSource,
} from './rebuild-open-design-native.mjs'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const repoRoot = path.resolve(scriptDir, '../../..')

function sha256(filePath) {
  return createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

function pinnedPackageRoot() {
  const checkout = process.env.A24_OPEN_DESIGN_SOURCE_DIR?.trim()
  if (!checkout) return null
  return path.join(
    checkout,
    'node_modules/.pnpm/better-sqlite3@12.10.0/node_modules/better-sqlite3',
  )
}

test('git apply --no-index writes only the temporary directory', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-apply-'))
  const outside = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-outside-'))
  const tracked = path.join(repoRoot, 'apps/desktop/package.json')
  const trackedBefore = sha256(tracked)
  try {
    fs.mkdirSync(path.join(root, 'src'))
    fs.writeFileSync(path.join(root, 'src/a.txt'), 'one\ntwo\n')
    fs.writeFileSync(path.join(outside, 'src-a.txt'), 'one\ntwo\n')
    const patch = path.join(root, 'a.patch')
    fs.writeFileSync(
      patch,
      ['--- a/src/a.txt', '+++ b/src/a.txt', '@@ -1,2 +1,2 @@', ' one', '-two', '+TWO', ''].join('\n'),
    )
    applyGitPatch(root, patch)
    assert.equal(fs.readFileSync(path.join(root, 'src/a.txt'), 'utf8'), 'one\nTWO\n')
    assert.equal(fs.readFileSync(path.join(outside, 'src-a.txt'), 'utf8'), 'one\ntwo\n')
    assert.equal(sha256(tracked), trackedBefore)
    assert.throws(() => applyGitPatch(root, patch))
    assert.equal(fs.readFileSync(path.join(root, 'src/a.txt'), 'utf8'), 'one\nTWO\n')
    assert.throws(() => applyGitPatch(repoRoot, patch), /temporary directory/)
    assert.equal(sha256(tracked), trackedBefore)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
    fs.rmSync(outside, { recursive: true, force: true })
  }
})

test('V8 adapter rejects a source that is not the pin and does not patch it', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-reject-'))
  try {
    fs.mkdirSync(path.join(root, 'src/util'), { recursive: true })
    const macros = path.join(root, 'src/util/macros.cpp')
    const source = path.join(root, 'src/better_sqlite3.cpp')
    fs.writeFileSync(macros, 'not-the-pin\n')
    fs.writeFileSync(source, 'not-the-pin\n')
    const before = sha256(macros)
    assert.throws(() => applyBetterSqlite3V8Adapter(root), /not the pinned 12\.10\.0 source/)
    assert.equal(sha256(macros), before)
    assert.throws(() => assertOriginalSqliteSources(root), /not the pinned 12\.10\.0 source/)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('V8 adapter matches the pinned 12.10.0 sources and applies once', (t) => {
  const packageRoot = pinnedPackageRoot()
  if (packageRoot == null) {
    t.skip('A24_OPEN_DESIGN_SOURCE_DIR is not set')
    return
  }
  assertOriginalSqliteSources(packageRoot)
  const backup = '/private/tmp/ui34-sqlite-src-bak'
  for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
    assert.equal(sha256(path.join(packageRoot, relative)), sums.original)
    if (fs.existsSync(path.join(backup, relative))) {
      assert.equal(sha256(path.join(backup, relative)), sums.original)
    }
  }
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-v8-'))
  try {
    for (const relative of Object.keys(BETTER_SQLITE3_V8_FILES)) {
      const target = path.join(root, relative)
      fs.mkdirSync(path.dirname(target), { recursive: true })
      fs.copyFileSync(path.join(packageRoot, relative), target)
    }
    const first = applyBetterSqlite3V8Adapter(root)
    assert.equal(first.applied, true)
    for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
      assert.equal(sha256(path.join(root, relative)), sums.patched)
      assert.equal(sha256(path.join(packageRoot, relative)), sums.original)
    }
    const before = sha256(path.join(root, 'src/better_sqlite3.cpp'))
    const second = applyBetterSqlite3V8Adapter(root)
    assert.equal(second.applied, false)
    assert.equal(sha256(path.join(root, 'src/better_sqlite3.cpp')), before)
    assert.equal(
      sha256(path.join(root, 'src/util/macros.cpp')),
      BETTER_SQLITE3_V8_FILES['src/util/macros.cpp'].patched,
    )
    assert.equal(fs.existsSync(BETTER_SQLITE3_V8_PATCH), true)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('native probe persists a row across close and reopen, and skips cross builds', () => {
  const source = openDesignNativeProbeSource()
  assert.match(source, /CREATE TABLE agent24_od_probe/)
  assert.match(source, /readonly: true/)
  assert.doesNotMatch(source, /:memory:/)
  assert.equal(hostRuntimeCanProbe(process.platform, process.arch), true)
  assert.equal(hostRuntimeCanProbe('linux', 'x64'), process.platform === 'linux' && process.arch === 'x64')
  assert.equal(hostRuntimeCanProbe('win32', 'arm64'), false)
})

test('dependency overrides no longer name packages this tree does not request', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(scriptDir, '../../../package.json'), 'utf8'))
  const overrides = manifest.pnpm.overrides
  assert.equal(overrides['glob@>=10.2.0 <10.5.0'], undefined)
  assert.equal(overrides['ip-address@>=10.0.0 <10.7.4'], undefined)
  assert.equal(Object.hasOwn(overrides, 'electron-builder-squirrel-windows'), false)
  assert.equal(overrides['tar@>=7.0.0 <7.5.24'], '7.5.24')
  assert.equal(overrides['axios@>=1.0.0 <1.20.0'], '1.20.0')
})

test('V8 adapter does not fetch the patch or vendor the upstream sources', () => {
  const adapter = fs.readFileSync(path.join(scriptDir, 'open-design-native-v8.mjs'), 'utf8')
  const rebuild = fs.readFileSync(path.join(scriptDir, 'rebuild-open-design-native.mjs'), 'utf8')
  assert.doesNotMatch(adapter, /https?:\/\//)
  assert.doesNotMatch(adapter, /parseUnifiedDiff|applyHunks/)
  assert.match(adapter, /git',\s*\['apply', '--no-index'/)
  assert.match(rebuild, /https:\/\/electronjs\.org\/headers/)
  assert.equal(fs.existsSync(path.join(scriptDir, 'fixtures/better-sqlite3-12.10.0')), false)
})
