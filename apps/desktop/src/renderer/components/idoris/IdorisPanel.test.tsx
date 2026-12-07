// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import IdorisPanel from './IdorisPanel'

let requests: BackendProxyRequest[]
const status = { state: 'running', version: '0.4.0', data_port: 8740, admin_port: 8741, roles: ['daily'], last_error: null, migration_pending: false, last_migration_error: null, current_operation: null, verification: null, budget_suggestion: null, budget_unavailable_reason: null }
const engine = { id: 'omlx', engine_kind: 'omlx', state: 'ready', managed: true, owned: true }
let engineResponse: { ok: boolean; status: number; data: unknown }
let lastError: string | null
let statusPatch: Record<string, unknown>
let setupCode: string | undefined
let candidateModels: string[]
const openExternal = vi.fn(async () => undefined)
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  requests.push(request)
  if (request.path.endsWith('/engines')) return engineResponse
  if (request.path.endsWith('/status')) return { ok: true, status: 200, data: { ...status, last_error: lastError, ...statusPatch } }
  if (request.path.endsWith('/omlx/candidates')) return { ok: true, status: 200, data: { key_from_local_settings: false, candidates: [{ endpoint: '', identity: 'omlx', authentication: 'ready', models: candidateModels }] } }
  if (request.path.includes('/operations/')) return { ok: true, status: 200, data: { operation_id: 'op-9', action: 'connect', phase: 'done', result: 'failed', error_code: 'setup_failed', cancellable: false, ...(setupCode ? { setup_code: setupCode } : {}) } }
  if (request.path.startsWith('/api/v1/components')) return { ok: true, status: 200, data: { components: [{ id: 'idoris', version: '0.4.0', state: 'ready', form: 'resident', provides: [] }] } }
  return { ok: true, status: 202, data: { operation_id: 'op-1', action: 'start', phase: 'queued', result: null, error_code: null, cancellable: true } }
})

beforeEach(() => { requests = []; lastError = null; statusPatch = {}; setupCode = undefined; candidateModels = []; engineResponse = { ok: true, status: 200, data: { engines: [engine] } }; setLocale('en'); proxy.mockClear(); openExternal.mockClear(); window.agent24 = { backendProxy: proxy, openExternal } as never })
afterEach(cleanup)

