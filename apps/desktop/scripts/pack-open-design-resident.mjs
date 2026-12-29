// Packs Open Design as an Agent24 on-demand resident service (COMPONENT-SPEC-v1
// 甲.3 / 甲.5 / 乙.5): one tar.gz with its own Node, loaded by the kernel's generic
// component mechanism (rust/crates/agent24-components: lock.rs, install.rs,
// integrity.rs, sign.rs). darwin-arm64 only.
//
// The generic mechanism requires: only regular files (no symlinks), the unpacked
// file set equals the lock's `assets.<platform>.files`, only `executables` are
// executable, `run` starts `executables[0]`, every executable carries our Team ID
// and hardened runtime. Sizes are capped (today: 512 MiB packed, 1 GiB unpacked).
//
// Stages (each runnable alone, all state lives under --work):
//
//   stage     copy app/ open-design/ open-design-web-standalone/ from an Open Design
//             packaged Resources directory into <work>/pkg/open-design-<ver>/, and
//             make sure app/prebundled/agent24-resident.{cjs,mjs} is there
//   flatten   replace the pnpm symlinks of the web standalone with real directories
//   slim      drop source maps, other platforms' binaries and Electron-only files
//   node      download the pinned official Node and put bin/node into the package
//   native    rebuild better-sqlite3 for that Node's ABI (from the pinned npm tarball)
//   manifest  list every file, the executables (Mach-O executables, bin/node first)
//             and the files to sign (executables and Mach-O libraries)
//   sign      (release session only) codesign every Mach-O; `--dry-run` prints argv
//   notarize  (release session only) notarytool submit a zip of the package tree
//   pack      deterministic tar.gz of exactly the manifest's files
//   lock      draft locks/open-design.lock.json for the packed tar.gz
//   all       stage flatten slim node native manifest pack lock (unsigned)
//
//   node pack-open-design-resident.mjs <stage> --work <dir> [options]
//     --resources <dir>      Open Design packaged Resources (stage)
//     --resident-dist <dir>  Open Design apps/packaged/dist with agent24-resident.* (stage)
//     --without-opencode     drop the bundled opencode agent (slim)
//     --source-commit <sha>  Open Design commit the package is built from (lock)
//     --tag <tag>            release tag for the asset url placeholder (lock)
//     --version <v>          lock version (default v<Open Design version>)
//     --identity <id> --dry-run                    (sign)
//     --keychain-profile <profile>                 (notarize)
//
// Signing and notarizing are NOT part of `all`: they need the Developer ID key and the
// notary profile and run in the release session. The order there is
//   all-but-pack → sign → manifest → pack → lock → notarize
// (signing rewrites Mach-O bytes, so pack and lock come after it; the notarized zip is
// made from the same tree and does not change any byte).

import { execFile, execFileSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { Readable } from 'node:stream'
import { pipeline } from 'node:stream/promises'
import { pathToFileURL } from 'node:url'
import { promisify } from 'node:util'
import zlib from 'node:zlib'

import {
  EXPECTED_TEAM_ID,
  classifyMachO,
  codesignOutputHasRuntimeFlag,
  codesignVerifyArgs,
  entitlementsTextHasJit,
  teamIdFromIdentity,
  teamIdRequirement,
} from './open-design-mac-release.mjs'
import { OPEN_DESIGN_PIN_VERSION } from './pack-open-design-component.mjs'
import { openDesignNativeProbeSource } from './rebuild-open-design-native.mjs'

const execFileAsync = promisify(execFile)

export const PLATFORM = 'darwin-arm64'
export const RESOURCE_TREES = ['app', 'open-design', 'open-design-web-standalone']
export const RESIDENT_ENTRY_FILES = ['agent24-resident.cjs', 'agent24-resident.mjs']
export const WEB_STANDALONE = 'open-design-web-standalone'

// Open Design's engines field is `node: ~24`; 24.x is the current LTS line (Krypton).
// The digest is the official SHASUMS256.txt entry for this file.
export const NODE_VERSION = '24.24.0'
export const NODE_DIST = {
  name: `node-v${NODE_VERSION}-darwin-arm64.tar.gz`,
  url: `https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-darwin-arm64.tar.gz`,
  sha256: 'a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14',
}

// Same version Open Design pins; integrity is pnpm-lock.yaml's entry for it.
export const BETTER_SQLITE3 = {
  version: '12.10.0',
  url: 'https://registry.npmjs.org/better-sqlite3/-/better-sqlite3-12.10.0.tgz',
  integrity: 'sha512-CyzaZRQKyHkB2ZInfTTl2nvT33EbDpjkLEbE8/Zck3Ll6O0qqvuGdrJ45HgtH+HykRg88ITY3AdreBGN70aBSQ==',
}

export const OPENCODE_DIR = 'open-design/bin/libexec/opencode'
/** Executables that need JIT: node (V8) and opencode (bun / JavaScriptCore). */
export const JIT_EXECUTABLES = ['bin/node', `${OPENCODE_DIR}/opencode`]
export const JIT_ENTITLEMENTS_PLIST = `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.cs.allow-jit</key>
  <true/>
  <key>com.apple.security.cs.allow-unsigned-executable-memory</key>
  <true/>
</dict>
</plist>
`

export const LIMITS = { packedBytes: 512 * 1024 * 1024, unpackedBytes: 1024 * 1024 * 1024 }
export const LOCK_REPO = 'https://github.com/iDoris-ai/open-design-agent24'
// Fixed tar metadata so the same tree always packs to the same bytes.
export const TAR_MTIME = 1577836800 // 2020-01-01T00:00:00Z

// `-e` code without `{` or `}`: lock.rs refuses any `{...}` in run.args that is not
// {port}, {data_dir} or {content_files}. Under `node -e code -- a b` process.argv is
// [node, a, b] (no script slot), and the resident entry reads process.argv.slice(2),
// so the entry path is put into argv[1] first: the entry then sees exactly what
// `node <root>/app/prebundled/agent24-resident.cjs --port=.. --data-dir=..` gives it.
export const RESIDENT_EVAL =
  "process.argv.splice(1,0,require('path').join(process.execPath,'..','..','app','prebundled','agent24-resident.cjs'));require(process.argv[1])"

// ---------------------------------------------------------------------------
// layout and small helpers

export function packageDirName(odVersion) {
  return `open-design-${odVersion}`
}

export function layout(work, odVersion = OPEN_DESIGN_PIN_VERSION) {
  const dirName = packageDirName(odVersion)
  return {
    work,
    dirName,
    pkg: path.join(work, 'pkg', dirName),
    cache: path.join(work, 'cache'),
    build: path.join(work, 'build'),
    out: path.join(work, 'out'),
    report: path.join(work, 'report.json'),
    manifest: path.join(work, 'out', 'manifest.json'),
  }
}

function posix(p) {
  return p.split(path.sep).join('/')
}

function log(line) {
  process.stdout.write(`${line}\n`)
}

export function sha256File(file) {
  const hash = crypto.createHash('sha256')
  const fd = fs.openSync(file, 'r')
  const buf = Buffer.allocUnsafe(1024 * 1024)
  try {
    for (;;) {
      const n = fs.readSync(fd, buf, 0, buf.length, null)
      if (n === 0) break
      hash.update(n === buf.length ? buf : buf.subarray(0, n))
    }
  } finally {
    fs.closeSync(fd)
  }
  return hash.digest('hex')
}

/** Every entry under `root`, never following symlinks. */
export function walk(root) {
  const files = []
  const symlinks = []
  const other = []
  const visit = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name)
      if (entry.isSymbolicLink()) symlinks.push(full)
      else if (entry.isDirectory()) visit(full)
      else if (entry.isFile()) files.push(full)
      else other.push(full)
    }
  }
  visit(root)
  return { files, symlinks, other }
}

