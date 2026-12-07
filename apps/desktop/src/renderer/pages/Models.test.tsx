// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import ModelsPage from './Models'
import { setLocale } from '../i18n'

describe('ModelsPage', () => {
  beforeEach(() => { setLocale('zh') })
  beforeEach(() => {
    window.agent24 = {
      backendProxy: vi.fn().mockResolvedValue({ ok: false, status: 503, data: null }),
    } as never
  })

  it('renders model list title', () => {
    render(<ModelsPage />)
    expect(screen.getByText('模型管理')).toBeInTheDocument()
  })

  it('renders all model entries', () => {
    render(<ModelsPage />)
    expect(screen.getByText('Qwen3-30B-A3B')).toBeInTheDocument()
    expect(screen.getByText('bge-m3')).toBeInTheDocument()
    expect(screen.getByText('FLUX.1-schnell')).toBeInTheDocument()
  })

  it('has no download button (no action behind it; David 2026-11-30)', () => {
    render(<ModelsPage />)
    expect(screen.queryByRole('button', { name: /下载模型/ })).not.toBeInTheDocument()
  })

  it('renders model badges', () => {
    render(<ModelsPage />)
    const badges = screen.getAllByText('常驻')
    expect(badges.length).toBeGreaterThan(0)
    const ondemand = screen.getAllByText('按需')
    expect(ondemand.length).toBeGreaterThan(0)
  })

  // AUDIT-1: requests must hit the daemon's real route, `/api/v1/models`
  // (`rust/apps/agent24d/src/routes.rs` `get_models`) — not the nonexistent
  // `/api/llm/models` that always 404'd and made this page claim no model
  // was running even while one was.
  it('requests /api/v1/models, not /api/llm/models', () => {
    render(<ModelsPage />)
    expect(window.agent24.backendProxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/models' })
  })

  it('renders the live model list from the { models: [...] } envelope', async () => {
    window.agent24 = {
      backendProxy: vi.fn().mockResolvedValue({
        ok: true,
        status: 200,
        data: {
          models: [
            { id: 'Qwen3-8B-4bit', provider: 'idoris-local', tier: 'local', loaded: true },
            { id: 'Qwen3-0.6B-4bit', provider: 'idoris-local', tier: 'local', loaded: false },
          ],
          default_model: 'Qwen3-8B-4bit',
        },
      }),
    } as never

    render(<ModelsPage />)

    await waitFor(() => {
      expect(screen.getByText('Qwen3-8B-4bit')).toBeInTheDocument()
    })
    expect(screen.getByText('Qwen3-0.6B-4bit')).toBeInTheDocument()
    expect(screen.getByText('已加载')).toBeInTheDocument()
    expect(screen.getByText('未加载')).toBeInTheDocument()
    expect(screen.queryByText('暂无可用模型 — iDoris 接入后此处显示实时模型状态')).not.toBeInTheDocument()
  })

  it('mounts the reusable iDoris daemon panel', async () => {
    render(<ModelsPage />)
    await waitFor(() => expect(window.agent24.backendProxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/idoris/status' }))
    expect(screen.getByRole('heading', { name: '本地模型（iDoris）' })).toBeInTheDocument()
  })
})

describe('ModelsPage English default', () => {
  it('shows the English page title', () => {
    window.agent24 = {
      backendProxy: vi.fn().mockResolvedValue({ ok: false, status: 503, data: null }),
    } as never
    render(<ModelsPage />)
    expect(screen.getByText('Model management')).toBeInTheDocument()
  })
})
