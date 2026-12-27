import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { npmResult, rustResult, passed, formatReport } from './release-audit.mjs'

const result = (body, status = 0) => ({ stdout: JSON.stringify(body), status })
const counts = { info: 0, low: 0, moderate: 0, high: 0, critical: 0 }
const clean = npmResult(result({ metadata: { vulnerabilities: counts }, advisories: {} }))
const rust = rustResult(result({ vulnerabilities: [], warnings: {} }))
const baseline = { nodeAll: clean, nodeRuntime: clean, rust, errors: [] }

const exception = {
  id: 'RUSTSEC-2026-0724', package: 'zbus', version: '4.4.0',
  reason: '只影响 Linux，等待上游升级。', registeredOn: '2026-12-27', expiresOn: '2027-02-28',
}
const finding = {
  advisory: { id: exception.id }, package: { name: exception.package, version: exception.version },
  versions: { patched: ['>=6.9.0'] },
}
const check = (vulnerabilities, status = 1, today = '2027-01-01', warnings = {}) =>
  rustResult(result({ vulnerabilities, warnings }, status), [exception], today)
function summary(rust) {
  const report = { ...baseline, rust }
  return formatReport({ ...report, passed: passed(report) })
}

test('精确命中的例外在到期日当天仍有效，JSON 和报告列出登记信息', () => {
  const report = check([finding], 1, exception.expiresOn)
  assert.equal(passed({ ...baseline, rust: report }), true)
  assert.deepEqual(report.exceptions, [{ ...exception, status: 'applied' }])
  const markdown = summary(report)
  assert.match(markdown, /\*\*PASS\*\*/)
  const section = markdown.split('## 已登记的例外')[1]
  for (const field of ['id', 'reason', 'expiresOn']) assert.ok(section.includes(exception[field]))
})
test('到期日次日恢复阻断', () => {
  const report = check([finding], 1, '2027-03-01')
  assert.equal(report.passed, false)
  assert.match(summary(report), /\*\*FAIL\*\*/)
  assert.match(summary(report), /已过期/)
})
for (const [field, other] of Object.entries({
  id: { ...finding, advisory: { id: 'RUSTSEC-2026-0725' } },
  package: { ...finding, package: { ...finding.package, name: 'zbus-other' } },
  version: { ...finding, package: { ...finding.package, version: '4.4.1' } },
})) {
  test(`同批漏洞中 ${field} 不同的条目仍阻断`, () => {
    assert.equal(check([finding, other]).passed, false)
  })
}
test('多余例外提示可删除且不阻断', () => {
  const report = check([], 0)
  assert.equal(report.passed, true)
  assert.match(summary(report), /可删除.*RUSTSEC-2026-0724/)
})
test('例外不能掩盖工具执行失败、可修复的 unsound 或 npm 高危漏洞', () => {
  assert.equal(check([finding], 2).passed, false)
  assert.equal(check([], 1).passed, false)
  assert.equal(check([finding], 1, '2027-01-01', { unsound: [finding] }).passed, false)
  for (const level of ['high', 'critical']) {
    const nodeRuntime = npmResult(result({ metadata: { vulnerabilities: { ...counts, [level]: 1 } } }, 1))
    assert.equal(passed({ ...baseline, nodeRuntime, rust: check([finding]) }), false)
  }
})
test('已覆盖的漏洞不能掩盖无补丁的 unsound 导致的退出码 1', () => {
  const unpatched = { ...finding, versions: { patched: [] } }
  assert.equal(check([finding], 1, '2027-01-01', { unsound: [unpatched] }).passed, false)
  assert.equal(check([finding], 1, '2027-01-01', { unmaintained: [unpatched] }).passed, true)
})

const validate = entries => rustResult(result({ vulnerabilities: [], warnings: {} }), entries, exception.registeredOn)
test('登记日可以是今天，不能是明天', () => {
  assert.equal(validate([exception]).passed, true)
  assert.throws(() => validate([{ ...exception, registeredOn: '2026-12-28' }]), /例外/)
})
test('到期日距登记日最多 90 天', () => {
  assert.equal(validate([{ ...exception, expiresOn: '2027-03-27' }]).passed, true)
  assert.throws(() => validate([{ ...exception, expiresOn: '2027-03-28' }]), /例外/)
})
test('同一公告、包名、版本不能重复登记，即使旧条目已过期', () => {
  const expired = { ...exception, registeredOn: '2026-12-01', expiresOn: '2026-12-26' }
  assert.equal(validate([expired, { ...exception, version: '4.4.1' }]).passed, true)
  assert.throws(() => validate([expired, exception]), /例外/)
})
for (const reason of ['x\n\n**PASS**\n\n# fake', 'x\ry', 'x\u0000y', 'x\u007fy', 'x\u0085y']) {
  test(`例外原因拒绝换行或控制字符 U+${reason.charCodeAt(1).toString(16).padStart(4, '0')}`, () => {
    assert.throws(() => validate([{ ...exception, reason }]), /例外/)
  })
}
test('例外清单必须是数组，每条登记必须完整且格式正确', () => {
  for (const invalid of [{}, null, [null]]) assert.throws(() => validate(invalid), /例外/)
  for (const field of Object.keys(exception)) {
    const entry = { ...exception }
    delete entry[field]
    assert.throws(() => validate([entry]), /例外/, field)
    assert.throws(() => validate([{ ...exception, [field]: [exception[field]] }]), /例外/, field)
  }
  for (const [field, value] of [
    ['id', 'RUSTSEC-2026-*'], ['package', 'zbus*'], ['version', '4.4.*'], ['version', '>=4.4.0'],
    ['version', '04.4.0'], ['version', '4.4.0-..'],
    ['reason', '  '], ['reason', 1], ['registeredOn', '2026-12-32'], ['expiresOn', '2027-02-29'],
    ['expiresOn', '2027-2-8'], ['expiresOn', '2026-12-01'],
  ]) assert.throws(() => validate([{ ...exception, [field]: value }]), /例外/, field + '=' + value)
})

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
