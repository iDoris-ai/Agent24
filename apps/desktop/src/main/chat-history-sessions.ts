import fs from 'node:fs'
import path from 'node:path'
import type { components, Session } from '@agent24/api-client'
import {
  CHAT_HISTORY_ID, chatHistorySummary, type ChatHistoryMessage, type ChatHistoryRecord,
} from '../shared/chat-history'
import { searchWords, type ChatHistoryHit } from '../shared/chat-search'
import type { BackendProxyRequest } from '../shared/ipc-types'
import { createChatHistoryStore, MAX_QUERY_UNITS, newConversation, parseChatHistoryRecord, searchRecord, TITLE_RANK } from './chat-history'
import { uploadChatHistory } from './chat-history-upload'

type Request = (request: BackendProxyRequest) => Promise<{ ok: boolean; data: unknown; status?: number }>
type Message = components['schemas']['SessionMessage']
const base = '/api/v1/sessions'

export function createDesktopHistory(dir: string, request: Request) {
  const legacy = createChatHistoryStore(dir)
  const sessions = new Map<string, Session>()
  const display = createChatHistoryStore(dir, sessions)
  let store: typeof legacy | undefined = legacy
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
        if (row.channel === 'desktop' && row.id.startsWith('sess_') && !row.title) {
          const visible = (await readMessages(row.id)).some(m => m.role === 'user' && m.content && (m.session_chat || m.run_id === null))
          if (!visible) continue
        }
        sessions.set(row.id, row)
      }
    }
  }

  async function readMessages(id: string) {
    const data = await read({ method: 'GET', path: `${base}/${id}/messages` }) as { messages: Message[] }
    return data.messages
  }

  async function messages(id: string) {
    return (await readMessages(id)).flatMap((m): ChatHistoryMessage[] => {
      if (m.role === 'tool' || m.content === null) return []
      return m.role === 'user'
        ? [{ role: 'user', content: m.content, at: m.created_at, delivered: true }]
        : [{ role: 'assistant', content: m.content, at: m.created_at, run_id: m.session_chat ? null : m.run_id, latency: null }]
    })
  }

  const send = (body: ChatHistoryRecord) => request({ method: 'POST', path: base + '/import', body })
  async function insert(id: string, message: ChatHistoryMessage, position?: number) {
    const { role, content, at } = message
    await read({ method: 'POST', path: `${base}/${id}/messages`, body: { role, content, at, position } })
  }

  async function keepCreated(record: ChatHistoryRecord) {
    try { display.keepDisplay(record) } catch (error) {
      await remove(record.id)
      throw error
    }
  }

  async function append(value: unknown) {
    if (!await kernel()) throw new Error('Kernel unavailable')
    const record = parseChatHistoryRecord(value)
    const { id, title, created_at, updated_at } = record
    if (!sessions.has(id)) {
      const response = await send({ ...record, messages: [], archived_at: null })
      const data = response.data as { id?: string; status?: string } | null
      if (!response.ok || data?.id !== id) throw new Error('Could not open chat session')
      if (data.status === 'imported') {
        sessions.set(id, { id, title, created_at, updated_at, archived_at: null, channel: 'desktop', workspace_id: null })
        await keepCreated({ ...display.get(id)!, title_source: 'prompt' })
      } else {
        await refresh()
        if (!sessions.has(id)) throw new Error('Unknown chat session')
      }
    }
    const delta = record.messages
    if (!delta.length) return
    const prior = await messages(id)
    // A failed model call may already have persisted the question.
    if (delta[0].role === 'user' && prior.at(-1)?.role === 'user' && prior.at(-1)?.content === delta[0].content) {
      delta.shift()
    }
    for (const message of delta) await insert(id, message)
    display.keepDisplay({ ...display.get(id)!, messages: [...prior, ...delta] })
  }

  async function align(record: ChatHistoryRecord) {
    const { id, messages: local } = record
    const row = sessions.get(id)
    if (!row) return false
    const remote = await messages(id)
    const same = (a: ChatHistoryMessage, b?: ChatHistoryMessage) => a.role === b?.role && a.content === b.content
    const missing: number[] = []
    let cursor = 0
    for (const [i, message] of local.entries()) {
      if (same(message, remote[cursor])) cursor++
      else missing.push(i)
    }
    if (cursor !== remote.length) return false
    for (const i of missing) await insert(id, local[i], i)
    const checked = missing.length ? await messages(id) : remote
    if (local.length !== checked.length || !local.every((m, i) => same(m, checked[i]))) return false

    const source = display.get(id)!.title_source
    if (row.title && row.title !== record.title && TITLE_RANK[source] > TITLE_RANK[record.title_source]) {
      record.title = row.title
      record.title_source = source
    }
    const archived = record.archived_at !== null
    if (row.title !== record.title || (row.archived_at !== null) !== archived) {
      await patch(id, { title: record.title, archived })
    }
    const saved = sessions.get(id)!
    return saved.title === record.title && (saved.archived_at !== null) === archived
  }

  async function initialize() {
    // Legacy knowledge runs already belong to separate sessions. Copy their
    // visible text during alignment without moving or reassigning those runs.
    const result = await uploadChatHistory(dir, record =>
      send(record.messages.some(m => m.role === 'assistant' && m.run_id) ? { ...record, messages: [] } : record))
    const fallback = (reason: string) => {
      console.warn('[chat-history] staying on v3 until next launch:', reason)
      store = legacy
      return result
    }
    const old = legacy.list()
    const file = (id: string) => path.join(dir, 'chat-history', id + '.json')
    if (result.failed || old.some(r => !fs.existsSync(file(r.id) + '.imported'))) return fallback('incomplete import')
    await refresh()
    const records = old.map(({ id }) => legacy.get(id)!)
    for (const record of records) {
      if (!await align(record)) return fallback('incomplete session ' + record.id)
    }
    const moved = new Map<string, string>()
    try {
      for (const record of records) {
        const original = file(record.id)
        const marker = original + '.imported'
        const backup = fs.statSync(marker).size ? original + '.' + Date.now() + '.imported' : marker
        fs.renameSync(original, backup)
        moved.set(original, backup)
        display.keepDisplay(record, true)
      }
    } catch (error) {
      for (const [original, backup] of moved) fs.renameSync(backup, original)
      throw error
    }
    store = display
    return result
  }

  let startup: ReturnType<typeof initialize> | undefined
  function start() {
    if (startup) return startup
    store = undefined
    startup = initialize().catch(error => {
      console.warn('[chat-history] startup failed, retaining local history', error)
      store = legacy
      startup = undefined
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
    record.messages = display.decorate(record.id, await messages(record.id))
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
  async function remove(id: unknown) {
    if (!await kernel()) return legacy.delete(id)
    const record = display.get(id)
    if (!record) throw new Error('Unknown chat session')
    const response = await request({ method: 'DELETE', path: `${base}/${record.id}` })
    if (!response.ok) throw new Error(response.status === 409 ? 'session_conflict' : 'delete_failed')
    sessions.delete(record.id)
    legacy.delete(record.id)
  }

  async function clear() {
    if (!await kernel()) return legacy.clear()
    let failure: unknown
    for (const { id } of await list()) {
      try { await remove(id) } catch (error) { failure ??= error }
    }
    if (failure) throw failure
  }

  async function create(input: Parameters<typeof newConversation>[0]) {
    if (!await kernel()) return legacy.create(input)
    const record = newConversation(input)
    const response = await send(record)
    const data = response.data as { id?: string; status?: string } | null
    if (!response.ok || data?.id !== record.id || data.status !== 'imported') throw new Error('Could not create chat session')
    const { id, title, created_at, updated_at, archived_at } = record
    sessions.set(id, { id, title, created_at, updated_at, archived_at, channel: 'desktop', workspace_id: null })
    await keepCreated(record)
    return chatHistorySummary(record)
  }

  return {
    start, kernel, local, list, get, search, setTitle, organize, append, delete: remove, clear,
    routing: {
      create,
      get: (id: unknown) => local().get(id),
      appendRun: (...args: Parameters<typeof legacy.appendRun>) => local().appendRun(...args),
      markDraftUnseen: (id: string) => local().markDraftUnseen(id),
    },
  }
}

