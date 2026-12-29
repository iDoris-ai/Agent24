import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import { classifyMachO } from './open-design-mac-release.mjs'
import {
  RESIDENT_EVAL,
  assetName,
  buildLockDraft,
  buildManifest,
  checkLockDraft,
  flattenPnpm,
  packTar,
  readTarMembers,
  sha256File,
  slimPackage,
  stageResources,
  ustarNameFields,
  verifyTarAgainstManifest,
  walk,
} from './pack-open-design-resident.mjs'

const isMac = process.platform === 'darwin'
const COMMIT = '0123456789abcdef0123456789abcdef01234567'

function tmp(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-od-resident-'))
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  return dir
}

function write(root, relative, content = '') {
  const file = path.join(root, relative)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content)
  return file
}

function link(root, relative, target) {
  const file = path.join(root, relative)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.symlinkSync(target, file)
}

function pkgJson(name, version) {
  return JSON.stringify({ name, version, main: 'index.js' })
}

/** pnpm layout like the Next.js standalone output:
 * - foo@1 depends on bar@2 (same as the top-level bar: stays shared)
 * - baz@1 depends on bar@1 (conflicts with top-level bar@2: nested)
 * - @s/q@1 is scoped and depends on nothing
 * - hoisted@1 is only reachable through .pnpm/node_modules (dropped) */
function seedPnpmWeb(web) {
  const store = 'node_modules/.pnpm'
  write(web, `${store}/foo@1.0.0/node_modules/foo/package.json`, pkgJson('foo', '1.0.0'))
  write(web, `${store}/foo@1.0.0/node_modules/foo/index.js`, "module.exports = 'foo+' + require('bar')")
  link(web, `${store}/foo@1.0.0/node_modules/bar`, '../../bar@2.0.0/node_modules/bar')
  write(web, `${store}/bar@2.0.0/node_modules/bar/package.json`, pkgJson('bar', '2.0.0'))
  write(web, `${store}/bar@2.0.0/node_modules/bar/index.js`, "module.exports = 'bar2'")
  write(web, `${store}/bar@1.0.0/node_modules/bar/package.json`, pkgJson('bar', '1.0.0'))
  write(web, `${store}/bar@1.0.0/node_modules/bar/index.js`, "module.exports = 'bar1'")
  write(web, `${store}/baz@1.0.0/node_modules/baz/package.json`, pkgJson('baz', '1.0.0'))
  write(web, `${store}/baz@1.0.0/node_modules/baz/index.js`, "module.exports = 'baz+' + require('bar')")
  link(web, `${store}/baz@1.0.0/node_modules/bar`, '../../bar@1.0.0/node_modules/bar')
  write(web, `${store}/@s+q@1.0.0/node_modules/@s/q/package.json`, pkgJson('@s/q', '1.0.0'))
  write(web, `${store}/@s+q@1.0.0/node_modules/@s/q/index.js`, "module.exports = 'q'")
  write(web, `${store}/hoisted@1.0.0/node_modules/hoisted/index.js`, "module.exports = 'hoisted'")
  link(web, `${store}/node_modules/hoisted`, '../hoisted@1.0.0/node_modules/hoisted')
  for (const name of ['foo', 'bar', 'baz']) {
    const version = name === 'bar' ? '2.0.0' : '1.0.0'
    link(web, `apps/web/node_modules/${name}`, `../../../${store}/${name}@${version}/node_modules/${name}`)
  }
  link(web, 'apps/web/node_modules/@s/q', `../../../../${store}/@s+q@1.0.0/node_modules/@s/q`)
  write(
    web,
    'apps/web/server.js',
    "process.stdout.write([require('foo'), require('baz'), require('bar'), require('@s/q')].join(','))",
  )
}

test('flatten leaves zero symlinks, drops .pnpm and keeps module resolution', (t) => {
  const web = path.join(tmp(t), 'open-design-web-standalone')
  seedPnpmWeb(web)
  const before = execFileSync(process.execPath, ['apps/web/server.js'], { cwd: web, encoding: 'utf8' })
  assert.equal(before, 'foo+bar2,baz+bar1,bar2,q')

  const result = flattenPnpm(web)
  assert.deepEqual(result.consumers, ['apps/web/node_modules'])
  assert.equal(result.nested, 1)
  const after = walk(web)
  assert.equal(after.symlinks.length, 0)
  assert.equal(fs.existsSync(path.join(web, 'node_modules')), false)
  assert.equal(
    fs.readFileSync(path.join(web, 'apps/web/node_modules/baz/node_modules/bar/index.js'), 'utf8'),
    "module.exports = 'bar1'",
  )
  assert.equal(fs.existsSync(path.join(web, 'apps/web/node_modules/foo/node_modules')), false)
  const flat = execFileSync(process.execPath, ['apps/web/server.js'], { cwd: web, encoding: 'utf8' })
  assert.equal(flat, before)
})