export function measure(root) {
  const { files, symlinks } = walk(root)
  let bytes = 0
  for (const f of files) bytes += fs.statSync(f).size
  return { files: files.length, bytes, symlinks: symlinks.length }
}

function recordStage(paths, stage, extra = {}) {
  const report = fs.existsSync(paths.report) ? JSON.parse(fs.readFileSync(paths.report, 'utf8')) : { stages: [] }
  const entry = { stage, ...measure(paths.pkg), ...extra }
  report.stages = report.stages.filter((s) => s.stage !== stage)
  report.stages.push(entry)
  fs.mkdirSync(path.dirname(paths.report), { recursive: true })
  fs.writeFileSync(paths.report, `${JSON.stringify(report, null, 2)}\n`)
  log(`[${stage}] files=${entry.files} bytes=${entry.bytes} symlinks=${entry.symlinks}`)
  return entry
}

function requireDir(dir, label) {
  if (!fs.statSync(dir, { throwIfNoEntry: false })?.isDirectory()) throw new Error(`${label} is missing: ${dir}`)
}

function requireFile(file, label) {
  if (!fs.statSync(file, { throwIfNoEntry: false })?.isFile()) throw new Error(`${label} is missing: ${file}`)
}

// ---------------------------------------------------------------------------
// stage

export function stageResources({ resources, pkg, residentDist, odVersion = OPEN_DESIGN_PIN_VERSION }) {
  if (!resources || !path.isAbsolute(resources)) throw new Error('--resources must be an absolute path')
  const source = fs.realpathSync(resources)
  for (const tree of RESOURCE_TREES) {
    const st = fs.lstatSync(path.join(source, tree), { throwIfNoEntry: false })
    if (!st?.isDirectory() || st.isSymbolicLink()) throw new Error(`Open Design resource tree is missing: ${tree}`)
  }
  const manifest = JSON.parse(fs.readFileSync(path.join(source, 'app', 'package.json'), 'utf8'))
  if (manifest.version !== odVersion) {
    throw new Error(`Open Design resources are ${manifest.version}, expected ${odVersion}`)
  }
  fs.rmSync(pkg, { recursive: true, force: true })
  fs.mkdirSync(pkg, { recursive: true })
  for (const tree of RESOURCE_TREES) {
    fs.cpSync(path.join(source, tree), path.join(pkg, tree), {
      recursive: true,
      errorOnExist: true,
      force: false,
      verbatimSymlinks: true,
    })
  }
  const prebundled = path.join(pkg, 'app', 'prebundled')
  if (residentDist) {
    // Until tools-pack copies the resident entry (tools/pack/src/resources/index.ts),
    // take it from the Open Design workspace build: apps/packaged/dist.
    for (const file of RESIDENT_ENTRY_FILES) {
      const from = path.join(residentDist, file)
      requireFile(from, 'Open Design resident entry')
      fs.copyFileSync(from, path.join(prebundled, file))
    }
  }
  for (const file of RESIDENT_ENTRY_FILES) requireFile(path.join(prebundled, file), 'app/prebundled resident entry')
}

// ---------------------------------------------------------------------------
// flatten: pnpm `node_modules/<pkg> -> .pnpm/<id>/node_modules/<pkg>` becomes a real
// directory. Each package's own dependencies are the siblings of its real directory
// in .pnpm/<id>/node_modules/; a dependency that resolves to the same .pnpm package
// at the top level stays shared, anything else is nested under
// <pkg>/node_modules/<dep>. Then .pnpm is deleted. Packages that nobody links (e.g. a
// second sharp only reachable through .pnpm/node_modules hoisting) disappear with it.

