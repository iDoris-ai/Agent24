// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import HomePage from './Home'
import { setLocale } from '../i18n'

vi.mock('./chat/history', async () => {
  const actual = await vi.importActual<typeof import('./chat/history')>('./chat/history')
  return { ...actual, openConversation: vi.fn() }
})
import * as agentApi from './agent/api'
import { openConversation, resetHistoryStore, saveConversation, setChatBusy } from './chat/history'
import { CHAT_HISTORY_FORMAT, CHAT_HISTORY_VERSION, type ChatHistoryRecord, type ChatHistorySummary } from '../../shared/chat-history'

const props = { moduleCount: 2, onNavigate: vi.fn() }

async function openGuide() {
  fireEvent.click(screen.getByText('How Agent24 works'))
  await screen.findByRole('slider')
}

function summary(patch: Partial<ChatHistorySummary> & Pick<ChatHistorySummary, 'id' | 'title'>): ChatHistorySummary {
  return {
    title_source: 'user', group_id: null, archived_at: null,
    created_at: '2026-11-28T10:00:00Z', updated_at: '2026-11-28T10:24:00Z',
    pending: [], initiator: 'user', unseen: [], first_prompt: '', tasks: [],
    ...patch,
  }
}

async function seed(item: ChatHistorySummary) {
  const agent24 = ((window as unknown as { agent24?: { chatHistory?: unknown } }).agent24) ?? {}
  agent24.chatHistory = { save: vi.fn().mockResolvedValue(item), onChanged: () => () => {} }
  Object.defineProperty(window, 'agent24', { value: agent24, configurable: true })
  const { id, title, title_source, group_id, archived_at, created_at, updated_at, pending, initiator, unseen } = item
  const record: ChatHistoryRecord = {
    format: CHAT_HISTORY_FORMAT, version: CHAT_HISTORY_VERSION,
    id, title, title_source, group_id, archived_at, created_at, updated_at,
    messages: [], runs: [], pending, initiator, unseen,
  }
  await saveConversation(record)
}