test('stage copies the three trees and the resident entry from the dist', (t) => {
  const root = tmp(t)
  const resources = path.join(root, 'Resources')
  write(resources, 'app/package.json', JSON.stringify({ version: '9.9.9' }))
  write(resources, 'app/prebundled/web-sidecar.mjs', '')
  write(resources, 'open-design/skills/a.md', 'a')
  write(resources, 'open-design-web-standalone/apps/web/server.js', '')
  write(resources, 'icon.icns', 'not copied')
  const dist = path.join(root, 'dist')
  write(dist, 'agent24-resident.cjs', 'cjs')
  write(dist, 'agent24-resident.mjs', 'mjs')
  const pkg = path.join(root, 'pkg', 'open-design-9.9.9')

  assert.throws(() => stageResources({ resources, pkg, odVersion: '9.9.9' }), /resident entry is missing/)
  stageResources({ resources, pkg, residentDist: dist, odVersion: '9.9.9' })
  assert.equal(fs.readFileSync(path.join(pkg, 'app/prebundled/agent24-resident.cjs'), 'utf8'), 'cjs')
  assert.equal(fs.existsSync(path.join(pkg, 'icon.icns')), false)
  assert.throws(() => stageResources({ resources, pkg, residentDist: dist, odVersion: '1.0.0' }), /expected 1.0.0/)
})

test('slim removes maps, other platforms and Electron files; opencode only on request', (t) => {
  const pkg = tmp(t)
  for (const rel of [
    'app/node_modules/onnxruntime-node/bin/napi-v3/linux/x64/lib.so',
    'app/node_modules/onnxruntime-node/bin/napi-v3/darwin/x64/lib.dylib',
    'app/node_modules/node-pty/prebuilds/win32-x64/pty.node',
    'app/main.cjs',
    'app/prebundled/packaged-main.mjs',
    'app/prebundled/agent24-headless.mjs',
    'open-design-web-standalone/apps/web/.next/static/a.js.map',
  ]) write(pkg, rel, 'x')
  const kept = [
    'app/node_modules/onnxruntime-node/bin/napi-v3/darwin/arm64/lib.dylib',
    'app/node_modules/node-pty/prebuilds/darwin-arm64/pty.node',
    'app/prebundled/agent24-resident.cjs',
    'open-design-web-standalone/apps/web/.next/static/a.js',
    'open-design/bin/libexec/opencode/opencode',
  ]
  for (const rel of kept) write(pkg, rel, 'x')

  const removed = slimPackage(pkg)
  assert.ok(removed.every((r) => typeof r.why === 'string' && r.why.length > 0))
  const left = walk(pkg).files.map((f) => path.relative(pkg, f).split(path.sep).join('/')).sort()
  assert.deepEqual(left, [...kept].sort())
  assert.equal(fs.existsSync(path.join(pkg, 'app/node_modules/onnxruntime-node/bin/napi-v3/linux')), false)

  slimPackage(pkg, { withoutOpencode: true })
  assert.equal(fs.existsSync(path.join(pkg, 'open-design/bin/libexec')), false)
})

test('ustar names split at a slash and come back whole', (t) => {
  const long = `open-design-9.9.9/${'d'.repeat(120)}/${'f'.repeat(90)}.js`
  assert.deepEqual(ustarNameFields('a/b'), { name: 'a/b', prefix: '' })
  const fields = ustarNameFields(long)
  assert.equal(`${fields.prefix}/${fields.name}`, long)
  assert.throws(() => ustarNameFields(`x/${'f'.repeat(101)}`), /does not fit/)
})