function linkEntries(nodeModules) {
  const links = []
  if (!fs.existsSync(nodeModules)) return links
  for (const entry of fs.readdirSync(nodeModules, { withFileTypes: true })) {
    if (entry.name === '.pnpm' || entry.name === '.bin') continue
    const full = path.join(nodeModules, entry.name)
    if (entry.name.startsWith('@') && entry.isDirectory()) {
      for (const scoped of fs.readdirSync(full, { withFileTypes: true })) {
        if (scoped.isSymbolicLink()) links.push({ name: `${entry.name}/${scoped.name}`, link: path.join(full, scoped.name) })
      }
    } else if (entry.isSymbolicLink()) {
      links.push({ name: entry.name, link: full })
    }
  }
  return links
}

function insideDir(dir, target) {
  return target === dir || target.startsWith(`${dir}${path.sep}`)
}

/** `real` is `.pnpm/<id>/node_modules/<name>`; returns `.pnpm/<id>/node_modules`. */
function pnpmSiblingsDir(real, name) {
  let dir = real
  for (let i = 0; i < name.split('/').length; i++) dir = path.dirname(dir)
  return dir
}

export function flattenPnpm(webRoot) {
  const pnpmDir = path.join(webRoot, 'node_modules', '.pnpm')
  requireDir(pnpmDir, 'pnpm store of the web standalone')
  const pnpmReal = fs.realpathSync(pnpmDir)
  const consumers = []
  const findConsumers = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.isSymbolicLink()) continue
      const full = path.join(dir, entry.name)
      if (full === path.join(webRoot, 'node_modules')) continue
      if (entry.name === 'node_modules') {
        if (linkEntries(full).length > 0) consumers.push(full)
        continue
      }
      findConsumers(full)
    }
  }
  findConsumers(webRoot)

  let materialized = 0
  let nested = 0
  // dest: where the package goes; real: its directory in .pnpm; name: package name;
  // scope: name -> real path of what the enclosing node_modules chain already provides.
  const materialize = (dest, real, name, provided, depth) => {
    if (depth > 32) throw new Error(`pnpm dependency chain too deep at ${name}`)
    if (!insideDir(pnpmReal, real)) throw new Error(`pnpm link escapes the store: ${name} -> ${real}`)
    fs.rmSync(dest, { recursive: true, force: true })
    fs.mkdirSync(path.dirname(dest), { recursive: true })
    fs.cpSync(real, dest, { recursive: true, verbatimSymlinks: true, errorOnExist: true, force: false })
    const inner = walk(dest)
    if (inner.symlinks.length > 0 || inner.other.length > 0) {
      throw new Error(`package ${name} contains symlinks or special files: ${inner.symlinks[0] ?? inner.other[0]}`)
    }
    materialized += 1
    const deps = linkEntries(pnpmSiblingsDir(real, name)).filter((d) => d.name !== name)
    const scope = new Map(provided)
    const pending = []
    for (const dep of deps) {
      const depReal = fs.realpathSync(dep.link)
      if (scope.get(dep.name) !== depReal) {
        scope.set(dep.name, depReal)
        pending.push({ dep, depReal })
      }
    }
    for (const { dep, depReal } of pending) {
      nested += 1
      materialize(path.join(dest, 'node_modules', dep.name), depReal, dep.name, scope, depth + 1)
    }
  }

  for (const nodeModules of consumers) {
    const links = linkEntries(nodeModules).map(({ name, link }) => ({ name, link, real: fs.realpathSync(link) }))
    const provided = new Map(links.map(({ name, real }) => [name, real]))
    for (const { name, link, real } of links) materialize(link, real, name, provided, 0)
  }
  fs.rmSync(pnpmDir, { recursive: true, force: true })
  const topNodeModules = path.join(webRoot, 'node_modules')
  if (fs.existsSync(topNodeModules) && fs.readdirSync(topNodeModules).length === 0) fs.rmdirSync(topNodeModules)
  const left = walk(webRoot)
  if (left.symlinks.length > 0) throw new Error(`symlinks left after flatten: ${left.symlinks.slice(0, 5).join(', ')}`)
  return { consumers: consumers.map((c) => posix(path.relative(webRoot, c))), materialized, nested }
}

export function assertNoSymlinks(root) {
  const { symlinks, other } = walk(root)
  if (symlinks.length > 0) throw new Error(`package contains symlinks: ${symlinks.slice(0, 5).join(', ')}`)
  if (other.length > 0) throw new Error(`package contains special files: ${other.slice(0, 5).join(', ')}`)
}

// ---------------------------------------------------------------------------
// slim. Every rule says why the path is never loaded by the resident entry.

