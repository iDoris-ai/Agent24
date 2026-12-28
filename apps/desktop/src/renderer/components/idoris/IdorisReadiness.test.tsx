// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { idorisErrors, idorisMessages } from './IdorisPanel.i18n'
import IdorisReadiness from './IdorisReadiness'

const base = { state: 'running', version: '0.6.0', data_port: 8740, admin_port: 8741, roles: ['daily'], last_error: null, migration_pending: false, last_migration_error: null, current_operation: null, verification: null, budget_suggestion: null, budget_unavailable_reason: null }
let status: Record<string, unknown>
let engines: unknown[]
let models: unknown
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  if (request.path.endsWith('/engines')) return { ok: true, status: 200, data: { engines } }
  if (request.path.endsWith('/models/local')) return { ok: true, status: 200, data: { models } }
  if (request.path.endsWith('/start')) {
    status = { ...base, state: 'starting' }
    return { ok: true, status: 202, data: { operation_id: 'op', action: 'start', phase: 'queued', result: null, error_code: null, cancellable: true } }
  }
  return { ok: true, status: 200, data: status }
})

beforeEach(() => { status = base; engines = []; models = null; setLocale('zh'); proxy.mockClear(); window.agent24 = { backendProxy: proxy } as never })
afterEach(() => { cleanup(); vi.useRealTimers() })

