// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { render, screen, fireEvent, waitFor, act, within } from '@testing-library/react'
import { App, extractDaemonDefaultModel } from './App'
import { LOCALE_STORAGE_KEY, setLocale } from './i18n'
import { SETTINGS_TAB_STORAGE_KEY } from './pages/Settings'

const mockBackendProxy = vi.fn()
const mockGetAppVersion = vi.fn()
const mockBackendEndpoint = vi.fn()
const mockRetryBackend = vi.fn()
const mockSetNavPrefs = vi.fn()

beforeEach(() => {
  vi.clearAllMocks()
  mockGetAppVersion.mockResolvedValue('1.0.0')
  mockBackendProxy.mockResolvedValue({ ok: true, status: 200, data: { status: 'ok', ts: Date.now(), schedules: [], runs: [] } })
  mockBackendEndpoint.mockResolvedValue({ port: 60128 })
  mockRetryBackend.mockResolvedValue(null)
  mockSetNavPrefs.mockResolvedValue(undefined)

  Object.defineProperty(window, 'agent24', {
    value: {
      backendProxy: mockBackendProxy,
      getAppVersion: mockGetAppVersion,
      backendEndpoint: mockBackendEndpoint,
      retryBackend: mockRetryBackend,
      getNavPrefs: vi.fn().mockResolvedValue({ pinned: ['documents', 'design', 'create'], slotCount: 3, showOverview: true }),
      setNavPrefs: mockSetNavPrefs,
      agentearSnapshot: vi.fn().mockResolvedValue([]),
      modelCallSnapshot: vi.fn().mockResolvedValue([]),
      onAgentEarEvent: vi.fn(() => () => {}),
      onModelCallEvent: vi.fn(() => () => {}),
      documents: {
        request: vi.fn(({ op }: { op: string }) => Promise.resolve({ ok: true, status: 200, data:
          op === 'list' ? { documents: [], next_cursor: null } : { storage: { state: 'ready' } },
        })),
        onImportProgress: () => () => {},
        onEvent: () => () => {},
      },
    },
    writable: true,
    configurable: true,
  })
})

const callsTo = (path: string) => mockBackendProxy.mock.calls.filter(([req]) => req?.path === path).length

it('keeps the module banner hidden when launchd will upgrade the service', async () => {
  setLocale('zh')
  const residentServiceStatus = vi.fn().mockResolvedValue({ installed: true, available: true, upgrade: { kind: 'needed' } })
  Object.assign(window.agent24, { residentServiceStatus })
  await act(async () => { render(<App />) })
  expect(residentServiceStatus).toHaveBeenCalled()
  expect(screen.queryByRole('button', { name: '现在更新' })).not.toBeInTheDocument()
})

it('waits for Update now, keeps the hint after denial and accepts an explicit retry', async () => {
  setLocale('zh')
  const updateBundledModules = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true)
  Object.assign(window.agent24, {
    residentServiceStatus: async () => ({ installed: true, available: true, upgrade: { kind: 'module_update' } }),
    updateBundledModules,
  })
  render(<App />)
  const update = await screen.findByRole('button', { name: '现在更新' })
  expect(screen.getByText('有内置模块需要更新，需重启后台服务')).toBeInTheDocument()
  expect(updateBundledModules).not.toHaveBeenCalled()
  fireEvent.click(update)
  await waitFor(() => expect(update).toBeEnabled())
  await act(async () => { fireEvent.focus(window) })
  expect(updateBundledModules).toHaveBeenCalledTimes(1)
  fireEvent.click(update)
  await waitFor(() => expect(update).not.toBeInTheDocument())
  expect(updateBundledModules).toHaveBeenCalledTimes(2)
})

