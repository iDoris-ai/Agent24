// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { act, fireEvent, render, screen } from '@testing-library/react'
import type { BackendStartupResult } from '../../shared/ipc-types'
import { setLocale } from '../i18n'
import { resetStartupGateForTests, StartupGate } from './StartupGate'

const startup = vi.fn<() => Promise<BackendStartupResult>>()
const retry = vi.fn()
const reveal = vi.fn()
const proxy = vi.fn()
let notifyReady: (() => void) | null = null

function closed(over: Partial<BackendStartupResult> = {}): BackendStartupResult {
  return { connected: false, startupFailure: null, refusal: null, ...over }
}

function installAgent() {
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    writable: true,
    value: {
      backendStartup: startup,
      onBackendReady: (cb: () => void) => {
        notifyReady = cb
        return () => { if (notifyReady === cb) notifyReady = null }
      },
      retryBackend: retry,
      revealDaemonLog: reveal,
      backendProxy: proxy,
      getAppVersion: vi.fn().mockResolvedValue('1.0.0'),
      backendEndpoint: vi.fn().mockResolvedValue({ port: 60128 }),
      getNavPrefs: vi.fn().mockResolvedValue({ pinned: ['documents', 'design', 'create'], slotCount: 3, showOverview: true }),
      setNavPrefs: vi.fn().mockResolvedValue(undefined),
      residentServiceStatus: vi.fn().mockResolvedValue({ available: false, installed: false }),
      agentearSnapshot: vi.fn().mockResolvedValue([]),
      modelCallSnapshot: vi.fn().mockResolvedValue([]),
      onAgentEarEvent: vi.fn(() => () => {}),
      onModelCallEvent: vi.fn(() => () => {}),
      documents: {
        request: vi.fn(({ op }: { op: string }) => Promise.resolve({
          ok: true,
          status: 200,
          data: op === 'list' ? { documents: [], next_cursor: null } : { storage: { state: 'ready' } },
        })),
        onImportProgress: () => () => {},
        onEvent: () => () => {},
      },
    },
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  notifyReady = null
  resetStartupGateForTests()
  localStorage.clear()
  setLocale('en')
  proxy.mockResolvedValue({ ok: true, status: 200, data: { status: 'ok', schedules: [], runs: [] } })
  retry.mockResolvedValue(null)
  reveal.mockResolvedValue(true)
  installAgent()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('StartupGate', () => {
  it('shows the app immediately when the background is already connected, and does not keep the gate', async () => {
    startup.mockResolvedValue(closed({ connected: true }))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByText('Starting the background service…')).not.toBeInTheDocument()
    expect(proxy).toHaveBeenCalled()
  })

  it('shows the real navigation and the selected pending before any business page or daemon read', async () => {
    let resolveReady: (value: BackendStartupResult) => void = () => {}
    startup.mockReturnValue(new Promise((resolve) => { resolveReady = resolve }))
    await act(async () => { render(<StartupGate />) })
    const nav = screen.getByRole('navigation', { name: 'Main navigation' })
    expect(nav).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Overview' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Documents' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Capabilities' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Settings' })).toBeInTheDocument()
    expect(screen.getByRole('complementary', { name: 'Details' })).toBeInTheDocument()
    expect(screen.getByRole('status', { name: 'Overview' })).toHaveTextContent('Starting the background service…')
    expect(screen.queryByRole('heading', { name: 'Recent activity' })).not.toBeInTheDocument()
    expect(screen.queryByPlaceholderText(/Type a message/)).not.toBeInTheDocument()
    expect(proxy).not.toHaveBeenCalled()
    await act(async () => { resolveReady(closed({ connected: true })) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Recent activity' })).toBeInTheDocument()
    expect(screen.queryByRole('status', { name: 'Overview' })).not.toBeInTheDocument()
    expect(screen.queryByText('Starting the background service…')).not.toBeInTheDocument()
  })

  it('keeps the page chosen while waiting and shows that page once the background is ready', async () => {
    let resolveReady: (value: BackendStartupResult) => void = () => {}
    startup.mockReturnValue(new Promise((resolve) => { resolveReady = resolve }))
    await act(async () => { render(<StartupGate />) })
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }))
    expect(screen.getByRole('status', { name: 'Settings' })).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: 'General' })).not.toBeInTheDocument()
    expect(proxy).not.toHaveBeenCalled()
    await act(async () => { resolveReady(closed({ connected: true })) })
    expect(await screen.findByRole('tab', { name: 'General' })).toBeInTheDocument()
    expect(screen.queryByRole('status', { name: 'Settings' })).not.toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Recent activity' })).not.toBeInTheDocument()
  })

  it('restores the saved page into the pending shell and then into that page', async () => {
    localStorage.setItem('agent24.lastPage', 'settings')
    let resolveReady: (value: BackendStartupResult) => void = () => {}
    startup.mockReturnValue(new Promise((resolve) => { resolveReady = resolve }))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('status', { name: 'Settings' })).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: 'General' })).not.toBeInTheDocument()
    await act(async () => { resolveReady(closed({ connected: true })) })
    expect(await screen.findByRole('tab', { name: 'General' })).toBeInTheDocument()
  })

  it('opens when main reports the new connection, without waiting for the next poll', async () => {
    let current = closed()
    startup.mockImplementation(() => Promise.resolve(current))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.getByRole('status', { name: 'Overview' })).toBeInTheDocument()
    current = closed({ connected: true })
    await act(async () => { notifyReady?.() })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByText('Starting the background service…')).not.toBeInTheDocument()
  })

  it('offers retry and logs on a start failure without waiting out the ten seconds', async () => {
    const error = 'migration 34 was previously applied but is missing in the resolved migrations'
    startup.mockResolvedValue(closed({ startupFailure: { code: 'start_failed', error } }))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('navigation', { name: 'Main navigation' })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Recent activity' })).not.toBeInTheDocument()
    expect(screen.getByText('Backend failed to start')).toBeInTheDocument()
    expect(screen.getByText('The database is newer than this app. Install the latest Agent24.')).toBeInTheDocument()
    expect(screen.getByText(error)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Retry start' }))
    fireEvent.click(screen.getByRole('button', { name: 'View logs' }))
    expect(retry).toHaveBeenCalledTimes(1)
    expect(reveal).toHaveBeenCalledTimes(1)
  })

  it('offers retry and logs when enrolment is refused while the service process is not a reason to open', async () => {
    startup.mockResolvedValue(closed({ refusal: { code: 'identity_rejected', permanent: true } }))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByText(/identity_rejected/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByPlaceholderText(/Type a message/)).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'View logs' })).toBeInTheDocument()
  })

  it('after ten seconds without a connection, offers retry and logs, then opens once connected and stays open', async () => {
    vi.useFakeTimers()
    let current = closed()
    startup.mockImplementation(() => Promise.resolve(current))
    await act(async () => { render(<StartupGate />) })
    expect(screen.queryByRole('button', { name: 'View logs' })).not.toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(9_999) })
    expect(screen.queryByRole('button', { name: 'View logs' })).not.toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    expect(screen.getByText('This is taking longer than usual.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Retry start' }))
    expect(retry).toHaveBeenCalledTimes(1)
    current = closed({ connected: true })
    await act(async () => { await vi.advanceTimersByTimeAsync(250) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    current = closed({ startupFailure: { code: 'exit', error: 'gone' } })
    await act(async () => { await vi.advanceTimersByTimeAsync(2_000) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByText('Starting the background service…')).not.toBeInTheDocument()
    expect(screen.queryByText('Backend failed to start')).not.toBeInTheDocument()
  })

  it('keeps the app mounted across a later gate mount in the same session', async () => {
    startup.mockResolvedValue(closed({ connected: true }))
    const first = await act(async () => render(<StartupGate />))
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    first.unmount()
    startup.mockResolvedValue(closed({ startupFailure: { code: 'exit', error: 'gone' } }))
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByText('Starting the background service…')).not.toBeInTheDocument()
  })

  it('uses the reduced-motion mark and the zh and th copy', async () => {
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: String(query).includes('reduce'),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
      onchange: null,
    })) as unknown as typeof window.matchMedia
    startup.mockResolvedValue(closed())
    const view = await act(async () => render(<StartupGate />))
    expect(screen.getByRole('status').className).toContain('startup-gate--reduced')
    expect(screen.getByRole('status', { name: 'Overview' })).toBeInTheDocument()
    await act(async () => { setLocale('zh') })
    view.rerender(<StartupGate />)
    expect(screen.getByText('正在启动后台服务…')).toBeInTheDocument()
    expect(screen.getByRole('status', { name: '总览' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '助理' })).toBeInTheDocument()
    await act(async () => { setLocale('th') })
    view.rerender(<StartupGate />)
    expect(screen.getByText('กำลังเริ่มบริการเบื้องหลัง…')).toBeInTheDocument()
    expect(screen.getByRole('status', { name: 'ภาพรวม' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'ผู้ช่วย' })).toBeInTheDocument()
  })

  it('stays on the gate when the startup bridge is missing', async () => {
    Object.defineProperty(window, 'agent24', {
      configurable: true,
      value: { retryBackend: retry, revealDaemonLog: reveal },
    })
    vi.useFakeTimers()
    await act(async () => { render(<StartupGate />) })
    expect(screen.getByRole('button', { name: 'Assistant' })).toBeInTheDocument()
    expect(screen.queryByPlaceholderText(/Type a message/)).not.toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
    expect(screen.getByRole('button', { name: 'View logs' })).toBeInTheDocument()
    expect(proxy).not.toHaveBeenCalled()
  })

  it('drops the startup subscription when the shell unmounts', async () => {
    startup.mockReturnValue(new Promise(() => {}))
    const view = await act(async () => render(<StartupGate />))
    expect(notifyReady).not.toBeNull()
    view.unmount()
    expect(notifyReady).toBeNull()
    const calls = startup.mock.calls.length
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 300)) })
    expect(startup.mock.calls.length).toBe(calls)
  })
})

