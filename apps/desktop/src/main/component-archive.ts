// Archive and install-tree helpers for components the desktop still downloads
// itself (WeKnora Lite). Moved out of the former Open Design installer, which the
// kernel replaced (Open Design is now loaded by its lock, COMPONENT-SPEC-v1 乙.5).
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import fs from 'node:fs'
import path from 'node:path'
import readline from 'node:readline'

/** M4: after a successful install, nothing should be able to modify the
 * installed tree's content again short of deleting and reinstalling it —
 * chmod every directory to 0500 (owner read+execute, no write — not even
 * for the owner) and every file to 0444 (owner/group/other read-only).
 * Bottom-up (children before their parent) so this process's own
 * traversal never needs write access to a directory it just locked down;
 * chmod itself only needs ownership of the target, never write permission
 * on its parent. Symlinks are left untouched — verifyComponentContract's
 * own symlink walk (run just before this, via the caller) already proved
 * every one of them resolves inside the installed tree. */
export function makeInstalledTreeReadOnly(root: string): void {
  const stat = fs.lstatSync(root)
  if (stat.isSymbolicLink()) return
  if (stat.isDirectory()) {
    for (const entry of fs.readdirSync(root)) makeInstalledTreeReadOnly(path.join(root, entry))
    // Codex re-review (2026-10-06): hardcoding 0o500/0o444 here stripped
    // the EXECUTE bit from every file, including ones that legitimately
    // need it — e.g. @ffmpeg-installer's bundled ffmpeg binary, which the
    // fork's own daemon spawns directly (spawn(ffmpegInstaller.path)).
    // That made video export / cover-image generation fail with EACCES
    // the moment the tree went read-only, reproduced for real. Clear only
    // the write bits (owner/group/other) and keep whatever read/execute
    // bits tar extraction already set — "read-only" should mean exactly
    // that, not "read-only AND non-executable".
    fs.chmodSync(root, (stat.mode & 0o777) & ~0o222)
  } else if (stat.isFile()) {
    fs.chmodSync(root, (stat.mode & 0o777) & ~0o222)
  }
}

/** Counterpart to makeInstalledTreeReadOnly, needed before this installer
 * can remove an OLD install at the same dir to make room for a re-install
 * (manifest/version upgrade at the same odSha/platform/arch) — deleting a
 * directory entry needs write on its PARENT, which 0500 deliberately
 * removed. Top-down (parent before children) is fine either way here:
 * 0500 already permits readdir/traversal, this just restores write too. */
export function makeInstalledTreeWritableForRemoval(root: string): void {
  const stat = fs.lstatSync(root, { throwIfNoEntry: false })
  if (stat == null || stat.isSymbolicLink()) return
  if (stat.isDirectory()) {
    fs.chmodSync(root, 0o700)
    for (const entry of fs.readdirSync(root)) makeInstalledTreeWritableForRemoval(path.join(root, entry))
  } else if (stat.isFile()) {
    fs.chmodSync(root, 0o600)
  }
}

/** Hardening on top of the post-extraction symlink walk above, which only
 * inspects symlink entries: a REGULAR file or directory entry whose path
 * contains `..` or starts with `/` could still write outside the extraction
 * directory during `tar -x` itself, before any of our verification code
 * runs. Reject the whole tarball before extracting anything. */
