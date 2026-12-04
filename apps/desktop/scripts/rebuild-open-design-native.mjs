import { execFile, execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { promisify } from 'node:util'

import { checkOpenDesignSource } from './open-design-mac-release.mjs'
import {
  applyBetterSqlite3V8Adapter,
  BETTER_SQLITE3_V8_FILES,
} from './open-design-native-v8.mjs'

const execFileAsync = promisify(execFile)
const BETTER_SQLITE3_VERSION = '12.10.0'
const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const desktopRoot = path.resolve(scriptDir, '..')
const stagedAppRoot = path.join(desktopRoot, '.open-design-resources', 'app')

function requireFile(filePath, label) {
  const stat = fs.statSync(filePath, { throwIfNoEntry: false })
  if (!stat?.isFile()) throw new Error(`${label} is missing: ${filePath}`)
}

function resolveElectronRuntime() {
  const manifestPath = path.join(desktopRoot, 'node_modules', 'electron', 'package.json')
  requireFile(manifestPath, 'Agent24 Electron manifest')
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  const packageRoot = path.dirname(manifestPath)
  const pathFile = path.join(packageRoot, 'path.txt')
  let executable = null
  if (fs.statSync(pathFile, { throwIfNoEntry: false })?.isFile()) {
    const relativeExecutable = fs.readFileSync(pathFile, 'utf8').trim()
    if (relativeExecutable.length > 0) {
      const candidate = path.resolve(packageRoot, 'dist', relativeExecutable)
      if (fs.statSync(candidate, { throwIfNoEntry: false })?.isFile()) executable = candidate
    }
  }
  return { executable, version: manifest.version }
}

async function run(command, args, options = {}) {
  return execFileAsync(command, args, {
    cwd: options.cwd,
    env: options.env ?? process.env,
    maxBuffer: 32 * 1024 * 1024,
  })
}

function fileSha256(filePath) {
  return createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

function assertPinnedSqliteSources(packageRoot) {
  for (const [relative, sums] of Object.entries(BETTER_SQLITE3_V8_FILES)) {
    const sum = fileSha256(path.join(packageRoot, relative))
    if (sum !== sums.original) {
      throw new Error(`Open Design better-sqlite3 ${relative} is not the pinned 12.10.0 source`)
    }
  }
}

// npm's own node-gyp, not a binary checked into the repo. A wrapper is written
// only under the temporary build directory when `node-gyp` is absent from PATH.
function commandOnPath(env, name) {
  const finder = process.platform === 'win32' ? 'where.exe' : '/usr/bin/which'
  try {
    execFileSync(finder, [name], { env, stdio: 'ignore' })
    return true
  } catch {
    return false
  }
}

function withNpmNodeGyp(env, buildSource) {
  if (commandOnPath(env, 'node-gyp')) return env
  const bundled = path.resolve(
    path.dirname(fs.realpathSync(process.execPath)),
    '../lib/node_modules/npm/node_modules/node-gyp/bin/node-gyp.js',
  )
  if (!fs.statSync(bundled, { throwIfNoEntry: false })?.isFile()) {
    throw new Error('node-gyp is not on PATH and npm did not ship one next to this Node')
  }
  const binDir = path.join(buildSource, '.a24-node-gyp')
  fs.mkdirSync(binDir, { recursive: true })
  const wrapper = path.join(binDir, process.platform === 'win32' ? 'node-gyp.cmd' : 'node-gyp')
  if (process.platform === 'win32') {
    fs.writeFileSync(wrapper, `@echo off\r\n"${process.execPath}" "${bundled}" %*\r\n`)
  } else {
    fs.writeFileSync(wrapper, `#!/bin/sh\nexec "${process.execPath}" "${bundled}" "$@"\n`, { mode: 0o755 })
    fs.chmodSync(wrapper, 0o755)
  }
  return { ...env, PATH: `${binDir}${path.delimiter}${env.PATH ?? ''}` }
}

export function hostRuntimeCanProbe(platform, arch) {
  return platform === process.platform && arch === process.arch
}

// File-backed create/insert/update, then close and open again read-only.
// :memory: cannot show that the rebuilt module actually persists.
export function openDesignNativeProbeSource() {
  return [
    "const fs = require('node:fs')",
    "const os = require('node:os')",
    "const path = require('node:path')",
    "const Database = require('better-sqlite3')",
    "const file = path.join(os.tmpdir(), 'agent24-od-native-' + process.pid + '.sqlite')",
    'fs.rmSync(file, { force: true })',
    'const db = new Database(file)',
    "db.exec('CREATE TABLE agent24_od_probe (id INTEGER PRIMARY KEY, note TEXT NOT NULL)')",
    "const inserted = db.prepare('INSERT INTO agent24_od_probe (note) VALUES (?)').run('electron-45')",
    "if (inserted.changes !== 1) throw new Error('Open Design native probe insert failed')",
    "const updated = db.prepare('UPDATE agent24_od_probe SET note = ? WHERE id = ?').run('rewritten', inserted.lastInsertRowid)",
    "if (updated.changes !== 1) throw new Error('Open Design native probe update failed')",
    'db.close()',
    'const again = new Database(file, { readonly: true })',
    "const row = again.prepare('SELECT id, note FROM agent24_od_probe').get()",
    'again.close()',
    'fs.rmSync(file, { force: true })',
    "if (!row || row.id !== 1 || row.note !== 'rewritten') throw new Error('Open Design native probe reopen failed')",
  ].join('; ')
}

function resolveNativeSource() {
  const sourceRootValue = process.env.A24_OPEN_DESIGN_SOURCE_DIR?.trim()
  if (!sourceRootValue || !path.isAbsolute(sourceRootValue)) {
    throw new Error('A24_OPEN_DESIGN_SOURCE_DIR must be an absolute exact Open Design checkout path')
  }
  const sourceRoot = fs.realpathSync(sourceRootValue)
  // Clean porcelain and exact pin. Called before the staged tree is touched,
  // so a dirty checkout fails even when this script is invoked on its own.
  checkOpenDesignSource(sourceRoot)

  const pnpmRoot = path.join(sourceRoot, 'node_modules', '.pnpm')
  const packageRoot = path.join(
    pnpmRoot,
    `better-sqlite3@${BETTER_SQLITE3_VERSION}`,
    'node_modules',
    'better-sqlite3',
  )
  const packagePath = path.join(packageRoot, 'package.json')
  requireFile(packagePath, 'Open Design source better-sqlite3 manifest')
  requireFile(path.join(packageRoot, 'binding.gyp'), 'Open Design source better-sqlite3 binding.gyp')
  const manifest = JSON.parse(fs.readFileSync(packagePath, 'utf8'))
  if (manifest.name !== 'better-sqlite3' || manifest.version !== BETTER_SQLITE3_VERSION) {
    throw new Error('Open Design source better-sqlite3 identity changed')
  }
  if (manifest.scripts?.['build-release'] !== 'node-gyp rebuild --release') {
    throw new Error('Open Design source better-sqlite3 build-release contract changed')
  }
  if (manifest.scripts?.['prebuild-release'] != null || manifest.scripts?.['postbuild-release'] != null) {
    throw new Error('Open Design source better-sqlite3 build-release lifecycle changed')
  }
  return packageRoot
}

export async function rebuildOpenDesignNativeModules() {
  const nativeSource = resolveNativeSource()
  const packagePath = path.join(stagedAppRoot, 'package.json')
  const sqliteManifest = path.join(stagedAppRoot, 'node_modules', 'better-sqlite3', 'package.json')
  requireFile(packagePath, 'staged Open Design package manifest')
  requireFile(sqliteManifest, 'staged Open Design better-sqlite3 manifest')
  const sqliteRoot = path.dirname(sqliteManifest)
  const sqlitePackage = JSON.parse(fs.readFileSync(sqliteManifest, 'utf8'))
  if (sqlitePackage.name !== 'better-sqlite3' || sqlitePackage.version !== BETTER_SQLITE3_VERSION) {
    throw new Error('staged Open Design better-sqlite3 package identity changed')
  }

  const { executable, version } = resolveElectronRuntime()
  const arch = process.env.A24_ELECTRON_ARCH?.trim() || process.arch
  const platform = process.env.A24_ELECTRON_PLATFORM?.trim() || process.platform
  const rebuildEnv = {
    ...process.env,
    npm_config_runtime: 'electron',
    npm_config_target: version,
    npm_config_arch: arch,
    npm_config_target_arch: arch,
    npm_config_platform: platform,
    npm_config_disturl: 'https://electronjs.org/headers',
    npm_config_build_from_source: 'true',
  }

  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'agent24-od-native-'))
  const buildSource = path.join(tempRoot, 'better-sqlite3')
  try {
    assertPinnedSqliteSources(nativeSource)
    fs.cpSync(nativeSource, buildSource, { recursive: true, dereference: true })
    fs.rmSync(path.join(buildSource, 'build'), { recursive: true, force: true })
    const adapted = applyBetterSqlite3V8Adapter(buildSource)
    assertPinnedSqliteSources(nativeSource)
    if (!adapted.applied) {
      throw new Error('temporary better-sqlite3 copy was already patched before the adapter ran')
    }
    const buildEnv = withNpmNodeGyp(rebuildEnv, buildSource)
    if (process.platform === 'win32') {
      await run('cmd.exe', ['/d', '/s', '/c', 'npm.cmd', 'run', 'build-release'], {
        cwd: buildSource,
        env: buildEnv,
      })
    } else {
      await run('npm', ['run', 'build-release'], { cwd: buildSource, env: buildEnv })
    }

    const builtModule = path.join(buildSource, 'build', 'Release', 'better_sqlite3.node')
    requireFile(builtModule, 'rebuilt Open Design better-sqlite3 native module')
    const stagedModule = path.join(sqliteRoot, 'build', 'Release', 'better_sqlite3.node')
    fs.mkdirSync(path.dirname(stagedModule), { recursive: true })
    fs.copyFileSync(builtModule, stagedModule)
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true })
  }

  const canProbeHostRuntime = hostRuntimeCanProbe(platform, arch)
  if (executable != null && canProbeHostRuntime) {
    // A private HOME keeps Electron-as-node away from the developer login keychain.
    const probeHome = fs.mkdtempSync(path.join(os.tmpdir(), 'agent24-od-probe-home-'))
    try {
      await run(executable, ['-e', openDesignNativeProbeSource()], {
        cwd: stagedAppRoot,
        env: {
          ...process.env,
          ELECTRON_RUN_AS_NODE: '1',
          HOME: probeHome,
          USERPROFILE: probeHome,
        },
      })
    } finally {
      fs.rmSync(probeHome, { recursive: true, force: true })
    }
  }

  process.stdout.write(
    `Rebuilt Open Design native modules for Electron ${version} (${platform}-${arch}); ` +
      `runtime probe ${executable == null || !canProbeHostRuntime ? 'deferred to packaged validation' : 'passed'}\n`,
  )
}

if (process.argv[1] != null && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await rebuildOpenDesignNativeModules()
}