describe('IdorisPanel core status', () => {
  it('shows engine states and reasons and replaces stale data on refresh', async () => {
    const external = { ...engine, id: 'external', state: 'failed', reason: 'connection refused', managed: false, owned: false }
    engineResponse = { ok: true, status: 200, data: { engines: [engine, external] } }
    render(<IdorisPanel />)
    const section = within(await screen.findByRole('region', { name: 'Engines' }))
    expect(await section.findByText('Ready')).toHaveAttribute('data-state', 'ready')
    expect(section.getByText('omlx')).toBeInTheDocument()
    expect(section.getByText('external')).toBeInTheDocument()
    expect(section.getByText('Failed')).toHaveAttribute('data-state', 'failed')
    expect(section.getByText('connection refused')).toBeInTheDocument()
    expect(section.queryByRole('button')).toBeNull()

    engineResponse = { ok: true, status: 200, data: { engines: [{ ...engine, state: 'restarting' }] } }
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await section.findByText('Restarting')).toHaveAttribute('data-state', 'restarting')
    expect(section.queryByText('connection refused')).toBeNull()

    engineResponse = { ok: false, status: 503, data: { error: { code: 'idoris_unavailable' } } }
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await section.findByText('Engine status is unavailable.')).toBeInTheDocument()
    expect(section.queryByText('Restarting')).toBeNull()
    expect(screen.getByTestId('idoris-state')).toHaveTextContent('Running')
  })
  it('names the last error without claiming the state could not be read', async () => {
    lastError = 'verify_failed'
    render(<IdorisPanel />)
    expect(await screen.findByRole('alert')).toHaveTextContent('The local model did not pass its chat check.')
    expect(screen.getByTestId('idoris-state')).toHaveTextContent('Running')
    expect(screen.queryByText(/Cannot read iDoris state/)).toBeNull()
  })
  it('shows read-only status and reconnects through the existing start operation', async () => {
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Running')
    expect(screen.getByText('Version: 0.4.0')).toBeInTheDocument()
    expect(screen.getByText(/Data port: 8740/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /install/i })).not.toBeInTheDocument()
    expect(screen.queryByLabelText('Daily model (required)')).not.toBeInTheDocument()
    expect(screen.queryByLabelText('oMLX endpoint')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Connect' }))
    await waitFor(() => expect(requests.some(request => request.path.endsWith('/start'))).toBe(true))
    expect(requests.some(request => request.path.endsWith('/connect') || request.path.includes('/candidates'))).toBe(false)
  })
  it('says iDoris manages local models only while it runs', async () => {
    const view = render(<IdorisPanel />)
    expect(await screen.findByText('Local models are managed by iDoris. You do not need to open oMLX.app.')).toBeInTheDocument()
    view.unmount()
    statusPatch = { state: 'stopped' }
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toBeInTheDocument()
    expect(screen.queryByText(/managed by iDoris/)).toBeNull()
  })
  it('offers no manual connect before the daemon has connected', async () => {
    statusPatch = { state: 'not_configured', roles: [] }
    candidateModels = ['Qwen3-8B-4bit']
    render(<IdorisPanel />)
    expect(await screen.findByRole('button', { name: 'Refresh' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Connect' })).toBeNull()
    expect(requests.some(request => request.method === 'POST')).toBe(false)
  })
  it('asks to install oMLX when setup reports no engine, with the download link', async () => {
    setLocale('zh')
    statusPatch = { state: 'starting', roles: [], current_operation: 'op-9' }
    setupCode = 'engine_not_installed'
    render(<IdorisPanel />)
    await screen.findByRole('button', { name: '刷新' })
    statusPatch = { state: 'failed', roles: [], last_error: 'setup_failed' }
    fireEvent.click(screen.getByRole('button', { name: '刷新' }))
    const alert = await screen.findByRole('alert')
    await waitFor(() => expect(alert).toHaveTextContent('还没有安装 oMLX。请先安装，装好后会自动继续。'))
    expect(alert).not.toHaveTextContent('本地模型服务配置没有完成')
    expect(requests.some(request => request.path === '/api/v1/idoris/operations/op-9')).toBe(true)
    fireEvent.click(within(alert).getByRole('button', { name: '打开 oMLX 下载页' }))
    expect(openExternal).toHaveBeenCalledWith('https://github.com/jundot/omlx/releases')
  })
  it('says where to put a model when setup reports the model missing', async () => {
    setLocale('zh')
    statusPatch = { state: 'starting', roles: [], current_operation: 'op-9' }
    setupCode = 'model_not_installed'
    render(<IdorisPanel />)
    await screen.findByRole('button', { name: '刷新' })
    statusPatch = { state: 'failed', roles: [], last_error: 'setup_failed' }
    fireEvent.click(screen.getByRole('button', { name: '刷新' }))
    const alert = await screen.findByRole('alert')
    await waitFor(() => expect(alert).toHaveTextContent('没有找到可用的本地模型。请把模型放到 ~/.omlx/models/<模型名> 这一层目录下。'))
    expect(within(alert).queryByRole('button')).toBeNull()
  })
  it('says where to put a model when no local chat model exists', async () => {
    setLocale('zh')
    statusPatch = { state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    candidateModels = ['bge-m3']
    render(<IdorisPanel />)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('没有找到可用的本地模型。请把模型放到 ~/.omlx/models/<模型名> 这一层目录下。'))
  })
  it('keeps the existing line when a chat model exists', async () => {
    statusPatch = { state: 'not_configured', roles: [], last_error: 'omlx_unreachable' }
    candidateModels = ['Qwen3-8B-4bit']
    render(<IdorisPanel />)
    expect(await screen.findByRole('alert')).toHaveTextContent('No model engine was found on this computer.')
    await waitFor(() => expect(requests.some(request => request.path.endsWith('/omlx/candidates'))).toBe(true))
    expect(screen.getByRole('alert')).toHaveTextContent('No model engine was found on this computer.')
  })
})
