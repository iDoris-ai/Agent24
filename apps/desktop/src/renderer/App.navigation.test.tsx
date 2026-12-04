// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { App } from './App'
import { setLocale } from './i18n'
import { refreshHistory, resetHistoryStore, setChatBusy } from './pages/chat/history'
import { openDocument } from './pages/documents/doc-focus'
import { resetRunStatusesForTests } from './pages/chat/run-status'
import { resetPlaces } from './nav/places'
import { CHAT_HISTORY_FORMAT, CHAT_HISTORY_VERSION, chatHistorySummary, type ChatHistoryRecord } from '../shared/chat-history'

// UI-24：左上角的后退 / 前进，走遍页面、对话和文档详情。

const at = '2026-12-01T01:00:00.000Z'
const record = (id: string, title: string): ChatHistoryRecord => ({
  format: CHAT_HISTORY_FORMAT, version: CHAT_HISTORY_VERSION, id, title, title_source: 'user',
  group_id: null, archived_at: null, created_at: at, updated_at: at, pending: [], runs: [], initiator: 'user', unseen: [],
  messages: [{ role: 'user', content: `${title}的问题`, at, delivered: true }],
})
let records: Map<string, ChatHistoryRecord>
const ok = (data: unknown) => Promise.resolve({ ok: true, status: 200, data })

beforeEach(() => {
  setLocale('zh')
  records = new Map([['c_a', record('c_a', '甲')], ['c_b', record('c_b', '乙')]])
  resetHistoryStore()
  resetRunStatusesForTests()
  resetPlaces()
  Object.defineProperty(window, 'agent24', {
    value: {
      backendProxy: vi.fn().mockResolvedValue({ ok: true, status: 200, data: { status: 'ok', ts: Date.now(), schedules: [], runs: [] } }),
      getAppVersion: vi.fn().mockResolvedValue('1.0.0'),
      omlxStart: vi.fn().mockResolvedValue({ ok: true, url: '' }),
      backendEndpoint: vi.fn().mockResolvedValue({ port: 60128 }),
      getNavPrefs: vi.fn().mockResolvedValue({ pinned: ['documents'], slotCount: 3, showOverview: true }),
      setNavPrefs: vi.fn().mockResolvedValue(undefined),
      agentearSnapshot: vi.fn().mockResolvedValue([]),
      modelCallSnapshot: vi.fn().mockResolvedValue([]),
      onAgentEarEvent: vi.fn(() => () => {}),
      onModelCallEvent: vi.fn(() => () => {}),
      onRunEvent: vi.fn(() => () => {}),
      chatHistory: {
        list: vi.fn(async () => [...records.values()].map(chatHistorySummary)),
        get: vi.fn(async (id: string) => records.get(id) ?? null),
        save: vi.fn(async (r: ChatHistoryRecord) => chatHistorySummary(r)),
        markSeen: vi.fn(async (id: string) => { const r = records.get(id); return r ? chatHistorySummary(r) : null }),
        onChanged: vi.fn(() => () => {}),
      },
      documents: {
        // 详情读不到：标题栏和返回照样在，够这里用
        request: vi.fn(({ op }: { op: string }) => op === 'list' ? ok({ documents: [], next_cursor: null })
          : op === 'get' ? Promise.resolve({ ok: false, status: 404, error: { code: 'document_not_found', message: 'gone' } })
            : ok({ storage: { state: 'ready' } })),
        onImportProgress: () => () => {},
        onEvent: () => () => {},
      },
    },
    writable: true, configurable: true,
  })
})
afterEach(() => { vi.restoreAllMocks() })

const back = () => screen.getByRole('button', { name: '后退' })
const forward = () => screen.getByRole('button', { name: '前进' })
const click = async (el: HTMLElement) => { await act(async () => { fireEvent.click(el) }) }
const nav = (name: string) => click(screen.getAllByRole('button', { name }).find(b => b.classList.contains('nav-item'))!)
const conversation = async (title: string) => {
  await click(screen.getAllByText(title).map(el => el.closest('button')).find((b): b is HTMLButtonElement => b !== null && b.classList.contains('chat-history-open'))!)
  await waitFor(() => expect(screen.getAllByText(`${title}的问题`)[0]).toBeVisible())
}
const start = async () => {
  await act(async () => { render(<App />) })
  await act(async () => { await refreshHistory() })
  await screen.findByText('甲')
}
const pageIs = (name: string) => expect(document.querySelector('.topbar-page')).toHaveTextContent(name)

