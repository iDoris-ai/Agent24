import http from 'node:http'
import type { AddressInfo } from 'node:net'
import { afterEach, describe, expect, it } from 'vitest'
import {
  CHAT_STREAM_FIRST_FRAME_MS,
  CHAT_STREAM_IDLE_MS,
  CHAT_STREAM_PATH,
  createSseParser,
  openChatStream,
} from './chat-stream'
import type { ChatStreamNotice } from '../shared/ipc-types'

describe('SSE frames', () => {
  it('reads several frames from one chunk', () => {
    const parser = createSseParser()
    const notes = parser.push(Buffer.from(
      'event: delta\ndata: {"text":"甲"}\n\nevent: delta\ndata: {"text":"乙"}\n\n',
    ))
    expect(notes).toEqual([{ kind: 'delta', text: '甲' }, { kind: 'delta', text: '乙' }])
  })

  it('holds a frame that is split across chunks', () => {
    const parser = createSseParser()
    expect(parser.push(Buffer.from('event: delta\ndata: {"text":"A"'))).toEqual([])
    expect(parser.push(Buffer.from('}\n\n'))).toEqual([{ kind: 'delta', text: 'A' }])
  })

  it('does not split a multibyte character across chunks', () => {
    const parser = createSseParser()
    const frame = Buffer.from('event: delta\ndata: {"text":"你好"}\n\n')
    const good = frame.indexOf(Buffer.from('好'))
    expect(parser.push(frame.subarray(0, good + 1))).toEqual([])
    expect(parser.push(frame.subarray(good + 1))).toEqual([{ kind: 'delta', text: '你好' }])
  })

  it('surfaces an error event', () => {
    const parser = createSseParser()
    expect(parser.push(Buffer.from(
      'event: error\ndata: {"error":{"code":"provider_unavailable","message":"down"}}\n\n',
    ))).toEqual([{ kind: 'error', data: { error: { code: 'provider_unavailable', message: 'down' } } }])
  })
})

describe('openChatStream', () => {
  const servers: http.Server[] = []
  afterEach(async () => {
    await Promise.all(servers.splice(0).map(server => new Promise<void>((resolve) => server.close(() => resolve()))))
  })

  function serve(on: http.RequestListener): Promise<number> {
    const server = http.createServer(on)
    servers.push(server)
    return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve((server.address() as AddressInfo).port)))
  }

  const endpoint = (port: number) => ({ port, authHeaders: { Authorization: 'Bearer secret' } })

  it('keeps the deadlines in one place', () => {
    expect(CHAT_STREAM_FIRST_FRAME_MS).toBe(150_000)
    expect(CHAT_STREAM_IDLE_MS).toBe(90_000)
  })

  it('posts only /api/v1/chat with stream:true and the daemon credential, and returns a JSON body as one result', async () => {
    let seen: { path?: string; auth?: string; body?: unknown } = {}
    const port = await serve((req, res) => {
      const chunks: Buffer[] = []
      req.on('data', (chunk: Buffer) => chunks.push(chunk))
      req.on('end', () => {
        seen = { path: req.url, auth: req.headers.authorization, body: JSON.parse(Buffer.concat(chunks).toString()) as unknown }
        res.writeHead(200, { 'Content-Type': 'application/json' })
        res.end(JSON.stringify({ message: { content: 'whole' } }))
      })
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [{ role: 'user', content: 'hi' }] }, (n) => notes.push(n))
    await opened.settled
    expect(seen.path).toBe(CHAT_STREAM_PATH)
    expect(seen.auth).toBe('Bearer secret')
    expect(seen.body).toMatchObject({ stream: true, messages: [{ role: 'user', content: 'hi' }] })
    expect(notes).toEqual([{ kind: 'response', response: { ok: true, status: 200, data: { message: { content: 'whole' } } } }])
  })

  it('returns a non-SSE error body unchanged', async () => {
    const port = await serve((_req, res) => {
      res.writeHead(400, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ error: { code: 'bad_request', message: 'no' } }))
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n))
    await opened.settled
    expect(notes).toEqual([{
      kind: 'response',
      response: { ok: false, status: 400, data: { error: { code: 'bad_request', message: 'no' } } },
    }])
  })

  it('times out when the stream goes idle after a frame', async () => {
    const port = await serve((_req, res) => {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      res.write('event: delta\ndata: {"text":"a"}\n\n')
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n), { firstFrameMs: 2_000, idleMs: 40 })
    await opened.settled
    expect(notes[0]).toEqual({ kind: 'delta', text: 'a' })
    expect(notes.at(-1)).toMatchObject({ kind: 'response', response: { ok: false, data: { error: { code: 'timeout' } } } })
  })

  it('reads two frames from one write, then done', async () => {
    const port = await serve((_req, res) => {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      res.write('event: delta\ndata: {"text":"甲"}\n\nevent: delta\ndata: {"text":"乙"}\n\n')
      res.end('event: done\ndata: {"message":{"content":"甲乙"}}\n\n')
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n))
    await opened.settled
    expect(notes.map(n => n.kind === 'delta' ? n.text : n.kind)).toEqual(['甲', '乙', 'done'])
  })

  it('times out when the first frame never arrives', async () => {
    const port = await serve((req, res) => {
      req.resume()
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      res.flushHeaders()
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n), { firstFrameMs: 30, idleMs: 5_000 })
    await opened.settled
    expect(notes).toEqual([{ kind: 'response', response: expect.objectContaining({ ok: false, data: { error: expect.objectContaining({ code: 'timeout' }) } }) }])
  })

  it('waits out a slow JSON body instead of the first-frame deadline', async () => {
    const port = await serve((_req, res) => {
      setTimeout(() => {
        res.writeHead(200, { 'Content-Type': 'application/json' })
        res.end(JSON.stringify({ message: { content: 'late' } }))
      }, 50)
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n), { firstFrameMs: 20, idleMs: 20 })
    await opened.settled
    expect(notes).toEqual([{ kind: 'response', response: { ok: true, status: 200, data: { message: { content: 'late' } } } }])
  })

  it('destroys the request when cancelled', async () => {
    let closed!: () => void
    const requestClosed = new Promise<void>((resolve) => { closed = resolve })
    let arrived!: () => void
    const requestArrived = new Promise<void>((resolve) => { arrived = resolve })
    const port = await serve((req) => {
      arrived()
      req.on('close', () => closed())
    })
    const notes: ChatStreamNotice[] = []
    const opened = openChatStream(endpoint(port), { messages: [] }, (n) => notes.push(n), { firstFrameMs: 5_000, idleMs: 5_000 })
    await requestArrived
    opened.cancel()
    await requestClosed
    await opened.settled
    expect(notes).toEqual([])
  })
})
