// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import IdorisReadiness from './IdorisReadiness'

const base = { state: 'running', version: '0.6.0', data_port: 8740, admin_port: 8741, roles: ['daily'], last_error: null, migration_pending: false, last_migration_error: null, current_operation: null, verification: null, budget_suggestion: null, budget_unavailable_reason: null }
let status: Record<string, unknown>
let setupCode: string
let candidateModels: string[]
const openExternal = vi.fn(async () => undefined)
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  if (request.path.includes('/operations/')) return { ok: true, status: 200, data: { operation_id: 'op-9', action: 'connect', phase: 'done', result: 'failed', error_code: 'setup_failed', cancellable: false, setup_code: setupCode } }
  if (request.path.endsWith('/omlx/candidates')) return { ok: true, status: 200, data: { candidates: [{ endpoint: '', identity: 'omlx', authentication: 'ready', models: candidateModels }] } }
  return { ok: true, status: 200, data: status }
})

beforeEach(() => { status = base; setupCode = 'engine_not_installed'; candidateModels = []; setLocale('zh'); proxy.mockClear(); openExternal.mockClear(); window.agent24 = { backendProxy: proxy, openExternal } as never })
afterEach(() => { cleanup(); vi.useRealTimers() })

describe('IdorisReadiness', () => {
  it('renders nothing while the service runs', async () => {
    const { container } = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/idoris/status' }))
    await Promise.resolve()
    expect(container).toBeEmptyDOMElement()
  })

  it('says why it is not ready and that it retries', async () => {
    status = { ...base, state: 'failed', last_error: 'verify_failed' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务还没准备好：本地模型没有通过对话检查。 会自动重试。')
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('does not promise a retry for a contract mismatch', async () => {
    status = { ...base, state: 'failed', last_error: 'contract_mismatch' }
    render(<IdorisReadiness />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent('本地模型服务还没准备好：iDoris 身份或版本契约不匹配')
    expect(notice).not.toHaveTextContent('会自动重试')
  })

  it('says it is getting ready while starting or while an operation runs', async () => {
    status = { ...base, state: 'starting' }
    const first = render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在准备，稍等片刻。')
    first.unmount()
    status = { ...base, state: 'failed', last_error: 'verify_failed', current_operation: 'op-1' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在准备，稍等片刻。')
  })

  it('falls back to the plain line for other states', async () => {
    status = { ...base, state: 'not_installed', last_error: 'not_installed' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent(/^本地模型服务还没准备好。$/)
  })

  it('asks to install oMLX with a download button once setup reported no engine', async () => {
    vi.useFakeTimers()
    status = { ...base, state: 'starting', roles: [], current_operation: 'op-9' }
    render(<IdorisReadiness onOpenSettings={() => undefined} />)
    await vi.advanceTimersByTimeAsync(0)
    status = { ...base, state: 'failed', roles: [], last_error: 'setup_failed' }
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    const notice = screen.getByRole('status')
    expect(notice).toHaveTextContent('还没有安装 oMLX。请先安装，装好后会自动继续。')
    expect(notice).not.toHaveTextContent('本地模型服务还没准备好')
    expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/idoris/operations/op-9' })
    expect(screen.getByRole('button', { name: '打开模型设置' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '打开 oMLX 下载页' }))
    expect(openExternal).toHaveBeenCalledWith('https://github.com/jundot/omlx/releases')
  })

  it('says where to put a model once setup reported the model missing', async () => {
    vi.useFakeTimers()
    setupCode = 'model_not_installed'
    status = { ...base, state: 'starting', roles: [], current_operation: 'op-9' }
    render(<IdorisReadiness />)
    await vi.advanceTimersByTimeAsync(0)
    status = { ...base, state: 'failed', roles: [], last_error: 'setup_failed' }
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(screen.getByRole('status')).toHaveTextContent('没有找到可用的本地模型。请把模型放到 ~/.omlx/models/<模型名> 这一层目录下。')
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('says where to put a model when no local chat model exists', async () => {
    status = { ...base, state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    candidateModels = ['bge-m3']
    render(<IdorisReadiness />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('没有找到可用的本地模型。请把模型放到 ~/.omlx/models/<模型名> 这一层目录下。'))
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('keeps the existing reason when a local chat model exists', async () => {
    status = { ...base, state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    candidateModels = ['Qwen3-8B-4bit']
    render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/idoris/omlx/candidates' }))
    await Promise.resolve()
    expect(screen.getByRole('status')).toHaveTextContent('本地模型服务还没准备好：没有找到本机的模型引擎。 会自动重试。')
  })

  it('offers the settings button only when given a handler', async () => {
    status = { ...base, state: 'stopped' }
    const onOpenSettings = vi.fn()
    render(<IdorisReadiness onOpenSettings={onOpenSettings} />)
    fireEvent.click(await screen.findByRole('button', { name: '打开模型设置' }))
    expect(onOpenSettings).toHaveBeenCalledTimes(1)
  })

  it('renders nothing when the status cannot be read', async () => {
    proxy.mockRejectedValueOnce(new Error('daemon down'))
    const { container } = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalled())
    await Promise.resolve()
    expect(container).toBeEmptyDOMElement()
    cleanup()
    proxy.mockResolvedValueOnce({ ok: false, status: 503, data: { error: { code: 'backend_not_ready' } } } as never)
    const second = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(2))
    await Promise.resolve()
    expect(second.container).toBeEmptyDOMElement()
  })

  it('polls every 5 s until ready, then every 30 s, and stops on unmount', async () => {
    vi.useFakeTimers()
    status = { ...base, state: 'starting' }
    const view = render(<IdorisReadiness />)
    await vi.advanceTimersByTimeAsync(0)
    expect(proxy).toHaveBeenCalledTimes(1)
    status = base
    await vi.advanceTimersByTimeAsync(5_000)
    expect(proxy).toHaveBeenCalledTimes(2)
    expect(view.container).toBeEmptyDOMElement()
    await vi.advanceTimersByTimeAsync(5_000)
    expect(proxy).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(25_000)
    expect(proxy).toHaveBeenCalledTimes(3)
    view.unmount()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(proxy).toHaveBeenCalledTimes(3)
  })
})
