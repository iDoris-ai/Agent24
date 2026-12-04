import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { npmResult, rustResult, passed } from './release-audit.mjs'

const result = (body, status = 0) => ({ stdout: JSON.stringify(body), status })
const counts = { info: 0, low: 0, moderate: 0, high: 0, critical: 0 }
const clean = npmResult(result({ metadata: { vulnerabilities: counts }, advisories: {} }))
const rust = rustResult(result({ vulnerabilities: [], warnings: {} }))
const baseline = { nodeAll: clean, nodeRuntime: clean, rust, errors: [] }

test('build-only high advisories block release even with a clean runtime', () => {
  const all = npmResult(result({ metadata: { vulnerabilities: { ...counts, high: 18 } } }, 1))
  assert.equal(passed(baseline), true)
  assert.equal(passed({ ...baseline, nodeAll: all }), false)
})
test('missing or malformed audit and nonzero Rust check fail closed', () => {
  assert.throws(() => npmResult(result({ error: 'registry unavailable' }, 1)))
  assert.throws(() => rustResult(result({})))
  assert.equal(passed({ ...baseline, rust: rustResult(result({ vulnerabilities: [], warnings: {} }, 1)) }), false)
  assert.equal(passed({ ...baseline, errors: ['RustSec unavailable'] }), false)
})
test('informational advisories carry their package and available update', () => {
  const item = { advisory: { id: 'RUSTSEC-example' }, package: { name: 'example', version: '1' }, versions: { patched: ['>=2'] } }
  const report = rustResult(result({ vulnerabilities: [], warnings: { unsound: [item] } }))
  assert.deepEqual(report.warnings[0].patched, ['>=2'])
  assert.equal(report.warnings[0].kind, 'unsound')
  assert.equal(report.passed, false)
  assert.equal(rustResult(result({ vulnerabilities: [item], warnings: {} })).passed, false)
})
test('both tag build workflows depend on the audit, and the release publishes its reports', () => {
  const load = name => readFileSync(new URL('../.github/workflows/' + name, import.meta.url), 'utf8')
  for (const file of ['release.yml', 'release-desktop.yml']) {
    const build = load(file).split(/^  build:\s*$/m)[1].split(/^  [\w-]+:\s*$/m)[0]
    assert.match(build, /^    needs: audit$/m)
    assert.match(load(file), /uses: .\/.github\/workflows\/release-audit.yml/)
  }
  assert.match(load('release.yml'), /release-audit\/release-audit.md release-audit\/release-audit.json/)
})
