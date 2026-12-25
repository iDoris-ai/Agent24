// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import KnowledgePage from './Knowledge'
import { CapabilitiesContext } from '../capabilities/types'
import { setLocale } from '../i18n'
import type { KnowledgeEntryDraftSummary, KnowledgeViewCitation, KnowledgeViewConfirmAsk, KnowledgeViewState } from '../../shared/ipc-types'
import { takeHandoff } from './chat/handoff'
import { requestEntry } from './chat/knowledge-entry'
import { closeDrafts, openDraft, openDraftList } from './knowledge-entry-drafts'

const show = vi.fn()
const bounds = vi.fn()
const hide = vi.fn()
const reload = vi.fn()
let stateListener: ((s: KnowledgeViewState) => void) | null = null
let citationListener: ((c: KnowledgeViewCitation) => void) | null = null
let confirmListener: ((ask: KnowledgeViewConfirmAsk) => void) | null = null
const answer = vi.fn()
const shownAsk = vi.fn()
// M4 A7: the conversation open in the main window, as the history list keeps it.
let activeId: string | null = null
vi.mock('./chat/history', async (original) => ({
  ...(await original<typeof import('./chat/history')>()),
  getHistoryState: () => ({ items: [], activeId, busy: false, groups: { groups: [] }, archiving: [] }),
}))
let resizeCallback: ResizeObserverCallback | null = null

beforeEach(() => {
  vi.clearAllMocks()
  stateListener = null
  citationListener = null
  confirmListener = null
  activeId = null
  setLocale('en')
  show.mockResolvedValue({ ok: true })
  reload.mockResolvedValue({ ok: true })
  bounds.mockResolvedValue(undefined)
  hide.mockResolvedValue(undefined)
  Object.defineProperty(window, 'agent24', {
    value: {
      knowledgeView: {
        show, bounds, hide, reload,
        onState: (cb: (s: KnowledgeViewState) => void) => { stateListener = cb; return () => { stateListener = null } },
        onCitation: (cb: (c: KnowledgeViewCitation) => void) => { citationListener = cb; return () => { citationListener = null } },
        onConfirm: (cb: (ask: KnowledgeViewConfirmAsk) => void) => { confirmListener = cb; return () => { confirmListener = null } },
        answer,
        shown: shownAsk,
      },
    },
    configurable: true,
  })
  globalThis.ResizeObserver = class {
    constructor(cb: ResizeObserverCallback) { resizeCallback = cb }
    observe() {}
    disconnect() {}
    unobserve() {}
  } as unknown as typeof ResizeObserver
})

