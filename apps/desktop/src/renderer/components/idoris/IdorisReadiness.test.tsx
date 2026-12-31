// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { idorisMessages } from './IdorisPanel.i18n'
import IdorisReadiness from './IdorisReadiness'

let rows: unknown[]
let listFails: boolean
let requests: BackendProxyRequest[]
const openExternal = vi.fn()
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  requests.push(request)
  if (request.method === 'GET' && request.path === '/api/v1/components') {
    return listFails ? { ok: false, status: 503, data: null } : { ok: true, status: 200, data: { components: rows } }
  }
  if (request.method === 'POST') return { ok: true, status: 200, data: { id: 'gw-1', version: '0.4.0', state: 'starting' } }
  return { ok: false, status: 404, data: null }
})

function row(state: string, reason?: string) {
  return {
    id: 'gw-1',
    version: '0.4.0',
    state,
    ...(reason === undefined ? {} : { reason }),
    provides: [{ id: 'model-gateway' }],
  }
}

beforeEach(() => {
  rows = [row('ready')]
  listFails = false
  requests = []
  setLocale('zh')
  proxy.mockClear()
  openExternal.mockClear()
  window.agent24 = { backendProxy: proxy, openExternal } as never
})
afterEach(() => { cleanup(); vi.useRealTimers() })

describe('IdorisReadiness (SW-5: reads the model-gateway component row)', () => {
  it('renders nothing while the provider is ready', async () => {
    const { container } = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/components' }))
    await act(async () => {})
    expect(container).toBeEmptyDOMElement()
  })

  it('says it is starting while the row is starting', async () => {
    rows = [row('starting')]
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在启动，稍等片刻。')
  })

  it('says it is getting ready while the row is installing', async () => {
    rows = [row('installing')]
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在准备，稍等片刻。')
  })

  it('prompts the missing oMLX when degraded with reason engine_not_installed', async () => {
    rows = [row('degraded', 'engine_not_installed')]
    render(<IdorisReadiness onOpenSettings={() => undefined} />)
    expect(await screen.findByRole('status')).toHaveTextContent('iDoris 没有找到本地模型引擎。')
    fireEvent.click(screen.getByRole('button', { name: '打开 oMLX 下载页' }))
    expect(openExternal).toHaveBeenCalledWith('https://github.com/jundot/omlx/releases')
    expect(screen.getByRole('button', { name: '打开模型设置' })).toBeInTheDocument()
  })

  it('reads any other degraded reason as preparing', async () => {
    rows = [row('degraded', 'relays')]
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在准备，稍等片刻。')
  })

  it('offers install when absent and posts to the generic route', async () => {
    rows = [row('absent')]
    render(<IdorisReadiness />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent('未安装')
    fireEvent.click(screen.getByRole('button', { name: '下载并安装' }))
    await waitFor(() => expect(requests.some((request) => request.method === 'POST' && request.path === '/api/v1/components/gw-1/install')).toBe(true))
  })

  it('offers start when stopped, with the settings button when given a handler', async () => {
    rows = [row('stopped')]
    const onOpenSettings = vi.fn()
    render(<IdorisReadiness onOpenSettings={onOpenSettings} />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent('已停止')
    fireEvent.click(screen.getByRole('button', { name: '启动' }))
    await waitFor(() => expect(requests.some((request) => request.method === 'POST' && request.path === '/api/v1/components/gw-1/start')).toBe(true))
    fireEvent.click(screen.getByRole('button', { name: '打开模型设置' }))
    expect(onOpenSettings).toHaveBeenCalledTimes(1)
  })

  it('shows the failed state with its reason and offers start', async () => {
    rows = [row('failed', 'start_failed')]
    render(<IdorisReadiness />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent('故障')
    expect(notice).toHaveTextContent('start_failed')
    expect(screen.getByRole('button', { name: '启动' })).toBeInTheDocument()
  })

  it('reports the row through onState, and null when the list cannot be read', async () => {
    const onState = vi.fn()
    rows = [row('starting')]
    const first = render(<IdorisReadiness onState={onState} />)
    await waitFor(() => expect(onState).toHaveBeenCalledWith(expect.objectContaining({ id: 'gw-1', state: 'starting' })))
    first.unmount()
    listFails = true
    const onState2 = vi.fn()
    const second = render(<IdorisReadiness onState={onState2} />)
    await waitFor(() => expect(onState2).toHaveBeenCalledWith(null))
    expect(second.container).toBeEmptyDOMElement()
  })

  it('renders nothing when the list cannot be read', async () => {
    listFails = true
    const { container } = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalled())
    await act(async () => {})
    expect(container).toBeEmptyDOMElement()
  })

  it('keeps all translations free of engine paths', () => {
    expect(JSON.stringify(idorisMessages)).not.toMatch(/[.]omlx/i)
  })

  it('polls every 5 s until ready, then every 30 s, and stops on unmount', async () => {
    vi.useFakeTimers()
    rows = [row('starting')]
    const view = render(<IdorisReadiness />)
    await act(() => vi.advanceTimersByTimeAsync(0))
    expect(proxy).toHaveBeenCalledTimes(1)
    await act(() => vi.advanceTimersByTimeAsync(5_000))
    expect(proxy).toHaveBeenCalledTimes(2)
    rows = [row('ready')]
    await act(() => vi.advanceTimersByTimeAsync(5_000))
    expect(proxy).toHaveBeenCalledTimes(3)
    expect(view.container).toBeEmptyDOMElement()
    await act(() => vi.advanceTimersByTimeAsync(5_000))
    expect(proxy).toHaveBeenCalledTimes(3)
    await act(() => vi.advanceTimersByTimeAsync(25_000))
    expect(proxy).toHaveBeenCalledTimes(4)
    view.unmount()
    await act(() => vi.advanceTimersByTimeAsync(60_000))
    expect(proxy).toHaveBeenCalledTimes(4)
  })
})