test('the run -e code has no template braces and the lock check refuses unknown ones', () => {
  assert.equal(/[{}]/.test(RESIDENT_EVAL), false)
  const lock = {
    assets: { 'darwin-arm64': { files: ['a/bin/node'], executables: ['a/bin/node'], sha256: 'a'.repeat(64), bytes: 1 } },
    run: { args: ['-e', 'x={y}'] },
  }
  assert.throws(() => checkLockDraft(lock), /\{y\} would be refused/)
})

test('manifest, tar and lock draft agree (Mach-O executables 0755, everything else 0644)', { skip: !isMac }, async (t) => {
  const root = tmp(t)
  const dirName = 'open-design-9.9.9'
  const pkg = path.join(root, 'pkg', dirName)
  fs.mkdirSync(path.join(pkg, 'bin'), { recursive: true })
  fs.copyFileSync('/usr/bin/true', path.join(pkg, 'bin', 'node'))
  write(pkg, 'open-design/bin/vela', '')
  fs.copyFileSync('/usr/bin/true', path.join(pkg, 'open-design/bin/vela'))
  write(pkg, 'app/prebundled/agent24-resident.cjs', "'use strict'")
  write(pkg, 'app/node_modules/x/build/Release/x.node', 'not mach-o')
  write(pkg, 'open-design/skills/run.sh', '#!/bin/sh\n')
  write(pkg, `open-design-web-standalone/apps/web/.next/static/${'c'.repeat(80)}/${'p'.repeat(60)}.js`, 'js')

  const manifest = buildManifest(pkg, { dirName })
  assert.deepEqual(manifest.executables, [`${dirName}/bin/node`, `${dirName}/open-design/bin/vela`])
  assert.deepEqual(manifest.files, [...manifest.files].sort())
  assert.ok(manifest.sign.find((s) => s.path === `${dirName}/bin/node`).jit)
  assert.equal(manifest.sign.find((s) => s.path === `${dirName}/open-design/bin/vela`).jit, false)
  for (const exe of manifest.executables) {
    assert.equal(classifyMachO(path.join(root, 'pkg', exe))?.kind, 'executable')
  }

  const out = path.join(root, 'out', assetName('9.9.9'))
  const tar = await packTar({ pkgParent: path.dirname(pkg), manifest, out })
  assert.equal(verifyTarAgainstManifest(tar.path, manifest), manifest.files.length)
  const members = readTarMembers(tar.path)
  assert.deepEqual(members.map((m) => m.name), manifest.files)
  for (const m of members) {
    assert.equal(m.type, '0')
    assert.equal(m.mode, manifest.executables.includes(m.name) ? 0o755 : 0o644)
    assert.equal(m.uid, 0)
    assert.equal(m.gid, 0)
  }
  // bsdtar reads the same members.
  const listed = execFileSync('tar', ['-tzf', tar.path], { encoding: 'utf8' }).trim().split('\n')
  assert.deepEqual(listed, manifest.files)

  // Deterministic: same tree, same bytes.
  const again = await packTar({ pkgParent: path.dirname(pkg), manifest, out: path.join(root, 'out2', 'again.tar.gz') })
  assert.equal(again.sha256, tar.sha256)

  const lock = buildLockDraft({ manifest, tar, odVersion: '9.9.9', sourceCommit: COMMIT })
  assert.ok(checkLockDraft(lock))
  const asset = lock.assets['darwin-arm64']
  assert.equal(asset.sha256, sha256File(tar.path))
  assert.equal(asset.bytes, fs.statSync(tar.path).size)
  assert.deepEqual(asset.files, members.map((m) => m.name))
  assert.equal(asset.executables[0], `${dirName}/bin/node`)
  assert.ok(asset.executables.every((e) => asset.files.includes(e)))
  assert.equal(asset.url, `https://github.com/iDoris-ai/open-design-agent24/releases/download/v9.9.9/${asset.name}`)
  assert.deepEqual(lock.signing, { macos_team_id: 'HYAP444FN9', notarized: true })
  assert.deepEqual(lock.run.args.slice(2), ['--', '--port={port}', '--data-dir={data_dir}'])
  assert.equal(lock.start, 'on_demand')
})

test('manifest refuses a package that still has a symlink', (t) => {
  const pkg = tmp(t)
  write(pkg, 'bin/node', '')
  link(pkg, 'app/node_modules/x', '../../bin')
  assert.throws(() => buildManifest(pkg, { dirName: 'p' }), /symlinks/)
})