describe('HomePage', () => {
  beforeEach(() => { resetHistoryStore(); setLocale('en') })

  it('starts with the machine demo collapsed', async () => {
    render(<HomePage backendOk={true} {...props} />)
    expect(screen.queryByRole('slider')).not.toBeInTheDocument()
    expect(document.querySelector('.home-machine')).toBeNull()
    await openGuide()
    expect(screen.getByRole('slider')).toBeInTheDocument()
  })

  it('unmounts the machine demo after the guide closes', async () => {
    render(<HomePage backendOk={true} {...props} />)
    await openGuide()
    fireEvent.click(screen.getByText('How Agent24 works'))
    await waitFor(() => expect(screen.queryByRole('slider')).not.toBeInTheDocument())
    expect(document.querySelector('.home-machine')).toBeNull()
  })

  it('narrates the first stage while the backend is online', async () => {
    render(<HomePage backendOk={true} {...props} />)
    await openGuide()
    expect(screen.getByRole('slider')).toHaveAttribute('aria-valuenow', '1')
    expect(screen.getByText(/A desktop conversation starts a run/)).toBeInTheDocument()
  })

  it('shows the real default model and recent activity with a link to the full list', async () => {
    const list = vi.spyOn(agentApi, 'listRuns').mockResolvedValue([{
      id: 'run-1', session_id: null, status: 'completed', input: { prompt: 'Summarize the weekly report' },
      usage: { total_tokens: 0 }, created_at: '2026-11-28T10:00:00Z',
    }])
    const onNavigate = vi.fn()
    try {
      render(<HomePage {...props} backendOk={true} defaultModel="Qwen3-8B" onNavigate={onNavigate} />)
      expect(within(document.querySelector('.column-facts') as HTMLElement).getByText('Qwen3-8B')).toBeVisible()
      const activity = screen.getByRole('region', { name: 'Recent activity' })
      expect(await within(activity).findByText('Summarize the weekly report')).toBeVisible()
      expect(within(activity).getByText('Completed')).toHaveAttribute('data-state', 'completed')
      expect(within(activity).getByText('Summarize the weekly report').parentElement?.querySelector('time')).toBeTruthy()
      fireEvent.click(within(activity).getByRole('button', { name: /View all/ }))
      expect(onNavigate).toHaveBeenCalledWith('settings/activity')
    } finally { list.mockRestore() }
  })

  it('stops the machine and says why when the backend is offline', async () => {
    render(<HomePage backendOk={false} {...props} defaultModel="Qwen3-8B" />)
    const strip = document.querySelector('.column-facts') as HTMLElement
    expect(within(strip).queryByText('2')).not.toBeInTheDocument()
    expect(within(strip).queryByText('Qwen3-8B')).not.toBeInTheDocument()
    await openGuide()
    expect(screen.getByText(/Backend offline/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Play|Pause/ })).toBeDisabled()
  })

  // QA 0.6.1 §3c: the service daemon refused this build. Its /health answers,
  // so 「not answering /api/v1/health」 was wrong; say the refusal and the way out.
  it('says the service refused this app, not that /health is silent', async () => {
    render(<HomePage backendOk={false} refusal={{ code: 'identity_rejected', permanent: true }} {...props} />)
    await openGuide()
    expect(screen.queryByText(/not answering/)).not.toBeInTheDocument()
    expect(screen.queryByText('Offline')).not.toBeInTheDocument()
    expect(screen.getAllByText(/The background service refused this app \(identity_rejected\)/).length).toBeGreaterThanOrEqual(2)
    expect(screen.getByText(/Settings → General/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Play|Pause/ })).toBeDisabled()
  })

  it('a refusal that is retried says so', async () => {
    render(<HomePage backendOk={false} refusal={{ code: 'timeout', permanent: false }} {...props} />)
    await openGuide()
    expect(screen.getAllByText(/Could not enrol with the background service \(timeout\); retrying/).length).toBeGreaterThanOrEqual(2)
  })

  it('steps with the arrow keys and keeps readout and aria in sync', async () => {
    render(<HomePage backendOk={true} {...props} />)
    await openGuide()
    const fig = screen.getByRole('slider')
    act(() => { fireEvent.keyDown(fig, { key: 'ArrowRight' }) })
    act(() => { fireEvent.keyDown(fig, { key: 'ArrowRight' }) })
    expect(fig).toHaveAttribute('aria-valuenow', '3')
    expect(fig.getAttribute('aria-valuetext')).toMatch(/^Step 3\/9: .*M-D memory/)
    expect(screen.getByText(/^3 \//)).toBeInTheDocument()
    act(() => { fireEvent.keyDown(fig, { key: 'Home' }) })
    expect(fig).toHaveAttribute('aria-valuenow', '1')
  })

  it('opens the page behind a picked component', async () => {
    const onNavigate = vi.fn()
    render(<HomePage backendOk={true} {...props} onNavigate={onNavigate} />)
    await openGuide()
    fireEvent.click(screen.getByRole('button', { name: /Approval gate/ }))
    fireEvent.click(screen.getByText('Open this page →'))
    // M4 A6: approvals are decided in the assistant; the run store opens
    // Settings → Activity (the runs page is no more).
    expect(onNavigate).toHaveBeenLastCalledWith('assistant')
  })

  it('opens Settings → Activity for the ledger: the runs page is no more (M4 A6)', async () => {
    const onNavigate = vi.fn()
    render(<HomePage backendOk={true} {...props} onNavigate={onNavigate} />)
    await openGuide()
    fireEvent.click(screen.getByRole('button', { name: /Ledger/ }))
    fireEvent.click(screen.getByText('Open this page →'))
    expect(onNavigate).toHaveBeenLastCalledWith('settings/activity')
  })

  it('follows the global language setting', async () => {
    render(<HomePage backendOk={true} {...props} />)
    act(() => { setLocale('zh') })
    expect(screen.getByText('Agent24 总览')).toBeInTheDocument()
    fireEvent.click(screen.getByText('了解 Agent24 如何工作'))
    expect(await screen.findByText(/桌面对话发起一次 run/)).toBeInTheDocument()
    act(() => { setLocale('th') })
    expect(screen.getByText('ภาพรวม Agent24')).toBeInTheDocument()
  })

  it('keeps the caption quiet for screen readers while autoplaying, and announces manual steps', async () => {
    render(<HomePage backendOk={true} {...props} />)
    await openGuide()
    const caption = screen.getByText(/A desktop conversation starts a run/)
    expect(caption).toHaveAttribute('aria-live', 'off')
    act(() => { fireEvent.keyDown(screen.getByRole('slider'), { key: 'ArrowRight' }) })
    expect(screen.getByText(/agent24d creates the run/)).toHaveAttribute('aria-live', 'polite')
  })

  it('stops when reduced motion is switched on while the page is open', async () => {
    let listener: ((e: { matches: boolean }) => void) | undefined
    const original = window.matchMedia
    window.matchMedia = ((q: string) => ({
      matches: false, media: q,
      addEventListener: (_: string, fn: typeof listener) => { listener = fn },
      removeEventListener: () => {},
    })) as unknown as typeof window.matchMedia
    try {
      render(<HomePage backendOk={true} {...props} />)
      await openGuide()
      // The button renders with the guide, but the matchMedia change listener
      // is registered in a passive effect that can flush a macrotask after
      // that commit (the React Scheduler yields once a commit blocks the
      // thread past its 5ms frame budget, and findBy only drains one
      // setTimeout(0)). Wait for the registration itself before firing it.
      await screen.findByRole('button', { name: 'Pause' })
      await waitFor(() => expect(listener).toBeDefined())
      act(() => { listener?.({ matches: true }) })
      await screen.findByRole('button', { name: 'Play' })
    } finally {
      window.matchMedia = original
    }
  })

  it('opens the assistant on a real confirmation and skips archived or unknown items', async () => {
    const onNavigate = vi.fn()
    await act(async () => {
      await seed(summary({
        id: 'c-wait', title: 'Save the contract revision',
        pending: [{ id: 'p1', kind: 'confirm', label: 'Save as v2', at: '2026-11-28T10:24:00Z' }],
      }))
      await seed(summary({ id: 'c-arch', title: 'Archived ask', archived_at: '2026-11-28T09:00:00Z', pending: [{ id: 'p2', kind: 'approval', label: 'old', at: '2026-11-28T09:00:00Z' }] }))
      await seed(summary({ id: 'c-plain', title: 'Just a chat' }))
    })
    render(<HomePage backendOk={true} {...props} onNavigate={onNavigate} />)
    const card = screen.getByRole('region', { name: /Needs you/ })
    expect(within(card).getByText('Save the contract revision')).toBeVisible()
    expect(within(card).queryByText('Archived ask')).not.toBeInTheDocument()
    expect(within(card).queryByText('Just a chat')).not.toBeInTheDocument()
    expect(within(card).getByText('Save as v2')).toBeVisible()
    fireEvent.click(within(card).getByRole('button', { name: 'Review' }))
    expect(onNavigate).toHaveBeenCalledWith('assistant')
    expect(openConversation).toHaveBeenCalledWith('c-wait')
  })

  it('disables confirmation while the assistant is busy and hides the list when offline', async () => {
    await act(async () => {
      await seed(summary({
        id: 'c-wait', title: 'Save the contract revision',
        pending: [{ id: 'p1', kind: 'confirm', label: 'Save as v2', at: '2026-11-28T10:24:00Z' }],
      }))
    })
    setChatBusy(true)
    const { unmount } = render(<HomePage backendOk={true} {...props} />)
    expect(screen.getByRole('button', { name: 'Review' })).toBeDisabled()
    unmount()
    render(<HomePage backendOk={false} {...props} />)
    expect(screen.getByText('Confirmations are unavailable until the backend is online')).toBeInTheDocument()
    expect(screen.queryByText('Save the contract revision')).not.toBeInTheDocument()
  })
})
