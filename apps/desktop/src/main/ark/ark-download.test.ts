import { createHash } from 'node:crypto'
import * as fs from 'node:fs/promises'
import * as os from 'node:os'
import * as path from 'node:path'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { ArkDownloadError, downloadVerified } from './ark-download'

const URL_OK = 'https://download.kiwix.org/test.zim'
const DATA = Buffer.from('ark offline knowledge pack '.repeat(200))
const SHA = createHash('sha256').update(DATA).digest('hex')

let dir: string
let dest: string
let part: string

beforeEach(async () => {
  dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ark-dl-'))
  dest = path.join(dir, 'sub', 'pack.zim')
  part = `${dest}.part`
})

afterEach(async () => {
  await fs.rm(dir, { recursive: true, force: true })
})

function streamOf(buf: Buffer, chunk = 512): ReadableStream<Uint8Array> {
  let off = 0
  return new ReadableStream({
    pull(c) {
      if (off >= buf.length) {
        c.close()
        return
      }
      c.enqueue(new Uint8Array(buf.subarray(off, off + chunk)))
      off += chunk
    },
  })
}

function makeResponse(body: ReadableStream<Uint8Array> | null, status: number, url = URL_OK): Response {
  const res = new Response(body, { status })
  Object.defineProperty(res, 'url', { value: url })
  return res
}

interface Call {
  url: string
  headers: Record<string, string>
}

function fakeFetch(handler: (call: Call) => Response): { fetchImpl: typeof fetch; calls: Call[] } {
  const calls: Call[] = []
  const fetchImpl = (async (input: string | URL | Request, init?: RequestInit) => {
    const call = { url: String(input), headers: (init?.headers ?? {}) as Record<string, string> }
    calls.push(call)
    return handler(call)
  }) as typeof fetch
  return { fetchImpl, calls }
}

async function expectCode(p: Promise<unknown>, code: string): Promise<void> {
  const err = await p.then(
    () => null,
    (e: unknown) => e,
  )
  expect(err).toBeInstanceOf(ArkDownloadError)
  expect((err as ArkDownloadError).code).toBe(code)
}

async function exists(p: string): Promise<boolean> {
  return fs.stat(p).then(
    () => true,
    () => false,
  )
}

