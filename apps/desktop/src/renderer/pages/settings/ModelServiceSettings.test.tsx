// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { cleanup, render, screen, fireEvent, waitFor } from '@testing-library/react'
import { ModelServiceSettings } from './ModelServiceSettings'
import { setLocale } from '../../i18n'

const proxy = vi.fn()
let localModels: unknown = null
let recommendation: unknown = { model_id: null }
// The whole response body when a test needs something other than a ready recommendation.
let recommendationBody: unknown = null

const daemonModels = {
  models: [
    { id: 'FLUX.1-schnell', provider: 'local', tier: 'local', loaded: false },
    { id: 'Qwen3-8B-4bit', provider: 'local', tier: 'local', loaded: true },
    { id: 'CosyVoice2', provider: 'local', tier: 'local', loaded: false },
    { id: 'Qwen3-30B', provider: 'local', tier: 'local', loaded: true },
  ],
  default_model: 'Qwen3-8B-4bit',
}

beforeEach(() => {
  cleanup()
  setLocale('en')
  proxy.mockReset()
  localModels = null
  recommendation = { model_id: null }
  recommendationBody = null
  proxy.mockImplementation(async (req: { method: string; path?: string; body?: { model?: string } }) => {
    if (req.path === '/api/v1/models/local') return { ok: true, data: { models: localModels } }
    if (req.path === '/api/v1/models/recommendation?role=chat') {
      return { ok: true, data: recommendationBody ?? { status: 'ready', source: 'idoris_http', recommendation } }
    }
    if (req.method === 'GET' && req.path === '/api/v1/models') {
      return { ok: true, status: 200, data: daemonModels }
    }
    if (req.method === 'GET') return { ok: false, status: 404, data: null }
    return { ok: true, status: 200, data: { model: req.body?.model } }
  })
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    value: { backendProxy: proxy },
  })
})

