// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { act, render, screen, fireEvent, waitFor, within } from '@testing-library/react'
import ChatPage from '../Chat'
import { ChatHistoryList, shortTime } from './ChatHistoryList'
import { clearConversations, deleteConversation, getHistoryState, refreshHistory, resetHistoryStore, setRetrySleepForTests, showAssistantPanel } from './history'
import { setLocale } from '../../i18n'
import { chatHistorySummary, type ChatHistoryRecord } from '../../../shared/chat-history'
import { aside } from './skill-list-aside'

const proxy = vi.fn()
let saved: Map<string, ChatHistoryRecord>
const chatHistory = { list: vi.fn(), get: vi.fn(), save: vi.fn(), delete: vi.fn(), clear: vi.fn(), setTitle: vi.fn(), markSeen: vi.fn() }
const summary = chatHistorySummary
const RANK = { prompt: 0, model: 1, schedule: 2, assistant: 2, user: 3 } as const
/** Saves as main does: a stronger title on file is kept (main/chat-history.ts). */
function put(r: ChatHistoryRecord) {
  const before = saved.get(r.id)
  const record = before && RANK[before.title_source] > RANK[r.title_source]
    ? { ...structuredClone(r), title: before.title, title_source: before.title_source }
    : structuredClone(r)
  saved.set(r.id, record)
  return summary(record)
}
/** An in-memory store behind the bridge; reset before every test. */
function memoryStore() {
  chatHistory.list.mockReset().mockImplementation(async () => [...saved.values()]
    .map(summary)
    .sort((a, b) => b.updated_at.localeCompare(a.updated_at)))
  chatHistory.get.mockReset().mockImplementation(async (id: string) => saved.get(id) ?? null)
  chatHistory.save.mockReset().mockImplementation(async (r: ChatHistoryRecord) => put(r))
  chatHistory.delete.mockReset().mockImplementation(async (id: string) => { saved.delete(id) })
  chatHistory.clear.mockReset().mockImplementation(async () => { saved.clear() })
  // M6 C1: as main does, nothing of it unseen any more; null when not on file.
  chatHistory.markSeen.mockReset().mockImplementation(async (id: string) => {
    const before = saved.get(id)
    if (!before) return null
    saved.set(id, { ...before, unseen: [] })
    return summary(saved.get(id)!)
  })
  chatHistory.setTitle.mockReset().mockImplementation(async (id: string, title: string, source: 'user' | 'model') => {
    const before = saved.get(id)
    if (!before) return null
    if (RANK[before.title_source] > RANK[source]) return summary(before)
    saved.set(id, { ...before, title, title_source: source })
    return summary(saved.get(id)!)
  })
}

function stored(id: string, title: string, updated: string): ChatHistoryRecord {
  return {
    format: 'agent24.desktop.chat-history', version: 3, id, title, title_source: 'prompt', group_id: null, archived_at: null, runs: [], pending: [], initiator: 'user', unseen: [],
    created_at: '2026-11-07T10:00:00.000Z', updated_at: updated,
    messages: [
      { role: 'user', content: title, at: '2026-11-07T10:00:00.000Z', delivered: true },
      { role: 'assistant', content: `答：${title}`, at: '2026-11-07T10:00:01.000Z', run_id: null,
        latency: { modelName: 'qwen', tier: 'local', firstTokenMs: null, totalMs: 1200 } },
      { role: 'user', content: '没发出去的', at: '2026-11-07T10:00:02.000Z', delivered: false },
    ],
  }
}

/** Failed saves wait for `retry()` instead of a timer, so tests decide when
 *  a retry happens, however slow the queries before it are. */
let waiting: Array<() => void> = []
function holdRetries() {
  setRetrySleepForTests(() => new Promise<void>(go => { waiting.push(go) }))
}
async function retry() {
  await waitFor(() => expect(waiting.length).toBeGreaterThan(0))
  const go = waiting
  waiting = []
  go.forEach(g => g())
  await new Promise(r => setTimeout(r, 0))
}

/** These calls to save (1-based) fail; the others save as usual. */
function failSave(...nth: number[]) {
  let calls = 0
  chatHistory.save.mockImplementation(async (r: ChatHistoryRecord) => {
    calls += 1
    if (nth.includes(calls)) throw new Error('ENOSPC')
    return put(r)
  })
}

const showChat = vi.fn()
function renderBoth() {
  return render(<><ChatHistoryList showChat={showChat} /><ChatPage /></>)
}
const send = (text: string) => {
  const box = screen.getByPlaceholderText(/输入消息/)
  fireEvent.change(box, { target: { value: text } })
  fireEvent.keyDown(box, { key: 'Enter', shiftKey: false })
}
const historyList = () => screen.getByRole('region', { name: '历史对话' })
const findHistoryList = () => screen.findByRole('region', { name: '历史对话' })

/** UI-06 G2: a conversation's actions are in its ⋯ menu; deleting asks first. */
const menuOf = (title: string) => {
  fireEvent.click(within(historyList()).getByRole('button', { name: `对话「${title}」的操作` }))
  return within(historyList()).getByRole('menu')
}
const deleteItem = (title: string) => within(menuOf(title)).getByRole('menuitem', { name: '删除…' })
function deleteFromMenu(title: string) {
  fireEvent.click(deleteItem(title))
  answerDialog(true)
}
const renameFromMenu = (title: string) => fireEvent.click(within(menuOf(title)).getByRole('menuitem', { name: '重命名' }))

