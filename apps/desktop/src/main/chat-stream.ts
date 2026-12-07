// UI-59: POST /api/v1/chat with stream:true. SSE frames are split on blank
// lines; a TCP chunk may hold half a frame or several, and a UTF-8 sequence
// may cross chunks. Not an Electron module — backend-proxy.test's neighbour.

import http from 'node:http'
import {
  CHAT_TIMEOUT_MS,
  findAllowedRoute,
  PROXY_MAX_BODY_BYTES,
  proxyError,
  type ProxyEndpoint,
} from './backend-proxy'
import type { ChatStreamNotice } from '../shared/ipc-types'

export const CHAT_STREAM_PATH = '/api/v1/chat'
/** No whole-reply deadline: the first SSE frame, then silence between frames. */
export const CHAT_STREAM_FIRST_FRAME_MS = 150_000
export const CHAT_STREAM_IDLE_MS = 90_000

export function createSseParser(): { push(chunk: Buffer | null): ChatStreamNotice[] } {
  const decoder = new TextDecoder()
  let text = ''
  return {
    push(chunk) {
      text += chunk ? decoder.decode(chunk, { stream: true }) : decoder.decode()
      const out: ChatStreamNotice[] = []
      for (;;) {
        const m = /\r?\n\r?\n/.exec(text)
        if (!m) break
        const note = frameNotice(text.slice(0, m.index))
        text = text.slice(m.index + m[0].length)
        if (note) out.push(note)
      }
      if (chunk === null && text.trim()) {
        const note = frameNotice(text)
        text = ''
        if (note) out.push(note)
      }
      return out
    },
  }
}

function frameNotice(raw: string): ChatStreamNotice | null {
  let event = 'message'
  const data: string[] = []
  for (const line of raw.split(/\r?\n/)) {
    if (line === '' || line.startsWith(':')) continue
    const cut = line.indexOf(':')
    const field = cut === -1 ? line : line.slice(0, cut)
    const value = cut === -1 ? '' : line.slice(cut + 1).replace(/^ /, '')
    if (field === 'event') event = value
    else if (field === 'data') data.push(value)
  }
  const payload = data.join('\n')
  if (event === 'delta') {
    try {
      const parsed = JSON.parse(payload) as { text?: unknown }
      return typeof parsed.text === 'string' ? { kind: 'delta', text: parsed.text } : null
    } catch {
      return { kind: 'error', data: { error: { code: 'proxy_failed', message: 'invalid delta' } } }
    }
  }
  if (event !== 'done' && event !== 'error') return null
  try {
    return { kind: event, data: JSON.parse(payload) as unknown }
  } catch {
    return { kind: 'error', data: { error: { code: 'proxy_failed', message: 'invalid stream event' } } }
  }
}

export interface OpenedChatStream {
  cancel: () => void
  settled: Promise<void>
}

/** Posts `/api/v1/chat` only, with the daemon credential and `stream: true`.
 *  Allowlist is the same row `backendProxy` uses. `emit` runs until `done`,
 *  `error`, a non-SSE body, or `cancel`. */
