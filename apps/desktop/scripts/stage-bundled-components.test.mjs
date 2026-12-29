import assert from 'node:assert/strict'
import crypto from 'node:crypto'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  assetUrl,
  bundledArchiveName,
  downloadArchive,
  hostPlatform,
  parseArgs,
  stageArchive,
} from './stage-bundled-components.mjs'

const SCRIPT = path.join(path.dirname(fileURLToPath(import.meta.url)), 'stage-bundled-components.mjs')
const BYTES = Buffer.from('a locked archive, not really gzip')
const SHA = crypto.createHash('sha256').update(BYTES).digest('hex')

function tmp(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-bundled-'))
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  return dir
}

function lockWith(asset = {}, extra = {}) {
  return {
    schema: 2,
    id: 'demo',
    version: 'v1.0.0',
    release_url_base: 'https://github.com/example/demo/releases/download',
    assets: { 'darwin-arm64': { name: 'demo-v1.0.0.tar.gz', sha256: SHA, files: ['demo'], executables: ['demo'], ...asset } },
    ...extra,
  }
}

test('the bundled name is the pinned sha256 and the asset name', () => {
  assert.equal(bundledArchiveName({ sha256: SHA, name: 'x.tar.gz' }), `${SHA}-x.tar.gz`)
  assert.equal(hostPlatform('darwin', 'arm64'), 'darwin-arm64')
  assert.equal(hostPlatform('win32', 'x64'), null)
  assert.equal(assetUrl(lockWith(), lockWith().assets['darwin-arm64']),
    'https://github.com/example/demo/releases/download/v1.0.0/demo-v1.0.0.tar.gz')
  assert.equal(assetUrl(lockWith(), { name: 'a', url: 'https://x.example/a' }), 'https://x.example/a')
})

test('a local archive that matches the lock is staged under its bundled name', (t) => {
  const dir = tmp(t)
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, BYTES)
  const out = path.join(dir, 'components')
  const dest = stageArchive({ lock: lockWith({ bytes: BYTES.length }), platform: 'darwin-arm64', out, archive })
  assert.equal(dest, path.join(out, `${SHA}-demo-v1.0.0.tar.gz`))
  assert.deepEqual(fs.readFileSync(dest), BYTES)
  assert.deepEqual(fs.readdirSync(out), [`${SHA}-demo-v1.0.0.tar.gz`])
})

test('a wrong archive, size or lock leaves nothing behind', (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, Buffer.concat([BYTES, Buffer.from('x')]))
  assert.throws(() => stageArchive({ lock: lockWith(), platform: 'darwin-arm64', out, archive }), /the lock pins/)
  fs.writeFileSync(archive, BYTES)
  assert.throws(() => stageArchive({ lock: lockWith({ bytes: BYTES.length + 1 }), platform: 'darwin-arm64', out, archive }),
    /bytes, the lock pins/)
  assert.throws(() => stageArchive({ lock: lockWith(), platform: 'linux-x64', out, archive }), /no asset for linux-x64/)
  assert.throws(() => stageArchive({ lock: lockWith({ name: '../escape' }), platform: 'darwin-arm64', out, archive }),
    /not a file name/)
  assert.throws(() => stageArchive({ lock: lockWith({ sha256: 'ABC' }), platform: 'darwin-arm64', out, archive }),
    /64 lowercase hex/)
  assert.throws(() => stageArchive({ lock: { ...lockWith(), schema: 1 }, platform: 'darwin-arm64', out, archive }),
    /schema 2/)
  const link = path.join(dir, 'link.tar.gz')
  fs.symlinkSync(archive, link)
  assert.throws(() => stageArchive({ lock: lockWith(), platform: 'darwin-arm64', out, archive: link }), /not a regular file/)
  assert.deepEqual(fs.existsSync(out) ? fs.readdirSync(out) : [], [])
})

test('--download fetches the lock address and checks it the same way', async (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  const asked = []
  const serving = (body, status = 200) => async (url) => {
    asked.push(url)
    return new Response(body, { status })
  }
  const dest = await downloadArchive({ lock: lockWith(), platform: 'darwin-arm64', out, fetchImpl: serving(BYTES) })
  assert.deepEqual(fs.readFileSync(dest), BYTES)
  assert.deepEqual(asked, ['https://github.com/example/demo/releases/download/v1.0.0/demo-v1.0.0.tar.gz'])
  fs.rmSync(out, { recursive: true })
  await assert.rejects(downloadArchive({ lock: lockWith(), platform: 'darwin-arm64', out, fetchImpl: serving(Buffer.from('other')) }),
    /the lock pins/)
  await assert.rejects(downloadArchive({ lock: lockWith(), platform: 'darwin-arm64', out, fetchImpl: serving('', 404) }),
    /HTTP 404/)
  await assert.rejects(downloadArchive({ lock: lockWith({ url: 'http://x.example/a' }), platform: 'darwin-arm64', out, fetchImpl: serving(BYTES) }),
    /not https/)
  assert.deepEqual(fs.readdirSync(out), [])
})

test('arguments need a lock, an output and exactly one source', () => {
  assert.throws(() => parseArgs(['--out', 'o', '--archive', 'a']), /required/)
  assert.throws(() => parseArgs(['--lock', 'l', '--out', 'o']), /exactly one/)
  assert.throws(() => parseArgs(['--lock', 'l', '--out', 'o', '--archive', 'a', '--download']), /exactly one/)
  assert.throws(() => parseArgs(['--lock', 'l', '--out', 'o', '--bogus']), /unknown argument/)
  assert.deepEqual(parseArgs(['--lock', 'l', '--out', 'o', '--platform', 'linux-x64', '--download']),
    { lock: 'l', out: 'o', platform: 'linux-x64', download: true })
})