describe('top bar health and model refresh', () => {
  beforeEach(() => { setLocale('zh') })

  it('does not re-read the model on the quiet health tick, and does read it on focus, visibility and a model change', async () => {
    vi.useFakeTimers()
    mockBackendProxy.mockResolvedValue({ ok: true, status: 200, data: { default_model: 'active-model' } })
    let ready: (() => void) | undefined
    Object.assign(window.agent24, {
      onBackendReady: (cb: () => void) => { ready = cb; return () => {} },
    })
    const view = render(<App />)
    try {
      await act(async () => {})
      const health = callsTo('/api/v1/health')
      const models = callsTo('/api/v1/models')
      expect(health).toBeGreaterThan(0)
      expect(models).toBeGreaterThan(0)
      await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
      expect(callsTo('/api/v1/health')).toBe(health)
      expect(callsTo('/api/v1/models')).toBe(models)
      await act(async () => { await vi.advanceTimersByTimeAsync(25_000) })
      expect(callsTo('/api/v1/health')).toBe(health + 1)
      expect(callsTo('/api/v1/models')).toBe(models)
      await act(async () => { fireEvent.focus(window) })
      expect(callsTo('/api/v1/health')).toBe(health + 2)
      expect(callsTo('/api/v1/models')).toBe(models + 1)
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' })
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      expect(callsTo('/api/v1/health')).toBe(health + 2)
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' })
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      expect(callsTo('/api/v1/health')).toBe(health + 3)
      expect(callsTo('/api/v1/models')).toBe(models + 2)
      await act(async () => { window.dispatchEvent(new Event('agent24:chat-default-model')) })
      expect(callsTo('/api/v1/models')).toBe(models + 3)
      await act(async () => { ready?.() })
      expect(callsTo('/api/v1/health')).toBe(health + 5)
      expect(callsTo('/api/v1/models')).toBe(models + 4)
    } finally {
      view.unmount()
      Reflect.deleteProperty(document, 'visibilityState')
      vi.useRealTimers()
    }
  })

  it('rechecks a down backend on the five second recovery cadence', async () => {
    vi.useFakeTimers()
    mockBackendProxy.mockResolvedValue({ ok: false, status: 0, data: null })
    const view = render(<App />)
    try {
      await act(async () => {})
      const health = callsTo('/api/v1/health')
      expect(health).toBeGreaterThan(0)
      expect(callsTo('/api/v1/models')).toBe(0)
      await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
      expect(callsTo('/api/v1/health')).toBe(health + 1)
      expect(callsTo('/api/v1/models')).toBe(0)
    } finally {
      view.unmount()
      vi.useRealTimers()
    }
  })

  it('reads the model again on the next health tick after a read rejects', async () => {
    vi.useFakeTimers()
    let rejectModels = false
    mockBackendProxy.mockImplementation((req: { path?: string }) => {
      if (req.path === '/api/v1/models') {
        return rejectModels
          ? Promise.reject(new Error('proxy rejected'))
          : Promise.resolve({ ok: true, status: 200, data: { default_model: 'active-model' } })
      }
      return Promise.resolve({ ok: true, status: 200, data: { status: 'ok' } })
    })
    const view = render(<App />)
    try {
      await act(async () => {})
      expect(screen.getByText('active-model · 日常对话模型')).toBeInTheDocument()
      const models = callsTo('/api/v1/models')
      rejectModels = true
      await act(async () => { fireEvent.focus(window) })
      await act(async () => {})
      expect(callsTo('/api/v1/models')).toBe(models + 1)
      expect(screen.getByText('日常对话模型未确认')).toBeInTheDocument()
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
      expect(callsTo('/api/v1/models')).toBe(models + 2)
    } finally {
      view.unmount()
      vi.useRealTimers()
    }
  })
})

