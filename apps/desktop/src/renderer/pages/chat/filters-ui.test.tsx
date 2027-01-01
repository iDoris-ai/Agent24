// @vitest-environment jsdom
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { chatMessages } from '../Chat.i18n'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { createChatHistoryStore } from '../../../main/chat-history'
import { CHAT_HISTORY_FORMAT, CHAT_HISTORY_VERSION, type ChatHistoryRecord } from '../../../shared/chat-history'
import type { RunEvent } from '../../../shared/ipc-types'
import { DraftProvider } from './DraftInbox'
import { ChatHistoryList } from './ChatHistoryList'
import { refreshGroups, refreshHistory, resetHistoryStore } from './history'
import { resetRunStatusesForTests } from './run-status'
import { setLocale } from '../../i18n'

// M4 A3: the four filters of the history list, against main's real store and
// a daemon whose runs' statuses the test sets, with its /events.

let dir: string
let store: ReturnType<typeof createChatHistoryStore>
const wrap = <A extends unknown[], R>(f: (...a: A) => R) => vi.fn(async (...a: A) => f(...a))
/** The daemon's runs: their status, or absent (404). */
let runs: Record<string, string>
let proxy: ReturnType<typeof vi.fn>
let emit: (event: RunEvent) => void

function record(id: string, prompt: string, hour: number): ChatHistoryRecord {
  const at = `2026-11-09T${String(hour).padStart(2, '0')}:00:00.000Z`
  return {
    format: CHAT_HISTORY_FORMAT, version: CHAT_HISTORY_VERSION, id, title: prompt, title_source: 'prompt',
    group_id: null, archived_at: null, created_at: at, updated_at: at, runs: [], pending: [], initiator: 'user', unseen: [],
    messages: [{ role: 'user', content: prompt, at, delivered: true }],
  }
}

beforeEach(() => {
  setLocale('zh')
  dir = fs.mkdtempSync(path.join(os.tmpdir(), 'filters-ui-'))
  store = createChatHistoryStore(dir)
  runs = {}
  proxy = vi.fn(async (req: { method: string; path: string }) => {
    // S2: a completed run's document writes come from its trajectory.
    if (req.path.endsWith('/trajectory')) return { ok: true, status: 200, data: { messages: [] } }
    const id = decodeURIComponent(req.path.replace('/api/v1/runs/', ''))
    return id in runs ? { ok: true, status: 200, data: { id, status: runs[id] } } : { ok: false, status: 404, data: null }
  })
  const listeners = new Set<(e: RunEvent) => void>()
  emit = event => { for (const l of listeners) l(event) }
  const bridge = {
    list: wrap(() => store.list()), get: wrap((id: string) => store.get(id)), save: wrap((r: unknown) => store.save(r)),
    delete: wrap((id: string) => store.delete(id)), clear: wrap(() => store.clear()),
    organize: wrap((id: string, p: unknown) => store.organize(id, p)),
  }
  const chatGroups = { get: wrap(() => store.groups()), setCollapsed: wrap((t: string, c: boolean) => store.setCollapsed(t, c)) }
  Object.defineProperty(window, 'agent24', {
    value: {
      chatHistory: bridge, chatGroups, backendProxy: proxy,
      onRunEvent: (cb: (e: RunEvent) => void) => { listeners.add(cb); return () => listeners.delete(cb) },
    },
    writable: true, configurable: true,
  })
  resetHistoryStore()
  resetRunStatusesForTests()
})
afterEach(() => { vi.restoreAllMocks(); fs.rmSync(dir, { recursive: true, force: true }) })

const list = () => screen.getByRole('region', { name: '历史对话' })

