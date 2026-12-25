// Ark download primitive: resumable, streamed, sha256-verified HTTPS download.
// Writes to `${dest}.part`, resumes with a Range request, and only renames to
// `dest` after the size and sha256 both match the pinned manifest values.

import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import * as fs from 'node:fs/promises'
import * as path from 'node:path'

export type ArkDownloadErrorCode =
  | 'aborted'
  | 'sha256_mismatch'
  | 'size_mismatch'
  | 'http'
  | 'insecure_redirect'
  | 'idle_timeout'
  | 'io'

export class ArkDownloadError extends Error {
  constructor(
    readonly code: ArkDownloadErrorCode,
    message: string,
  ) {
    super(message)
    this.name = 'ArkDownloadError'
  }
}

export interface DownloadVerifiedOptions {
  url: string
  dest: string
  sha256: string
  bytes: number
  signal?: AbortSignal
  onProgress?: (receivedBytes: number, totalBytes: number) => void
  fetchImpl?: typeof fetch
  idleTimeoutMs?: number
}

const PROGRESS_INTERVAL_MS = 100

function isHttps(u: string): boolean {
  try {
    return new URL(u).protocol === 'https:'
  } catch {
    return false
  }
}

async function fileSize(p: string): Promise<number> {
  try {
    return (await fs.stat(p)).size
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') return 0
    throw err
  }
}

async function sha256File(p: string): Promise<string> {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(p)) hash.update(chunk as Buffer)
  return hash.digest('hex')
}

async function fetchToPart(opts: DownloadVerifiedOptions, part: string, startSize: number): Promise<void> {
  const fetchImpl = opts.fetchImpl ?? fetch
  const idleTimeoutMs = opts.idleTimeoutMs ?? 30_000
  const total = opts.bytes

  // One internal controller fed by the caller's signal and the idle timer.
  const ctrl = new AbortController()
  let reason: 'aborted' | 'idle_timeout' | null = null
  let reader: ReadableStreamDefaultReader<Uint8Array> | null = null
  const stop = (why: 'aborted' | 'idle_timeout') => {
    if (reason) return
    reason = why
    ctrl.abort()
    reader?.cancel().catch(() => {})
  }
  const onUserAbort = () => stop('aborted')
  if (opts.signal?.aborted) throw new ArkDownloadError('aborted', 'download aborted')
  opts.signal?.addEventListener('abort', onUserAbort)

  let idleTimer: NodeJS.Timeout | null = null
  const armIdle = () => {
    if (idleTimer) clearTimeout(idleTimer)
    idleTimer = setTimeout(() => stop('idle_timeout'), idleTimeoutMs)
  }

  const fail = (): never => {
    if (reason === 'idle_timeout') {
      throw new ArkDownloadError('idle_timeout', `no data received for ${idleTimeoutMs} ms`)
    }
    throw new ArkDownloadError('aborted', 'download aborted')
  }

  let fh: fs.FileHandle | null = null
  try {
    armIdle()
    const headers: Record<string, string> = {}
    if (startSize > 0) headers.Range = `bytes=${startSize}-`
    let res: Response
    try {
      res = await fetchImpl(opts.url, { redirect: 'follow', headers, signal: ctrl.signal })
    } catch (err) {
      if (reason) fail()
      throw new ArkDownloadError('http', `request failed: ${(err as Error).message}`)
    }
    if (reason) fail()

    const finalUrl = res.url || opts.url
    if (!isHttps(finalUrl)) {
      throw new ArkDownloadError('insecure_redirect', `refusing non-https final URL: ${finalUrl}`)
    }
    if (!res.ok) throw new ArkDownloadError('http', `HTTP ${res.status} for ${opts.url}`)
    if (!res.body) throw new ArkDownloadError('http', 'response has no body')

    // 206 -> append to the existing .part; anything else (200) -> start over.
    let received = startSize
    if (startSize > 0 && res.status === 206) {
      fh = await fs.open(part, 'a')
    } else {
      received = 0
      fh = await fs.open(part, 'w')
    }

    reader = res.body.getReader()
    if (reason) fail()
    let lastProgress = 0
    for (;;) {
      const { done, value } = await reader.read()
      if (reason) fail()
      if (done) break
      armIdle()
      if (value && value.byteLength > 0) {
        // 不比清单多写：异常镜像发得比 bytes 多时就停，交给下面的大小 / sha256 校验删掉 .part。
        if (received + value.byteLength > opts.bytes) {
          void reader.cancel().catch(() => {})
          break
        }
        await fh.write(value)
        received += value.byteLength
        const now = Date.now()
        if (opts.onProgress && now - lastProgress >= PROGRESS_INTERVAL_MS) {
          lastProgress = now
          opts.onProgress(received, total)
        }
      }
    }
    opts.onProgress?.(received, total)
  } catch (err) {
    if (err instanceof ArkDownloadError) throw err
    if (reason) fail()
    throw new ArkDownloadError('io', `download failed: ${(err as Error).message}`)
  } finally {
    if (idleTimer) clearTimeout(idleTimer)
    opts.signal?.removeEventListener('abort', onUserAbort)
    await fh?.close().catch(() => {})
  }
}

export async function downloadVerified(opts: DownloadVerifiedOptions): Promise<void> {
  if (!isHttps(opts.url)) {
    throw new ArkDownloadError('insecure_redirect', `refusing non-https URL: ${opts.url}`)
  }
  if (opts.signal?.aborted) throw new ArkDownloadError('aborted', 'download aborted')

  const part = `${opts.dest}.part`
  try {
    await fs.mkdir(path.dirname(opts.dest), { recursive: true })
  } catch (err) {
    throw new ArkDownloadError('io', `cannot create directory: ${(err as Error).message}`)
  }

  let existing: number
  try {
    existing = await fileSize(part)
  } catch (err) {
    throw new ArkDownloadError('io', `cannot stat ${part}: ${(err as Error).message}`)
  }

  if (existing < opts.bytes) {
    await fetchToPart(opts, part, existing)
  } else {
    opts.onProgress?.(existing, opts.bytes)
  }

  try {
    const size = await fileSize(part)
    if (size !== opts.bytes) {
      await fs.rm(part, { force: true })
      throw new ArkDownloadError('size_mismatch', `expected ${opts.bytes} bytes, got ${size}`)
    }
    const digest = await sha256File(part)
    if (digest !== opts.sha256.toLowerCase()) {
      await fs.rm(part, { force: true })
      throw new ArkDownloadError('sha256_mismatch', `sha256 mismatch: expected ${opts.sha256}, got ${digest}`)
    }
    await fs.rename(part, opts.dest)
  } catch (err) {
    if (err instanceof ArkDownloadError) throw err
    throw new ArkDownloadError('io', `verify/rename failed: ${(err as Error).message}`)
  }
}