describe('App', () => {
  // These assertions predate i18n and are written against the zh copy.
  beforeEach(() => { setLocale('zh') })

  it('marks the root with `mac` only on macOS', async () => {
    const spy = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel')
    const { container, unmount } = await act(async () => render(<App />))
    expect(container.querySelector('.app')).toHaveClass('mac')
    unmount()
    spy.mockReturnValue('Win32')
    const other = await act(async () => render(<App />))
    expect(other.container.querySelector('.app')).not.toHaveClass('mac')
    spy.mockRestore()
  })

  it('renders the fixed sidebar and default pins without Workbench', async () => {
    await act(async () => { render(<App />) })
    expect(screen.getAllByText('助理').length).toBeGreaterThan(0)
    expect(screen.queryByText('工作台')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '能力中心' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '本地模型' })).not.toBeInTheDocument()
    expect(screen.getAllByText('设置').length).toBeGreaterThan(0)
  })

  it('keeps the installed version in the top bar when the sidebar is collapsed', async () => {
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getByRole('button', { name: '收起侧栏' }))
    expect(screen.getByText('v1.0.0').closest('.topbar')).toBeInTheDocument()
  })

  it('opens a full capability page, shows the center breadcrumb and clears it on sidebar navigation', async () => {
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getByRole('button', { name: '能力中心' }))
    fireEvent.click(within(screen.getByRole('main')).getByRole('button', { name: '创作' }))
    expect(screen.getByRole('status')).toHaveTextContent('尚未设置')
    expect(screen.getByText('安装并连接视频创作服务，即可开始创作。')).toBeInTheDocument()
    const breadcrumb = screen.getByRole('navigation', { name: '面包屑' })
    expect(breadcrumb).toHaveTextContent('能力中心›创作')
    fireEvent.click(within(breadcrumb).getByRole('button'))
    expect(screen.getByRole('main')).toHaveTextContent('领域 OS')
    fireEvent.click(within(screen.getByRole('navigation', { name: '主导航' })).getByRole('button', { name: '创作' }))
    expect(screen.queryByRole('navigation', { name: '面包屑' })).not.toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('尚未设置')
  })

  it('shows backend status after health check', async () => {
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText(/后端服务运行中/)).toBeInTheDocument()
    })
  })

  // FU-93: the sidebar used to hardcode ":8765", but agent24d is spawned with
  // `--port 0` and actually listens on whatever port the OS handed it — the
  // demo saw 60128. Assert the REAL port from backendEndpoint(), not a guess.
  it('shows the daemon\'s real port, not a hardcoded one (FU-93)', async () => {
    mockBackendEndpoint.mockResolvedValue({ port: 60128 })
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText('后端服务运行中 :60128')).toBeInTheDocument()
    })
    expect(screen.queryByText(/:8765/)).not.toBeInTheDocument()
  })

  it('shows offline with a retry, and no start-failure copy when the daemon gave no reason', async () => {
    mockBackendProxy.mockResolvedValue({ ok: false, status: 0, data: null })
    mockBackendEndpoint.mockResolvedValue(null)
    await act(async () => { render(<App />) })
    await waitFor(() => expect(screen.getByText('后端服务离线')).toBeInTheDocument())
    expect(screen.queryByText('后台启动失败')).not.toBeInTheDocument()
    expect(screen.queryByText('数据库比当前 App 新，请安装最新版 Agent24')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试启动' }))
    expect(mockRetryBackend).toHaveBeenCalledTimes(1)
  })

  it('shows the start failure, the migration hint, the raw reason, and retry', async () => {
    const error = 'migration 34 was previously applied but is missing in the resolved migrations'
    mockBackendProxy.mockResolvedValue({ ok: false, status: 0, data: null })
    mockBackendEndpoint.mockResolvedValue({ port: null, startupFailure: { code: 'start_failed', error } })
    await act(async () => { render(<App />) })
    await waitFor(() => expect(screen.getByText('后台启动失败')).toBeInTheDocument())
    expect(screen.getByText('数据库比当前 App 新，请安装最新版 Agent24')).toBeInTheDocument()
    expect(screen.getAllByTitle(error).length).toBeGreaterThan(0)
    expect(screen.queryByText(error)).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '原因' }))
    expect(screen.getByText(error)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试启动' }))
    expect(mockRetryBackend).toHaveBeenCalledTimes(1)
    expect(screen.queryByText('后端服务离线')).not.toBeInTheDocument()
  })

  it('shows plain "running" text when the port is not yet known', async () => {
    mockBackendEndpoint.mockResolvedValue(null)
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText('后端服务运行中')).toBeInTheDocument()
    })
  })

  // QA 0.6.1 §3c: the service daemon refused this unsigned build; the
  // sidebar said only 「离线」. It now names the refusal and the way out.
  it('names an enrolment refusal and the way out instead of plain offline', async () => {
    mockBackendProxy.mockResolvedValue({ ok: false, status: 503, data: null })
    const backendRefusal = vi.fn().mockResolvedValue({ code: 'identity_rejected', permanent: true })
    Object.assign(window.agent24, { backendRefusal })
    await act(async () => { render(<App />) })
    // The overview page says it too (Home.test.tsx); this is the sidebar's.
    const footer = () => within(document.querySelector('.sidebar-footer') as HTMLElement)
    await waitFor(() => {
      expect(footer().getByText('后台服务拒绝了本应用（identity_rejected）')).toBeInTheDocument()
    })
    expect(footer().getByText(/设置 → 通用/)).toBeInTheDocument()
    expect(screen.queryByText('后端服务离线')).not.toBeInTheDocument()
  })

  it('a refusal that is retried says so', async () => {
    mockBackendProxy.mockResolvedValue({ ok: false, status: 503, data: null })
    Object.assign(window.agent24, { backendRefusal: vi.fn().mockResolvedValue({ code: 'timeout', permanent: false }) })
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(within(document.querySelector('.sidebar-footer') as HTMLElement).getByText('后台服务登记失败（timeout），正在重试')).toBeInTheDocument()
    })
  })

  it('shows the daemon default_model in the top bar', async () => {
    mockBackendProxy.mockImplementation((req: { method: string; path: string }) => {
      if (req.path === '/api/v1/models') {
        return Promise.resolve({
          ok: true,
          status: 200,
          data: { models: [], default_model: 'Qwen3.6-35B-A3B-MLX-8bit' },
        })
      }
      return Promise.resolve({ ok: true, status: 200, data: { status: 'ok', ts: Date.now(), schedules: [] } })
    })
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText('Qwen3.6-35B-A3B-MLX-8bit · 日常对话模型')).toBeInTheDocument()
      expect(screen.getByText('Qwen3.6-35B-A3B-MLX-8bit · 日常对话模型')).toHaveAttribute(
        'title',
        '没指定模型的对话用这个日常模型。单条回答下面的名字只属于那一次。',
      )
    })
  })

  it('shows 日常对话模型未确认 when the daemon has no default_model', async () => {
    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText('日常对话模型未确认')).toBeInTheDocument()
    })
    expect(screen.queryByText(/Qwen3/)).not.toBeInTheDocument()
  })

  it.each(['missing', 'found', 'empty', undefined])('Home warns only for missing bundled resources (%s)', async (state) => {
    const bundled_resources = state && { state, path: state === 'missing' ? null : '/app/Resources' }
    mockBackendProxy.mockImplementation(async ({ path }) => ({
      ok: true, status: 200, data: path === '/api/v1/os' ? { modules: [], bundled_resources } : { status: 'ok' },
    }))
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getAllByText('总览')[0])
    const warning = screen.queryByText('找不到 App 随包目录，随包模块不会自动安装或升级；请从 App 里重新安装后台服务')
    if (state !== 'missing') {
      expect(warning).toBeNull()
      return
    }
    expect(warning).toBeVisible()
    act(() => setLocale('en'))
    expect(screen.getByText(/Reinstall the background service from the app/)).toBeVisible()
    act(() => setLocale('th'))
    expect(screen.getByText(/โปรดติดตั้งบริการเบื้องหลังใหม่จากในแอป/)).toBeVisible()
  })

  it('Home module count reads GET /api/v1/os', async () => {
    mockBackendProxy.mockImplementation((req: { path: string }) =>
      Promise.resolve(
        req.path === '/api/v1/os'
          ? { ok: true, status: 200, data: { modules: [{ name: 'a', state: 'mounted' }, { name: 'b', state: 'mounted' }, { name: 'c', state: 'mounted' }, { name: 'd', state: 'disabled' }, { name: 'e', state: 'refused' }] } }
          : { ok: true, status: 200, data: { status: 'ok' } },
      ),
    )
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getAllByText('总览')[0])
    await waitFor(() => {
      expect(mockBackendProxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/os' })
      expect(screen.getByText('已加载模块').nextElementSibling).toHaveTextContent('3')
    })
  })

  it('Home module count is 0 when every OS module is disabled or refused', async () => {
    mockBackendProxy.mockImplementation((req: { path: string }) =>
      Promise.resolve(
        req.path === '/api/v1/os'
          ? { ok: true, status: 200, data: { modules: [{ name: 'a', state: 'disabled' }, { name: 'b', state: 'refused' }] } }
          : { ok: true, status: 200, data: { status: 'ok' } },
      ),
    )
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getAllByText('总览')[0])
    await waitFor(() => {
      expect(mockBackendProxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/os' })
      expect(screen.getByText('已加载模块').nextElementSibling).toHaveTextContent('0')
    })
  })

  // A5: node-daemon-era module entries are gone from the navigation.
  it('has no module-manager / codebox / service-box / hello entries (A5)', async () => {
    await act(async () => { render(<App />) })
    expect(screen.queryByText('模块管理')).not.toBeInTheDocument()
    expect(screen.queryByText('安装模块')).not.toBeInTheDocument()
    expect(screen.queryByText('能力模块')).not.toBeInTheDocument()
  })

  it('navigates to settings page on click', async () => {
    await act(async () => { render(<App />) })
    // There are multiple '设置' elements (nav + topbar); click the nav button
    const navBtns = screen.getAllByText('设置')
    fireEvent.click(navBtns[0])
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: '通用' })).toBeInTheDocument()
    })
  })

  it('the Documents nav entry opens the documents page through its typed channel (#705)', async () => {
    const request = vi.fn((req: { op: string }) =>
      Promise.resolve(
        req.op === 'list'
          ? { ok: true, status: 200, data: { documents: [], next_cursor: null } }
          : { ok: true, status: 200, data: { storage: { state: 'ready' } } },
      ),
    )
    ;(window.agent24 as unknown as Record<string, unknown>).documents = {
      request,
      importFile: vi.fn(),
      onImportProgress: () => () => {},
      onEvent: () => () => {},
    }
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getByRole('button', { name: '文档' }))
    await waitFor(() => expect(screen.getByText('还没有文档。')).toBeInTheDocument())
    expect(request).toHaveBeenCalledWith({ op: 'list', limit: 200 })
    // The page never falls back to the generic proxy for documents.
    expect(mockBackendProxy.mock.calls.some(([r]) => String(r.path).includes('/documents'))).toBe(false)
  })

  it('toggles sidebar collapse', async () => {
    await act(async () => { render(<App />) })
    const collapseBtn = screen.getByRole('button', { name: '收起侧栏' })
    fireEvent.click(collapseBtn)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: '展开侧栏' })).toBeInTheDocument()
    })
  })

  it('shows offline status when backend is unreachable', async () => {
    mockBackendProxy.mockResolvedValue({ ok: false, status: 503, data: null })

    await act(async () => { render(<App />) })
    await waitFor(() => {
      expect(screen.getByText('后端服务离线')).toBeInTheDocument()
    })
  })

  // M1-T14: switching to another page and back used to UNMOUNT ChatPage
  // (`{page === 'assistant' && <ChatPage />}`), which reset its message list and
  // minted a fresh `session_id` — silently starting a new D1 memory session
  // on every round trip through another page. ChatPage must now stay
  // mounted (hidden via `display: none`) so a conversation survives
  // navigation.
  it('keeps the chat conversation and session_id across navigating away and back (M1-T14)', async () => {
    mockBackendProxy.mockImplementation((req: { method: string; path: string }) => {
      if (req.path === '/api/v1/chat') {
        return Promise.resolve({ ok: true, status: 200, data: { message: { content: 'ack' } } })
      }
      return Promise.resolve({ ok: true, status: 200, data: { status: 'ok', ts: Date.now(), schedules: [] } })
    })

    await act(async () => { render(<App />) })
    fireEvent.click(within(screen.getByRole('navigation', { name: '主导航' })).getByRole('button', { name: '助理' }))
    const textarea = screen.getByPlaceholderText(/输入消息/)
    fireEvent.change(textarea, { target: { value: 'hello there' } })
    fireEvent.keyDown(textarea, { key: 'Enter', shiftKey: false })
    await waitFor(() => {
      expect(screen.getByText('hello there')).toBeInTheDocument()
      expect(screen.getByText('ack')).toBeInTheDocument()
    })
    const firstSessionId = mockBackendProxy.mock.calls.find(
      (c) => c[0].path === '/api/v1/chat',
    )?.[0].body.session_id
    expect(firstSessionId).toBeTruthy()

    // Navigate to Settings and back. ChatPage stays mounted the whole
    // time (just hidden) — `hello there` is still findable in the DOM, so
    // the real assertion is on visibility, not presence.
    fireEvent.click(screen.getByRole('button', { name: '设置' }))
    await waitFor(() => {
      expect(screen.getByText('hello there')).not.toBeVisible()
    })
    fireEvent.click(screen.getByRole('button', { name: '返回' }))

    // The message list and session id must be exactly as they were.
    await waitFor(() => {
      expect(screen.getByText('hello there')).toBeVisible()
      expect(screen.getByText('ack')).toBeVisible()
    })

    mockBackendProxy.mockClear()
    fireEvent.change(screen.getByPlaceholderText(/输入消息/), { target: { value: 'second message' } })
    fireEvent.keyDown(screen.getByPlaceholderText(/输入消息/), { key: 'Enter', shiftKey: false })
    await waitFor(() => {
      expect(mockBackendProxy).toHaveBeenCalledWith(
        expect.objectContaining({ path: '/api/v1/chat' }),
      )
    })
    const secondSessionId = mockBackendProxy.mock.calls.find(
      (c) => c[0].path === '/api/v1/chat',
    )?.[0].body.session_id
    expect(secondSessionId).toBe(firstSessionId)

    // Issue #1517: an explicit new chat still works inside the always-mounted
    // page, and switching pages afterwards keeps the NEW conversation.
    fireEvent.click(screen.getByRole('button', { name: '新对话' }))
    expect(screen.queryByText('hello there')).not.toBeInTheDocument()
    mockBackendProxy.mockClear()
    fireEvent.change(screen.getByPlaceholderText(/输入消息/), { target: { value: 'fresh topic' } })
    fireEvent.keyDown(screen.getByPlaceholderText(/输入消息/), { key: 'Enter', shiftKey: false })
    await waitFor(() => expect(screen.getByText('fresh topic')).toBeInTheDocument())
    const thirdSessionId = mockBackendProxy.mock.calls.find(
      (c) => c[0].path === '/api/v1/chat',
    )?.[0].body.session_id
    expect(thirdSessionId).not.toBe(firstSessionId)
    fireEvent.click(screen.getByRole('button', { name: '设置' }))
    fireEvent.click(screen.getByRole('button', { name: '返回' }))
    await waitFor(() => expect(screen.getByText('fresh topic')).toBeVisible())

    // 「助理」 itself is the assistant's panel, not the conversation opened last.
    await waitFor(() => expect(screen.getByRole('button', { name: '新对话' })).toBeEnabled())
    fireEvent.click(screen.getByRole('button', { name: '能力中心' }))
    fireEvent.click(within(screen.getByRole('navigation', { name: '主导航' })).getByRole('button', { name: '助理' }))
    expect(screen.queryByText('fresh topic')).not.toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Agent24' })).toBeVisible()
  })
})

