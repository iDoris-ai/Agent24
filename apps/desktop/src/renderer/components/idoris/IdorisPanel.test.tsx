// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import IdorisPanel from './IdorisPanel'

let requests: BackendProxyRequest[]
let rows: unknown[]
let listFails: boolean
let actionFails: boolean
const openExternal = vi.fn()
const proxy = vi.fn(async (request: BackendProxyRequest) => {
  requests.push(request)
  if (request.method === 'GET' && request.path === '/api/v1/components') {
    return listFails ? { ok: false, status: 503, data: null } : { ok: true, status: 200, data: { components: rows } }
  }
  if (request.method === 'POST' && /^\/api\/v1\/components\/[^/]+\/(install|start|stop)$/.test(request.path)) {
    return actionFails
      ? { ok: false, status: 500, data: { error: { code: 'component_start_failed' } } }
      : { ok: true, status: 200, data: { id: 'gw-1', version: '0.4.0', state: 'starting' } }
  }
  return { ok: false, status: 404, data: null }
})

function row(id: string, state: string, options: { reason?: string; provides?: string[]; version?: string | null } = {}) {
  return {
    id,
    version: options.version === undefined ? '0.4.0' : options.version,
    state,
    ...(options.reason === undefined ? {} : { reason: options.reason }),
    provides: (options.provides ?? ['model-gateway']).map((provide) => ({ id: provide })),
  }
}

beforeEach(() => {
  requests = []
  rows = [row('gw-1', 'ready')]
  listFails = false
  actionFails = false
  setLocale('en')
  proxy.mockClear()
  openExternal.mockClear()
  window.agent24 = { backendProxy: proxy, openExternal } as never
})
afterEach(cleanup)

describe('IdorisPanel (SW-5: component row + generic lifecycle)', () => {
  it('shows a ready provider found by capability, with version and the managed hint', async () => {
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Running')
    expect(screen.getByTestId('idoris-state')).toHaveAttribute('data-state', 'ready')
    expect(screen.getByText('Version: 0.4.0')).toBeInTheDocument()
    expect(screen.getByText('Local models are managed by iDoris.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /install|start/i })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeInTheDocument()
  })

  it('finds the provider by the model-gateway capability, not by component id', async () => {
    rows = [row('model-gateway', 'failed', { provides: [] }), row('resident-7', 'ready')]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Running')
    expect(screen.getByTestId('idoris-state')).toHaveAttribute('data-state', 'ready')
  })

  it('shows preparing while starting or installing', async () => {
    rows = [row('gw-1', 'starting')]
    const first = render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Preparing')
    expect(screen.getByRole('alert')).toHaveTextContent('The local model service is starting. One moment.')
    first.unmount()
    rows = [row('gw-1', 'installing')]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Preparing')
    expect(screen.getByRole('alert')).toHaveTextContent('The local model service is getting ready. One moment.')
  })

  it('prompts the missing oMLX when degraded with reason engine_not_installed', async () => {
    rows = [row('gw-1', 'degraded', { reason: 'engine_not_installed' })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('oMLX not installed')
    expect(screen.getByRole('alert')).toHaveTextContent('iDoris could not find the local model engine.')
    fireEvent.click(screen.getByRole('button', { name: 'Open the oMLX download page' }))
    expect(openExternal).toHaveBeenCalledWith('https://github.com/jundot/omlx/releases')
  })

  it('reads any other degraded reason as preparing', async () => {
    rows = [row('gw-1', 'degraded', { reason: 'relays' })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Preparing')
    expect(screen.getByRole('alert')).toHaveTextContent('The local model service is getting ready. One moment.')
  })

  it('offers install when absent and posts to the generic route', async () => {
    rows = [row('gw-1', 'absent', { version: null })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('Not installed')
    fireEvent.click(screen.getByRole('button', { name: 'Download and install' }))
    await waitFor(() => expect(requests.some((request) => request.method === 'POST' && request.path === '/api/v1/components/gw-1/install')).toBe(true))
  })

  it.each(['stopped', 'failed'] as const)('offers start when %s and posts to the generic route', async (state) => {
    rows = [row('gw-1', state, { reason: state === 'failed' ? 'start_failed' : undefined })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent(state === 'failed' ? 'Failed' : 'Stopped')
    fireEvent.click(screen.getByRole('button', { name: 'Start' }))
    await waitFor(() => expect(requests.some((request) => request.method === 'POST' && request.path === '/api/v1/components/gw-1/start')).toBe(true))
  })

  it('says when no component provides the model gateway', async () => {
    rows = [row('hyphae', 'ready', { provides: ['comm'] })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('No model gateway component is listed.')
    expect(screen.getByTestId('idoris-state')).toHaveAttribute('data-state', 'missing')
  })

  it('shows an error when the component list cannot be read', async () => {
    listFails = true
    render(<IdorisPanel />)
    expect(await screen.findByRole('alert')).toHaveTextContent('Cannot read the component list.')
  })

  it('shows an error when the lifecycle call fails', async () => {
    rows = [row('gw-1', 'stopped')]
    actionFails = true
    render(<IdorisPanel />)
    fireEvent.click(await screen.findByRole('button', { name: 'Start' }))
    expect(await screen.findByText('Cannot read iDoris state. Check the daemon connection and refresh.')).toBeInTheDocument()
  })

  it('keeps the zh copy for the new labels', async () => {
    setLocale('zh')
    rows = [row('gw-1', 'degraded', { reason: 'engine_not_installed' })]
    render(<IdorisPanel />)
    expect(await screen.findByTestId('idoris-state')).toHaveTextContent('未安装 oMLX')
    expect(screen.getByRole('alert')).toHaveTextContent('iDoris 没有找到本地模型引擎。')
  })
})