test('the command line stages a local archive and fails on a wrong one', (t) => {
  const dir = tmp(t)
  const lockFile = path.join(dir, 'demo.lock.json')
  fs.writeFileSync(lockFile, JSON.stringify(lockWith()))
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, BYTES)
  const out = path.join(dir, 'components')
  const stdout = execFileSync(process.execPath,
    [SCRIPT, '--lock', lockFile, '--out', out, '--platform', 'darwin-arm64', '--archive', archive], { encoding: 'utf8' })
  assert.match(stdout, /staged demo v1\.0\.0 \(darwin-arm64\)/)
  assert.ok(fs.existsSync(path.join(out, `${SHA}-demo-v1.0.0.tar.gz`)))
  fs.writeFileSync(archive, 'tampered')
  assert.throws(() => execFileSync(process.execPath,
    [SCRIPT, '--lock', lockFile, '--out', path.join(dir, 'other'), '--platform', 'darwin-arm64', '--archive', archive],
    { encoding: 'utf8', stdio: 'pipe' }), /the lock pins/)
})

test('asset name, sha256 and url must be strings', (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, BYTES)
  const stage = (asset) => () => stageArchive({ lock: lockWith(asset), platform: 'darwin-arm64', out, archive })
  assert.throws(stage({ name: 7 }), /the asset name is not a string/)
  assert.throws(stage({ name: ['demo.tar.gz'] }), /the asset name is not a string/)
  assert.throws(stage({ sha256: { hex: SHA } }), /the asset sha256 is not a string/)
  assert.throws(stage({ url: 42 }), /the asset url is not a string/)
  assert.deepEqual(fs.existsSync(out) ? fs.readdirSync(out) : [], [])
})

test('--download refuses a declared or streamed size over the cap', async (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  const lock = lockWith()
  // Declared too large: refused before a byte is read.
  let pulled = 0
  const body = new ReadableStream({ pull(controller) { pulled++; controller.enqueue(new Uint8Array(8)) } })
  const declared = async () => new Response(body, { headers: { 'content-length': String(BYTES.length + 1) } })
  await assert.rejects(downloadArchive({ lock, platform: 'darwin-arm64', out, fetchImpl: declared, maxBytes: BYTES.length }),
    /is larger than/)
  assert.ok(pulled <= 1, `read ${pulled} chunks of a body declared too large`)
  // No length declared, body over the cap: refused while streaming, nothing left behind.
  const chunks = [BYTES, BYTES]
  const streamed = async () => new Response(new ReadableStream({
    pull(controller) { const next = chunks.shift(); if (next) controller.enqueue(next); else controller.close() },
  }))
  await assert.rejects(downloadArchive({ lock, platform: 'darwin-arm64', out, fetchImpl: streamed, maxBytes: BYTES.length }),
    /is larger than/)
  assert.deepEqual(fs.readdirSync(out), [])
  // Within the cap: staged.
  const dest = await downloadArchive({ lock, platform: 'darwin-arm64', out, fetchImpl: async () => new Response(BYTES),
    maxBytes: BYTES.length })
  assert.deepEqual(fs.readFileSync(dest), BYTES)
})

test('--download never writes through an existing temporary file or link', async (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  fs.mkdirSync(out)
  const victim = path.join(dir, 'victim')
  fs.writeFileSync(victim, 'keep')
  const partial = path.join(out, `.download-${process.pid}-demo-v1.0.0.tar.gz`)
  fs.symlinkSync(victim, partial)
  await assert.rejects(downloadArchive({ lock: lockWith(), platform: 'darwin-arm64', out, fetchImpl: async () => new Response(BYTES) }),
    /EEXIST/)
  assert.equal(fs.readFileSync(victim, 'utf8'), 'keep')
  assert.ok(fs.lstatSync(partial).isSymbolicLink(), 'the existing link is left alone')
})

test('a staged archive is readable by every user, also a downloaded one', async (t) => {
  const dir = tmp(t)
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, BYTES, { mode: 0o600 })
  const local = stageArchive({ lock: lockWith(), platform: 'darwin-arm64', out: path.join(dir, 'a'), archive })
  assert.equal(fs.statSync(local).mode & 0o777, 0o644)
  const fetched = await downloadArchive({ lock: lockWith(), platform: 'darwin-arm64', out: path.join(dir, 'b'),
    fetchImpl: async () => new Response(BYTES) })
  assert.equal(fs.statSync(fetched).mode & 0o777, 0o644)
})

test('an existing temporary file of the stage step is refused and left alone', (t) => {
  const dir = tmp(t)
  const out = path.join(dir, 'components')
  fs.mkdirSync(out)
  const archive = path.join(dir, 'in.tar.gz')
  fs.writeFileSync(archive, BYTES)
  const theirs = path.join(out, `${SHA}-demo-v1.0.0.tar.gz.partial-${process.pid}`)
  fs.writeFileSync(theirs, 'not ours')
  assert.throws(() => stageArchive({ lock: lockWith(), platform: 'darwin-arm64', out, archive }), /EEXIST/)
  assert.equal(fs.readFileSync(theirs, 'utf8'), 'not ours')
})
