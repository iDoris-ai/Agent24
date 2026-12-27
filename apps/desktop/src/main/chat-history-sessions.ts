import fs from 'node:fs'
import path from 'node:path'
import type { components, Session } from '@agent24/api-client'
import {
  CHAT_HISTORY_ID, chatHistorySummary, type ChatHistoryMessage, type ChatHistoryRecord,
} from '../shared/chat-history'
import { searchWords, type ChatHistoryHit } from '../shared/chat-search'
import type { BackendProxyRequest } from '../shared/ipc-types'
import { createChatHistoryStore, MAX_QUERY_UNITS, newConversation, searchRecord } from './chat-history'
import { uploadChatHistory } from './chat-history-upload'

type Request = (request: BackendProxyRequest) => Promise<{ ok: boolean; data: unknown; status?: number }>
type Message = components['schemas']['SessionMessage']
const base = '/api/v1/sessions'

export function createDesktopHistory(dir: string, request: Request) {
  const legacy = createChatHistoryStore(dir)
  const sessions = new Map<string, Session>()
  const display = createChatHistoryStore(dir, sessions)
  let store: typeof legacy | undefined
  const local = () => {
    if (!store) throw new Error('Chat history not ready')
    return store
  }

  async function read(req: BackendProxyRequest) {
    const response = await request(req)
    if (!response.ok) throw new Error('Chat history unavailable')
    return response.data
  }

  async function refresh() {
    const data = await read({ method: 'GET', path: base }) as { sessions: Session[] }
    if (!Array.isArray(data?.sessions)) throw new Error('Invalid sessions')
    sessions.clear()
    for (const row of data.sessions) {
      if (CHAT_HISTORY_ID.test(row.id) && row.workspace_id === null && (row.channel === 'desktop' || row.channel === 'cli')) {
        sessions.set(row.id, row)
      }
    }
  }

  async function messages(id: string) {
    const data = await read({ method: 'GET', path: `${base}/${id}/messages` }) as { messages: Message[] }
    return data.messages.flatMap((m): ChatHistoryMessage[] => {
      if (m.role === 'tool' || m.content === null) return []
      return m.role === 'user'
        ? [{ role: 'user', content: m.content, at: m.created_at, delivered: true }]
        : [{ role: 'assistant', content: m.content, at: m.created_at, run_id: m.run_id, latency: null }]
    })
  }

  const send = (body: ChatHistoryRecord) => request({ method: 'POST', path: base + '/import', body })
  async function initialize() {
    const result = await uploadChatHistory(dir, send)
    const fallback = (reason: string) => {
      console.warn('[chat-history] staying on v3 until next launch:', reason)
      store = legacy
      return result
    }
    const old = legacy.list()
    const file = (id: string) => path.join(dir, 'chat-history', id + '.json')
    if (result.failed || old.some(r => !fs.existsSync(file(r.id) + '.imported'))) return fallback('incomplete import')
    if (!old.length) {
      store = display
      // Background task routing can precede the first window's list request.
      await refresh().catch(() => console.warn('[chat-history] sessions unavailable at startup'))
      return result
    }
    await refresh()
    for (const { id } of old) {
      if (!sessions.has(id)) return fallback('missing session ' + id)
      const remote = await messages(id)
      if (legacy.get(id)!.messages.some((m, i) => m.role !== remote[i]?.role || m.content !== remote[i]?.content)) {
        return fallback('incomplete transcript ' + id)
      }
    }
    // Only empty R-30 markers are replaced by the original bytes.
    for (const { id } of old) {
      const record = legacy.get(id)!
      const marker = file(id) + '.imported'
      const backup = fs.statSync(marker).size ? file(id) + '.' + Date.now() + '.imported' : marker
      fs.renameSync(file(id), backup)
      display.keepDisplay(record)
    }
    store = display
    return result
  }

  let startup: ReturnType<typeof initialize> | undefined
  function start() {
    startup ??= initialize().catch(error => {
      console.warn('[chat-history] startup failed, retaining local history', error)
      store = legacy
      throw error
    })
    return startup
  }
  async function kernel() {
    await startup?.catch(() => {})
    return local() === display
  }

  async function list() {
    if (!await kernel()) return legacy.list()
    await refresh()
    return display.list()
  }
  async function get(value: unknown) {
    if (!await kernel()) return legacy.get(value)
    let record = display.get(value)
    if (!record) {
      await refresh()
      record = display.get(value)
      if (!record) return null
    }
    record.messages = await messages(record.id)
    return record
  }
  async function search(query: unknown) {
    if (!await kernel()) return legacy.search(query)
    if (typeof query !== 'string' || query.length > MAX_QUERY_UNITS) return []
    const words = searchWords(query)
    const hits: ChatHistoryHit[] = []
    if (words.length) for (const { id } of await list()) {
      const record = await get(id)
      if (record) hits.push(...searchRecord(record, words))
    }
    return hits
  }
  async function patch(id: string, body: { title?: string; archived?: boolean }) {
    const row = await read({ method: 'PATCH', path: `${base}/${id}`, body }) as Session
    if (row.id !== id) throw new Error('Invalid session')
    sessions.set(id, row)
  }
  async function setTitle(id: unknown, title: unknown, source: unknown) {
    if (await kernel()) {
      const next = display.setTitle(id, title, source, true)
      if (!next || next.title_source !== source) return next
      await patch(next.id, { title: next.title })
      const record = { ...display.get(next.id)!, title_source: next.title_source }
      display.keepDisplay(record)
      return chatHistorySummary(record)
    }
    return legacy.setTitle(id, title, source)
  }
  async function organize(id: unknown, change: unknown) {
    if (await kernel()) {
      const next = display.organize(id, change, true)
      if (!next) return null
      if ((change as { archived?: boolean }).archived !== undefined) await patch(next.id, { archived: next.archived_at !== null })
    }
    return local().organize(id, change)
  }
  async function create(input: Parameters<typeof newConversation>[0]) {
    if (!await kernel()) return legacy.create(input)
    const record = newConversation(input)
    const response = await send(record)
    const data = response.data as { id?: string; status?: string } | null
    if (!response.ok || data?.id !== record.id || data.status !== 'imported') throw new Error('Could not create chat session')
    const { id, title, created_at, updated_at, archived_at } = record
    sessions.set(id, { id, title, created_at, updated_at, archived_at, channel: 'desktop', workspace_id: null })
    display.keepDisplay(record)
    return chatHistorySummary(record)
  }

  return {
    start, kernel, local, list, get, search, setTitle, organize,
    routing: {
      create,
      get: (id: unknown) => local().get(id),
      appendRun: (...args: Parameters<typeof legacy.appendRun>) => local().appendRun(...args),
      markDraftUnseen: (id: string) => local().markDraftUnseen(id),
    },
  }
}