export const SLIM_RULES = [
  {
    paths: [
      'app/node_modules/onnxruntime-node/bin/napi-v3/linux',
      'app/node_modules/onnxruntime-node/bin/napi-v3/win32',
      'app/node_modules/onnxruntime-node/bin/napi-v3/darwin/x64',
    ],
    why: 'onnxruntime-node loads bin/napi-v3/<platform>/<arch>/ only; darwin-arm64 is kept',
  },
  {
    glob: { dir: 'app/node_modules/node-pty/prebuilds', keep: ['darwin-arm64'] },
    why: 'node-pty loads prebuilds/<platform>-<arch>/ only; darwin-arm64 is kept',
  },
  {
    paths: ['app/node_modules/esbuild/bin/esbuild'],
    why: 'install-time copy of @esbuild/darwin-arm64/bin/esbuild for the esbuild CLI; the JS API (lib/main.js generateBinPath) resolves @esbuild/darwin-arm64 and nothing spawns the CLI',
  },
  {
    paths: ['app/main.cjs', 'app/preload.cjs', 'app/prebundled/packaged-main.mjs'],
    why: 'Electron main process and preload of the Open Design desktop app; the resident entry starts the daemon and web sidecars directly',
  },
  {
    paths: ['app/prebundled/agent24-headless.cjs', 'app/prebundled/agent24-headless.mjs'],
    why: 'the Electron-hosted Agent24 entry (--config) used by the 0.7.x desktop; this package runs agent24-resident',
  },
  {
    paths: [
      'app/node_modules/@open-design/web',
      'app/node_modules/next',
      'app/node_modules/@next',
      'app/node_modules/openai',
      'app/node_modules/react',
      'app/node_modules/react-dom',
    ],
    why: 'removed by the old release-mac.sh too: the web UI runs from open-design-web-standalone',
  },
]

export const OPENCODE_RULE = {
  paths: [OPENCODE_DIR],
  why: '--without-opencode: the bundled opencode agent (bun) is optional; Open Design runs without it',
}

function removeTracked(root, relative, removed) {
  const full = path.join(root, relative)
  const st = fs.lstatSync(full, { throwIfNoEntry: false })
  if (!st) return
  const m = st.isDirectory() ? measure(full) : { files: 1, bytes: st.size }
  fs.rmSync(full, { recursive: true, force: true })
  removed.push({ path: relative, files: m.files, bytes: m.bytes })
}

export function slimPackage(pkg, { withoutOpencode = false } = {}) {
  const removed = []
  const rules = withoutOpencode ? [...SLIM_RULES, OPENCODE_RULE] : SLIM_RULES
  for (const rule of rules) {
    const before = removed.length
    for (const relative of rule.paths ?? []) removeTracked(pkg, relative, removed)
    if (rule.glob) {
      const dir = path.join(pkg, rule.glob.dir)
      if (fs.existsSync(dir)) {
        for (const name of fs.readdirSync(dir).sort()) {
          if (!rule.glob.keep.includes(name)) removeTracked(pkg, `${rule.glob.dir}/${name}`, removed)
        }
      }
    }
    for (const item of removed.slice(before)) item.why = rule.why
  }
  // Source maps: only devtools read them; nothing at runtime requires a .map file.
  let maps = 0
  let mapBytes = 0
  for (const file of walk(pkg).files) {
    if (file.endsWith('.map')) {
      mapBytes += fs.statSync(file).size
      fs.rmSync(file)
      maps += 1
    }
  }
  removed.push({ path: '**/*.map', files: maps, bytes: mapBytes, why: 'source maps are read by devtools only' })
  pruneEmptyDirs(pkg)
  return removed
}

/** The kernel refuses empty directories after install; a tar of files only has none,
 * but keep the staged tree the same shape as what will be unpacked. */
export function pruneEmptyDirs(root) {
  const visit = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (entry.isDirectory()) visit(path.join(dir, entry.name))
    }
    if (dir !== root && fs.readdirSync(dir).length === 0) fs.rmdirSync(dir)
  }
  visit(root)
}

// ---------------------------------------------------------------------------
// downloads

async function download(url, dest) {
  const response = await fetch(url, { redirect: 'follow' })
  if (!response.ok || !response.body) throw new Error(`download failed: ${url} -> HTTP ${response.status}`)
  const tmp = `${dest}.part-${process.pid}`
  await pipeline(Readable.fromWeb(response.body), fs.createWriteStream(tmp))
  fs.renameSync(tmp, dest)
}

async function fetchPinned(url, dest, check) {
  fs.mkdirSync(path.dirname(dest), { recursive: true })
  if (fs.existsSync(dest) && check(dest)) return dest
  fs.rmSync(dest, { force: true })
  log(`downloading ${url}`)
  await download(url, dest)
  if (!check(dest)) {
    fs.rmSync(dest, { force: true })
    throw new Error(`digest mismatch for ${url}`)
  }
  return dest
}

function sriMatches(file, integrity) {
  const [algo, expected] = integrity.split('-', 2)
  return crypto.createHash(algo).update(fs.readFileSync(file)).digest('base64') === expected
}

/** Downloads, verifies and unpacks the pinned Node; returns its directory. */
export async function ensureNodeDist(cache) {
  const tarball = await fetchPinned(NODE_DIST.url, path.join(cache, NODE_DIST.name), (f) => sha256File(f) === NODE_DIST.sha256)
  const dir = path.join(cache, NODE_DIST.name.replace(/\.tar\.gz$/, ''))
  if (!fs.existsSync(path.join(dir, 'bin', 'node'))) {
    fs.rmSync(dir, { recursive: true, force: true })
    execFileSync('tar', ['-xzf', tarball, '-C', cache])
  }
  requireFile(path.join(dir, 'bin', 'node'), 'node binary in the official tarball')
  return dir
}

export async function addNode({ pkg, cache }) {
  const nodeDir = await ensureNodeDist(cache)
  const dest = path.join(pkg, 'bin', 'node')
  fs.mkdirSync(path.dirname(dest), { recursive: true })
  fs.copyFileSync(path.join(nodeDir, 'bin', 'node'), dest)
  fs.chmodSync(dest, 0o755)
  // Node's license travels with its binary.
  fs.copyFileSync(path.join(nodeDir, 'LICENSE'), path.join(pkg, 'bin', 'node.LICENSE'))
  const version = execFileSync(dest, ['--version'], { encoding: 'utf8', env: { PATH: '/usr/bin:/bin' } }).trim()
  if (version !== `v${NODE_VERSION}`) throw new Error(`bundled node reports ${version}, expected v${NODE_VERSION}`)
  return { nodeDir, version }
}

