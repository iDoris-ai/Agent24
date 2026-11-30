// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { CapabilitiesContext, NavPrefsContext, type CapabilityDef } from '../capabilities/types'
import type { ChatHistorySummary } from '../../shared/chat-history'
import { setLocale } from '../i18n'
import { refreshGroups, refreshHistory, registerChatPage, registerReveal, resetHistoryStore, setChatBusy } from '../pages/chat/history'
import { ConfirmDialog } from '../ui'
import { SidebarSearch } from './SidebarSearch'

const defs: CapabilityDef[] = [
  { id: 'documents', group: 'office', nameKey: 'documents.name', descKey: '', builtin: true, page: 'documents' },
  { id: 'design', group: 'creative', nameKey: 'design.name', descKey: '', builtin: false, page: 'creative' },
]
const item = (id: string, title: string, more: Partial<ChatHistorySummary> = {}): ChatHistorySummary => ({
  id, title, title_source: 'user', group_id: null, archived_at: null, created_at: '2026-11-08T00:00:00.000Z', updated_at: '2026-11-08T00:00:00.000Z',
  first_prompt: '', tasks: [], pending: [], initiator: 'user', unseen: [], ...more,
})
const search = vi.fn()
const opened = vi.fn()
const revealed = vi.fn()
const open = vi.fn()
const openSidebar = vi.fn()
const showChat = vi.fn()

function Host() {
  const [active, setActive] = useState(false)
  return <CapabilitiesContext.Provider value={{ defs, open }}>
    <NavPrefsContext.Provider value={{ prefs: { pinned: ['documents'], slotCount: 1, showOverview: true }, setPrefs: vi.fn() }}>
      <SidebarSearch active={active} setActive={setActive} openSidebar={openSidebar} showChat={showChat} shortcut="⌘K" />
    </NavPrefsContext.Provider>
  </CapabilitiesContext.Provider>
}
const box = () => screen.getByRole('combobox')
const type = (value: string) => fireEvent.change(box(), { target: { value } })
const shortcut = () => fireEvent.keyDown(window, { key: 'k', metaKey: true })
const options = () => screen.queryAllByRole('option').map(o => o.textContent)

beforeEach(async () => {
  vi.clearAllMocks()
  setLocale('zh')
  resetHistoryStore()
  search.mockResolvedValue([])
  const items = [
    item('chat_a', '周报', { group_id: 'grp_1' }),
    item('chat_b', 'ΛΟΓΟΣ'),
    item('chat_c', '旧计划', { archived_at: '2026-11-08T00:00:00.000Z' }),
  ]
  Object.defineProperty(window, 'agent24', { configurable: true, writable: true, value: {
    chatHistory: { list: async () => items, search },
    chatGroups: { get: async () => ({ groups: [{ id: 'grp_1', name: '工作', created_at: '', collapsed: false }], assistant_collapsed: false, archive_collapsed: true }) },
  } })
  registerChatPage(opened, () => {})
  registerReveal(revealed)
  await refreshHistory()
  await refreshGroups()
})
afterEach(() => resetHistoryStore())

describe('SidebarSearch', () => {
  it('opens on a click or ⌘K (showing the sidebar), closes on Escape or ⌘K again', async () => {
    render(<Host />)
    fireEvent.click(screen.getByRole('button', { name: /搜索对话/ }))
    expect(box()).toHaveFocus()
    expect(screen.getByRole('status')).toHaveTextContent('回车打开第一个')
    fireEvent.keyDown(box(), { key: 'Escape', isComposing: true })
    fireEvent.keyDown(box(), { key: 'Escape' })
    await waitFor(() => expect(screen.getByRole('button', { name: /搜索对话/ })).toHaveFocus())
    shortcut()
    expect(openSidebar).toHaveBeenCalled()
    expect(box()).toHaveFocus()
    box().blur()
    shortcut()
    expect(box()).toHaveFocus()
    shortcut()
    expect(screen.queryByRole('combobox')).toBeNull()
  })

  it('finds titles and groups at once, every word, archived ones too', () => {
    render(<Host />)
    shortcut()
    type('工作 周')
    expect(options()).toEqual(['周报工作'])
    type('σ')
    expect(options()).toEqual(['ΛΟΓΟΣ对话'])
    type('计划')
    expect(options()).toEqual(['旧计划对话 · 已归档'])
    expect(screen.getByText('计划', { selector: 'mark' })).toBeInTheDocument()
  })

  it('adds what the content search finds, and opens it: chat shown, revealed in the list', async () => {
    search.mockResolvedValue([{ id: 'chat_b', role: 'user', snippet: '把 (预算) 改一下', hits: 3 }])
    render(<Host />)
    shortcut()
    type('(预算)')
    expect(screen.getByRole('status')).toHaveTextContent('正在搜索对话内容…')
    await waitFor(() => expect(options()).toEqual(['ΛΟΓΟΣ你：把 (预算) 改一下对话 · 3 处']))
    expect(search).toHaveBeenCalledExactlyOnceWith('(预算)')
    fireEvent.keyDown(box(), { key: 'Enter' })
    expect(opened).toHaveBeenCalledExactlyOnceWith('chat_b')
    expect(showChat).toHaveBeenCalledTimes(1)
    expect(revealed).toHaveBeenCalledExactlyOnceWith('chat_b')
    expect(screen.queryByRole('combobox')).toBeNull()
  })

  it('says when nothing matches', async () => {
    render(<Host />)
    shortcut()
    type('没有这个')
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('没有匹配的结果'))
  })

  it('goes to capabilities and settings, by arrows or a click', () => {
    render(<Host />)
    shortcut()
    const group = within(screen.getByRole('group', { name: '前往' }))
    expect(group.getAllByRole('option').map(o => o.textContent)).toEqual([
      '文档 能力 · 已固定', '设计 能力 · 未固定', '能力中心 操作', '设置 › 通用 操作', '设置 › 活动 操作',
    ])
    fireEvent.keyDown(box(), { key: 'ArrowDown' })
    fireEvent.keyDown(box(), { key: 'ArrowUp' })
    fireEvent.keyDown(box(), { key: 'ArrowUp' })
    fireEvent.keyDown(box(), { key: 'Enter' })
    expect(open).toHaveBeenLastCalledWith('settings/activity', 'switcher')
    shortcut()
    type('设计')
    fireEvent.click(screen.getByRole('option', { name: '设计 能力 · 未固定' }))
    expect(open).toHaveBeenLastCalledWith('design', 'switcher')
  })

  it('does not open another conversation while a reply is on its way', () => {
    act(() => setChatBusy(true))
    render(<Host />)
    shortcut()
    type('周报')
    expect(screen.getByRole('option')).toHaveAttribute('aria-disabled', 'true')
    fireEvent.keyDown(box(), { key: 'Enter' })
    fireEvent.click(screen.getByRole('option'))
    expect(opened).not.toHaveBeenCalled()
  })

  it('leaves ⌘K alone under a dialog', () => {
    render(<><Host /><ConfirmDialog title="t" message="m" confirmLabel="y" cancelLabel="n" closeLabel="x" onCancel={() => {}} onConfirm={() => {}} /></>)
    shortcut()
    expect(screen.queryByRole('combobox')).toBeNull()
  })
})