describe('后退 / 前进', () => {
  it('刚打开时两个都不可用', async () => {
    await start()
    expect(back()).toBeDisabled()
    expect(forward()).toBeDisabled()
  })

  it('在页面之间走，提示写明去哪', async () => {
    await start()
    await nav('文档')
    await nav('能力中心')
    expect(back()).toHaveAttribute('title', expect.stringContaining('文档'))
    await click(back())
    pageIs('文档')
    await click(back())
    pageIs('总览')
    expect(back()).toBeDisabled()
    await click(forward())
    pageIs('文档')
  })

  it('在对话之间走；从别的页点开对话，不多记一站旧对话', async () => {
    await start()
    await conversation('甲')
    await conversation('乙')
    await nav('能力中心')
    await conversation('甲')
    await click(back())
    pageIs('能力中心')
    await click(back())
    await waitFor(() => expect(screen.getByText('乙的问题')).toBeVisible())
    await click(forward())
    pageIs('能力中心')
    await click(forward())
    await waitFor(() => expect(screen.getByText('甲的问题')).toBeVisible())
    expect(back()).toHaveAttribute('title', expect.stringContaining('能力中心'))
  })

  it('从对话跳到文档详情，后退回到那个对话，前进再回详情', async () => {
    await start()
    await conversation('甲')
    await act(async () => { openDocument('doc_1') })
    await nav('文档')
    await waitFor(() => expect(document.querySelector('.docs-detail-view')).toBeInTheDocument())
    await click(back())
    await waitFor(() => expect(screen.getByText('甲的问题')).toBeVisible())
    await click(forward())
    await waitFor(() => expect(document.querySelector('.docs-detail-view')).toBeInTheDocument())
  })

  it('文档列表和详情是两站', async () => {
    await start()
    await nav('文档')
    await act(async () => { openDocument('doc_1') })
    await waitFor(() => expect(document.querySelector('.docs-detail-view')).toBeInTheDocument())
    await click(back())
    expect(document.querySelector('.docs-detail-view')).toBeNull()
    pageIs('文档')
    expect(back()).toHaveAttribute('title', expect.stringContaining('总览'))
    await click(forward())
    await waitFor(() => expect(document.querySelector('.docs-detail-view')).toBeInTheDocument())
  })

  it('设置是一站，后退回到打开它之前的页面', async () => {
    await start()
    await nav('文档')
    await nav('设置')
    await click(await screen.findByRole('tab', { name: '关于' }))
    await click(back())
    pageIs('文档')
    await click(forward())
    pageIs('设置')
    expect(await screen.findByRole('tab', { name: '关于' })).toHaveAttribute('aria-selected', 'true')
  })

  it('回答进行中不能换到另一个对话，但能去别的页面', async () => {
    await start()
    await nav('文档')
    await conversation('甲')
    await conversation('乙')
    await act(async () => { setChatBusy(true) })
    expect(back()).toBeDisabled()
    expect(back()).toHaveAttribute('title', expect.stringContaining('回答'))
    await act(async () => { setChatBusy(false) })
    expect(back()).toBeEnabled()
  })

  it('删掉的对话跳过', async () => {
    await start()
    await conversation('甲')
    await conversation('乙')
    records.delete('c_a')
    await act(async () => { await refreshHistory() })
    expect(back()).toHaveAttribute('title', expect.stringContaining('总览'))
    await click(back())
    pageIs('总览')
  })

  it('从助理面板点开对话，后退回到面板，前进再回对话（Codex C1）', async () => {
    (window.agent24.getNavPrefs as ReturnType<typeof vi.fn>).mockResolvedValue({ pinned: ['documents'], slotCount: 3, showOverview: false })
    await start()
    pageIs('助理')
    await conversation('甲')
    await conversation('乙')
    await click(back())
    await waitFor(() => expect(screen.getByText('甲的问题')).toBeVisible())
    expect(back()).toBeEnabled()
    expect(back()).toHaveAttribute('title', expect.stringContaining('新对话'))
    await click(back())
    await waitFor(() => expect(screen.queryByText('甲的问题')).toBeNull())
    pageIs('助理')
    expect(back()).toBeDisabled()
    await click(forward())
    await waitFor(() => expect(screen.getByText('甲的问题')).toBeVisible())
    await click(forward())
    await waitFor(() => expect(screen.getByText('乙的问题')).toBeVisible())
  })

  it('不放进侧栏的总览不算一站', async () => {
    (window.agent24.getNavPrefs as ReturnType<typeof vi.fn>).mockResolvedValue({ pinned: ['documents'], slotCount: 3, showOverview: false })
    await start()
    pageIs('助理')
    expect(back()).toBeDisabled()
    await nav('文档')
    await click(back())
    pageIs('助理')
    expect(back()).toBeDisabled()
  })

  it.each([
    ['MacIntel', { key: '[', metaKey: true }, { key: ']', metaKey: true }],
    ['Win32', { key: 'ArrowLeft', altKey: true }, { key: 'ArrowRight', altKey: true }],
  ])('快捷键（%s）', async (platform, backKey, forwardKey) => {
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform)
    await start()
    await nav('文档')
    await act(async () => { fireEvent.keyDown(window, backKey) })
    pageIs('总览')
    await act(async () => { fireEvent.keyDown(window, forwardKey) })
    pageIs('文档')
    // 输入法组字中不动
    await act(async () => { fireEvent.keyDown(window, { ...backKey, isComposing: true }) })
    pageIs('文档')
  })

  it.each(['MacIntel', 'Win32'])('收起左栏后按钮还在，只有一套（%s）', async platform => {
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform)
    await start()
    await nav('文档')
    await click(screen.getByRole('button', { name: '收起侧栏' }))
    expect(screen.getAllByRole('button', { name: '后退' })).toHaveLength(1)
    await click(back())
    pageIs('总览')
    await click(screen.getByRole('button', { name: '展开侧栏' }))
    expect(screen.getAllByRole('button', { name: '后退' })).toHaveLength(1)
  })
})
