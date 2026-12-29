// Puts the archive a component lock pins into a directory that the app ships as
// `Contents/Resources/components`, so the kernel installs that component without the
// network (COMPONENT-SPEC-v1 甲.5 / 甲.7 J-18).
//
// The file is named `<sha256>-<asset name>`, both taken from the lock: the kernel looks
// for exactly that name and still checks the bytes against the lock (sha256, exact size
// when the lock gives one, signature at install). Shipping an archive does not skip any
// check; a wrong file is only not used.
//
//   node stage-bundled-components.mjs --lock <locks/<id>.lock.json> --out <dir>
//        [--platform darwin-arm64] (--archive <file> | --download)
//
//   --archive <file>  take the archive from a local file (checked against the lock)
//   --download        fetch it from the lock's address and check it the same way
//   --platform        lock platform key; default: this machine's
//
// No release flow calls this yet. To ship a component, run it into a staging directory
// and add that directory to the mac `extraResources` as `components`.

import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

/** The kernel's cap for a locked archive (`download.rs` MAX_ARCHIVE_BYTES). */
export const MAX_ARCHIVE_BYTES = 512 * 1024 * 1024

/** `<sha256>-<name>`: what the kernel looks for (`bundled_archive_name`). */
export function bundledArchiveName(asset) {
  return `${asset.sha256}-${asset.name}`
}

/** This machine's lock platform key, or null. */
export function hostPlatform(platform = process.platform, arch = process.arch) {
  const os = { darwin: 'darwin', linux: 'linux' }[platform]
  const cpu = { arm64: 'arm64', x64: 'x64' }[arch]
  return os && cpu ? `${os}-${cpu}` : null
}

/** The lock's asset for `platform`, with the fields this step relies on checked. */
export function lockAsset(lock, platform) {
  if (!lock || lock.schema !== 2) throw new Error('not a schema 2 component lock')
  const asset = lock.assets?.[platform]
  if (!asset || typeof asset !== 'object') throw new Error(`the lock has no asset for ${platform}`)
  for (const field of ['name', 'sha256']) {
    if (typeof asset[field] !== 'string') throw new Error(`the asset ${field} is not a string`)
  }
  if (asset.url !== undefined && typeof asset.url !== 'string') throw new Error('the asset url is not a string')
  if (!/^[a-f0-9]{64}$/.test(asset.sha256)) throw new Error('the asset sha256 is not 64 lowercase hex')
  const name = asset.name
  if (!name || name.includes('/') || name.includes('\\') || name === '.' || name === '..') {
    throw new Error(`the asset name ${JSON.stringify(name)} is not a file name`)
  }
  if (asset.bytes !== undefined && !(Number.isInteger(asset.bytes) && asset.bytes > 0)) {
    throw new Error('the asset bytes is not a positive integer')
  }
  return asset
}

/** Where the lock says the asset is published (`ComponentLock::asset_url`). */
export function assetUrl(lock, asset) {
  if (asset.url) return asset.url
  if (typeof lock.release_url_base !== 'string' || !lock.release_url_base) throw new Error('the lock has neither an asset url nor release_url_base')
  return `${lock.release_url_base.replace(/\/+$/, '')}/${lock.version}/${asset.name}`
}

function sha256Of(file) {
  const hash = crypto.createHash('sha256')
  const fd = fs.openSync(file, 'r')
  try {
    const buffer = Buffer.alloc(1024 * 1024)
    let read
    while ((read = fs.readSync(fd, buffer, 0, buffer.length, null)) > 0) hash.update(buffer.subarray(0, read))
  } finally {
    fs.closeSync(fd)
  }
  return hash.digest('hex')
}

/** Throws unless `file` is the asset the lock pins: size cap, exact size, sha256. */
export function checkArchive(file, asset) {
  const stat = fs.lstatSync(file)
  if (!stat.isFile()) throw new Error(`${file} is not a regular file`)
  if (stat.size > MAX_ARCHIVE_BYTES) throw new Error(`${file} is larger than ${MAX_ARCHIVE_BYTES} bytes`)
  if (asset.bytes !== undefined && stat.size !== asset.bytes) {
    throw new Error(`${file} has ${stat.size} bytes, the lock pins ${asset.bytes}`)
  }
  const sha = sha256Of(file)
  if (sha !== asset.sha256) throw new Error(`${file} has sha256 ${sha}, the lock pins ${asset.sha256}`)
}

