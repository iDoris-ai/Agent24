// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react'
import ChatPage from '../Chat'
import { ChatHistoryList } from './ChatHistoryList'
import { resetHistoryStore } from './history'
import { setLocale } from '../../i18n'
import { chatHistorySummary, type ChatHistoryRecord } from '../../../shared/chat-history'
import { aside } from './skill-list-aside'

// UI-33: the open conversation keeps the first prompt as its title. A model
// is not asked to title it on the interactive path. A manual rename still wins.

type Req = { method: string; path: string; body?: { session_id?: string; thinking?: string; messages?: Array<{ role: string; content: string }> } }
const isTitle = (req: Req) => req.body?.messages?.[0]?.role === 'system'

const proxy = vi.fn()
const titleCalls = () => proxy.mock.calls.map(c => c[0] as Req).filter(isTitle)

let saved: Map<string, ChatHistoryRecord>
const RANK = { prompt: 0, model: 1, schedule: 2, assistant: 2, user: 3 } as const
const summary = chatHistorySummary
/** Behaves as main/chat-history.ts does: a stronger title on file wins. */
const chatHistory = {
  list: vi.fn(async () => [...saved.values()].map(summary).sort((a, b) => b.updated_at.localeCompare(a.updated_at))),
  get: vi.fn(async (id: string) => saved.get(id) ?? null),
  save: vi.fn(async (r: ChatHistoryRecord) => {
    const before = saved.get(r.id)
    const record = before && RANK[before.title_source] > RANK[r.title_source]
      ? { ...structuredClone(r), title: before.title, title_source: before.title_source }
      : structuredClone(r)
    saved.set(r.id, record)
    return summary(record)
  }),
  delete: vi.fn(async (id: string) => { saved.delete(id) }),
  clear: vi.fn(async () => { saved.clear() }),
  setTitle: vi.fn(async (id: string, title: string, source: 'user' | 'model') => {
    const before = saved.get(id)
    if (!before) return null
    if (RANK[before.title_source] > RANK[source]) return summary(before)
    saved.set(id, { ...before, title, title_source: source })
    return summary(saved.get(id)!)
  }),
}

const renderBoth = () => render(<><ChatHistoryList showChat={() => {}} /><ChatPage /></>)
const send = (text: string) => {
  const box = screen.getByPlaceholderText(/输入消息/)
  fireEvent.change(box, { target: { value: text } })
  fireEvent.keyDown(box, { key: 'Enter', shiftKey: false })
}
/** Sends a prompt and waits for its reply and the page to settle. */
const turn = async (text: string, n: number) => {
  send(text)
  await waitFor(() => expect(screen.getAllByText('ack')).toHaveLength(n))
  await new Promise(r => setTimeout(r, 0))
}
const historyList = () => screen.getByRole('region', { name: '历史对话' })
/** UI-06 G2: renaming is in a conversation's ⋯ menu. */
const renameFromMenu = async (title: string) => {
  fireEvent.click(await within(historyList()).findByRole('button', { name: `对话「${title}」的操作` }))
  fireEvent.click(within(historyList()).getByRole('menuitem', { name: '重命名' }))
}
const sessionId = () => (proxy.mock.calls.map(c => c[0] as Req).find(r => r.method === 'POST' && r.path === '/api/v1/chat')!.body!.session_id)!

beforeEach(() => {
  setLocale('zh')
  vi.clearAllMocks()
  resetHistoryStore()
  saved = new Map()
  proxy.mockImplementation(() => Promise.resolve({ ok: true, status: 200, data: { message: { content: 'ack' } } }))
  Object.defineProperty(window, 'agent24', { value: { backendProxy: aside(proxy), chatHistory }, writable: true, configurable: true })
})
afterEach(() => { vi.restoreAllMocks() })

describe('prompt titles', () => {
  it('keeps the first prompt, sends that prompt to the selected model, and asks for no title', async () => {
    renderBoth()
    await turn('帮我写一份本周的周报', 1)
    await within(historyList()).findByRole('button', { name: '帮我写一份本周的周报' })
    const id = sessionId()
    expect(saved.get(id)).toMatchObject({ title: '帮我写一份本周的周报', title_source: 'prompt' })
    expect(titleCalls()).toHaveLength(0)
    const chats = proxy.mock.calls.map(c => c[0] as Req).filter(r => r.method === 'POST' && r.path === '/api/v1/chat')
    expect(chats).toHaveLength(1)
    expect(chats[0].body).toMatchObject({
      session_id: id,
      thinking: 'direct',
      messages: [expect.objectContaining({ role: 'user', content: '帮我写一份本周的周报' })],
    })
    await turn('再加一段总结', 2)
    expect(titleCalls()).toHaveLength(0)
    expect(saved.get(id)).toMatchObject({ title: '帮我写一份本周的周报', title_source: 'prompt' })
  })

  it('keeps a short first prompt instead of waiting for a model title', async () => {
    renderBoth()
    await turn('你好', 1)
    await turn('在吗', 2)
    expect(titleCalls()).toHaveLength(0)
    expect(saved.get(sessionId())).toMatchObject({ title: '你好', title_source: 'prompt' })
  })

  it('a manual rename wins over later turns', async () => {
    renderBoth()
    await turn('帮我写一份本周的周报', 1)
    await renameFromMenu('帮我写一份本周的周报')
    const input = within(historyList()).getByRole('textbox', { name: '对话标题' })
    fireEvent.change(input, { target: { value: '我的周报' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await within(historyList()).findByRole('button', { name: '我的周报' })
    await turn('再加一段总结', 2)
    expect(titleCalls()).toHaveLength(0)
    expect(chatHistory.setTitle).not.toHaveBeenCalledWith(expect.anything(), expect.anything(), 'model')
    expect(saved.get(sessionId())).toMatchObject({ title: '我的周报', title_source: 'user' })
    expect(within(historyList()).queryByRole('button', { name: '帮我写一份本周的周报' })).toBeNull()
  })

  it('a conversation opened from the history keeps its title; a new chat uses its own prompt', async () => {
    saved.set('chat_old_1', {
      format: 'agent24.desktop.chat-history', version: 3, id: 'chat_old_1', title: '旧', title_source: 'prompt', group_id: null, archived_at: null, runs: [], pending: [], initiator: 'user', unseen: [],
      created_at: '2026-11-07T10:00:00.000Z', updated_at: '2026-11-07T10:00:01.000Z',
      messages: [{ role: 'user', content: '旧', at: '2026-11-07T10:00:00.000Z', delivered: true }],
    })
    renderBoth()
    fireEvent.click(await within(await screen.findByRole('region', { name: '历史对话' })).findByRole('button', { name: '旧' }))
    await waitFor(() => expect(screen.getAllByText('旧').length).toBeGreaterThan(1))
    await turn('接着聊聊周报怎么写', 1)
    expect(titleCalls()).toHaveLength(0)
    expect(saved.get('chat_old_1')).toMatchObject({ title: '旧', title_source: 'prompt' })
    fireEvent.click(screen.getByRole('button', { name: /新对话/ }))
    await turn('另起一个话题：请假流程', 1)
    await within(historyList()).findByRole('button', { name: '另起一个话题：请假流程' })
    expect(titleCalls()).toHaveLength(0)
  })
})
