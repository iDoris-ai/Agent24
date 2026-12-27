import { spawnSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync, appendFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const repo = fileURLToPath(new URL('../', import.meta.url))
const levels = ['info', 'low', 'moderate', 'high', 'critical']

function run(command, args, cwd = repo) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 })
  if (result.error) throw result.error
  if (result.status === null) throw new Error(command + ' interrupted by ' + result.signal)
  return result
}

export function npmResult(result) {
  const data = JSON.parse(result.stdout)
  const counts = data.metadata?.vulnerabilities
  if (data.error || !levels.every(k => Number.isSafeInteger(counts?.[k]) && counts[k] >= 0)) {
    throw new Error('npm audit returned an incomplete report')
  }
  const detected = levels.some(k => counts[k] > 0)
  if (result.status !== 0 && !(result.status === 1 && detected)) throw new Error('pnpm audit failed')
  return { counts, advisories: Object.values(data.advisories ?? {}).map(a => ({
    package: a.module_name, id: a.github_advisory_id, severity: a.severity, patched: a.patched_versions,
  })) }
}

const exactVersion = /^(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}(?:-[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?(?:\+[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?$/

function validDate(value) {
  const date = new Date(value)
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === value
}

function validateExceptions(entries, today) {
  if (!Array.isArray(entries)) throw new Error('例外清单必须是数组')
  const seen = new Set()
  for (const [index, entry] of entries.entries()) {
    const { id, package: name, version, reason, registeredOn, expiresOn } = entry ?? {}
    if (typeof id !== 'string' || !/^RUSTSEC-\d{4}-\d{4}$/.test(id) ||
        typeof name !== 'string' || !/^[a-zA-Z0-9_][a-zA-Z0-9_-]*$/.test(name) ||
        typeof version !== 'string' || !exactVersion.test(version) ||
        typeof reason !== 'string' || !reason.trim() || /\p{Cc}/u.test(reason) ||
        !validDate(registeredOn) || !validDate(expiresOn) || registeredOn > expiresOn) {
      throw new Error(`第 ${index + 1} 条 RustSec 例外字段缺失或格式错误`)
    }
    if (registeredOn > today) throw new Error(`第 ${index + 1} 条 RustSec 例外登记日晚于审计日`)
    if (Date.parse(expiresOn) - Date.parse(registeredOn) > 90 * 24 * 60 * 60 * 1000) {
      throw new Error(`第 ${index + 1} 条 RustSec 例外有效期超过 90 天`)
    }
    const key = `${id}:${name}:${version}`
    if (seen.has(key)) throw new Error(`第 ${index + 1} 条 RustSec 例外重复登记`)
    seen.add(key)
  }
}

function matches(entry, v) {
  return entry.id === v.id && entry.package === v.package && entry.version === v.version
}

export function rustResult(result, entries = [], today = new Date().toISOString().slice(0, 10)) {
  validateExceptions(entries, today)
  const data = JSON.parse(result.stdout)
  if (!Array.isArray(data.vulnerabilities) || !data.warnings || typeof data.warnings !== 'object') throw new Error('RustSec audit returned an incomplete report')
  const compact = v => ({ package: v.package.name, version: v.package.version, id: v.advisory.id, patched: v.versions?.patched ?? [] })
  const warnings = Object.entries(data.warnings).flatMap(([kind, records]) => records.map(v => ({ kind, ...compact(v) })))
  const patchableUnsound = warnings.some(w => w.kind === 'unsound' && w.patched.length > 0)
  const vulnerabilities = data.vulnerabilities.map(compact)
  const exceptions = entries.map(entry => {
    const found = vulnerabilities.some(v => matches(entry, v))
    const status = !found ? 'unused' : entry.expiresOn < today ? 'expired' : 'applied'
    return { ...entry, status }
  })
  const covered = vulnerabilities.every(v => exceptions.some(e => e.status === 'applied' && matches(e, v)))
  // unsound can also cause exit 1, even without a patch. Exceptions only cover vulnerabilities.
  const completed = result.status === 0 ||
    (result.status === 1 && vulnerabilities.length > 0 && !warnings.some(w => w.kind === 'unsound'))
  return { passed: completed && covered && !patchableUnsound, vulnerabilities, warnings, exceptions }
}

export function passed(report) {
  return !report.errors.length && [report.nodeAll, report.nodeRuntime].every(v => v?.counts.high === 0 && v.counts.critical === 0) && report.rust?.passed === true
}

function audit(out) {
  const report = { commit: run('git', ['rev-parse', 'HEAD']).stdout.trim(), checkedAt: new Date().toISOString(), errors: [] }
  const capture = (name, fn) => {
    try { report[name] = fn() } catch (e) { report.errors.push(name + ': ' + e.message) }
  }
  for (const [name, scope] of [['nodeAll', []], ['nodeRuntime', ['--prod']]]) {
    capture(name, () => npmResult(run('pnpm', ['audit', '--json', '--registry=https://registry.npmjs.org', ...scope])))
  }
  capture('rust', () => {
    const entries = JSON.parse(readFileSync(new URL('./release-audit-exceptions.json', import.meta.url), 'utf8'))
    const cwd = path.join(repo, 'rust')
    if (run('cargo', ['deny', 'fetch', 'db'], cwd).status !== 0) throw new Error('RustSec database refresh failed')
    const result = run('cargo', ['deny', '--format', 'json', '--locked', 'check', '-W', 'unmaintained', 'advisories', '--audit-compatible-output'], cwd)
    return rustResult(result, entries, report.checkedAt.slice(0, 10))
  })
  report.passed = passed(report)
  const markdown = formatReport(report)
  mkdirSync(out, { recursive: true })
  writeFileSync(path.join(out, 'release-audit.json'), JSON.stringify(report, null, 2) + '\n')
  writeFileSync(path.join(out, 'release-audit.md'), markdown)
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, markdown)
  process.stdout.write(markdown)
  if (!report.passed) process.exitCode = 1
}

export function formatReport(report) {
  const lines = ['# Agent24 dependency audit', '', report.checkedAt + ' · ' + report.commit, '', report.passed ? '**PASS**' : '**FAIL**', '']
  for (const [name, label] of [['nodeAll', 'Node including build dependencies'], ['nodeRuntime', 'Node runtime']]) {
    if (report[name]) lines.push('- ' + label + ' — ' + levels.map(k => k + ' ' + report[name].counts[k]).join(', '))
  }
  if (report.rust) lines.push('- RustSec — vulnerabilities ' + report.rust.vulnerabilities.length + ', informational advisories ' + report.rust.warnings.length)
  const items = [...(report.nodeAll?.advisories ?? []), ...(report.rust?.vulnerabilities ?? []), ...(report.rust?.warnings ?? [])]
  for (const item of items) {
    const id = item.id ?? ''
    const url = id.startsWith('RUSTSEC-') ? 'https://rustsec.org/advisories/' + id + '.html' : 'https://github.com/advisories/' + id
    const fixed = Array.isArray(item.patched) ? item.patched.join(', ') : item.patched
    lines.push('- ' + [item.package, item.version, item.kind ?? item.severity, fixed ? 'patched ' + fixed : '', '[' + id + '](' + url + ')'].filter(Boolean).join(' · '))
  }
  for (const error of report.errors) lines.push('- Audit error — ' + error)
  if (report.rust?.exceptions.length) {
    lines.push('', '## 已登记的例外', '')
    const labels = { applied: '已生效', expired: '已过期', unused: '可删除' }
    for (const e of report.rust.exceptions) {
      lines.push(`- ${labels[e.status]} · ${e.id} · ${e.package} ${e.version} · 到期日 ${e.expiresOn} · ${e.reason}`)
    }
  }
  return lines.join('\n') + '\n'
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  audit(path.resolve(process.argv[2] === '--out' ? process.argv[3] : 'release-audit'))
}