// ---------------------------------------------------------------------------
// native: better-sqlite3 for the bundled Node's ABI. The old flow's V8 adapter
// (open-design-native-v8.mjs) only exists for Electron 45's V8 15; Node 24 ships V8
// 13.6, where the pinned 12.10.0 sources build unchanged, so no patch is applied.

export async function rebuildNative({ pkg, cache, build }) {
  const nodeDir = await ensureNodeDist(cache)
  const nodeBin = path.join(nodeDir, 'bin', 'node')
  const nodeGyp = path.join(nodeDir, 'lib', 'node_modules', 'npm', 'node_modules', 'node-gyp', 'bin', 'node-gyp.js')
  requireFile(nodeGyp, 'node-gyp shipped with the pinned Node')
  const tarball = await fetchPinned(
    BETTER_SQLITE3.url,
    path.join(cache, `better-sqlite3-${BETTER_SQLITE3.version}.tgz`),
    (f) => sriMatches(f, BETTER_SQLITE3.integrity),
  )
  const staged = path.join(pkg, 'app', 'node_modules', 'better-sqlite3')
  const stagedManifest = JSON.parse(fs.readFileSync(path.join(staged, 'package.json'), 'utf8'))
  if (stagedManifest.version !== BETTER_SQLITE3.version) {
    throw new Error(`staged better-sqlite3 is ${stagedManifest.version}, expected ${BETTER_SQLITE3.version}`)
  }
  const source = path.join(build, 'better-sqlite3')
  fs.rmSync(source, { recursive: true, force: true })
  fs.mkdirSync(source, { recursive: true })
  execFileSync('tar', ['-xzf', tarball, '-C', source, '--strip-components=1'])
  const env = {
    PATH: `${path.join(nodeDir, 'bin')}:/usr/bin:/bin:/usr/sbin:/sbin`,
    HOME: build,
    TMPDIR: build,
    LANG: 'en_US.UTF-8',
  }
  execFileSync(nodeBin, [nodeGyp, 'rebuild', '--release', `--nodedir=${nodeDir}`, '--jobs=4'], {
    cwd: source,
    env,
    stdio: ['ignore', 'pipe', 'inherit'],
    maxBuffer: 64 * 1024 * 1024,
  })
  const built = path.join(source, 'build', 'Release', 'better_sqlite3.node')
  requireFile(built, 'rebuilt better_sqlite3.node')
  const dest = path.join(staged, 'build', 'Release', 'better_sqlite3.node')
  fs.mkdirSync(path.dirname(dest), { recursive: true })
  fs.copyFileSync(built, dest)
  // File-backed write, close, reopen read-only, with the package's own node.
  const probeTmp = fs.mkdtempSync(path.join(build, 'probe-'))
  try {
    execFileSync(path.join(pkg, 'bin', 'node'), ['-e', openDesignNativeProbeSource()], {
      cwd: path.join(pkg, 'app'),
      env: { PATH: '/usr/bin:/bin', HOME: probeTmp, TMPDIR: probeTmp, LANG: 'en_US.UTF-8' },
      stdio: ['ignore', 'pipe', 'pipe'],
    })
  } finally {
    fs.rmSync(probeTmp, { recursive: true, force: true })
  }
  return { module: posix(path.relative(pkg, dest)), abi: execFileSync(nodeBin, ['-p', 'process.versions.modules'], { encoding: 'utf8', env }).trim() }
}

// ---------------------------------------------------------------------------
// manifest

export function buildManifest(pkg, { dirName }) {
  assertNoSymlinks(pkg)
  const files = walk(pkg).files.map((f) => posix(path.relative(pkg, f))).sort()
  const executables = []
  const libraries = []
  for (const rel of files) {
    const kind = classifyMachO(path.join(pkg, rel))?.kind
    if (kind === 'executable') executables.push(rel)
    else if (kind === 'library') libraries.push(rel)
  }
  if (!executables.includes('bin/node')) throw new Error('package has no bin/node executable')
  const orderedExecutables = ['bin/node', ...executables.filter((e) => e !== 'bin/node')]
  let bytes = 0
  for (const rel of files) bytes += fs.statSync(path.join(pkg, rel)).size
  const prefix = (rel) => `${dirName}/${rel}`
  for (const rel of files) ustarNameFields(prefix(rel)) // throws when a path cannot be stored
  return {
    dirName,
    unpackedBytes: bytes,
    files: files.map(prefix),
    executables: orderedExecutables.map(prefix),
    sign: [
      ...orderedExecutables.map((rel) => ({ path: prefix(rel), kind: 'executable', jit: JIT_EXECUTABLES.includes(rel) })),
      ...libraries.map((rel) => ({ path: prefix(rel), kind: 'library', jit: false })),
    ],
  }
}

// ---------------------------------------------------------------------------
// sign / notarize (release session only; never run by `all`)

/** codesign argv per Mach-O: hardened runtime and secure timestamp for all; JIT
 * entitlements only for node and opencode; never disable-library-validation, so every
 * .node/.dylib must carry the same Team ID (they are all in the list). Libraries are
 * signed before executables. */
