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
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  requests.push(request)
  if (request.path.endsWith('/engines')) return engineResponse
  if (request.path.endsWith('/status')) return { ok: true, status: 200, data: { ...status, last_error: lastError, ...statusPatch } }
  if (request.path.startsWith('/api/v1/components')) return { ok: true, status: 200, data: { components: [{ id: 'idoris', version: '0.4.0', state: 'ready', form: 'resident', provides: [] }] } }
  return { ok: true, status: 202, data: { operation_id: 'op-1', action: 'start', phase: 'queued', result: null, error_code: null, cancellable: true } }
})

beforeEach(() => { requests = []; lastError = null; statusPatch = {}; engineResponse = { ok: true, status: 200, data: { engines: [engine] } }; setLocale('en'); proxy.mockClear(); window.agent24 = { backendProxy: proxy } as never })
afterEach(cleanup)

describe('IdorisPanel core status', () => {
  it('labels a pending signature check even if another engine is ready', async () => {
    const checking = { ...engine, id: 'local', state: 'absent', reason: 'engine_verify_timeout' }
    engineResponse = { ok: true, status: 200, data: { engines: [engine, checking] } }
    render(<IdorisPanel />)
    const section = within(await screen.findByRole('region', { name: 'Engines' }))
    expect(await section.findByText(/retries automatically/)).toBeInTheDocument()
    expect(section.queryByText('Missing')).toBeNull()
  })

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
    expect(await screen.findByText('Local models are managed by iDoris.')).toBeInTheDocument()
    view.unmount()
    statusPatch = { state: 'stopped' }
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toBeInTheDocument()
    expect(screen.queryByText(/managed by iDoris/)).toBeNull()
  })
  it('offers no manual connect before the daemon has connected', async () => {
    statusPatch = { state: 'not_configured', roles: [] }
    render(<IdorisPanel />)
    expect(await screen.findByRole('button', { name: 'Refresh' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Connect' })).toBeNull()
    expect(requests.some(request => request.method === 'POST')).toBe(false)
  })
  it('retries a startup failure even if the last setup error named a model', async () => {
    statusPatch = { state: 'failed', last_error: 'start_failed', last_setup_code: 'model_not_installed' }
    render(<IdorisPanel />)
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('The local model service could not start.')
    expect(alert).toHaveTextContent('start_failed')
    expect(alert).not.toHaveTextContent('No usable local model')
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(requests.some(request => request.path.endsWith('/start'))).toBe(true)
  })

  it.each([
    ['engine_not_installed', 'iDoris 没有找到本地模型引擎'],
    ['model_not_installed', '请在 iDoris 的模型设置里下载或添加模型'],
  ])('relays setup rejection %s', async (last_setup_code, message) => {
    setLocale('zh')
    statusPatch = { state: 'failed', roles: [], last_error: 'setup_failed', last_setup_code }
    render(<IdorisPanel />)
    expect(await screen.findByRole('alert')).toHaveTextContent(message)
    expect(requests.some(request => request.path.includes('/candidates'))).toBe(false)
  })
})