export async function assertSafeTarMembers(
  tarBinary: string, tarballPath: string, signal: AbortSignal, label = 'Component',
): Promise<void> {
  // M1 (review finding, 2026-10-05): this used to buffer the whole listing
  // via execFileAsync with a fixed maxBuffer. Real-app verification already
  // showed a real open-design-web-standalone/node_modules tree can exceed
  // 1MB of listing text — but a FIXED ceiling (we had raised it to 64MB) is
  // never actually safe against an arbitrarily large (or maliciously
  // padded) tarball; it only moves the failure threshold. spawn + readline
  // processes the listing one line at a time and never holds more than a
  // single line in memory.
  // R2: `signal` lets a cancel/pause kill this own `tar -tzf` child promptly;
  // the resulting non-zero exit surfaces as a plain listing-failed error.
  const child = spawn(tarBinary, ['-tzf', tarballPath], { stdio: ['ignore', 'pipe', 'pipe'], signal })
  child.on('error', () => {})
  // Register the 'exit' listener BEFORE draining stdout below. `tar -tzf`
  // on a small tarball can exit before the readline loop over stdout even
  // finishes draining — 'exit' only fires once per process lifetime, so a
  // listener attached after the loop can miss an event that already fired,
  // and `await`ing it then hangs forever. once() queues immediately and
  // resolves whenever the event lands, so there is no ordering race.
  const exitPromise = once(child, 'exit') as Promise<[number | null, NodeJS.Signals | null]>
  // R2: `events.once()` rejects on 'error', which the signal-driven kill
  // above emits before 'exit' — mark handled now so it's never reported as
  // unhandled; the real rejection still surfaces at `await exitPromise`.
  exitPromise.catch(() => {})
  const rl = readline.createInterface({ input: child.stdout, crlfDelay: Infinity })
  let stderr = ''
  child.stderr.on('data', (chunk: Buffer) => { stderr = (stderr + chunk.toString()).slice(-4_000) })

  let unsafeEntry: string | null = null
  try {
    for await (const rawLine of rl) {
      const line = rawLine.trim()
      if (!line) continue
      const name = line.endsWith('/') ? line.slice(0, -1) : line
      if (name.startsWith('/') || name.split('/').includes('..')) {
        unsafeEntry = line
        break
      }
    }
  } finally {
    rl.close()
  }

  if (unsafeEntry) {
    child.kill()
    throw new Error(`${label} tarball contains an unsafe path entry: ${unsafeEntry}`)
  }

  const [exitCode] = await exitPromise
  if (exitCode !== 0) {
    throw new Error(`${label} tarball listing failed (tar -tzf exit ${exitCode}): ${stderr.trim()}`)
  }
}

/** After extraction: a hardlink (`nlink > 1` on a regular file) or a
 * non-regular file (device, FIFO, socket) is rejected. Directory nlink counts
 * subdirectories and is not treated as a hardlink. Symlinks are left to
 * verifySymlinksRecursive. */
export function assertExtractedEntriesAreRegular(root: string, label = 'Component'): void {
  const visit = (current: string): void => {
    const stat = fs.lstatSync(current)
    if (stat.isSymbolicLink()) return
    if (stat.isDirectory()) {
      for (const name of fs.readdirSync(current)) visit(path.join(current, name))
      return
    }
    const relative = path.relative(root, current) || current
    if (!stat.isFile()) {
      throw new Error(`${label} contains a non-regular file: ${relative}`)
    }
    if (stat.nlink > 1) {
      throw new Error(`${label} contains a hardlink: ${relative} (nlink=${stat.nlink})`)
    }
  }
  visit(root)
}

/**
 * Release verification hook (NOT a user feature): lets a maintainer prove the
 * signed, packaged app can download -> verify -> install -> run the component
 * against a tarball served from this machine BEFORE it is published to GitHub.
 *
 * Deliberately narrow:
 *  - only plain `http://` on the literal hosts `127.0.0.1` or `[::1]`
 *    (`localhost` is a name and is rejected), never a remote host and never
 *    credentials — nothing off-box can be reached through it;
 *  - only the transport changes: the sha256 and size still come from the
 *    manifest baked into the app, so a swapped tarball is rejected exactly as
 *    in production;
 *  - it only rewrites the asset's directory, keeping the manifest's asset file
 *    name. The exemption applies to the first request only: a later hop that
 *    lands on the override origin (including a redirect that stays there) is
 *    rejected. Another port or https is not the override, and the hostname is
 *    not added to the global download allowlist.
 * Anything malformed is ignored (production behaviour), never half-applied.
 */
export function resolveLocalDownloadOverride(
  env: NodeJS.ProcessEnv, envName: string,
): URL | null {
  const raw = env[envName]?.trim()
  if (!raw) return null
  let parsed: URL
  try {
    parsed = new URL(raw)
  } catch {
    return null
  }
  // Literal addresses only. `localhost` resolves through the name and is rejected.
  const loopback = new Set(['127.0.0.1', '[::1]'])
  if (parsed.protocol !== 'http:' || !loopback.has(parsed.hostname)) return null
  if (parsed.username || parsed.password) return null
  if (!parsed.pathname.endsWith('/')) parsed.pathname += '/'
  return parsed
}