describe('App navigation integration', () => {
  function nav() { return within(screen.getByRole('navigation', { name: 'Main navigation' })) }
  function center() { fireEvent.click(nav().getByRole('button', { name: /Capabilities/ })) }
  function row(name: string) { return within(screen.getByRole('listitem', { name })) }
  async function switchTo(query: string) {
    fireEvent.keyDown(window, { key: 'k', metaKey: true })
    const input = screen.getByRole('combobox', { name: 'Search titles, groups and content' })
    fireEvent.change(input, { target: { value: query } })
    await act(async () => { fireEvent.keyDown(input, { key: 'Enter' }) })
    expect(screen.queryByRole('combobox', { name: 'Search titles, groups and content' })).not.toBeInTheDocument()
  }

  it('replaces Create with Schedules in the three pinned slots and persists both changes through IPC', async () => {
    await act(async () => { render(<App />) })
    expect(nav().getAllByRole('button').map(button => button.textContent).filter(Boolean)).toEqual([
      'Overview', 'Assistant', 'Documents', 'Design', 'Create', 'Capabilities', 'Settings',
    ])
    expect(nav().getByText('Pinned')).toBeInTheDocument()
    center()
    expect(row('Proactive').getByText('What the assistant does on its own, on schedule; each schedule\'s runs are in its own conversation.')).toBeInTheDocument()
    expect(row('Proactive').getByRole('button', { name: 'Slots full Proactive' })).toBeDisabled()
    fireEvent.click(row('Create').getByRole('button', { name: 'Pinned Create' }))
    await waitFor(() => expect(row('Proactive').getByRole('button', { name: 'Pin Proactive' })).toBeEnabled())
    expect(nav().queryByRole('button', { name: 'Create' })).not.toBeInTheDocument()
    fireEvent.click(row('Proactive').getByRole('button', { name: 'Pin Proactive' }))
    await waitFor(() => expect(nav().getByRole('button', { name: 'Proactive' })).toBeInTheDocument())
    expect(mockSetNavPrefs.mock.calls).toEqual([
      [{ pinned: ['documents', 'design'], slotCount: 3, showOverview: true }],
      [{ pinned: ['documents', 'design', 'schedules'], slotCount: 3, showOverview: true }],
    ])
  })

  it('opens Schedules with cmd-K sch Enter without a breadcrumb, and returns from Documents to the center', async () => {
    await act(async () => { render(<App />) })
    await switchTo('sch')
    expect(screen.getByRole('heading', { level: 1, name: 'Proactive' })).toBeInTheDocument()
    expect(screen.queryByRole('navigation', { name: 'Breadcrumb' })).not.toBeInTheDocument()
    center()
    for (const button of ['Documents', 'Open']) {
      await act(async () => { fireEvent.click(row('Documents').getByRole('button', { name: button })) })
      expect(screen.getByText('No documents yet.')).toBeInTheDocument()
      const breadcrumb = screen.getByRole('navigation', { name: 'Breadcrumb' })
      expect(breadcrumb).toHaveTextContent('Capabilities›Documents')
      fireEvent.click(within(breadcrumb).getByRole('button', { name: 'Capabilities' }))
      expect(screen.getByRole('heading', { level: 1, name: 'Capabilities' })).toBeInTheDocument()
    }
    await act(async () => { fireEvent.click(nav().getByRole('button', { name: 'Documents' })) })
    expect(screen.queryByRole('navigation', { name: 'Breadcrumb' })).not.toBeInTheDocument()
  })

  it('opens Settings from both switcher actions and the full-slots link, and opens Capabilities from the switcher', async () => {
    window.localStorage.setItem(SETTINGS_TAB_STORAGE_KEY, 'activity')
    await act(async () => { render(<App />) })
    for (const [target, tab] of [['settings/activity', 'Activity'], ['settings/general', 'General']]) {
      await switchTo(target)
      expect(screen.getByRole('tablist', { name: 'Settings sections' })).toBeInTheDocument()
      expect(screen.getByRole('tab', { name: tab, selected: true })).toBeInTheDocument()
      expect(screen.getByRole('tabpanel', { name: tab })).toBeInTheDocument()
      if (tab === 'Activity') expect(screen.getByRole('group', { name: 'Activity summary' })).toBeInTheDocument()
      else {
        expect(screen.getByLabelText('Language')).toBeInTheDocument()
        expect(document.getElementById('settings-pinned-slots')).not.toHaveAttribute('data-highlighted')
      }
      expect(screen.queryByRole('navigation', { name: 'Breadcrumb' })).not.toBeInTheDocument()
    }
    fireEvent.click(screen.getByRole('tab', { name: 'Activity' }))
    await switchTo('capabilities')
    expect(screen.getByRole('heading', { level: 1, name: 'Capabilities' })).toBeInTheDocument()
    await act(async () => { fireEvent.click(screen.getByRole('link', { name: 'Settings › General' })) })
    expect(screen.getByRole('tablist', { name: 'Settings sections' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'General', selected: true })).toBeInTheDocument()
    expect(screen.getByTestId('slot-count')).toHaveTextContent('3')
    expect(document.getElementById('settings-pinned-slots')).toHaveAttribute('data-highlighted', 'true')
  })

  it('reapplies a switcher target after manually changing tabs on the same Settings page', async () => {
    await act(async () => { render(<App />) })
    for (const [target, tab] of [['settings/general', 'General'], ['settings/activity', 'Activity']]) {
      await switchTo(target)
      fireEvent.click(screen.getByRole('tab', { name: 'Models' }))
      await switchTo(target)
      expect(screen.getByRole('tab', { name: tab, selected: true })).toBeInTheDocument()
    }
  })

  it('shows an explicit unavailable status when the component list cannot be read', async () => {
    mockBackendProxy.mockResolvedValue({ ok: false, status: 503, data: null })
    await act(async () => { render(<App />) })
    await act(async () => { center() })
    for (const name of ['Local models', 'Communication', 'Voice']) {
      expect(row(name).getByText('Status unavailable', { selector: '.cap-status' })).toBeInTheDocument()
    }
  })

  it('shows known model-gateway and Hyphae status in the center', async () => {
    mockBackendProxy.mockImplementation(({ path }: { path: string }) => Promise.resolve({ ok: true, status: 200, data:
      path.includes('/approvals?') ? { approvals: [{ id: 'one' }, { id: 'two' }] }
        : path === '/api/v1/components' ? {
          components: [
            { id: 'idoris', version: '0.4.0', state: 'installed', form: 'cli', provides: [{ id: 'model-gateway' }] },
            { id: 'hyphae', version: '1', state: 'ready', form: 'resident', provides: [] },
          ],
        }
        : path === '/api/v1/comm/daemon' ? { ok: true, data: {
          process: { state: 'running', generation: 1, consecutive_failures: 0, reason: null },
          relay_probe: null, catch_up: { state: 'unknown', last_incomplete_at_ms: null },
        } } : { status: 'ok' },
    }))
    await act(async () => { render(<App />) })
    // M6 C2: the assistant's count is the list's "Needs you", not the
    // daemon's pending approvals (pages/chat/proactive.test.tsx).
    expect(nav().getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    center()
    await waitFor(() => expect(row('Local models').getByText('Installed')).toBeInTheDocument())
    expect(row('Communication').getByText('Running')).toBeInTheDocument()
  })
})

describe('App language', () => {
  it('defaults to English when nothing is persisted', async () => {
    await act(async () => { render(<App />) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByText('Workbench')).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByText(/Backend running/)).toBeInTheDocument())
    expect(document.documentElement.lang).toBe('en')
  })

  it('switches every label at once from Settings and persists the choice', async () => {
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getAllByText('Settings')[0])
    await act(async () => {
      fireEvent.change(screen.getByLabelText('Language'), { target: { value: 'th' } })
    })
    expect(screen.getByRole('button', { name: 'ผู้ช่วย', hidden: true })).toBeInTheDocument()
    expect(screen.getAllByText('ตั้งค่า').length).toBeGreaterThan(0)
    expect(window.localStorage.getItem(LOCALE_STORAGE_KEY)).toBe('th')
    expect(document.documentElement.lang).toBe('th')
  })

  it('relabels the not-ready model message when the language changes', async () => {
    await act(async () => { render(<App />) })
    await waitFor(() => expect(screen.getByText('Daily chat model unconfirmed')).toBeInTheDocument())
    await act(async () => { setLocale('zh') })
    expect(screen.getByText('日常对话模型未确认')).toBeInTheDocument()
  })
})

