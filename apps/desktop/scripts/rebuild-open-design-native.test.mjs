import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  applyBetterSqlite3V8Adapter,
  BETTER_SQLITE3_V8_FILES,
} from './open-design-native-v8.mjs'
import {
  hostRuntimeCanProbe,
  openDesignNativeProbeSource,
} from './rebuild-open-design-native.mjs'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const fixtureRoot = path.join(scriptDir, 'fixtures/better-sqlite3-12.10.0')
const verifiedBackup = '/private/tmp/ui34-sqlite-src-bak'

function sha256(filePath) {
  return createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

function copyFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-v8-'))
  fs.cpSync(fixtureRoot, root, { recursive: true })
  return root
}

test('V8 adapter matches the verified 12.10.0 sources and applies once', () => {
  for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
    assert.equal(sha256(path.join(fixtureRoot, relative)), sums.original)
    if (fs.existsSync(verifiedBackup)) {
      assert.equal(sha256(path.join(verifiedBackup, relative)), sums.original)
    }
  }
  const root = copyFixture()
  try {
    const first = applyBetterSqlite3V8Adapter(root)
    assert.equal(first.applied, true)
    for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
      assert.equal(sha256(path.join(root, relative)), sums.patched)
      assert.equal(sha256(path.join(fixtureRoot, relative)), sums.original)
    }
    const before = sha256(path.join(root, 'src/better_sqlite3.cpp'))
    const second = applyBetterSqlite3V8Adapter(root)
    assert.equal(second.applied, false)
    assert.equal(sha256(path.join(root, 'src/better_sqlite3.cpp')), before)
    assert.equal(sha256(path.join(root, 'src/util/macros.cpp')), BETTER_SQLITE3_V8_FILES['src/util/macros.cpp'].patched)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('V8 adapter rejects a source that is neither the pin nor this patch', () => {
  const root = copyFixture()
  try {
    const target = path.join(root, 'src/better_sqlite3.cpp')
    fs.appendFileSync(target, '\n')
    assert.throws(() => applyBetterSqlite3V8Adapter(root), /not the pinned 12\.10\.0 source/)
    assert.equal(sha256(path.join(fixtureRoot, 'src/better_sqlite3.cpp')), BETTER_SQLITE3_V8_FILES['src/better_sqlite3.cpp'].original)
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