describe('IdorisReadiness', () => {
  it('renders nothing while the service runs', async () => {
    const { container } = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/idoris/status' }))
    await Promise.resolve()
    expect(container).toBeEmptyDOMElement()
  })

  it('shows the automatic retry time while the watchdog backs off', async () => {
    const at = '2026-12-28T12:00:00Z'
    status = { ...base, state: 'degraded', next_retry_at: at }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent(`本地模型服务将在 ${new Date(at).toLocaleTimeString('zh')} 自动重试。`)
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
    expect(await screen.findByRole('status')).toHaveTextContent('本地模型服务正在启动，稍等片刻。')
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

  it('keeps all translations free of engine paths', () => {
    expect(JSON.stringify([idorisMessages, idorisErrors])).not.toMatch(/[.]omlx/i)
  })

  it('prioritizes start_failed over a stale setup rejection and retries through start', async () => {
    status = { ...base, state: 'failed', last_error: 'start_failed', last_setup_code: 'model_not_installed' }
    render(<IdorisReadiness />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent('本地模型服务没有启动成功')
    expect(notice).not.toHaveTextContent('没有找到可用的本地模型')
    expect(proxy).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByText('iDoris 错误详情'))
    expect(notice.querySelector('details')).toHaveAttribute('open')
    expect(notice).toHaveTextContent('failed / start_failed')
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(proxy).toHaveBeenCalledWith(expect.objectContaining({ method: 'POST', path: '/api/v1/idoris/start' }))
    await waitFor(() => expect(notice).toHaveTextContent('本地模型服务正在启动'))
  })

  it.each([
    ['en', 'The local model service could not start.', 'Retry'],
    ['th', 'บริการโมเดลในเครื่องเริ่มทำงานไม่ได้', 'ลองอีกครั้ง'],
  ] as const)('shows a startup failure without a setup code in %s', async (locale, message, retry) => {
    setLocale(locale)
    status = { ...base, state: 'failed', last_error: 'start_failed' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent(message)
    expect(screen.getByRole('button', { name: retry })).toBeInTheDocument()
  })

  it('reports a missing engine only when iDoris says so', async () => {
    status = { ...base, state: 'failed', roles: [], last_error: 'setup_failed', last_setup_code: 'engine_not_installed' }
    const openExternal = vi.fn()
    window.agent24 = { backendProxy: proxy, openExternal } as never
    render(<IdorisReadiness onOpenSettings={() => undefined} />)
    expect(await screen.findByRole('status')).toHaveTextContent('iDoris 没有找到本地模型引擎')
    expect(screen.getByRole('button', { name: '打开模型设置' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '打开 oMLX 下载页' }))
    expect(openExternal).toHaveBeenCalledWith('https://github.com/jundot/omlx/releases')
  })

  it('uses the engine reason when the gateway is degraded', async () => {
    status = { ...base, state: 'degraded' }
    engines = [{ id: 'local', engine_kind: 'local', state: 'absent', reason: 'engine_not_found', managed: true, owned: true }]
    render(<IdorisReadiness />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('iDoris 没有找到本地模型引擎'))
    expect(screen.getByRole('status')).toHaveTextContent('engine_not_found')
    expect(screen.getByRole('button', { name: '打开 oMLX 下载页' })).toBeInTheDocument()
  })

  it.each([
    ['zh', '校验本地模型引擎的签名', '自动重试'],
    ['en', "local model engine's signature", 'retries automatically'],
    ['th', 'ตรวจสอบลายเซ็น', 'ลองใหม่โดยอัตโนมัติ'],
  ] as const)('explains automatic signature checks in %s without offering a download', async (locale, check, retry) => {
    setLocale(locale)
    status = { ...base, state: 'degraded' }
    engines = [{ id: 'local', engine_kind: 'local', state: 'absent', reason: 'engine_verify_timeout', managed: true, owned: true }]
    render(<IdorisReadiness />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent(check))
    expect(screen.getByRole('status')).toHaveTextContent(retry)
    expect(screen.queryByRole('button')).toBeNull()
  })

  it.each([
    ['failed', 'startup_timeout', '在后台自动重试'],
    ['absent', 'future_reason', '本地模型服务还没准备好。'],
  ])('handles %s with %s without suggesting installation', async (state, reason, message) => {
    engines = [{ id: 'local', engine_kind: 'local', state, reason, managed: true, owned: true }]
    render(<IdorisReadiness />)
    const notice = await screen.findByRole('status')
    expect(notice).toHaveTextContent(message)
    expect(notice).toHaveTextContent(reason)
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('reports an engine failure while the gateway runs, unless another engine is ready', async () => {
    const engine = { id: 'local', engine_kind: 'local', state: 'failed', reason: 'engine_exited', managed: true, owned: true }
    engines = [engine]
    const view = render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('engine_exited')
    view.unmount()
    engines = [engine, { ...engine, id: 'second', state: 'ready', reason: undefined }]
    const ready = render(<IdorisReadiness />)
    await waitFor(() => expect(proxy).toHaveBeenCalledTimes(4))
    expect(ready.container).toBeEmptyDOMElement()
  })

  it('points to iDoris settings for a confirmed missing model', async () => {
    status = { ...base, state: 'failed', roles: [], last_error: 'setup_failed', last_setup_code: 'model_not_installed' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('请在 iDoris 的模型设置里下载或添加模型')
  })

  it('uses an empty iDoris inventory only during initial setup', async () => {
    status = { ...base, state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    models = []
    render(<IdorisReadiness />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('请在 iDoris 的模型设置里下载或添加模型'))
  })

  it('reports no chat model when iDoris labels an embedding model as chat', async () => {
    status = { ...base, state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    models = [{ omlx_id: 'Qwen3-Embedding', kind: 'chat' }]
    render(<IdorisReadiness />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('没有找到可用的本地聊天模型'))
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('does not diagnose missing models when inventory is unavailable', async () => {
    status = { ...base, state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    render(<IdorisReadiness />)
    expect(await screen.findByRole('status')).toHaveTextContent('无法读取 iDoris 的本地模型列表')
  })

  it('offers the settings button only when given a handler', async () => {
    status = { ...base, state: 'stopped' }
    const onOpenSettings = vi.fn()
    render(<IdorisReadiness onOpenSettings={onOpenSettings} />)
    fireEvent.click(await screen.findByRole('button', { name: '打开模型设置' }))
    expect(screen.getByRole('status')).toHaveTextContent('本地模型服务未运行')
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

  it('keeps polling across a two-minute cold start', async () => {
    vi.useFakeTimers()
    status = { ...base, state: 'starting' }
    const view = render(<IdorisReadiness />)
    await act(() => vi.advanceTimersByTimeAsync(120_000))
    expect(view.container).toHaveTextContent('本地模型服务正在启动')
    status = base
    await act(() => vi.advanceTimersByTimeAsync(5_000))
    expect(view.container).toBeEmptyDOMElement()
  })

  it('polls every 5 s until ready, then every 30 s, and stops on unmount', async () => {
    vi.useFakeTimers()
    status = { ...base, state: 'starting' }
    const view = render(<IdorisReadiness />)
    await vi.advanceTimersByTimeAsync(0)
    expect(proxy).toHaveBeenCalledTimes(1)
    status = base
    await vi.advanceTimersByTimeAsync(5_000)
    expect(proxy).toHaveBeenCalledTimes(3)
    expect(view.container).toBeEmptyDOMElement()
    await vi.advanceTimersByTimeAsync(5_000)
    expect(proxy).toHaveBeenCalledTimes(3)
    await vi.advanceTimersByTimeAsync(25_000)
    expect(proxy).toHaveBeenCalledTimes(5)
    view.unmount()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(proxy).toHaveBeenCalledTimes(5)
  })
})