/** Copy a checked archive into `out` under its bundled name; returns the new path. */
export function stageArchive({ lock, platform, out, archive }) {
  const asset = lockAsset(lock, platform)
  checkArchive(archive, asset)
  fs.mkdirSync(out, { recursive: true })
  const dest = path.join(out, bundledArchiveName(asset))
  const partial = `${dest}.partial-${process.pid}`
  // Exclusive: an existing file or link of that name is an error, never written through,
  // and not removed below (only a file made here is).
  fs.copyFileSync(archive, partial, fs.constants.COPYFILE_EXCL)
  try {
    checkArchive(partial, asset)
    // Readable by the kernel whichever user it runs as (a downloaded file is 0600).
    fs.chmodSync(partial, 0o644)
    fs.renameSync(partial, dest)
  } finally {
    fs.rmSync(partial, { force: true })
  }
  return dest
}

/**
 * Fetch the asset from the lock's address into `out`, checked; returns the new path.
 * A declared `content-length` over the cap is refused before the body is read; the body
 * is streamed to an exclusively created file and refused as soon as it passes the cap.
 * `maxBytes` is for tests only.
 */
export async function downloadArchive({ lock, platform, out, fetchImpl = fetch, maxBytes = MAX_ARCHIVE_BYTES }) {
  const asset = lockAsset(lock, platform)
  const url = assetUrl(lock, asset)
  if (!url.startsWith('https://')) throw new Error(`the asset url is not https: ${url}`)
  const response = await fetchImpl(url, { redirect: 'follow' })
  if (!response.ok) throw new Error(`downloading ${url}: HTTP ${response.status}`)
  const tooLarge = () => new Error(`${url} is larger than ${maxBytes} bytes`)
  const declared = Number(response.headers?.get?.('content-length') ?? NaN)
  if (Number.isFinite(declared) && declared > maxBytes) {
    await response.body?.cancel?.().catch(() => {})
    throw tooLarge()
  }
  fs.mkdirSync(out, { recursive: true })
  const partial = path.join(out, `.download-${process.pid}-${asset.name}`)
  // `wx`: created here or an error; an existing file or link of that name is not followed.
  const fd = fs.openSync(partial, 'wx', 0o600)
  // Only a file made here is removed: an existing one of that name was refused above.
  try {
    let received = 0
    try {
      for await (const chunk of response.body ?? []) {
        received += chunk.length
        if (received > maxBytes) throw tooLarge()
        // writeSync may write less than asked: until the whole chunk is out.
        for (let done = 0; done < chunk.length; ) done += fs.writeSync(fd, chunk, done, chunk.length - done)
      }
    } finally {
      fs.closeSync(fd)
    }
    return stageArchive({ lock, platform, out, archive: partial })
  } finally {
    fs.rmSync(partial, { force: true })
  }
}

export function parseArgs(argv) {
  const args = { platform: hostPlatform(), download: false }
  for (let i = 0; i < argv.length; i++) {
    const flag = argv[i]
    const value = () => {
      const next = argv[++i]
      if (next === undefined) throw new Error(`${flag} needs a value`)
      return next
    }
    if (flag === '--lock') args.lock = value()
    else if (flag === '--out') args.out = value()
    else if (flag === '--platform') args.platform = value()
    else if (flag === '--archive') args.archive = value()
    else if (flag === '--download') args.download = true
    else throw new Error(`unknown argument ${flag}`)
  }
  if (!args.lock || !args.out) throw new Error('--lock and --out are required')
  if (!args.platform) throw new Error('no --platform and this machine has no lock platform key')
  if (Boolean(args.archive) === args.download) throw new Error('give exactly one of --archive or --download')
  return args
}

export async function main(argv) {
  const args = parseArgs(argv)
  const lock = JSON.parse(fs.readFileSync(args.lock, 'utf8'))
  const dest = args.download
    ? await downloadArchive({ lock, platform: args.platform, out: args.out })
    : stageArchive({ lock, platform: args.platform, out: args.out, archive: args.archive })
  console.log(`staged ${lock.id} ${lock.version} (${args.platform}) as ${dest}`)
  return dest
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(`stage-bundled-components: ${error.message}`)
    process.exit(1)
  })
}
