// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { setLocale } from '../../i18n'
import { ChatColumn, type ChatColumnProps } from './ChatColumn'
import { refreshHistory, resetHistoryStore } from './history'
import { resetRunStatusesForTests } from './run-status'

const ID = 'chat_one'
const item = {
  id: ID, title: '供应商合同改动', title_source: 'user', group_id: null, archived_at: null, first_prompt: 'x', initiator: 'user', unseen: [],
  created_at: '2026-11-29T10:18:00Z', updated_at: '2026-11-29T10:24:00Z', pending: [],
  tasks: [{ run_id: 'run_1', kind: 'task', started_at: '2026-11-29T10:20:00Z' }],
}
const list = vi.fn(), del = vi.fn(), organize = vi.fn(), setTitle = vi.fn(), proxy = vi.fn()
const props: ChatColumnProps = { conversation: ID, model: 'Qwen3-8B-4bit', document: '供应商合同', facts: null, documents: [] }

beforeEach(async () => {
  cleanup()
  vi.clearAllMocks()
  resetHistoryStore()
  resetRunStatusesForTests()
  setLocale('zh')
  list.mockResolvedValue([item])
  del.mockResolvedValue(undefined)
  organize.mockResolvedValue({ ...item, archived_at: '2026-11-29T11:00:00Z' })
  setTitle.mockImplementation(async (_id: string, title: string) => ({ ...item, title }))
  proxy.mockImplementation(async ({ method }: { method: string }) => (method === 'GET'
    ? { ok: true, status: 200, data: { id: 'run_1', status: 'awaiting_approval' } } : { ok: true, status: 200, data: {} }))
  Object.defineProperty(window, 'agent24', {
    value: { backendProxy: proxy, chatHistory: { list, delete: del, organize, setTitle, get: vi.fn(), save: vi.fn(), clear: vi.fn() } },
    writable: true, configurable: true,
  })
  await refreshHistory()
})
const show = async (over: Partial<ChatColumnProps> = {}) => { await act(async () => { render(<ChatColumn {...props} {...over} />) }) }

describe('ChatColumn', () => {
  it('shows what is known of the conversation and where its tasks stand', async () => {
    await show()
    expect(screen.getByText('供应商合同改动')).toBeInTheDocument()
    expect(screen.getByText('Qwen3-8B-4bit')).toBeInTheDocument()
    expect(screen.getByText('供应商合同')).toBeInTheDocument()
    expect(await screen.findByText('等你确认')).toBeInTheDocument()
    expect(screen.queryByText('检索到的内容')).not.toBeInTheDocument()
    expect(screen.queryByText('产出')).not.toBeInTheDocument()
  })

  it('decides no approval: that stays on the task card', async () => {
    await show()
    expect(screen.queryByRole('button', { name: '确认' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '拒绝' })).not.toBeInTheDocument()
  })

  it('names what was searched, never as what the answer used', async () => {
    await show({ facts: { kind: 'found', passages: 2, titles: ['营业执照 2026'] } })
    expect(screen.getByText('营业执照 2026')).toBeInTheDocument()
    expect(screen.getByText('以上是检索到的内容，不表示回答用了哪一段。')).toBeInTheDocument()
  })

  it('says a new conversation is empty and offers no action on it', async () => {
    await show({ conversation: 'chat_new', model: null, document: null })
    expect(screen.getByText('新对话，还没有内容。')).toBeInTheDocument()
    expect(screen.queryByRole('button')).not.toBeInTheDocument()
  })

  it('renames, and Escape renames nothing', async () => {
    await show()
    fireEvent.click(screen.getByRole('button', { name: '重命名' }))
    fireEvent.change(screen.getByLabelText('对话标题'), { target: { value: '新标题' } })
    fireEvent.keyDown(screen.getByLabelText('对话标题'), { key: 'Escape' })
    expect(setTitle).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '重命名' }))
    fireEvent.change(screen.getByLabelText('对话标题'), { target: { value: '新标题' } })
    await act(async () => { fireEvent.keyDown(screen.getByLabelText('对话标题'), { key: 'Enter' }) })
    expect(setTitle).toHaveBeenCalledExactlyOnceWith(ID, '新标题', 'user')
  })

  it('asks before deleting, saying which tasks stop', async () => {
    await show()
    await screen.findByText('等你确认')
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '删除…' })) })
    // P3-A: asked in ui/'s Dialog (was window.confirm); 「取消」 deletes nothing.
    expect(screen.getByRole('dialog')).toHaveTextContent('1 个进行中的任务会一并停止')
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(del).not.toHaveBeenCalled()
  })

  it('archives on request', async () => {
    await show()
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '归档' })) })
    expect(organize).toHaveBeenCalledWith(ID, { archived: true })
  })
})