describe('extractDaemonDefaultModel', () => {
  it('returns the default_model string when present', () => {
    expect(extractDaemonDefaultModel({ ok: true, data: { default_model: 'Qwen3.6-35B-A3B-MLX-8bit' } })).toBe(
      'Qwen3.6-35B-A3B-MLX-8bit',
    )
  })

  it('returns null when the response failed, or default_model is absent/null/blank', () => {
    expect(extractDaemonDefaultModel({ ok: false, data: { default_model: 'x' } })).toBeNull()
    expect(extractDaemonDefaultModel({ ok: true, data: {} })).toBeNull()
    expect(extractDaemonDefaultModel({ ok: true, data: { default_model: null } })).toBeNull()
    expect(extractDaemonDefaultModel({ ok: true, data: { default_model: '  ' } })).toBeNull()
    expect(extractDaemonDefaultModel({ ok: true, data: null })).toBeNull()
  })
})

describe('three columns (VI V1.1)', () => {
  beforeEach(() => { setLocale('zh') })

  it('puts the settings sections in the left column, and Back returns to the page before', async () => {
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getByRole('button', { name: '文档' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '设置' })) })
    const tabs = await screen.findByRole('tablist', { name: '设置分区' })
    expect(tabs.closest('.sidebar')).not.toBeNull()
    expect(screen.queryByRole('button', { name: '能力中心' })).not.toBeInTheDocument()
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '返回' })) })
    expect(screen.queryByRole('tablist', { name: '设置分区' })).not.toBeInTheDocument()
    expect(document.querySelector('.topbar-title')).toHaveTextContent('文档')
  })

  it('shows the right column on the overview and the assistant only, and hides it on request', async () => {
    await act(async () => { render(<App />) })
    const column = () => screen.queryByRole('complementary', { name: '详情' })
    expect(within(column()!).getByText('日常对话模型')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '收起右栏' }))
    expect(column()).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '展开右栏' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '助理' })) })
    expect(within(column()!).getByText('新对话，还没有内容。')).toBeInTheDocument()
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '文档' })) })
    expect(column()).toBeNull()
    expect(screen.queryByRole('button', { name: '收起右栏' })).not.toBeInTheDocument()
  })

  it('tells main the theme, so the window material follows it', async () => {
    const setUiTheme = vi.fn(() => Promise.resolve())
    Object.assign(window.agent24, { setUiTheme })
    localStorage.removeItem('agent24.theme')
    const first = await act(async () => render(<App />))
    expect(setUiTheme).toHaveBeenLastCalledWith('light')
    fireEvent.click(screen.getByTitle('切换夜间模式'))
    expect(setUiTheme).toHaveBeenLastCalledWith('dark')
    // The choice outlives the window: the next launch starts from it.
    first.unmount()
    setUiTheme.mockClear()
    await act(async () => { render(<App />) })
    expect(setUiTheme).toHaveBeenLastCalledWith('dark')
    localStorage.removeItem('agent24.theme')
  })

  it('is see-through only where the window has a material (macOS)', async () => {
    const spy = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('Win32')
    const other = await act(async () => render(<App />))
    expect(document.documentElement).not.toHaveClass('glass-window')
    other.unmount()
    spy.mockReturnValue('MacIntel')
    const mac = await act(async () => render(<App />))
    expect(document.documentElement).toHaveClass('glass-window')
    mac.unmount()
    expect(document.documentElement).not.toHaveClass('glass-window')
    spy.mockRestore()
  })

  it('turns the top of the left column into the search, and back', async () => {
    await act(async () => { render(<App />) })
    fireEvent.click(screen.getByRole('button', { name: /搜索对话/ }))
    expect(screen.getByRole('combobox', { name: '搜索标题、分组和内容' })).toHaveFocus()
    expect(screen.getByRole('navigation', { hidden: true }).parentElement).toHaveAttribute('hidden')
    fireEvent.keyDown(screen.getByRole('combobox', { name: '搜索标题、分组和内容' }), { key: 'Escape' })
    expect(screen.getByRole('navigation').parentElement).not.toHaveAttribute('hidden')
  })
})