/** P3-A: deleting asks in ui/'s Dialog (was window.confirm): answer it. */
const answerDialog = (yes: boolean) => fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: yes ? '删除' : '取消' }))

beforeEach(() => {
  setLocale('zh')
  vi.clearAllMocks()
  resetHistoryStore()
  saved = new Map()
  waiting = []
  memoryStore()
  // A title request (UI-04 T2, tested in title-gen.test.tsx) finds no model
  // here, so the prompt's title stays; every other call is the chat's.
  proxy.mockImplementation(async (req: { body?: { messages?: Array<{ role: string }> } }) =>
    req.body?.messages?.[0]?.role === 'system'
      ? { ok: false, status: 503, data: { error: { code: 'provider_unavailable', message: 'no local model' } } }
      : { ok: true, status: 200, data: { message: { content: 'ack' } } })
  Object.defineProperty(window, 'agent24', { value: { backendProxy: aside(proxy), chatHistory }, writable: true, configurable: true })
})
afterEach(() => { vi.restoreAllMocks() })

describe('chat history', () => {
  it('saves each conversation under its session_id, and lists it', async () => {
    renderBoth()
    expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull()
    send('第一个问题')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    const sessionId = proxy.mock.calls[0][0].body.session_id
    await waitFor(() => expect(saved.get(sessionId)?.messages).toHaveLength(2))
    const record = saved.get(sessionId)!
    expect(record).toMatchObject({ format: 'agent24.desktop.chat-history', version: 3, id: sessionId, title: '第一个问题' })
    expect(record.messages[0]).toMatchObject({ role: 'user', content: '第一个问题', delivered: true })
    expect(record.messages[1]).toMatchObject({ role: 'assistant', content: 'ack', run_id: null })
    expect(record.messages.every(m => /Z$/.test(m.at))).toBe(true)
    const item = await within(await screen.findByRole('region', { name: '历史对话' })).findByRole('button', { name: '第一个问题' })
    expect(item).toHaveAttribute('aria-current', 'true')
    // Saves update the list themselves: the whole list is read once, at mount.
    expect(chatHistory.list).toHaveBeenCalledTimes(1)
  })

  it('opens a saved conversation and continues it under the same session_id', async () => {
    const old = stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z')
    old.messages.push({ role: 'assistant', content: '本地模型暂时不可用，请稍后再试。', at: old.updated_at, run_id: null, latency: null })
    saved.set(old.id, old)
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '旧话题' }))
    expect(showChat).toHaveBeenCalled()
    await waitFor(() => expect(screen.getByText('答：旧话题')).toBeInTheDocument())
    expect(screen.getByText('未发送')).toBeInTheDocument()
    expect(screen.getByText('本地模型暂时不可用，请稍后再试。')).toBeInTheDocument()
    // Opening alone writes nothing.
    expect(chatHistory.save).not.toHaveBeenCalled()

    send('接着问')
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(1))
    const body = proxy.mock.calls[0][0].body
    expect(body.session_id).toBe('chat_old_1')
    // The prompt that was never sent is not sent now as context either.
    expect(body.messages).toEqual([
      { role: 'user', content: '旧话题' },
      { role: 'assistant', content: '答：旧话题' },
      { role: 'user', content: '接着问' },
    ])
    await waitFor(() => expect(saved.get('chat_old_1')?.messages).toHaveLength(6))
  })

  it('deleting the open conversation starts a new chat; deleting another keeps it', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T11:00:02.000Z'))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    await waitFor(() => expect(screen.getByText('答：话题甲')).toBeInTheDocument())

    deleteFromMenu('话题乙')
    await waitFor(() => expect(within(historyList()).queryByRole('button', { name: '话题乙' })).toBeNull())
    expect(screen.getByText('答：话题甲')).toBeInTheDocument()

    deleteFromMenu('话题甲')
    await waitFor(() => expect(screen.queryByText('答：话题甲')).toBeNull())
    expect(saved.size).toBe(0)
    expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull()
  })

  it('clears everything only after confirmation', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题甲' })
    fireEvent.click(within(historyList()).getByRole('button', { name: '清空' }))
    answerDialog(false)
    expect(chatHistory.clear).not.toHaveBeenCalled()
    fireEvent.click(within(historyList()).getByRole('button', { name: '清空' }))
    answerDialog(true)
    await waitFor(() => expect(chatHistory.clear).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull())
  })

  it('does not delete the open conversation or clear while its reply is in flight', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    let reply!: (v: unknown) => void
    proxy.mockReturnValueOnce(new Promise(r => { reply = r }))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    await waitFor(() => expect(screen.getByText('答：话题甲')).toBeInTheDocument())
    send('再问一句')
    await waitFor(() => expect(deleteItem('话题甲')).toBeDisabled())
    expect(within(historyList()).getByRole('button', { name: '清空' })).toBeDisabled()
    expect(within(historyList()).getByRole('button', { name: '话题乙' })).toBeDisabled()
    expect(deleteItem('话题乙')).toBeEnabled()

    reply({ ok: true, status: 200, data: { message: { content: '后来的答' } } })
    await waitFor(() => expect(saved.get('chat_a_1')?.messages.at(-1)?.content).toBe('后来的答'))
    await waitFor(() => expect(deleteItem('话题甲')).toBeEnabled())
  })

  it('a load that finishes after "New chat" is dropped', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    let load!: (v: ChatHistoryRecord | null) => void
    chatHistory.get.mockImplementationOnce(() => new Promise(r => { load = r }))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    fireEvent.click(screen.getByRole('button', { name: '新对话' }))
    load(saved.get('chat_a_1')!)
    await new Promise(r => setTimeout(r, 0))
    expect(screen.queryByText('答：话题甲')).toBeNull()
    send('新话题')
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(1))
    expect(proxy.mock.calls[0][0].body.session_id).not.toBe('chat_a_1')
    expect(proxy.mock.calls[0][0].body.messages).toEqual([{ role: 'user', content: '新话题' }])
  })

  it('「助理」 leaves the open conversation for the panel; opened again it has its draft', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    const item = await within(await findHistoryList()).findByRole('button', { name: '话题甲' })
    fireEvent.click(item)
    expect(await screen.findByText('答：话题甲')).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText(/输入消息/), { target: { value: '没写完' } })
    act(() => showAssistantPanel())
    expect(screen.queryByText('答：话题甲')).toBeNull()
    expect(screen.getByRole('heading', { name: 'Agent24' })).toBeInTheDocument()
    expect(screen.getByPlaceholderText(/输入消息/)).toHaveValue('')
    expect(item).not.toHaveAttribute('aria-current')
    // Already the panel: what is typed there stays.
    fireEvent.change(screen.getByPlaceholderText(/输入消息/), { target: { value: '新的草稿' } })
    act(() => showAssistantPanel())
    expect(screen.getByPlaceholderText(/输入消息/)).toHaveValue('新的草稿')
    fireEvent.click(item)
    expect(await screen.findByText('答：话题甲')).toBeInTheDocument()
    expect(screen.getByPlaceholderText(/输入消息/)).toHaveValue('没写完')
  })

  it('「助理」 drops a conversation still loading, and stays with one being answered', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    let load!: (v: ChatHistoryRecord | null) => void
    chatHistory.get.mockImplementationOnce(() => new Promise(r => { load = r }))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    act(() => showAssistantPanel())
    load(saved.get('chat_a_1')!)
    await act(() => new Promise(r => setTimeout(r, 0)))
    expect(screen.queryByText('答：话题甲')).toBeNull()

    let reply!: (v: unknown) => void
    proxy.mockImplementationOnce(() => new Promise(r => { reply = r }))
    send('新话题')
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(1))
    act(() => showAssistantPanel())
    expect(document.querySelector('.message.user')).toHaveTextContent('新话题')
    reply({ ok: true, status: 200, data: { message: { content: '后来的答' } } })
    expect(await screen.findByText('后来的答')).toBeInTheDocument()
  })

  it('a save finishing after "New chat" does not mark the old conversation open again', async () => {
    const pending: Array<() => void> = []
    chatHistory.save.mockImplementation(async (r: ChatHistoryRecord) => {
      await new Promise<void>(done => pending.push(done))
      saved.set(r.id, structuredClone(r))
    })
    renderBoth()
    send('话题丙')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: '新对话' }))
    fireEvent.change(screen.getByPlaceholderText(/输入消息/), { target: { value: '草稿' } })
    pending.forEach(done => done())
    const item = await within(await findHistoryList()).findByRole('button', { name: '话题丙' })
    expect(item).not.toHaveAttribute('aria-current')
    // Deleting it now leaves the new chat and its draft alone.
    deleteFromMenu('话题丙')
    await waitFor(() => expect(saved.size).toBe(0))
    expect(screen.getByPlaceholderText(/输入消息/)).toHaveValue('草稿')
  })

  it('retries a failed save of the finished reply without another change', async () => {
    // The save holding the reply (the second) fails once, then succeeds on its own retry.
    failSave(2)
    holdRetries()
    renderBoth()
    send('一')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(2))
    expect(saved.size).toBe(1)
    expect([...saved.values()][0].messages).toHaveLength(1)
    await retry()
    await waitFor(() => expect([...saved.values()][0]?.messages).toHaveLength(2))
  })

  it('a failed older save, retried late, does not overwrite the newer one with the reply', async () => {
    // The prompt-only save fails; the reply's save then succeeds before the retry.
    failSave(1)
    holdRetries()
    renderBoth()
    send('一')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect([...saved.values()][0]?.messages).toHaveLength(2))
    await retry()
    expect([...saved.values()][0]?.messages).toHaveLength(2)
    expect(chatHistory.save).toHaveBeenCalledTimes(2)
  })

  it('deleting another conversation does not cancel a retry', async () => {
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    failSave(2)
    holdRetries()
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题乙' })
    send('一')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(2))
    deleteFromMenu('话题乙')
    await waitFor(() => expect(saved.has('chat_b_1')).toBe(false))
    await retry()
    await waitFor(() => expect([...saved.values()][0]?.messages).toHaveLength(2))
  })

  it('a retry still waiting gives up once the conversation is deleted', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    await waitFor(() => expect(screen.getByText('答：话题甲')).toBeInTheDocument())
    failSave(2)
    holdRetries()
    send('再问')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(deleteItem('话题甲')).toBeEnabled())
    deleteFromMenu('话题甲')
    // Keep the conversation open until main confirms the deletion.
    expect(screen.getByText('答：话题甲')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByText('答：话题甲')).toBeNull())
    await waitFor(() => expect(saved.has('chat_a_1')).toBe(false))
    await retry()
    expect(saved.has('chat_a_1')).toBe(false)
  })

  it('reopening a conversation while its save waits to retry keeps the reply (PR-Daemon B1)', async () => {
    failSave(2)
    holdRetries()
    renderBoth()
    send('问A')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(2))
    // On disk: only the prompt; the reply's save waits to retry.
    expect([...saved.values()][0].messages.map(m => m.content)).toEqual(['问A'])
    // New chat, then reopen A inside the retry wait: the page gets the
    // unsaved record with the reply, not the prompt-only file.
    fireEvent.click(screen.getByRole('button', { name: '新对话' }))
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '问A' }))
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    proxy.mockResolvedValueOnce({ ok: true, status: 200, data: { message: { content: 'ack2' } } })
    send('第二问')
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(2))
    expect(proxy.mock.calls[1][0].body.messages).toEqual([
      { role: 'user', content: '问A' }, { role: 'assistant', content: 'ack' }, { role: 'user', content: '第二问' },
    ])
    await waitFor(() => expect([...saved.values()][0]?.messages.map(m => m.content)).toEqual(['问A', 'ack', '第二问', 'ack2']))
    await retry()
    expect([...saved.values()][0]?.messages.map(m => m.content)).toEqual(['问A', 'ack', '第二问', 'ack2'])
    expect([...saved.values()][0]?.messages[0]).toMatchObject({ delivered: true })
  })

  it('a conversation deleted while it is being opened is not opened (L1)', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    let load!: (v: ChatHistoryRecord | null) => void
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题乙' })
    chatHistory.get.mockImplementationOnce(() => new Promise(r => { load = r }))
    fireEvent.click(within(historyList()).getByRole('button', { name: '话题乙' }))
    const copy = saved.get('chat_b_1')!
    deleteFromMenu('话题乙')
    await waitFor(() => expect(saved.has('chat_b_1')).toBe(false))
    load(copy)
    await new Promise(r => setTimeout(r, 0))
    expect(screen.queryByText('答：话题乙')).toBeNull()
    send('新的')
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(1))
    expect(saved.has('chat_b_1')).toBe(false)
  })

  it.each([
    ['deleted', (title: string) => deleteFromMenu(title)],
    ['cleared', () => { fireEvent.click(within(historyList()).getByRole('button', { name: '清空' })); answerDialog(true) }],
  ])('the last save, failing and waiting to retry, stays gone once %s (L4)', async (_name, remove) => {
    // The reply's save (the second) fails and waits to retry.
    failSave(2)
    holdRetries()
    renderBoth()
    send('问C')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(2))
    await within(await findHistoryList()).findByRole('button', { name: '问C' })
    remove('问C')
    await waitFor(() => expect(saved.size).toBe(0))
    await retry()
    expect(saved.size).toBe(0)
    expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull()
  })

  it('a save finishing after its conversation was deleted does not list it again', async () => {
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题乙' })
    let finish!: () => void
    chatHistory.save.mockImplementationOnce(async (r: ChatHistoryRecord) => {
      await new Promise<void>(d => { finish = d })
      saved.set(r.id, structuredClone(r))
    })
    send('问D')
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(1))
    // While that save is in flight the page is busy; delete another, then
    // check the in-flight one does not resurrect a deleted entry either.
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    const id = proxy.mock.calls[0][0].body.session_id as string
    fireEvent.click(screen.getByRole('button', { name: '新对话' }))
    await within(historyList()).findByRole('button', { name: '问D' })
    deleteFromMenu('问D')
    await waitFor(() => expect(within(historyList()).queryByRole('button', { name: '问D' })).toBeNull())
    finish()
    await new Promise(r => setTimeout(r, 0))
    expect(within(historyList()).queryByRole('button', { name: '问D' })).toBeNull()
    expect(id).toMatch(/^chat_/)
  })

  it('clicking the open conversation drops another one still loading', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '话题甲' }))
    await waitFor(() => expect(screen.getByText('答：话题甲')).toBeInTheDocument())
    let load!: (v: ChatHistoryRecord | null) => void
    chatHistory.get.mockImplementationOnce(() => new Promise(r => { load = r }))
    fireEvent.click(within(historyList()).getByRole('button', { name: '话题乙' }))
    fireEvent.click(within(historyList()).getByRole('button', { name: '话题甲' }))
    load(saved.get('chat_b_1')!)
    await new Promise(r => setTimeout(r, 0))
    expect(screen.getByText('答：话题甲')).toBeInTheDocument()
    expect(screen.queryByText('答：话题乙')).toBeNull()
  })

  it('a list read that started before a retried save was listed does not undo it', async () => {
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    // Both saves of the new conversation fail: nothing of it is on disk yet.
    failSave(1, 2)
    holdRetries()
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题乙' })
    send('问E')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.save).toHaveBeenCalledTimes(2))
    expect(saved.size).toBe(1)
    // Deleting B starts a list read, held here: its snapshot has no 问E.
    let listed!: (v: unknown) => void
    chatHistory.list.mockImplementationOnce(() => new Promise(r => { listed = r }))
    deleteFromMenu('话题乙')
    await waitFor(() => expect(chatHistory.list).toHaveBeenCalledTimes(2))
    // Meanwhile the reply's retry succeeds and lists 问E.
    await retry()
    await within(historyList()).findByRole('button', { name: '问E' })
    listed([])
    await new Promise(r => setTimeout(r, 0))
    expect(within(historyList()).getByRole('button', { name: '问E' })).toBeInTheDocument()
  })

  it('works without the history bridge: the chat goes on, nothing is listed', async () => {
    Object.defineProperty(window, 'agent24', { value: { backendProxy: aside(proxy) }, writable: true, configurable: true })
    renderBoth()
    send('你好')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull()
  })
})