export function signPlan(manifest, { pkgParent, identity, entitlements }) {
  const ordered = [...manifest.sign.filter((s) => s.kind === 'library'), ...manifest.sign.filter((s) => s.kind === 'executable')]
  return ordered.map((item) => {
    const file = path.join(pkgParent, item.path)
    const args = ['--force', '--sign', identity, '--options', 'runtime', '--timestamp']
    if (item.jit) args.push('--entitlements', entitlements)
    args.push(file)
    return { ...item, file, args }
  })
}

export async function signPackage({ manifest, pkgParent, identity, entitlements, runCommand = execFileAsync, dryRun = false }) {
  if (!dryRun) {
    const team = teamIdFromIdentity(identity)
    if (team !== EXPECTED_TEAM_ID) throw new Error(`signing identity must be Team ${EXPECTED_TEAM_ID}, got ${identity}`)
  }
  fs.mkdirSync(path.dirname(entitlements), { recursive: true })
  fs.writeFileSync(entitlements, JIT_ENTITLEMENTS_PLIST)
  const plan = signPlan(manifest, { pkgParent, identity, entitlements })
  if (dryRun) return plan
  const requirement = teamIdRequirement(EXPECTED_TEAM_ID)
  for (const step of plan) {
    await runCommand('codesign', step.args)
    await runCommand('codesign', codesignVerifyArgs(step.file, { requirement }))
    const described = await runCommand('codesign', ['-dv', step.file])
    if (!codesignOutputHasRuntimeFlag(`${described?.stderr ?? ''}\n${described?.stdout ?? ''}`)) {
      throw new Error(`${step.path} is missing the hardened runtime flag`)
    }
    const ent = await runCommand('codesign', ['-d', '--entitlements', ':-', step.file])
    if (!step.jit && entitlementsTextHasJit(`${ent?.stdout ?? ''}`)) throw new Error(`${step.path} unexpectedly has JIT entitlements`)
  }
  return plan
}

/** Loose Mach-O files cannot be stapled; submitting registers their cdhashes so a
 * copy downloaded by a browser (quarantined) passes Gatekeeper too. */
export async function notarizePackage({ pkg, work, keychainProfile, runCommand = execFileAsync }) {
  if (!keychainProfile) throw new Error('--keychain-profile is required')
  const zip = path.join(work, 'out', 'notarize.zip')
  fs.rmSync(zip, { force: true })
  await runCommand('ditto', ['-c', '-k', '--keepParent', '--sequesterRsrc', pkg, zip])
  const { stdout } = await runCommand('xcrun', ['notarytool', 'submit', zip, '--keychain-profile', keychainProfile, '--wait', '--output-format', 'json'])
  const result = JSON.parse(stdout)
  fs.rmSync(zip, { force: true })
  if (result.status !== 'Accepted') throw new Error(`notarization ${result.id}: ${result.status}`)
  return result
}

// ---------------------------------------------------------------------------
// pack: ustar, regular files only, sorted, uid/gid 0, fixed mtime, 0755 for the
// executables and 0644 otherwise. No PAX records (install.rs only accepts time and
// provenance keys), so every path must fit ustar's prefix(155)/name(100) split.

export function ustarNameFields(name) {
  const bytes = Buffer.byteLength(name)
  if (bytes <= 100) return { name, prefix: '' }
  for (let i = name.length - 1; i > 0; i--) {
    if (name[i] !== '/') continue
    const prefix = name.slice(0, i)
    const rest = name.slice(i + 1)
    if (Buffer.byteLength(prefix) <= 155 && Buffer.byteLength(rest) <= 100 && rest.length > 0) return { name: rest, prefix }
  }
  throw new Error(`path does not fit a ustar header: ${name}`)
}

function octal(value, width) {
  return `${value.toString(8).padStart(width - 1, '0')}\0`
}

export function tarHeader(name, size, mode) {
  const header = Buffer.alloc(512)
  const fields = ustarNameFields(name)
  header.write(fields.name, 0, 100, 'utf8')
  header.write(octal(mode, 8), 100, 8, 'ascii')
  header.write(octal(0, 8), 108, 8, 'ascii')
  header.write(octal(0, 8), 116, 8, 'ascii')
  if (size >= 8 ** 11) throw new Error(`file too large for ustar: ${name}`)
  header.write(octal(size, 12), 124, 12, 'ascii')
  header.write(octal(TAR_MTIME, 12), 136, 12, 'ascii')
  header.write('        ', 148, 8, 'ascii')
  header.write('0', 156, 1, 'ascii')
  header.write('ustar\0', 257, 6, 'ascii')
  header.write('00', 263, 2, 'ascii')
  header.write(fields.prefix, 345, 155, 'utf8')
  let sum = 0
  for (const byte of header) sum += byte
  header.write(`${sum.toString(8).padStart(6, '0')}\0 `, 148, 8, 'ascii')
  return header
}

export async function packTar({ pkgParent, manifest, out }) {
  const executables = new Set(manifest.executables)
  async function* entries() {
    const buf = Buffer.allocUnsafe(1024 * 1024)
    for (const name of manifest.files) {
      const file = path.join(pkgParent, name)
      const st = fs.lstatSync(file)
      if (!st.isFile()) throw new Error(`not a regular file: ${name}`)
      yield tarHeader(name, st.size, executables.has(name) ? 0o755 : 0o644)
      const fd = fs.openSync(file, 'r')
      let left = st.size
      try {
        while (left > 0) {
          const n = fs.readSync(fd, buf, 0, Math.min(buf.length, left), null)
          if (n === 0) throw new Error(`file shrank while packing: ${name}`)
          left -= n
          yield Buffer.from(buf.subarray(0, n))
        }
      } finally {
        fs.closeSync(fd)
      }
      const pad = (512 - (st.size % 512)) % 512
      if (pad) yield Buffer.alloc(pad)
    }
    yield Buffer.alloc(1024)
  }
  fs.mkdirSync(path.dirname(out), { recursive: true })
  const tmp = `${out}.tmp-${process.pid}`
  await pipeline(Readable.from(entries()), zlib.createGzip({ level: 9 }), fs.createWriteStream(tmp))
  fs.renameSync(tmp, out)
  return { path: out, bytes: fs.statSync(out).size, sha256: sha256File(out) }
}