describe('downloadVerified', () => {
  it('downloads, verifies and renames into place (happy path)', async () => {
    const { fetchImpl, calls } = fakeFetch(() => makeResponse(streamOf(DATA), 200))
    const progress: Array<[number, number]> = []
    await downloadVerified({
      url: URL_OK,
      dest,
      sha256: SHA,
      bytes: DATA.length,
      fetchImpl,
      onProgress: (r, t) => progress.push([r, t]),
    })
    expect(await fs.readFile(dest)).toEqual(DATA)
    expect(await exists(part)).toBe(false)
    expect(calls[0].headers.Range).toBeUndefined()
    expect(progress.at(-1)).toEqual([DATA.length, DATA.length])
  })

  it('resumes an existing .part with Range and appends on 206', async () => {
    const half = 1000
    await fs.mkdir(path.dirname(dest), { recursive: true })
    await fs.writeFile(part, DATA.subarray(0, half))
    const { fetchImpl, calls } = fakeFetch(() => makeResponse(streamOf(DATA.subarray(half)), 206))
    await downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl })
    expect(calls[0].headers.Range).toBe(`bytes=${half}-`)
    expect(await fs.readFile(dest)).toEqual(DATA)
  })

  it('restarts from zero when the server ignores Range (200)', async () => {
    await fs.mkdir(path.dirname(dest), { recursive: true })
    await fs.writeFile(part, Buffer.from('garbage that must be discarded'))
    const { fetchImpl, calls } = fakeFetch(() => makeResponse(streamOf(DATA), 200))
    await downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl })
    expect(calls[0].headers.Range).toBe('bytes=30-')
    expect(await fs.readFile(dest)).toEqual(DATA)
  })

  it('skips fetching when .part is already complete', async () => {
    await fs.mkdir(path.dirname(dest), { recursive: true })
    await fs.writeFile(part, DATA)
    const { fetchImpl, calls } = fakeFetch(() => makeResponse(streamOf(DATA), 200))
    await downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl })
    expect(calls).toHaveLength(0)
    expect(await fs.readFile(dest)).toEqual(DATA)
  })

  it('deletes .part on sha256 mismatch', async () => {
    const { fetchImpl } = fakeFetch(() => makeResponse(streamOf(DATA), 200))
    await expectCode(
      downloadVerified({ url: URL_OK, dest, sha256: '0'.repeat(64), bytes: DATA.length, fetchImpl }),
      'sha256_mismatch',
    )
    expect(await exists(part)).toBe(false)
    expect(await exists(dest)).toBe(false)
  })

  it('deletes .part on size mismatch', async () => {
    const { fetchImpl } = fakeFetch(() => makeResponse(streamOf(DATA.subarray(0, 100)), 200))
    await expectCode(downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl }), 'size_mismatch')
    expect(await exists(part)).toBe(false)
  })

  it('never writes past the pinned size when a mirror sends too much', async () => {
    const oversized = new Uint8Array(DATA.length + 64)
    oversized.set(DATA)
    const { fetchImpl } = fakeFetch(() => makeResponse(streamOf(oversized), 200))
    await expectCode(downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl }), 'size_mismatch')
    expect(await exists(part)).toBe(false)
    expect(await exists(dest)).toBe(false)
  })

  it('keeps .part when aborted mid-stream', async () => {
    const ac = new AbortController()
    let sent = false
    const body = new ReadableStream<Uint8Array>({
      pull(c) {
        if (!sent) {
          sent = true
          c.enqueue(new Uint8Array(DATA.subarray(0, 700)))
          setTimeout(() => ac.abort(), 10)
        }
        // then stall forever until cancelled
        return new Promise(() => {})
      },
    })
    const { fetchImpl } = fakeFetch(() => makeResponse(body, 200))
    await expectCode(
      downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl, signal: ac.signal }),
      'aborted',
    )
    expect((await fs.stat(part)).size).toBe(700)
    expect(await exists(dest)).toBe(false)
  })

  it('times out when no bytes arrive and keeps .part', async () => {
    let sent = false
    const body = new ReadableStream<Uint8Array>({
      pull(c) {
        if (!sent) {
          sent = true
          c.enqueue(new Uint8Array(DATA.subarray(0, 300)))
          return
        }
        return new Promise(() => {})
      },
    })
    const { fetchImpl } = fakeFetch(() => makeResponse(body, 200))
    await expectCode(
      downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl, idleTimeoutMs: 50 }),
      'idle_timeout',
    )
    expect((await fs.stat(part)).size).toBe(300)
  })

  it('rejects a redirect to http as insecure_redirect', async () => {
    const { fetchImpl } = fakeFetch(() => makeResponse(streamOf(DATA), 200, 'http://evil.example/test.zim'))
    await expectCode(
      downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl }),
      'insecure_redirect',
    )
    expect(await exists(dest)).toBe(false)
  })

  it('rejects a non-https initial URL without fetching', async () => {
    const { fetchImpl, calls } = fakeFetch(() => makeResponse(streamOf(DATA), 200))
    await expectCode(
      downloadVerified({ url: 'http://download.kiwix.org/x.zim', dest, sha256: SHA, bytes: DATA.length, fetchImpl }),
      'insecure_redirect',
    )
    expect(calls).toHaveLength(0)
  })

  it('maps non-2xx responses to http', async () => {
    const { fetchImpl } = fakeFetch(() => makeResponse(null, 404))
    await expectCode(downloadVerified({ url: URL_OK, dest, sha256: SHA, bytes: DATA.length, fetchImpl }), 'http')
    expect(await exists(dest)).toBe(false)
  })
})