describe('renaming a conversation (UI-04)', () => {
  const rename = async (from: string) => {
    await findHistoryList()
    renameFromMenu(from)
    return within(historyList()).getByRole('textbox', { name: '对话标题' }) as HTMLInputElement
  }

  it('renames from its menu and Enter; later saves of the conversation keep the new title', async () => {
    renderBoth()
    send('第一个问题')
    await waitFor(() => expect(screen.getByText('ack')).toBeInTheDocument())
    const id = proxy.mock.calls[0][0].body.session_id
    await within(await findHistoryList()).findByRole('button', { name: '第一个问题' })
    const input = await rename('第一个问题')
    expect(input.value).toBe('第一个问题')
    fireEvent.change(input, { target: { value: '  周报  草稿 ' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await within(historyList()).findByRole('button', { name: '周报 草稿' })
    expect(chatHistory.setTitle).toHaveBeenCalledTimes(1)
    expect(chatHistory.setTitle).toHaveBeenCalledWith(id, '周报 草稿', 'user')
    await waitFor(() => expect(within(historyList()).getByRole('button', { name: '周报 草稿' })).toHaveFocus())
    // The next turn saves the first prompt's title again; the rename stays.
    proxy.mockResolvedValueOnce({ ok: true, status: 200, data: { message: { content: 'ack2' } } })
    send('第二个问题')
    await waitFor(() => expect(saved.get(id)?.messages).toHaveLength(4))
    await waitFor(() => expect(chatHistory.save.mock.calls.at(-1)?.[0].messages).toHaveLength(4))
    await new Promise(r => setTimeout(r, 0))
    expect(chatHistory.save.mock.calls.at(-1)?.[0]).toMatchObject({ title: '第一个问题', title_source: 'prompt' })
    expect(saved.get(id)).toMatchObject({ title: '周报 草稿', title_source: 'user' })
    expect(within(historyList()).getByRole('button', { name: '周报 草稿' })).toBeInTheDocument()
    expect(within(historyList()).queryByRole('button', { name: '第一个问题' })).toBeNull()
  })

  it('Escape, an empty title or the same title change nothing', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    let input = await rename('旧话题')
    fireEvent.change(input, { target: { value: '不要了' } })
    fireEvent.keyDown(input, { key: 'Escape' })
    expect(within(historyList()).queryByRole('textbox')).toBeNull()
    input = await rename('旧话题')
    fireEvent.change(input, { target: { value: '   ' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    input = await rename('旧话题')
    fireEvent.keyDown(input, { key: 'Enter' })
    await new Promise(r => setTimeout(r, 0))
    expect(chatHistory.setTitle).not.toHaveBeenCalled()
    expect(within(historyList()).getByRole('button', { name: '旧话题' })).toBeInTheDocument()
  })

  it('a double click or F2 starts a rename; leaving the box saves it once', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_old_2', stored('chat_old_2', '另一个', '2026-11-07T09:00:02.000Z'))
    renderBoth()
    const list = await findHistoryList()
    fireEvent.doubleClick(await within(list).findByRole('button', { name: '旧话题' }))
    let input = within(historyList()).getByRole('textbox', { name: '对话标题' })
    fireEvent.change(input, { target: { value: '改过的' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    fireEvent.blur(input)
    await within(historyList()).findByRole('button', { name: '改过的' })
    fireEvent.keyDown(within(historyList()).getByRole('button', { name: '另一个' }), { key: 'F2' })
    input = within(historyList()).getByRole('textbox', { name: '对话标题' })
    fireEvent.change(input, { target: { value: '也改了' } })
    fireEvent.blur(input)
    await within(historyList()).findByRole('button', { name: '也改了' })
    expect(chatHistory.setTitle.mock.calls).toEqual([
      ['chat_old_1', '改过的', 'user'],
      ['chat_old_2', '也改了', 'user'],
    ])
  })

  it('keeps a rename to 80 characters without splitting one', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    const input = await rename('旧话题')
    fireEvent.change(input, { target: { value: `${'字'.repeat(79)}👍🏽多余` } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalledWith('chat_old_1', `${'字'.repeat(79)}👍🏽`, 'user'))
  })

  it('Enter or Escape while an input method composes does not end the rename (Codex R1-2)', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    const input = await rename('旧话题')
    fireEvent.change(input, { target: { value: 'zhou' } })
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true })
    fireEvent.keyDown(input, { key: 'Escape', keyCode: 229 })
    expect(within(historyList()).getByRole('textbox', { name: '对话标题' })).toBe(input)
    fireEvent.change(input, { target: { value: '周报' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await within(historyList()).findByRole('button', { name: '周报' })
    expect(chatHistory.setTitle.mock.calls).toEqual([['chat_old_1', '周报', 'user']])
  })

  it('a box left as it opened renames nothing, even after an earlier rename lands (Codex R1-1)', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    let answer!: () => void
    chatHistory.setTitle.mockImplementationOnce((id: string, title: string) => new Promise(r => {
      answer = () => { saved.set(id, { ...saved.get(id)!, title, title_source: 'user' }); r(summary(saved.get(id)!)) }
    }))
    let input = await rename('旧话题')
    fireEvent.change(input, { target: { value: '新名' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalledTimes(1))
    // Opened again while the rename is on its way: the box still says 旧话题.
    input = await rename('旧话题')
    answer()
    // The row is still being edited while the new title lands.
    await waitFor(() => expect(getHistoryState().items[0]?.title).toBe('新名'))
    fireEvent.blur(input)
    await new Promise(r => setTimeout(r, 0))
    expect(chatHistory.setTitle).toHaveBeenCalledTimes(1)
    expect(saved.get('chat_old_1')?.title).toBe('新名')
  })

  it('shortening a title longer than 80 characters to 80 is a rename (Codex R2-1)', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '字'.repeat(81), '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '字'.repeat(81) })
    const input = await rename('字'.repeat(81))
    fireEvent.change(input, { target: { value: '字'.repeat(80) } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalledWith('chat_old_1', '字'.repeat(80), 'user'))
  })

  it('keeps 80 long emoji sequences whole (Codex R1-3)', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    const input = await rename('旧话题')
    expect(input).not.toHaveAttribute('maxlength')
    const family = '👨‍👩‍👧‍👦' // 11 UTF-16 units, one character
    fireEvent.change(input, { target: { value: family.repeat(81) } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalledWith('chat_old_1', family.repeat(80), 'user'))
  })

  it('a rename answered after its conversation was deleted does not list it again', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    let answer!: (v: unknown) => void
    chatHistory.setTitle.mockImplementationOnce(() => new Promise(r => { answer = r }))
    const input = await rename('旧话题')
    fireEvent.change(input, { target: { value: '新名' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalled())
    deleteFromMenu('旧话题')
    await waitFor(() => expect(chatHistory.delete).toHaveBeenCalledWith('chat_old_1'))
    answer({ ...summary(saved.get('chat_old_1') ?? stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z')), title: '新名', title_source: 'user' })
    await new Promise(r => setTimeout(r, 0))
    expect(screen.queryByRole('button', { name: '新名' })).toBeNull()
    expect(screen.queryByRole('region', { name: '历史对话' })).toBeNull()
  })

  it('a list read that started before a rename does not undo it', async () => {
    saved.set('chat_a_1', stored('chat_a_1', '话题甲', '2026-11-07T10:00:02.000Z'))
    saved.set('chat_b_1', stored('chat_b_1', '话题乙', '2026-11-07T09:00:02.000Z'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '话题甲' })
    // Deleting B starts a list read, held here: its snapshot has the old title.
    const snapshot = await chatHistory.list()
    let listed!: (v: unknown) => void
    chatHistory.list.mockImplementationOnce(() => new Promise(r => { listed = r }))
    deleteFromMenu('话题乙')
    await waitFor(() => expect(chatHistory.list).toHaveBeenCalledTimes(3))
    const input = await rename('话题甲')
    fireEvent.change(input, { target: { value: '甲改名' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await within(historyList()).findByRole('button', { name: '甲改名' })
    listed(snapshot.filter((s: { id: string }) => s.id !== 'chat_b_1'))
    await new Promise(r => setTimeout(r, 0))
    expect(within(historyList()).getByRole('button', { name: '甲改名' })).toBeInTheDocument()
    expect(within(historyList()).queryByRole('button', { name: '话题甲' })).toBeNull()
  })

  it('a failed rename keeps the old title', async () => {
    saved.set('chat_old_1', stored('chat_old_1', '旧话题', '2026-11-07T10:00:02.000Z'))
    chatHistory.setTitle.mockRejectedValueOnce(new Error('EACCES'))
    renderBoth()
    await within(await findHistoryList()).findByRole('button', { name: '旧话题' })
    const input = await rename('旧话题')
    fireEvent.change(input, { target: { value: '新名' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(chatHistory.setTitle).toHaveBeenCalled())
    await new Promise(r => setTimeout(r, 0))
    expect(within(historyList()).getByRole('button', { name: '旧话题' })).toBeInTheDocument()
  })
})

describe('finding a conversation (UI-04 T3)', () => {
  it('conversations with the same title show their time; the tooltip adds the first prompt', async () => {
    const a = stored('chat_a_1', '周报', '2026-11-07T10:00:00.000Z')
    const b = stored('chat_b_1', '周报', '2026-11-08T09:30:00.000Z')
    b.messages[0] = { ...b.messages[0], content: '写本周周报' }
    const c = stored('chat_c_1', '请假', '2026-11-06T08:00:00.000Z')
    for (const r of [a, b, c]) saved.set(r.id, r)
    render(<ChatHistoryList showChat={showChat} />)
    const list = await findHistoryList()
    const later = await within(list).findByRole('button', { name: `周报 ${shortTime(b.updated_at)}` })
    expect(within(list).getByRole('button', { name: `周报 ${shortTime(a.updated_at)}` })).toBeInTheDocument()
    expect(within(list).getByRole('button', { name: '请假' })).toBeInTheDocument()
    expect(within(list).getByRole('button', { name: `对话「周报 ${shortTime(b.updated_at)}」的操作` })).toBeInTheDocument()
    expect(later).toHaveAttribute('title', `周报 · 写本周周报 · ${shortTime(b.updated_at)}`)
    // The first prompt is left out of the tooltip when it is the title.
    expect(within(list).getByRole('button', { name: '请假' })).toHaveAttribute('title', `请假 · ${shortTime(c.updated_at)}`)
  })

  it('writes the time as MM-DD HH:mm in local time', () => {
    const d = new Date(2026, 10, 8, 9, 5)
    expect(shortTime(d.toISOString())).toBe('11-08 09:05')
    expect(shortTime('不是时间')).toBe('')
  })
})

// M6 C1: opening a conversation marks it seen (docs/ui/ASSISTANT-C.md §4).
describe('opening a conversation marks it seen (M6 C1)', () => {
  /** A schedule's conversation with a run not seen yet. Its run is left out
   *  of `runs` so that no card polls the daemon here (the bridge does not
   *  check); TaskCard.test.tsx shows the cards. */
  const unseenOne = (id: string, title: string): ChatHistoryRecord =>
    ({ ...stored(id, title, '2026-11-07T10:00:02.000Z'), initiator: 'schedule', unseen: ['run_1'] })
  const listed = (id: string) => getHistoryState().items.find(item => item.id === id)

  it('asks main to mark it seen and lists what main answers; opening still writes nothing', async () => {
    saved.set('chat_sch_1', unseenOne('chat_sch_1', '日程：周报'))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '日程：周报' }))
    await waitFor(() => expect(screen.getByText('答：日程：周报')).toBeInTheDocument())
    await waitFor(() => expect(chatHistory.markSeen).toHaveBeenCalledWith('chat_sch_1'))
    expect(chatHistory.markSeen).toHaveBeenCalledTimes(1)
    await waitFor(() => expect(listed('chat_sch_1')?.unseen).toEqual([]))
    expect(chatHistory.save).not.toHaveBeenCalled()
  })

  it('a failed mark leaves it unseen in the list, and the conversation open', async () => {
    saved.set('chat_sch_1', unseenOne('chat_sch_1', '日程：周报'))
    chatHistory.markSeen.mockRejectedValueOnce(new Error('EIO'))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '日程：周报' }))
    await waitFor(() => expect(chatHistory.markSeen).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(screen.getByText('答：日程：周报')).toBeInTheDocument())
    expect(listed('chat_sch_1')?.unseen).toEqual(['run_1'])
  })

  it('a bridge without markSeen still opens it', async () => {
    saved.set('chat_sch_1', unseenOne('chat_sch_1', '日程：周报'))
    Object.defineProperty(window, 'agent24', {
      value: { backendProxy: proxy, chatHistory: { ...chatHistory, markSeen: undefined } }, writable: true, configurable: true,
    })
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '日程：周报' }))
    await waitFor(() => expect(screen.getByText('答：日程：周报')).toBeInTheDocument())
    expect(listed('chat_sch_1')?.unseen).toEqual(['run_1'])
  })

  it('a conversation deleted while main marks it seen is not listed again', async () => {
    saved.set('chat_sch_1', unseenOne('chat_sch_1', '日程：周报'))
    let answer: (value: unknown) => void = () => {}
    chatHistory.markSeen.mockImplementationOnce(() => new Promise(r => { answer = r }))
    renderBoth()
    fireEvent.click(await within(await findHistoryList()).findByRole('button', { name: '日程：周报' }))
    await waitFor(() => expect(chatHistory.markSeen).toHaveBeenCalledTimes(1))
    deleteFromMenu('日程：周报')
    await waitFor(() => expect(listed('chat_sch_1')).toBeUndefined())
    answer(summary({ ...unseenOne('chat_sch_1', '日程：周报'), unseen: [] }))
    await new Promise(r => setTimeout(r, 0))
    expect(listed('chat_sch_1')).toBeUndefined()
  })
})

it('shows a disconnected history and retries without treating it as an empty list', async () => {
  saved.set('chat_old', stored('chat_old', '已恢复对话', '2026-11-07T10:00:00Z'))
  chatHistory.list.mockRejectedValueOnce(new Error('offline'))
  render(<ChatHistoryList showChat={showChat} />)
  expect(await screen.findByText('后台服务未连接')).toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: '重试' }))
  expect(await screen.findByText('已恢复对话')).toBeInTheDocument()
  expect(screen.queryByText('后台服务未连接')).toBeNull()
})

it('refreshes from the kernel after a reply without sending a transcript to save', async () => {
  const append = await kernelPage()
  send('内核对话')
  await screen.findByText('ack')
  await waitFor(() => expect(chatHistory.list).toHaveBeenCalledTimes(2))
  expect(append).toHaveBeenCalledWith(expect.objectContaining({ id: proxy.mock.calls[0][0].body.session_id, messages: [] }))
  expect(chatHistory.save).not.toHaveBeenCalled()
})

async function kernelPage() {
  const append = vi.fn(async (r: ChatHistoryRecord) => {
    put({ ...r, messages: [...(saved.get(r.id)?.messages ?? []), ...r.messages] })
  })
  Object.assign(window.agent24, { chatHistory: { ...chatHistory, kernel: async () => true, append } })
  renderBoth()
  await waitFor(() => expect(getHistoryState().kernel).toBe(true))
  return append
}

it.each([['请上网查一下 Electron 最新稳定版'], ['今天的天气如何？', '上网查一下']])('persists %s before a kernel search', async (...questions) => {
  const search = vi.fn(async ({ sessionId }: { sessionId: string }) => {
    const written = saved.get(sessionId)?.messages.filter(m => m.role === 'user').map(m => m.content)
    return { ok: false, reason: 'refused', written }
  })
  Object.assign(window.agent24, { publicWebSearch: search })
  await kernelPage()
  for (const q of questions) {
    send(q)
    if (q === '今天的天气如何？') await screen.findByText(/要我.*上网|可以.*上网/)
  }
  await waitFor(() => expect(search).toHaveBeenCalledTimes(1))
  expect((await search.mock.results[0].value).written).toEqual(questions)
  await waitFor(() => expect([...saved.values()][0].messages).toHaveLength(2 * questions.length))
})

it('stops before public search when the typed question write fails', async () => {
  const search = vi.fn().mockResolvedValue({ ok: false, reason: 'refused' })
  Object.assign(window.agent24, { publicWebSearch: search })
  const append = await kernelPage()
  append.mockRejectedValue(new Error('offline'))
  send('请上网查一下 Electron 最新稳定版')
  await waitFor(() => expect(append).toHaveBeenCalled())
  expect(search).not.toHaveBeenCalled()
})

it('records a local upload turn even without a model response', async () => {
  const append = await kernelPage()
  send('上传文档到知识库')
  await waitFor(() => expect(append).toHaveBeenCalled())
  expect([...saved.values()][0].messages).toMatchObject([{ role: 'user', content: '上传文档到知识库' }, { role: 'assistant' }])
})

it('propagates failed deletes and clears while the kernel is unavailable', async () => {
  saved.set('chat_a', stored('chat_a', '对话', '2026-12-27T00:00:00Z'))
  Object.assign(window.agent24, { chatHistory: { ...chatHistory, kernel: async () => false } })
  await refreshHistory()
  chatHistory.delete.mockRejectedValueOnce(new Error('offline'))
  chatHistory.clear.mockRejectedValueOnce(new Error('offline'))
  await expect(deleteConversation('chat_a')).rejects.toThrow()
  await expect(clearConversations()).rejects.toThrow()
  expect(getHistoryState().items.map(item => item.id)).toEqual(['chat_a'])
})

it('shows the kernel delete action and explains a conflict', async () => {
  saved.set('chat_a', stored('chat_a', '对话', '2026-12-27T00:00:00Z'))
  chatHistory.delete.mockRejectedValueOnce(new Error('session_conflict'))
  await kernelPage()
  await findHistoryList()
  deleteFromMenu('对话')
  expect(await screen.findByText(/工作区/)).toBeInTheDocument()
})


it('uses the ordinary chat id for knowledge even after changing the scope', async () => {
  await kernelPage()
  send('你好')
  await screen.findByText('ack')
  const id = proxy.mock.calls[0][0].body.session_id
  let scope = 'one'
  Object.assign(window.agent24, { knowledge: { status: async () => ({ active: true, knowledgeBaseIds: [scope] }) } })
  proxy.mockImplementation(async ({ path }: { path: string }) => path === '/api/v1/runs'
    ? { ok: true, data: { id: 'run_' + scope } }
    : { ok: true, data: { status: 'completed', output: { text: 'answer-' + scope } } })
  for (scope of ['one', 'two']) {
    send('解释这个概念')
    await screen.findByText('answer-' + scope, {}, { timeout: 3000 })
  }
  expect(proxy.mock.calls.filter(([r]) => r.path === '/api/v1/runs').map(([r]) => r.body.session_id)).toEqual([id, id])
  expect(proxy.mock.calls.some(([r]) => r.path === '/api/v1/sessions')).toBe(false)
})

it('N1 labels a local copy in the list and opens it read-only', async () => {
  const row = stored('chat_local', '旧对话', '2026-12-27T00:00:00Z')
  saved.set(row.id, row)
  chatHistory.list.mockResolvedValue([{ ...summary(row), legacy_readonly: true }])
  const append = await kernelPage()
  fireEvent.click(await within(await findHistoryList()).findByText('本地副本（只读）'))
  expect(await screen.findByText('答：旧对话')).toBeInTheDocument()
  expect(screen.queryByPlaceholderText(/输入消息/)).toBeNull()
  expect(append).not.toHaveBeenCalled()
  act(() => setLocale('en'))
  expect(within(screen.getByRole('region', { name: 'Conversations' })).getByText('Local copy (read-only)')).toBeVisible()
  act(() => setLocale('th'))
  expect(screen.getAllByText('สำเนาในเครื่อง (อ่านอย่างเดียว)')[0]).toBeVisible()
})

it('N5 retains the list and retries the selected body after a disconnect', async () => {
  const row = stored('chat_retry', '断线对话', '2026-12-27T00:00:00Z')
  saved.set(row.id, row)
  chatHistory.get.mockRejectedValueOnce(new Error('offline'))
  await kernelPage()
  fireEvent.click(await within(await findHistoryList()).findByText(row.title))
  expect(await screen.findByText('后台服务未连接')).toBeInTheDocument()
  expect(within(historyList()).getByText(row.title)).toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: '重试' }))
  expect(await screen.findByText('答：断线对话')).toBeInTheDocument()
})