/** Members of a tar.gz: [{ name, mode, size, type }]. Small reader for self-checks. */
export function readTarMembers(file) {
  const data = zlib.gunzipSync(fs.readFileSync(file), { maxOutputLength: 2 ** 32 - 1 })
  const members = []
  let offset = 0
  while (offset + 512 <= data.length) {
    const header = data.subarray(offset, offset + 512)
    if (header.every((b) => b === 0)) break
    const str = (start, len) => header.subarray(start, start + len).toString('utf8').replace(/\0.*$/s, '')
    const name = str(0, 100)
    const prefix = str(345, 155)
    const size = parseInt(str(124, 12).trim() || '0', 8)
    members.push({
      name: prefix ? `${prefix}/${name}` : name,
      mode: parseInt(str(100, 8).trim(), 8),
      size,
      type: String.fromCharCode(header[156] || 48),
      uid: parseInt(str(108, 8).trim(), 8),
      gid: parseInt(str(116, 8).trim(), 8),
      mtime: parseInt(str(136, 12).trim(), 8),
    })
    offset += 512 + Math.ceil(size / 512) * 512
  }
  return members
}

export function verifyTarAgainstManifest(tarFile, manifest) {
  const members = readTarMembers(tarFile)
  const names = members.map((m) => m.name)
  if (JSON.stringify(names) !== JSON.stringify(manifest.files)) throw new Error('tar members differ from the manifest files')
  const executables = new Set(manifest.executables)
  for (const m of members) {
    if (m.type !== '0') throw new Error(`tar member is not a regular file: ${m.name}`)
    const want = executables.has(m.name) ? 0o755 : 0o644
    if (m.mode !== want) throw new Error(`tar member ${m.name} has mode ${m.mode.toString(8)}`)
  }
  return members.length
}

// ---------------------------------------------------------------------------
// lock draft (field names and values per rust/crates/agent24-components/src/lock.rs)

export function assetName(odVersion) {
  return `open-design-${odVersion}-${PLATFORM}.tar.gz`
}

export function buildLockDraft({ manifest, tar, odVersion, version = `v${odVersion}`, sourceCommit, tag = version }) {
  if (!/^[0-9a-f]{40}$/.test(sourceCommit ?? '')) throw new Error('--source-commit must be a 40-character lowercase sha')
  const name = path.basename(tar.path)
  return {
    schema: 2,
    id: 'open-design',
    version,
    source: { repo: LOCK_REPO, commit: sourceCommit },
    signing: { macos_team_id: EXPECTED_TEAM_ID, notarized: true },
    assets: {
      [PLATFORM]: {
        name,
        url: `${LOCK_REPO}/releases/download/${tag}/${name}`,
        bytes: tar.bytes,
        sha256: tar.sha256,
        files: manifest.files,
        executables: manifest.executables,
      },
    },
    run: {
      form: 'resident',
      args: ['-e', RESIDENT_EVAL, '--', '--port={port}', '--data-dir={data_dir}'],
      ready_http_path: '/api/ready',
    },
    stop_grace_ms: 15000,
    ui: { path: '/' },
    start: 'on_demand',
    provides: [],
    requires: { kernel: [], operations: [] },
  }
}

/** The same structural checks lock.rs applies to these fields (no cargo needed). */
export function checkLockDraft(lock) {
  const asset = lock.assets[PLATFORM]
  const seen = new Set()
  for (const f of asset.files) {
    if (seen.has(f) || f === '' || f.startsWith('/') || f.includes('\\') || f.split('/').some((s) => s === '' || s === '.' || s === '..')) {
      throw new Error(`unsafe or duplicate lock file path: ${f}`)
    }
    seen.add(f)
  }
  if (asset.executables.length === 0) throw new Error('lock has no executables')
  for (const e of asset.executables) if (!seen.has(e)) throw new Error(`executable not in files: ${e}`)
  if (new Set(asset.executables).size !== asset.executables.length) throw new Error('duplicate executable')
  for (const arg of lock.run.args) {
    for (const m of arg.matchAll(/\{[^}]*\}/g)) {
      if (!['{port}', '{data_dir}', '{content_files}'].includes(m[0])) throw new Error(`run.args template ${m[0]} would be refused`)
    }
  }
  if (!/^[0-9a-f]{64}$/.test(asset.sha256) || !(asset.bytes > 0)) throw new Error('asset digest/size missing')
  return true
}

// ---------------------------------------------------------------------------
// CLI

export function parseArgs(argv) {
  const [stage, ...rest] = argv
  const opts = { stage, withoutOpencode: false, dryRun: false }
  for (let i = 0; i < rest.length; i++) {
    const arg = rest[i]
    const value = () => {
      const v = rest[++i]
      if (v == null) throw new Error(`${arg} needs a value`)
      return v
    }
    switch (arg) {
      case '--work': opts.work = path.resolve(value()); break
      case '--resources': opts.resources = path.resolve(value()); break
      case '--resident-dist': opts.residentDist = path.resolve(value()); break
      case '--without-opencode': opts.withoutOpencode = true; break
      case '--source-commit': opts.sourceCommit = value(); break
      case '--tag': opts.tag = value(); break
      case '--version': opts.version = value(); break
      case '--od-version': opts.odVersion = value(); break
      case '--identity': opts.identity = value(); break
      case '--keychain-profile': opts.keychainProfile = value(); break
      case '--dry-run': opts.dryRun = true; break
      default: throw new Error(`unknown option ${arg}`)
    }
  }
  if (!opts.work) throw new Error('--work <dir> is required')
  opts.odVersion ??= OPEN_DESIGN_PIN_VERSION
  return opts
}