it('opens a local v3 transcript while the daemon is offline without contacting it', async () => {
  startup.mockResolvedValue(closed({ startupFailure: { code: 'start_failed', error: 'offline' } }))
  const row = { id: 'chat_local', title: 'Offline conversation', tasks: [], pending: [], unseen: [],
    group_id: null, archived_at: null, updated_at: '2026-11-07T10:00:00Z' }
  Object.assign(window.agent24, { chatHistory: {
    kernel: async () => false,
    list: async () => [row],
    get: async () => ({ ...row, messages: [{ role: 'user', content: 'Saved question' }, { role: 'assistant', content: 'Saved answer' }] }),
  } })
  render(<StartupGate />)
  fireEvent.click(await screen.findByRole('button', { name: row.title }))
  expect(await screen.findByText('Saved answer')).toBeInTheDocument()
  expect(proxy).not.toHaveBeenCalled()
})

it('N5 keeps migrated titles and offers a daemon retry in the conversation', async () => {
  startup.mockResolvedValue(closed({ startupFailure: { code: 'start_failed', error: 'offline' } }))
  const row = { id: 'chat_cached', title: 'Cached title', updated_at: '2026-11-07T10:00:00Z',
    tasks: [], pending: [], unseen: [], group_id: null, archived_at: null, runs: [] }
  const append = vi.fn().mockResolvedValue(undefined)
  const get = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValue({
    ...row, messages: [{ role: 'user', content: 'Restored question', delivered: true },
      { role: 'assistant', content: 'Restored reply', run_id: null, latency: null }],
  })
  Object.assign(window.agent24, { chatHistory: {
    kernel: async () => false, list: async () => [row], get, append,
  } })
  render(<StartupGate />)
  fireEvent.click(await screen.findByRole('button', { name: 'Cached title' }))
  expect(await screen.findByText('Background service disconnected')).toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
  expect(retry).toHaveBeenCalledOnce()
  startup.mockResolvedValue(closed({ connected: true }))
  Object.assign(window.agent24.chatHistory, { kernel: async () => true })
  await act(async () => { notifyReady?.() })
  expect(await screen.findByText('Restored reply')).toBeInTheDocument()
  expect(append).not.toHaveBeenCalled()
})