describe('KnowledgePage: self-repair', () => {
  const repair = vi.fn()
  const failed = { state: 'closed', code: 'probe_failed' } as const
  beforeEach(() => {
    repair.mockReset()
    ;(window.agent24 as unknown as Record<string, unknown>).knowledge = { repair }
  })
  const openPage = async () => {
    const open = vi.fn()
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><KnowledgePage /></CapabilitiesContext.Provider>)
    await waitFor(() => expect(show).toHaveBeenCalled())
    return open
  }

  it('looks into a page that cannot be reached at once, and opens it again when nothing is wrong', async () => {
    let answer!: (r: unknown) => void
    repair.mockReturnValue(new Promise((resolve) => { answer = resolve }))
    await openPage()
    act(() => stateListener?.(failed))
    expect(screen.getByText(/Checking why/)).toBeTruthy()
    expect(screen.queryByText(/could not be reached/)).toBeNull()
    expect(repair).toHaveBeenCalledWith(false)
    await act(async () => answer({ cause: null, tried: ['unreachable'], local: true, reopen: true }))
    expect(reload).toHaveBeenCalledTimes(1)
  })

  it('does not reopen a page that came back by itself meanwhile', async () => {
    let answer!: (r: unknown) => void
    repair.mockReturnValue(new Promise((resolve) => { answer = resolve }))
    await openPage()
    act(() => stateListener?.(failed))
    act(() => stateListener?.({ state: 'ready' }))
    await act(async () => answer({ cause: null, tried: [], local: true, reopen: true }))
    expect(reload).not.toHaveBeenCalled()
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('what it cannot fix: the cause, what was tried, where to go, and the assistant with all of it', async () => {
    repair.mockResolvedValue({ cause: 'local_embedding', tried: ['local_embedding'], local: true, reopen: false })
    const open = await openPage()
    act(() => stateListener?.(failed))
    expect(await screen.findByText(/local model service \(iDoris\)/)).toBeTruthy()
    expect(screen.getByText('Tried: started the local knowledge base.')).toBeTruthy()
    expect(reload).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Open Local models' }))
    expect(open).toHaveBeenCalledWith('localModels', 'other')
    fireEvent.click(screen.getByRole('button', { name: 'Ask the assistant' }))
    expect(open).toHaveBeenLastCalledWith('assistant', 'other')
    const text = takeHandoff()
    expect(text).toMatch(/iDoris/)
    expect(text).toMatch(/started the local knowledge base/)
  })

  it('Check again is the user asking', async () => {
    repair.mockResolvedValue({ cause: 'page_missing', tried: [], local: true, reopen: false })
    await openPage()
    act(() => stateListener?.(failed))
    fireEvent.click(await screen.findByRole('button', { name: 'Check again' }))
    await waitFor(() => expect(repair).toHaveBeenLastCalledWith(true))
  })

  it.each(['session_rejected', 'revocation_mismatch', 'crash_loop', 'bridge_closed', 'empty_scope'] as const)('%s stays the user’s to reopen', async (code) => {
    await openPage()
    act(() => stateListener?.({ state: 'closed', code }))
    expect(await screen.findByRole('button', { name: 'Reload' })).toBeTruthy()
    expect(repair).not.toHaveBeenCalled()
  })

  it('Off is not a fault: the plain message stays', async () => {
    repair.mockResolvedValue({ cause: 'off', tried: [], local: false, reopen: false })
    show.mockResolvedValue({ ok: false, code: 'knowledge_off' })
    await openPage()
    expect(await screen.findByText(/not connected yet/)).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Ask the assistant' })).toBeNull()
  })
})

describe('KnowledgePage', () => {
  it('asks main to show the view over its area, with the shell theme, and hides it on unmount', async () => {
    const { unmount } = render(<div className="app light"><KnowledgePage /></div>)
    await waitFor(() => expect(show).toHaveBeenCalledTimes(1))
    const [rect, theme] = show.mock.calls[0]
    expect(Object.keys(rect).sort()).toEqual(['height', 'width', 'x', 'y'])
    expect(theme).toBe('light')
    act(() => { resizeCallback?.([], {} as ResizeObserver) })
    expect(bounds).toHaveBeenCalled()
    unmount()
    expect(hide).toHaveBeenCalledTimes(1)
    expect(stateListener).toBeNull()
  })

  it('sends only bounds and theme: no address, partition or token', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    expect(show.mock.calls[0]).toHaveLength(2)
    expect(show.mock.calls[0][1]).toBe('dark')
  })

  it('reports the shell theme again whenever it changes while the page is open, and not after unmount (M2 B1)', async () => {
    const { container, unmount } = render(<div className="app light"><KnowledgePage /></div>)
    await waitFor(() => expect(show).toHaveBeenCalledTimes(1))
    act(() => stateListener?.({ state: 'ready' }))
    const shell = container.firstElementChild as HTMLElement
    await act(async () => { shell.className = 'app' })
    await waitFor(() => expect(show).toHaveBeenCalledTimes(2))
    expect(show.mock.calls[1][1]).toBe('dark')
    expect(Object.keys(show.mock.calls[1][0]).sort()).toEqual(['height', 'width', 'x', 'y'])
    await act(async () => { shell.className = 'app light' })
    await waitFor(() => expect(show).toHaveBeenCalledTimes(3))
    expect(show.mock.calls[2][1]).toBe('light')
    // A class change that leaves the theme as it was reports nothing.
    await act(async () => { shell.className = 'app light focused' })
    await act(async () => { await new Promise((r) => setTimeout(r, 0)) })
    expect(show).toHaveBeenCalledTimes(3)
    unmount()
    shell.className = 'app'
    await act(async () => { await new Promise((r) => setTimeout(r, 0)) })
    expect(show).toHaveBeenCalledTimes(3)
  })

  it.each([
    [{ state: 'loading' }],
    [{ state: 'degraded', code: 'crashed' }],
    [{ state: 'degraded', code: 'load_failed' }],
  ] as const)('holds a theme change while the view is %j, so show() neither rebuilds nor reloads it, and reports it once ready (M2 B1, Codex r1 C1)', async (notReady) => {
    const { container } = render(<div className="app light"><KnowledgePage /></div>)
    await waitFor(() => expect(show).toHaveBeenCalledTimes(1))
    act(() => stateListener?.(notReady as KnowledgeViewState))
    const shell = container.firstElementChild as HTMLElement
    await act(async () => { shell.className = 'app' })
    await act(async () => { await new Promise((r) => setTimeout(r, 0)) })
    expect(show).toHaveBeenCalledTimes(1)
    act(() => stateListener?.({ state: 'ready' }))
    await waitFor(() => expect(show).toHaveBeenCalledTimes(2))
    expect(show.mock.calls[1][1]).toBe('dark')
    // Ready again with nothing new: no further report.
    act(() => stateListener?.({ state: 'ready' }))
    await act(async () => { await new Promise((r) => setTimeout(r, 0)) })
    expect(show).toHaveBeenCalledTimes(2)
  })

  it('counts the theme Reload sends as sent: a change back during that load still goes out once ready (M2 B1, Codex r2 C1)', async () => {
    const { container } = render(<div className="app light"><KnowledgePage /></div>)
    await waitFor(() => expect(show).toHaveBeenCalledTimes(1))
    act(() => stateListener?.({ state: 'degraded', code: 'load_failed' }))
    const shell = container.firstElementChild as HTMLElement
    await act(async () => { shell.className = 'app' })
    fireEvent.click(screen.getByRole('button', { name: 'Reload' }))
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1))
    expect(reload.mock.calls[0][1]).toBe('dark')
    act(() => stateListener?.({ state: 'loading' }))
    await act(async () => { shell.className = 'app light' })
    act(() => stateListener?.({ state: 'ready' }))
    await waitFor(() => expect(show).toHaveBeenCalledTimes(2))
    expect(show.mock.calls[1][1]).toBe('light')
  })

  it('not connected: says so in plain words and shows connection settings, not Reload', async () => {
    show.mockResolvedValue({ ok: false, code: 'knowledge_off' })
    const open = vi.fn()
    const status = vi.fn().mockResolvedValue({ enabled: false, endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a'], hasKey: true, active: false })
    const configure = vi.fn().mockResolvedValue({ ok: true })
    const current = window.agent24
    Object.defineProperty(window, 'agent24', { configurable: true, value: { ...current, knowledge: { status, configure, setEnabled: vi.fn().mockResolvedValue({ ok: true }) } } })
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><KnowledgePage /></CapabilitiesContext.Provider>)
    expect(await screen.findByText(/Knowledge is not connected yet/)).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Reload' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Open Settings' })).toBeNull()
    expect(open).not.toHaveBeenCalled()
    const address = await screen.findByLabelText('WeKnora API address')
    expect(address).toHaveValue('https://kb.example/api/v1')
    fireEvent.change(screen.getByLabelText('Knowledge base IDs'), { target: { value: 'kb-a\nkb-b' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(configure).toHaveBeenCalledWith({ endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a', 'kb-b'] }))
    expect(await screen.findByText('Saved.')).toBeTruthy()
    // The native view stays visible to main (no hide) but is parked off-window, so a saved binding can reopen.
    expect(hide).not.toHaveBeenCalled()
    expect(bounds.mock.calls.at(-1)?.[0].x).toBeGreaterThanOrEqual(20_000)
  })

  it('a ready page opens connection settings over a parked view, then restores the view', async () => {
    const status = vi.fn().mockResolvedValue({ enabled: false, endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a'], hasKey: true, active: false })
    const current = window.agent24
    Object.defineProperty(window, 'agent24', { configurable: true, value: { ...current, knowledge: { status, configure: vi.fn(), setEnabled: vi.fn() } } })
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'ready' }))
    expect(screen.queryByLabelText('WeKnora API address')).toBeNull()
    const shownAt = bounds.mock.calls.at(-1)?.[0].x ?? show.mock.calls.at(-1)?.[0].x ?? 0
    fireEvent.click(screen.getByRole('button', { name: 'Connection settings' }))
    expect(await screen.findByLabelText('WeKnora API address')).toBeTruthy()
    expect(screen.getByRole('region', { name: 'Connection settings' })).toBeTruthy()
    await waitFor(() => expect(bounds.mock.calls.at(-1)?.[0].x).toBe(shownAt + 20_000))
    expect(hide).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Back' }))
    expect(screen.queryByLabelText('WeKnora API address')).toBeNull()
    await waitFor(() => expect(bounds.mock.calls.at(-1)?.[0].x).toBe(shownAt))
  })

  it.each(['not_found', 'unreachable'] as const)('%s points at the connection settings on this page', async (cause) => {
    const repair = vi.fn().mockResolvedValue({ cause, tried: [], local: false, reopen: false })
    const current = window.agent24
    Object.defineProperty(window, 'agent24', { configurable: true, value: { ...current, knowledge: { repair, status: vi.fn().mockResolvedValue(null) } } })
    const open = vi.fn()
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><KnowledgePage /></CapabilitiesContext.Provider>)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'closed', code: 'probe_failed' }))
    const jump = await screen.findByRole('button', { name: 'Connection settings' })
    expect(screen.getByRole('region', { name: 'Connection settings' })).toBeTruthy()
    expect(screen.getByText(/connection settings on this page/)).toBeTruthy()
    fireEvent.click(jump)
    expect(open).not.toHaveBeenCalled()
    expect(document.activeElement).toBe(document.getElementById('knowledge-connection-settings'))
  })

  it('past the third bridge closing, connection settings stay usable and Reload does not', async () => {
    const setEnabled = vi.fn().mockResolvedValue({ ok: true })
    const status = vi.fn().mockResolvedValue({ enabled: true, endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a'], hasKey: true, active: true, source: 'remote' })
    const current = window.agent24
    Object.defineProperty(window, 'agent24', { configurable: true, value: { ...current, knowledge: { status, setEnabled, configure: vi.fn().mockResolvedValue({ ok: true }) } } })
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'closed', code: 'bridge_closed', final: true }))
    expect(await screen.findByText(/connection settings on this page/)).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Reload' })).toBeNull()
    await waitFor(() => expect(screen.getByLabelText('Let the assistant use Knowledge')).toBeEnabled())
    const toggle = screen.getByLabelText('Let the assistant use Knowledge')
    fireEvent.click(toggle)
    await waitFor(() => expect(setEnabled).toHaveBeenCalledWith(false))
    status.mockResolvedValue({ enabled: false, endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a'], hasKey: true, active: false, source: 'remote' })
    expect(hide).not.toHaveBeenCalled()
    expect(bounds.mock.calls.at(-1)?.[0].x).toBeGreaterThanOrEqual(20_000)
  })

  it('opens the connection settings when asked to, and parks the embedded view', async () => {
    const status = vi.fn().mockResolvedValue({ enabled: false, endpoint: 'https://kb.example/api/v1', knowledgeBaseIds: ['kb-a'], hasKey: true, active: false })
    const current = window.agent24
    Object.defineProperty(window, 'agent24', { configurable: true, value: { ...current, knowledge: { status, configure: vi.fn(), setEnabled: vi.fn() } } })
    render(<KnowledgePage connectionSettingsRequest={1} />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'ready' }))
    expect(await screen.findByLabelText('WeKnora API address')).toBeTruthy()
    expect(show.mock.calls[0][0].x).toBeGreaterThanOrEqual(20_000)
    expect(document.getElementById('knowledge-connection-settings')).toHaveFocus()
  })

  it('no Settings button once the page is up or merely reloadable', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'degraded', code: 'load_failed' }))
    expect(screen.getByRole('button', { name: 'Reload' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Open Settings' })).toBeNull()
  })

  it('offers reload after a crash loop, and reload asks main for a new instance', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => stateListener?.({ state: 'closed', code: 'crash_loop' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Reload' }))
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(screen.queryByText(/keeps crashing/)).toBeNull())
  })

  it('shows nothing over the page once it is ready', async () => {
    render(<KnowledgePage />)
    act(() => stateListener?.({ state: 'loading' }))
    expect(screen.getByText(/Opening the knowledge page/)).toBeTruthy()
    act(() => stateListener?.({ state: 'ready' }))
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('renders a citation as text, not HTML', async () => {
    const { container } = render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => citationListener?.({
      title: 'From the page',
      text: 'line\n<b>bold</b>',
      ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' },
    }))
    expect(screen.getByRole('complementary', { name: 'Citation' })).toBeTruthy()
    expect(screen.getByText('From the page')).toBeTruthy()
    const text = container.querySelector('.knowledge-citation-text')
    expect(text?.textContent).toBe('line\n<b>bold</b>')
    expect(container.querySelector('.knowledge-citation b')).toBeNull()
    expect(container.querySelector('.knowledge-page .knowledge-host')).toBeTruthy()
  })

  it('dismiss clears the strip', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    fireEvent.click(screen.getByRole('button', { name: 'Close' }))
    expect(screen.queryByText('body')).toBeNull()
    expect(document.querySelector('.knowledge-citation')).toBeNull()
  })

  it('a null citation clears the strip', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.getByText('body')).toBeTruthy()
    act(() => citationListener?.(null))
    expect(screen.queryByText('body')).toBeNull()
  })

  it('an untitled citation shows the fallback', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => citationListener?.({ title: null, text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.getByText('Untitled')).toBeTruthy()
    expect(screen.getByRole('complementary', { name: 'Citation' })).toBeTruthy()
  })

  const ASK = { id: 'a'.repeat(22), count: 2, titles: ['Alpha', null] as Array<string | null> }

  it('the confirmation panel shows the count and the titles', async () => {
    const { container } = render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => confirmListener?.(ASK))
    expect(screen.getByRole('dialog')).toBeTruthy()
    expect(screen.getByText('2 selected')).toBeTruthy()
    expect(screen.getByText('Alpha')).toBeTruthy()
    expect(screen.getByText('Untitled')).toBeTruthy()
    expect(container.querySelector('.knowledge-page > .knowledge-confirm')).toBeTruthy()
    expect(container.querySelector('.knowledge-host .knowledge-confirm')).toBeNull()
  })

  it('M4 A7: a dialog that comes up tells main which conversation is open; a null one does not', async () => {
    activeId = 'chat_open1'
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => confirmListener?.(ASK))
    expect(shownAsk).toHaveBeenCalledTimes(1)
    expect(shownAsk).toHaveBeenCalledWith(ASK.id, 'chat_open1')
    act(() => confirmListener?.(null))
    expect(shownAsk).toHaveBeenCalledTimes(1)
    activeId = null
    act(() => confirmListener?.(ASK))
    expect(shownAsk).toHaveBeenLastCalledWith(ASK.id, null)
  })

  it('accept answers true and opens the main chat, in that order', async () => {
    const open = vi.fn()
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><KnowledgePage /></CapabilitiesContext.Provider>)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => confirmListener?.(ASK))
    fireEvent.click(screen.getByRole('button', { name: 'Add to conversation' }))
    expect(answer).toHaveBeenCalledWith(ASK.id, true)
    expect(open).toHaveBeenCalledWith('assistant', 'other')
    expect(answer.mock.invocationCallOrder[0]).toBeLessThan(open.mock.invocationCallOrder[0])
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('decline answers false and leaves the chat where it is', async () => {
    const open = vi.fn()
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><KnowledgePage /></CapabilitiesContext.Provider>)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => confirmListener?.(ASK))
    fireEvent.click(screen.getByRole('button', { name: 'Not now' }))
    expect(answer).toHaveBeenCalledWith(ASK.id, false)
    expect(open).not.toHaveBeenCalled()
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('a null confirm closes the panel', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => confirmListener?.(ASK))
    expect(screen.getByRole('dialog')).toBeTruthy()
    act(() => confirmListener?.(null))
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('hides the citation strip while the confirmation panel is showing', async () => {
    render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.getByRole('complementary', { name: 'Citation' })).toBeTruthy()
    act(() => confirmListener?.(ASK))
    expect(screen.getByRole('dialog')).toBeTruthy()
    expect(screen.queryByRole('complementary', { name: 'Citation' })).toBeNull()
    expect(screen.queryByText('body')).toBeNull()
    act(() => confirmListener?.(null))
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(screen.getByRole('complementary', { name: 'Citation' })).toBeTruthy()
  })
})