describe('ModelServiceSettings default chat model', () => {
  it('keeps a failed start distinct from a missing model and an unknown recommendation', async () => {
    const status = { state: 'failed', version: null, data_port: null, admin_port: null, roles: [], last_error: 'start_failed',
      last_setup_code: 'model_not_installed', current_operation: null, verification: null, budget_suggestion: null, budget_unavailable_reason: null }
    proxy.mockImplementation(async ({ path }: { path: string }) => {
      if (path.endsWith('/status')) return { ok: true, data: status }
      if (path.includes('/recommendation')) return { ok: true, data: { status: 'unavailable', source: null, recommendation: null, reason: 'failed' } }
      return { ok: true, data: { models: [] } }
    })
    render(<ModelServiceSettings />)
    expect(await screen.findByRole('button', { name: 'Retry' })).toBeInTheDocument()
    expect(screen.getByText(/The local model service could not start/)).toBeInTheDocument()
    expect(screen.queryByText(/No usable local model|not reported a chat model|Not downloaded/)).toBeNull()
  })

  it('requires both an iDoris chat kind and a chat model name, including an empty inventory', async () => {
    localModels = [
      ...['chat', 'vision', 'embedding', 'rerank', 'image', 'ocr', 'tts', 'unknown'].map(kind => ({
        omlx_id: `model-${kind}`, kind,
      })),
      { omlx_id: 'Qwen3-VL', kind: 'vision' },
      { omlx_id: 'Qwen3-Embedding', kind: 'chat' },
      { omlx_id: 'Qwen3-Reranker', kind: 'chat' },
    ]
    const view = render(<ModelServiceSettings />)
    expect(await screen.findByRole('button', { name: 'model-vision' })).toBeInTheDocument()
    // Model rows are the labelled buttons.
    const modelButtons = () => screen.queryAllByRole('button').filter(button => button.hasAttribute('aria-label'))
    expect(modelButtons().map(button => button.getAttribute('aria-label'))).toEqual(['model-chat', 'model-vision'])
    view.unmount()
    localModels = []
    render(<ModelServiceSettings />)
    expect(await screen.findByText('The daemon has not reported a chat model.')).toBeInTheDocument()
    expect(modelButtons()).toEqual([])
  })

  it.each([
    ['tier_below_16gib', 'Suitable for devices with less than 16 GiB of memory.'],
    ['tier_16_48gib', 'Suitable for devices with 16–48 GiB of memory.'],
    ['tier_48_64gib', 'Suitable for devices with 48–64 GiB of memory.'],
    ['tier_64gib_plus', 'Suitable for devices with 64 GiB of memory or more.'],
    ['fallback_does_not_fit', 'The fallback model may exceed available memory.'],
    ['insufficient_memory', 'There is not enough memory for a recommended model.'],
  ])('marks an installed recommendation and translates %s', async (reason, expected) => {
    recommendation = { model_id: 'Qwen3-8B-4bit', installed: true, size_bytes: null, reason }
    render(<ModelServiceSettings />)
    expect(await screen.findByText('Recommended')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toHaveTextContent('Recommended')
    expect(screen.getByText(expected)).toBeInTheDocument()
  })

  it.each([
    [5_000_000_000, '未下载 · 约 5.0 GB'],
    [null, '未下载 · 体积未知'],
  ])('shows an unavailable recommendation with size %s without offering download or selection', async (sizeBytes, expected) => {
    setLocale('zh')
    recommendation = { model_id: 'new-chat-model', installed: false, size_bytes: sizeBytes, reason: 'future_reason' }
    render(<ModelServiceSettings />)
    expect(await screen.findByText('推荐')).toBeInTheDocument()
    expect(screen.getByText(expected)).toBeInTheDocument()
    expect(screen.getByText('请在 iDoris 的模型设置里下载或添加此模型。')).toBeInTheDocument()
    expect(screen.getByText('future_reason')).toBeInTheDocument()
    fireEvent.click(screen.getByText('new-chat-model'))
    expect(screen.queryByRole('button', { name: 'new-chat-model' })).not.toBeInTheDocument()
    expect(proxy).not.toHaveBeenCalledWith(expect.objectContaining({ method: 'PUT' }))
  })

  it.each([
    ['en', 'starting', 'iDoris is getting ready; the recommended model will appear once it is running.'],
    ['zh', 'starting', 'iDoris 正在准备，运行后会显示推荐模型。'],
    ['th', 'unavailable', 'ยังไม่มีคำแนะนำ: iDoris ไม่ได้ทำงานอยู่'],
    ['en', 'unavailable', 'No recommendation: iDoris is not running.'],
  ])('says the recommendation is %s/%s instead of naming a model', async (locale, status, expected) => {
    setLocale(locale as 'en' | 'zh' | 'th')
    recommendationBody = { status, source: null, recommendation: null, ...(status === 'unavailable' ? { reason: 'not_installed' } : {}) }
    render(<ModelServiceSettings />)
    expect(await screen.findByText(expected)).toBeInTheDocument()
    // The badge is matched exactly; the notice itself may contain the word.
    for (const badge of ['Recommended', '推荐', 'แนะนำ']) expect(screen.queryByText(badge)).not.toBeInTheDocument()
    // The daemon's own models stay selectable meanwhile.
    expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toBeInTheDocument()
  })

  it('ignores a recommendation body without a ready status (the removed fallback shape)', async () => {
    recommendationBody = { source: 'fallback', recommendation: { model_id: 'Qwen3-8B-4bit', installed: true, reason: 'idoris_unavailable' } }
    render(<ModelServiceSettings />)
    await screen.findByRole('button', { name: 'Qwen3-8B-4bit' })
    expect(screen.queryByText('Recommended')).not.toBeInTheDocument()
    expect(screen.queryByText(/getting ready|not running/)).not.toBeInTheDocument()
  })

  it('hides recommendations with no model id', async () => {
    render(<ModelServiceSettings />)
    await screen.findByRole('button', { name: 'Qwen3-8B-4bit' })
    expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/models/recommendation?role=chat' })
    expect(screen.queryByText('Recommended')).not.toBeInTheDocument()
  })

  it('falls back to name heuristics when local models are null and saves the clicked model', async () => {
    const heard = vi.fn()
    window.addEventListener('agent24:chat-default-model', heard)
    render(<ModelServiceSettings />)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toHaveAttribute('aria-pressed', 'true')
    })
    expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/models' })
    expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/models/local' })
    expect(screen.queryByText('FLUX.1-schnell')).not.toBeInTheDocument()
    expect(screen.queryByText('CosyVoice2')).not.toBeInTheDocument()
    expect(screen.getByText('Local model service (managed by iDoris)')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Qwen3-30B' }))
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Qwen3-30B' })).toHaveAttribute('aria-pressed', 'true')
    })
    expect(proxy).toHaveBeenCalledWith({
      method: 'PUT',
      path: '/api/v1/models/default',
      body: { model: 'Qwen3-30B' },
    })
    expect(heard).toHaveBeenCalledTimes(1)
    window.removeEventListener('agent24:chat-default-model', heard)
  })

  it('shows the save error and keeps the previous selection', async () => {
    proxy.mockImplementation(async (req: { method: string; path?: string }) => {
      if (req.method === 'GET' && req.path === '/api/v1/models') {
        return { ok: true, status: 200, data: daemonModels }
      }
      if (req.method === 'GET') return { ok: false, status: 404, data: null }
      return { ok: false, status: 400, data: {} }
    })
    render(<ModelServiceSettings />)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toHaveAttribute('aria-pressed', 'true')
    })
    fireEvent.click(screen.getByRole('button', { name: 'Qwen3-30B' }))
    expect(await screen.findByText('Could not save the default chat model.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toHaveAttribute('aria-pressed', 'true')
  })

  // 0.7.12: a change takes about 20 s and the daemon answers 409 to a second
  // one meanwhile, which showed as "could not save" while the first went through.
  it('says it is switching and sends nothing more until the change is done', async () => {
    let finish: (v: { ok: boolean; status: number; data: unknown }) => void = () => {}
    proxy.mockImplementation((req: { method: string; path?: string }) => {
      if (req.method === 'GET' && req.path === '/api/v1/models') return Promise.resolve({ ok: true, status: 200, data: daemonModels })
      if (req.method === 'GET') return Promise.resolve({ ok: false, status: 404, data: null })
      return new Promise((resolve) => { finish = resolve })
    })
    render(<ModelServiceSettings />)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Qwen3-8B-4bit' })).toHaveAttribute('aria-pressed', 'true')
    })
    fireEvent.click(screen.getByRole('button', { name: 'Qwen3-30B' }))
    expect(await screen.findByText('Switching to Qwen3-30B. A large model can take a minute or two; please wait.')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Qwen3-30B' }))
    fireEvent.click(screen.getByRole('button', { name: 'Qwen3-8B-4bit' }))
    expect(proxy.mock.calls.filter(([req]) => (req as { method: string }).method === 'PUT')).toHaveLength(1)
    finish({ ok: true, status: 200, data: {} })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Qwen3-30B' })).toHaveAttribute('aria-pressed', 'true')
    })
    expect(screen.queryByText(/Switching to/)).not.toBeInTheDocument()
    expect(screen.queryByText('Could not save the default chat model.')).not.toBeInTheDocument()
  })

  it('does not offer a model list while the daemon is offline', async () => {
    proxy.mockResolvedValue({ ok: false, status: 503, data: null })
    render(<ModelServiceSettings />)
    expect(await screen.findByText(/daemon is offline/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Qwen3-30B' })).not.toBeInTheDocument()
    expect(proxy).not.toHaveBeenCalledWith(expect.objectContaining({ method: 'PUT' }))
  })
})
