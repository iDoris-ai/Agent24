import { spawnSync } from 'node:child_process'
import { mkdirSync, writeFileSync, appendFileSync } from 'node:fs'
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

export function rustResult(result) {
  const data = JSON.parse(result.stdout)
  if (!Array.isArray(data.vulnerabilities) || !data.warnings || typeof data.warnings !== 'object') throw new Error('RustSec audit returned an incomplete report')
  const compact = v => ({ package: v.package.name, version: v.package.version, id: v.advisory.id, patched: v.versions?.patched ?? [] })
  const warnings = Object.entries(data.warnings).flatMap(([kind, records]) => records.map(v => ({ kind, ...compact(v) })))
  const patchableUnsound = warnings.some(w => w.kind === 'unsound' && w.patched.length > 0)
  return { passed: result.status === 0 && data.vulnerabilities.length === 0 && !patchableUnsound, vulnerabilities: data.vulnerabilities.map(compact), warnings }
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
    const cwd = path.join(repo, 'rust')
    if (run('cargo', ['deny', 'fetch', 'db'], cwd).status !== 0) throw new Error('RustSec database refresh failed')
    const result = run('cargo', ['deny', '--format', 'json', '--locked', 'check', '-W', 'unmaintained', 'advisories', '--audit-compatible-output'], cwd)
    return rustResult(result)
  })
  report.passed = passed(report)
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
  const markdown = lines.join('\n') + '\n'
  mkdirSync(out, { recursive: true })
  writeFileSync(path.join(out, 'release-audit.json'), JSON.stringify(report, null, 2) + '\n')
  writeFileSync(path.join(out, 'release-audit.md'), markdown)
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, markdown)
  process.stdout.write(markdown)
  if (!report.passed) process.exitCode = 1
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  audit(path.resolve(process.argv[2] === '--out' ? process.argv[3] : 'release-audit'))
}