const STAGES = {
  async stage(opts, paths) {
    stageResources({ resources: opts.resources, pkg: paths.pkg, residentDist: opts.residentDist, odVersion: opts.odVersion })
    recordStage(paths, 'stage')
  },
  async flatten(opts, paths) {
    const result = flattenPnpm(path.join(paths.pkg, WEB_STANDALONE))
    assertNoSymlinks(paths.pkg)
    recordStage(paths, 'flatten', { flatten: result })
  },
  async slim(opts, paths) {
    const removed = slimPackage(paths.pkg, { withoutOpencode: opts.withoutOpencode })
    fs.mkdirSync(paths.out, { recursive: true })
    fs.writeFileSync(path.join(paths.out, 'removed.json'), `${JSON.stringify(removed, null, 2)}\n`)
    recordStage(paths, 'slim', { withoutOpencode: opts.withoutOpencode })
  },
  async node(opts, paths) {
    const { version } = await addNode({ pkg: paths.pkg, cache: paths.cache })
    recordStage(paths, 'node', { node: version })
  },
  async native(opts, paths) {
    const result = await rebuildNative({ pkg: paths.pkg, cache: paths.cache, build: paths.build })
    recordStage(paths, 'native', { native: result })
  },
  async manifest(opts, paths) {
    const manifest = buildManifest(paths.pkg, { dirName: paths.dirName })
    fs.mkdirSync(paths.out, { recursive: true })
    fs.writeFileSync(paths.manifest, `${JSON.stringify(manifest, null, 2)}\n`)
    fs.writeFileSync(path.join(paths.out, 'sign-list.txt'), manifest.sign.map((s) => `${s.kind}${s.jit ? '+jit' : ''}\t${s.path}`).join('\n') + '\n')
    recordStage(paths, 'manifest', { executables: manifest.executables.length, toSign: manifest.sign.length })
  },
  async sign(opts, paths) {
    const manifest = JSON.parse(fs.readFileSync(paths.manifest, 'utf8'))
    const plan = await signPackage({
      manifest,
      pkgParent: path.dirname(paths.pkg),
      identity: opts.identity ?? (opts.dryRun ? '<Developer ID Application identity>' : undefined),
      entitlements: path.join(paths.out, 'jit-entitlements.plist'),
      dryRun: opts.dryRun,
    })
    for (const step of plan) log(`${opts.dryRun ? '[dry-run] ' : ''}codesign ${step.args.join(' ')}`)
  },
  async notarize(opts, paths) {
    const result = await notarizePackage({ pkg: paths.pkg, work: paths.work, keychainProfile: opts.keychainProfile })
    log(`notarized: ${result.id} ${result.status}`)
  },
  async pack(opts, paths) {
    const manifest = JSON.parse(fs.readFileSync(paths.manifest, 'utf8'))
    const tar = await packTar({ pkgParent: path.dirname(paths.pkg), manifest, out: path.join(paths.out, assetName(opts.odVersion)) })
    const members = verifyTarAgainstManifest(tar.path, manifest)
    fs.writeFileSync(path.join(paths.out, 'tar.json'), `${JSON.stringify(tar, null, 2)}\n`)
    recordStage(paths, 'pack', { packedBytes: tar.bytes, sha256: tar.sha256, members })
  },
  async lock(opts, paths) {
    const manifest = JSON.parse(fs.readFileSync(paths.manifest, 'utf8'))
    const tar = JSON.parse(fs.readFileSync(path.join(paths.out, 'tar.json'), 'utf8'))
    if (sha256File(tar.path) !== tar.sha256) throw new Error('tar changed after pack; run pack again')
    const lock = buildLockDraft({ manifest, tar, odVersion: opts.odVersion, version: opts.version, sourceCommit: opts.sourceCommit, tag: opts.tag })
    checkLockDraft(lock)
    const out = path.join(paths.out, 'open-design.lock.json')
    fs.writeFileSync(out, `${JSON.stringify(lock, null, 2)}\n`)
    log(`lock draft: ${out}`)
    log(`packed ${tar.bytes} / ${LIMITS.packedBytes}  unpacked ${manifest.unpackedBytes} / ${LIMITS.unpackedBytes}`)
  },
}

const ALL = ['stage', 'flatten', 'slim', 'node', 'native', 'manifest', 'pack', 'lock']

export async function main(argv) {
  const opts = parseArgs(argv)
  if (process.platform !== 'darwin' || process.arch !== 'arm64') throw new Error('this packer only builds darwin-arm64 on an arm64 Mac')
  const paths = layout(opts.work, opts.odVersion)
  const stages = opts.stage === 'all' ? ALL : [opts.stage]
  for (const name of stages) {
    const run = STAGES[name]
    if (!run) throw new Error(`unknown stage ${name}; one of ${[...Object.keys(STAGES), 'all'].join(', ')}`)
    const started = Date.now()
    await run(opts, paths)
    log(`[${name}] done in ${((Date.now() - started) / 1000).toFixed(1)}s`)
  }
}

if (process.argv[1] != null && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`ERROR: ${error instanceof Error ? error.message : String(error)}\n`)
    process.exit(1)
  })
}