/** P3-A: deleting asks in ui/'s Dialog (was window.confirm): its text, and an answer. */
const dialogText = () => screen.getByRole('dialog').textContent ?? ''
const answerDialog = (yes: boolean) => fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: yes ? '删除' : '取消' }))
const filters = () => within(list()).getByRole('combobox', { name: '筛选' })
const filter = (name: RegExp) => within(filters()).getByRole<HTMLOptionElement>('option', { name })
const pick = (name: RegExp) => fireEvent.change(filters(), { target: { value: filter(name).value } })
const shownTitles = () => within(list()).queryAllByRole('button').map(b => b.textContent).filter(t => ['周报', '日报', '闲聊', '旧事'].includes(t ?? ''))
const showList = async () => {
  await refreshHistory()
  render(<DraftProvider ready><ChatHistoryList showChat={() => {}} /></DraftProvider>)
  await screen.findByRole('region', { name: '历史对话' })
}

describe('the history list\'s four filters (M4 A3)', () => {
  it('shows no filters while no conversation has a task or waits on the user', async () => {
    store.save(record('chat_a', '闲聊', 1))
    await showList()
    expect(within(list()).queryByRole('combobox', { name: '筛选' })).toBeNull()
  })

  it('counts each filter from the daemon\'s status of each task and what waits on the user', async () => {
    store.save(record('chat_a', '周报', 4))
    store.save(record('chat_b', '日报', 3))
    store.save(record('chat_c', '闲聊', 2))
    store.promoteRun('chat_a', 'run_a')
    store.promoteRun('chat_b', 'run_b')
    store.setPending('chat_c', { id: 'ask_1', kind: 'confirm', label: '加进对话？', at: '2026-11-09T02:00:00.000Z' })
    runs = { run_a: 'running', run_b: 'completed' }
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (1)'))
    expect(filter(/^待我处理/)).toHaveTextContent('待我处理 (1)')
    expect(filter(/^已完成/)).toHaveTextContent('已完成 (1)')
    expect(filter(/^全部/).selected).toBe(true)
    // run_a, run_b, and run_b's trajectory (S2: asked once it completed).
    expect(proxy).toHaveBeenCalledTimes(3)
  })

  it('shows a filter\'s conversations flat, and goes back to the groups under "all"', async () => {
    for (let i = 0; i < 9; i++) store.save(record(`chat_x${i}`, `其他${i}`, 1))
    store.save(record('chat_a', '周报', 4))
    store.save(record('chat_b', '日报', 3))
    store.promoteRun('chat_a', 'run_a')
    store.promoteRun('chat_b', 'run_b')
    const { groups: [work] } = store.createGroup('工作')
    store.organize('chat_a', { group_id: work.id })
    runs = { run_a: 'running', run_b: 'running' }
    await refreshGroups()
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (2)'))
    expect(within(list()).getByRole('group', { name: '工作' })).toBeInTheDocument()
    pick(/^进行中/)
    // Flat: no group around its member.
    expect(within(list()).queryByRole('group', { name: '工作' })).toBeNull()
    expect(filter(/^进行中/).selected).toBe(true)
    expect(shownTitles()).toEqual(['周报', '日报'])
    expect(within(list()).queryByRole('button', { name: '其他0' })).toBeNull()
    pick(/^待我处理/)
    expect(within(list()).getByRole('status')).toHaveTextContent('这里没有对话')
    pick(/^全部/)
    expect(within(list()).getByRole('button', { name: '其他0' })).toBeInTheDocument()
    // The groups are back, the conversation in its own.
    expect(within(within(list()).getByRole('group', { name: '工作' })).getByRole('button', { name: '周报' })).toBeInTheDocument()
  })

  it('keeps the counts up to date from the daemon\'s events, asking again only the run that changed', async () => {
    store.save(record('chat_a', '周报', 4))
    store.promoteRun('chat_a', 'run_a')
    runs = { run_a: 'running' }
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (1)'))
    runs = { run_a: 'awaiting_approval' }
    act(() => emit({ type: 'approval.required', run_id: 'run_a' }))
    await waitFor(() => expect(filter(/^待我处理/)).toHaveTextContent('待我处理 (1)'))
    expect(filter(/^进行中/)).toHaveTextContent(/^进行中$/)
    runs = { run_a: 'completed' }
    act(() => emit({ type: 'run.completed', run_id: 'run_a' }))
    await waitFor(() => expect(filter(/^已完成/)).toHaveTextContent('已完成 (1)'))
    // A run the list does not show is not asked about.
    const asked = proxy.mock.calls.length
    act(() => emit({ type: 'run.completed', run_id: 'run_other' }))
    await act(async () => {})
    expect(proxy).toHaveBeenCalledTimes(asked)
  })

  it('leaves archived conversations out of every filter but "all"', async () => {
    store.save(record('chat_a', '周报', 4))
    store.save(record('chat_d', '旧事', 3))
    store.promoteRun('chat_a', 'run_a')
    store.promoteRun('chat_d', 'run_d')
    store.organize('chat_d', { archived: true })
    runs = { run_a: 'running', run_d: 'running' }
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (1)'))
    pick(/^进行中/)
    expect(shownTitles()).toEqual(['周报'])
    // Its run is not even asked about.
    expect(proxy).toHaveBeenCalledTimes(1)
  })

  it('counts a task the daemon does not have, or could not tell, nowhere but "all"', async () => {
    store.save(record('chat_a', '周报', 4))
    store.promoteRun('chat_a', 'run_gone')
    await showList()
    await waitFor(() => expect(proxy).toHaveBeenCalled())
    await act(async () => {})
    for (const name of [/^进行中/, /^待我处理/, /^已完成/]) expect(filter(name).textContent).not.toMatch(/\(/)
  })

  it('is reached by keyboard: one select holds the four filters', async () => {
    store.save(record('chat_a', '周报', 4))
    store.promoteRun('chat_a', 'run_a')
    runs = { run_a: 'running' }
    await showList()
    await waitFor(() => filter(/^进行中/))
    filters().focus()
    expect(filters()).toHaveFocus()
    expect(within(filters()).getAllByRole('option')).toHaveLength(4)
    expect(filter(/^进行中/).selected).toBe(false)
  })
})

// M4 A6: deleting stops the tasks still going on, and the question says so
// (PR-Daemon #1700 L2).
describe('deleting asks first, naming the tasks it stops (M4 A6)', () => {
  const deleteFromMenu = (title: string) => {
    fireEvent.click(within(list()).getByRole('button', { name: `对话「${title}」的操作` }))
    fireEvent.click(within(within(list()).getByRole('menu')).getByRole('menuitem', { name: '删除…' }))
  }

  it('names the tasks still going on in a conversation to delete', async () => {
    store.save(record('chat_a', '周报', 4))
    store.save(record('chat_b', '日报', 3))
    for (const id of ['run_1', 'run_2', 'run_3']) store.promoteRun('chat_a', id)
    store.promoteRun('chat_b', 'run_b')
    runs = { run_1: 'running', run_2: 'awaiting_approval', run_3: 'completed', run_b: 'completed' }
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (1)'))
    deleteFromMenu('周报')
    expect(dialogText()).toContain('删除对话「周报」？其中 2 个进行中的任务会一并停止。删除后不能恢复。')
    answerDialog(false)
    deleteFromMenu('日报')
    expect(dialogText()).toContain('删除对话「日报」？删除后不能恢复。')
    answerDialog(false)
    fireEvent.click(within(list()).getByRole('button', { name: '清空' }))
    expect(dialogText()).toContain('删除这台电脑上保存的全部对话？2 个进行中的任务会一并停止。删除后不能恢复。')
    answerDialog(false)
    expect(store.list()).toHaveLength(2)
  })

  it.each([
    ['en', 'A task could not be stopped, so nothing was deleted. Try again once the assistant is running.'],
    ['zh', '有任务没能停下，所以什么都没删。请在助理运行时再试一次。'],
    ['th', 'หยุดงานบางงานไม่ได้ จึงยังไม่ได้ลบอะไร ลองอีกครั้งเมื่อผู้ช่วยทำงานอยู่'],
  ] as const)('says in %s that nothing was deleted when a task could not be stopped', (locale, text) => {
    expect(chatMessages[locale]['history.tasksNotStopped']).toBe(text)
  })

  it('keeps the conversation and says so when a task of it cannot be stopped (Codex A6 C1)', async () => {
    store.save(record('chat_a', '周报', 4))
    store.promoteRun('chat_a', 'run_1')
    runs = { run_1: 'running' }
    await showList()
    await waitFor(() => expect(filter(/^进行中/)).toHaveTextContent('进行中 (1)'))
    proxy.mockImplementation(async (req: { path: string }) => (req.path.endsWith('/cancel')
      ? { ok: false, status: 503, data: null } : { ok: true, status: 200, data: { id: 'run_1', status: 'running' } }))
    // P4: said in a dialog (was window.alert).
    const told = async () => {
      await waitFor(() => expect(screen.getByRole('dialog', { name: '没有删除' })).toHaveTextContent('有任务没能停下，所以什么都没删。请在助理运行时再试一次。'))
      fireEvent.click(within(screen.getByRole('dialog', { name: '没有删除' })).getAllByRole('button', { name: '关闭' })[0]!)
      expect(screen.queryByRole('dialog')).toBeNull()
    }
    deleteFromMenu('周报')
    answerDialog(true)
    await told()
    fireEvent.click(within(list()).getByRole('button', { name: '清空' }))
    answerDialog(true)
    await told()
    expect(store.list()).toHaveLength(1)
  })
})

it('shows dormant drafts under Needs you and decides the displayed approval through the native dialog', async () => {
  const decide = vi.fn().mockResolvedValueOnce({ ok: false, data: { error: { code: 'cancelled' } } }).mockResolvedValue({ ok: true })
  store.save(record('chat_a', '周报', 1))
  Object.assign(window.agent24, { approvalDecide: decide })
  const draft = { kind: 'scheduled_draft', status: 'pending', summary: 'mail.send: ...', run_id: 'run_a',
    payload: { skill_name: '周报助手', to: '运营组', body: '周报正文' }, available_decisions: ['approve', 'deny'] }
  proxy.mockResolvedValue({ ok: true, data: { approvals: [] } })
  await showList()
  proxy.mockResolvedValue({ ok: true, data: { approvals: [
    { ...draft, id: 'ordinary', kind: 'exec' }, { ...draft, id: 'resolved', status: 'denied' },
    { ...draft, id: 'apr_a', available_decisions: ['approve'] }, { ...draft, id: 'apr_b', summary: 'daily.send: ...', payload: { target: '研发组', text: '日报正文' }, available_decisions: ['deny'] },
  ] } })
  act(() => emit({ type: 'approval.required', run_id: 'run_a' }))
  await screen.findByRole('option', { name: '待我处理 (2)' })
  expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/approvals?dormant=true' })
  pick(/^待我处理/)
  fireEvent.click(screen.getByRole('button', { name: /等你确认的草稿/ }))
  const dialog = screen.getByRole('dialog')
  for (const text of ['周报助手', '运营组', '周报正文', 'daily.send', '研发组', '日报正文']) expect(dialog).toHaveTextContent(text)
  const approve = within(dialog).getByRole('button', { name: '批准' })
  expect(within(dialog).getAllByRole('button', { name: '退回' })).toHaveLength(1)
  await act(async () => { fireEvent.click(approve) })
  expect(decide).toHaveBeenCalledWith('apr_a', { type: 'approve' })
  expect(dialog).toHaveTextContent('周报正文')
  await act(async () => { fireEvent.click(approve) })
  expect(dialog).not.toHaveTextContent('周报正文')
  await act(async () => { fireEvent.click(within(dialog).getByRole('button', { name: '退回' })) })
  expect(decide).toHaveBeenLastCalledWith('apr_b', { type: 'deny', reason: expect.stringMatching(/\S/) })
  expect(screen.queryByRole('dialog')).toBeNull()
})