const ONE: KnowledgeEntryDraftSummary = {
  id: 'd1', kind: 'note', title: 'Draft one', updated_at: '2026-01-01T00:00:00.000Z', target: 'same', findings: [],
}

/** Elements with this text that are not inside a hidden panel. */
const visible = (text: RegExp): HTMLElement[] => screen.queryAllByText(text).filter((el) => !el.closest('[hidden]'))

describe('knowledge entry drafts on the page', () => {
  afterEach(() => {
    act(() => {
      requestEntry(null)
      closeDrafts()
    })
  })

  function withEntry(knowledgeEntry: object): void {
    const current = window.agent24
    Object.defineProperty(window, 'agent24', {
      configurable: true,
      value: { ...current, knowledgeEntry },
    })
  }

  it('shows the drafts bar when nothing else is open, and nothing when the bridge has no knowledgeEntry', async () => {
    const first = render(<KnowledgePage />)
    await waitFor(() => expect(show).toHaveBeenCalled())
    expect(visible(/Knowledge entry drafts/)).toEqual([])
    expect(screen.queryByRole('button', { name: 'View' })).toBeNull()
    first.unmount()

    withEntry({ listDrafts: vi.fn(async () => [ONE, { ...ONE, id: 'd2', title: 'Draft two' }]) })
    render(<KnowledgePage />)
    expect(await screen.findByText('Knowledge entry drafts: 2')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'View' })).toBeTruthy()
  })

  it('hides the drafts panel and the bar while an entry, a confirmation, or a citation is open', async () => {
    withEntry({
      listDrafts: vi.fn(async () => [ONE]),
      admit: vi.fn(() => new Promise(() => {})),
    })
    openDraftList()
    render(<KnowledgePage />)
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry drafts' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'View' })).toBeNull()

    act(() => requestEntry('chat_abc'))
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry' })).toBeTruthy()
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
    expect(visible(/Knowledge entry drafts/)).toEqual([])

    act(() => requestEntry(null))
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry drafts' })).toBeTruthy()
    act(() => closeDrafts())
    expect(await screen.findByText('Knowledge entry drafts: 1')).toBeTruthy()

    const ask = { id: 'a'.repeat(22), count: 2, titles: ['Alpha', null] as Array<string | null> }
    act(() => confirmListener?.(ask))
    expect(screen.getByText('2 selected')).toBeTruthy()
    expect(visible(/Knowledge entry drafts/)).toEqual([])
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
    act(() => confirmListener?.(null))
    expect(await screen.findByText('Knowledge entry drafts: 1')).toBeTruthy()

    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.getByRole('complementary', { name: 'Citation' })).toBeTruthy()
    expect(visible(/Knowledge entry drafts/)).toEqual([])
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
  })

  it('hides an open drafts panel while a confirmation or a citation is open, and shows it again after', async () => {
    withEntry({ listDrafts: vi.fn(async () => [ONE]) })
    openDraftList()
    render(<KnowledgePage />)
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry drafts' })).toBeTruthy()
    act(() => confirmListener?.({ id: 'b'.repeat(22), count: 1, titles: ['Alpha'] }))
    expect(screen.getByText('1 selected')).toBeTruthy()
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
    act(() => confirmListener?.(null))
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry drafts' })).toBeTruthy()
    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
  })

  it('keeps unsaved edits in a draft while a citation covers it (Codex C2)', async () => {
    const draft = { ...ONE, body: 'original', message_from: 0, message_to: 1, conversation_id: 'chat_abc', created_at: ONE.updated_at, content_sha256: 'a'.repeat(64), format: null, submission: { pending: false, stuck: false, candidate: null }, knowledge_base_ids: [] }
    withEntry({ listDrafts: vi.fn(async () => [ONE]), getDraft: vi.fn(async () => draft) })
    act(() => openDraft(ONE.id))
    render(<KnowledgePage />)
    const body = await screen.findByLabelText('Body')
    fireEvent.change(body, { target: { value: 'my unsaved edit' } })
    act(() => citationListener?.({ title: 'T', text: 'body', ref: { knowledge_base_id: 'kb', knowledge_id: 'k', chunk_id: 'c' } }))
    expect(screen.queryByRole('dialog', { name: 'Knowledge entry drafts' })).toBeNull()
    act(() => citationListener?.(null))
    expect(await screen.findByRole('dialog', { name: 'Knowledge entry drafts' })).toBeTruthy()
    expect(screen.getByLabelText('Body')).toHaveValue('my unsaved edit')
  })
})