export function openChatStream(
  endpoint: ProxyEndpoint,
  body: unknown,
  emit: (notice: ChatStreamNotice) => void,
  opts: { host?: string; firstFrameMs?: number; idleMs?: number; maxBytes?: number } = {},
): OpenedChatStream {
  const refuse = (notice: ChatStreamNotice): OpenedChatStream => {
    emit(notice)
    return { cancel: () => {}, settled: Promise.resolve() }
  }
  if (!findAllowedRoute('POST', CHAT_STREAM_PATH)) {
    return refuse({ kind: 'response', response: proxyError('forbidden', 'POST /api/v1/chat is not available') })
  }
  let payload: string
  try {
    if (typeof body !== 'object' || body === null || Array.isArray(body)) throw new Error('not an object')
    payload = JSON.stringify({ ...(body as Record<string, unknown>), stream: true })
  } catch (err) {
    return refuse({
      kind: 'response',
      response: proxyError('invalid_request', `request body is not JSON-serializable: ${(err as Error).message}`),
    })
  }

  const firstFrameMs = opts.firstFrameMs ?? CHAT_STREAM_FIRST_FRAME_MS
  const idleMs = opts.idleMs ?? CHAT_STREAM_IDLE_MS
  const maxBytes = opts.maxBytes ?? PROXY_MAX_BODY_BYTES
  let settle!: () => void
  const settled = new Promise<void>((resolve) => { settle = resolve })
  let done = false
  let outReq: http.ClientRequest | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  let seenFrame = false
  const parser = createSseParser()
  const finish = (): boolean => {
    if (done) return false
    done = true
    if (timer) clearTimeout(timer)
    settle()
    return true
  }
  const fail = (code: 'timeout' | 'proxy_failed' | 'payload_too_large', message: string): void => {
    if (!finish()) return
    emit({ kind: 'response', response: proxyError(code, message) })
    outReq?.destroy()
  }
  const arm = (ms: number): void => {
    if (timer) clearTimeout(timer)
    timer = setTimeout(() => fail('timeout', seenFrame ? `chat stream idle for ${idleMs} ms` : `no chat frame within ${firstFrameMs} ms`), ms)
  }
  const cancel = (): void => {
    if (!finish()) return
    outReq?.destroy()
  }
  // Headers of a stream come back at once, then the first frame has 150s and
  // each later frame 90s of silence. Until the body is known to be SSE, keep
  // the one-shot chat budget so a slow JSON reply is not cut at 150s.
  arm(CHAT_TIMEOUT_MS)

  const chunks: Buffer[] = []
  let received = 0
  let sse = false
  let status = 500
  try {
    outReq = http.request(
      {
        host: opts.host ?? '127.0.0.1',
        port: endpoint.port,
        path: CHAT_STREAM_PATH,
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'text/event-stream',
          ...endpoint.authHeaders,
          'Content-Length': Buffer.byteLength(payload),
        },
      },
      (res) => {
        status = res.statusCode ?? 500
        sse = String(res.headers['content-type'] ?? '').includes('text/event-stream')
        if (sse && !seenFrame) arm(firstFrameMs)
        const declared = Number(res.headers['content-length'])
        if (!sse && Number.isFinite(declared) && declared > maxBytes) {
          fail('payload_too_large', `daemon response exceeds ${maxBytes} bytes`)
          return
        }
        res.on('data', (chunk: Buffer) => {
          if (done) return
          received += chunk.length
          if (received > maxBytes) {
            fail('payload_too_large', `daemon response exceeds ${maxBytes} bytes`)
            return
          }
          if (!sse) {
            chunks.push(chunk)
            return
          }
          if (seenFrame) arm(idleMs)
          for (const ev of parser.push(chunk)) {
            if (done) return
            if (ev.kind === 'delta') {
              seenFrame = true
              arm(idleMs)
              emit(ev)
              continue
            }
            if (!finish()) return
            emit(ev)
            outReq?.destroy()
          }
        })
        res.on('end', () => {
          if (done) return
          if (sse) {
            for (const ev of parser.push(null)) {
              if (ev.kind === 'delta') emit(ev)
              else if (finish()) emit(ev)
            }
            fail('proxy_failed', 'stream ended before done')
            return
          }
          let data: unknown = null
          try {
            data = JSON.parse(Buffer.concat(chunks).toString()) as unknown
          } catch {
            data = null
          }
          if (!finish()) return
          emit({ kind: 'response', response: { ok: status < 400, status, data } })
        })
        res.on('error', (err) => fail('proxy_failed', err.message))
      },
    )
  } catch (err) {
    fail('proxy_failed', (err as Error).message)
    return { cancel, settled }
  }
  outReq.on('error', (err) => fail('proxy_failed', err.message))
  outReq.write(payload)
  outReq.end()
  return { cancel, settled }
}
