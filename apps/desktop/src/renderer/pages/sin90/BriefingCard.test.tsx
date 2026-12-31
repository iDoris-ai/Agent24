// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AgentEarEventEnvelope, AttachedView } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { BriefingCard } from './BriefingCard'

const SAMPLE = {
  date: '2026-12-04',
  opening: '今天两件事。',
  items: [
    { id: 'a', sentence: '第一句。', title: '原文甲', url: 'https://blog.mushroom.cv/blog/a/', heard: false },
    { id: 'b', sentence: '第二句。', title: '原文乙', url: 'https://blog.mushroom.cv/blog/b/', heard: false },
  ],
  model: 'test',
  generated_at: '2026-12-04T08:00:00+07:00',
  reason: null as string | null,
}

let today: { ok: boolean; status: number; data: unknown }
let generated: { ok: boolean; status: number; data: unknown }
let progressBody: { progress: unknown } = { progress: null }
let generateImpl: (() => Promise<{ ok: boolean; status: number; data: unknown }>) | null = null
let modules: AttachedView[]
let speaks: Array<{ command_id: string; text: string; lang: string }>
let stops = 0
let onEvent: ((raw: unknown) => void) | null = null
const heardIds: string[] = []
const writes: Array<{ op?: string; date?: string }> = []
const paths: string[] = []

function progress(stage: string, extra: Record<string, unknown> = {}): { progress: unknown } {
  return {
    progress: {
      date: '2026-12-04', stage, elapsed_ms: 6000, stage_elapsed_ms: 4000,
      total: 17, by_domain: [{ domain: 'world', count: 17 }], missing: [],
      error: stage === 'cancelled' ? 'cancelled' : null, ...extra,
    },
  }
}

const STARTED = { ok: true, status: 202, data: { date: '2026-12-04', status: 'started' } }
const POLL = { timeout: 3000 }

function attached(status: string): AttachedView {
  return {
    name: 'agentear', manifest_digest: 'sha256:x', token_id: 'tok', created_at: '2026-12-04T00:00:00Z',
    attach_status: status, generation: 1,
  }
}

function emit(commandId: string, state: string): void {
  const envelope: AgentEarEventEnvelope = {
    schema: 'agentear.event/1', event_id: `e-${commandId}-${state}`, session_id: 's', seq: 1,
    type: 'speech', payload: { command_id: commandId, state },
  }
  onEvent?.(envelope)
}

function mount(): void {
  speaks = []
  stops = 0
  onEvent = null
  heardIds.length = 0
  writes.length = 0
  paths.length = 0
  const backendProxy = vi.fn(async (req: { method: string; path: string; body?: { command_id?: string; payload?: { text?: string; lang?: string } } }) => {
    paths.push(req.path)
    if (req.path.startsWith('/api/v1/sin90/briefings/progress?date=')) return { ok: true, status: 200, data: progressBody }
    if (req.path.startsWith('/api/v1/sin90/briefings/today')) return today
    if (req.path === '/api/v1/attached') return { ok: true, status: 200, data: { modules } }
    if (req.path.endsWith('/commands/speak')) {
      speaks.push({
        command_id: req.body?.command_id ?? '',
        text: req.body?.payload?.text ?? '',
        lang: req.body?.payload?.lang ?? '',
      })
      return { ok: true, status: 200, data: {} }
    }
    if (req.path.endsWith('/commands/stop_playback')) {
      stops += 1
      return { ok: true, status: 200, data: {} }
    }
    return { ok: false, status: 404, data: { error: { message: req.path } } }
  })
  const sin90Write = vi.fn(async (body: { op?: string; date?: string; ids?: string[] }) => {
    writes.push({ op: body.op, date: body.date })
    if (body.op === 'briefingGenerate') return generateImpl ? generateImpl() : generated
    if (body.op === 'briefingCancel') return { ok: true, status: 200, data: { date: body.date, status: 'cancelled' } }
    for (const id of body.ids ?? []) heardIds.push(id)
    const heard = new Set(heardIds)
    return {
      ok: true, status: 200,
      data: { ...SAMPLE, items: SAMPLE.items.map((item) => ({ ...item, heard: heard.has(item.id) })) },
    }
  })
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    value: {
      backendProxy,
      sin90Write,
      openExternal: vi.fn(async () => undefined),
      onAgentEarEvent: (cb: (raw: unknown) => void) => {
        onEvent = cb
        return () => { if (onEvent === cb) onEvent = null }
      },
    },
  })
  render(<BriefingCard />)
}

beforeEach(() => {
  setLocale('zh')
  today = { ok: false, status: 404, data: { error: 'no_briefing', date: '2026-12-04' } }
  generated = STARTED
  progressBody = { progress: null }
  generateImpl = null
  modules = []
})

afterEach(() => { cleanup(); setLocale('en') })

describe('今日简报', () => {
  it('shows an empty state when today has no briefing', async () => {
    mount()
    expect(await screen.findByText('今天还没有简报')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '生成' })).toBeEnabled()
  })

  it('says the local model is not ready instead of unavailable.no_provider', async () => {
    generated = {
      ok: false, status: 503,
      data: { error: { code: 'unavailable.no_provider', message: 'unavailable.no_provider' } },
    }
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '生成' }))
    expect(await screen.findByText('本地模型服务还没就绪。请到设置里的 iDoris 检查连接，然后再试。')).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('unavailable.no_provider')
  })

  it('hides an unknown generate code behind a generic sentence', async () => {
    generated = {
      ok: false, status: 500,
      data: { error: { code: 'zz_unknown_code', message: 'zz_unknown_code' } },
    }
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '生成' }))
    expect(await screen.findByText('简报生成失败，请稍后再试。')).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('zz_unknown_code')
  })

  it('starts with 202, polls progress by date, then reads today when done', async () => {
    mount()
    await screen.findByText('今天还没有简报')
    progressBody = progress('distilling', {
      by_domain: [
        { domain: 'world', count: 4 },
        { domain: 'ai-coding-agents', count: 4 },
        { domain: 'local-llm', count: 2 },
        { domain: 'agent', count: 1 },
        { domain: 'ethereum', count: 6 },
      ],
      missing: ['markets'],
    })
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    const steps = await screen.findByRole('list')
    expect(steps).toHaveClass('sin90-briefing-steps')
    await waitFor(() => expect(steps).toHaveTextContent('取到 17 条：世界要闻 4、AI 编程 Agent 4、本地大模型 2、Agent 开发 1、以太坊研究 6'))
    expect(steps).toHaveTextContent('✓ 向博客取今天这一期')
    expect(steps).toHaveTextContent('缺：markets')
    expect(steps).toHaveTextContent('已等 4 秒。模型没在内存里时要先加载，可能要一两分钟。')
    expect(screen.getByRole('button', { name: '取消生成' })).toBeInTheDocument()
    expect(screen.queryByText('原文甲')).not.toBeInTheDocument()
    const date = writes.find((w) => w.op === 'briefingGenerate')?.date
    expect(date).toMatch(/^\d{4}-\d{2}-\d{2}$/)
    expect(paths).toContain(`/api/v1/sin90/briefings/progress?date=${date}`)
    expect(paths.some((p) => p.startsWith('/api/v1/briefings/'))).toBe(false)
    today = { ok: true, status: 200, data: SAMPLE }
    progressBody = progress('done')
    expect(await screen.findByText('原文甲', undefined, POLL)).toBeInTheDocument()
    expect(document.querySelector('.sin90-briefing-steps')).toBeNull()
    expect(screen.getByRole('button', { name: '生成' })).toBeEnabled()
    expect(writes.map((w) => w.op)).toEqual(['briefingGenerate'])
  })

  it('stops polling on a failed generation and says why', async () => {
    mount()
    await screen.findByText('今天还没有简报')
    progressBody = progress('failed', { error: 'model_unavailable' })
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    expect(await screen.findByText('本地模型服务还没就绪。请到设置里的 iDoris 检查连接，然后再试。', undefined, POLL)).toBeInTheDocument()
    const steps = document.querySelector('.sin90-briefing-steps')
    expect(steps?.textContent).toContain('失败')
    expect(screen.getByRole('button', { name: '生成' })).toBeEnabled()
    fireEvent.click(screen.getByRole('button', { name: '关闭提示' }))
    expect(document.querySelector('.sin90-briefing-steps')).toBeNull()
  })

  it('cancels the running generation for that date', async () => {
    mount()
    await screen.findByText('今天还没有简报')
    progressBody = progress('distilling')
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    fireEvent.click(await screen.findByRole('button', { name: '取消生成' }))
    const date = writes.find((w) => w.op === 'briefingGenerate')?.date
    await waitFor(() => expect(writes).toContainEqual({ op: 'briefingCancel', date }))
    progressBody = progress('cancelled')
    expect(await screen.findByText('已取消这次生成，可以随时重新生成。', undefined, POLL)).toBeInTheDocument()
    expect(document.querySelector('.sin90-briefing-steps')).toBeNull()
    expect(screen.getByRole('button', { name: '生成' })).toBeEnabled()
  })

  it('says the generation was interrupted when Sin90 cancels it on restart', async () => {
    mount()
    await screen.findByText('今天还没有简报')
    progressBody = progress('distilling')
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    await screen.findByRole('button', { name: '取消生成' })
    progressBody = progress('cancelled')
    expect(await screen.findByText('简报服务重启过，这次生成被中断了，可以重新生成。', undefined, POLL)).toBeInTheDocument()
    expect(writes.map((w) => w.op)).toEqual(['briefingGenerate'])
  })

  it('picks up a generation that was already running when the page opened', async () => {
    progressBody = progress('fetching', { total: null })
    mount()
    expect(await screen.findByRole('button', { name: '取消生成' })).toBeInTheDocument()
    expect(document.querySelector('.sin90-briefing-steps')?.textContent).toContain('向博客取今天这一期')
    expect(writes).toEqual([])
    today = { ok: true, status: 200, data: SAMPLE }
    progressBody = progress('done')
    expect(await screen.findByText('原文甲', undefined, POLL)).toBeInTheDocument()
    expect(writes).toEqual([])
  })

  it('tells a reopened page that the last generation did not finish', async () => {
    progressBody = progress('cancelled')
    mount()
    expect(await screen.findByText('上次生成没有完成（被取消或简报服务重启过），可以重新生成。')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '生成' })).toBeEnabled()
  })

  it('gives up after 30 minutes of waiting and cancels the generation', async () => {
    mount()
    await screen.findByText('今天还没有简报')
    progressBody = progress('distilling', { elapsed_ms: 30 * 60_000 })
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    expect(await screen.findByText('简报 30 分钟内没有生成完，已经停下。可能本机有别的任务在占用显卡和内存，稍后再点一次。', undefined, POLL)).toBeInTheDocument()
    await waitFor(() => expect(writes.map((w) => w.op)).toEqual(['briefingGenerate', 'briefingCancel']))
  })

  it('generates for the current day when the window stayed open past midnight', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(new Date(2026, 11, 17, 23, 50))
    mount()
    expect(await screen.findByText('今天还没有简报')).toBeInTheDocument()
    vi.setSystemTime(new Date(2026, 11, 18, 11, 25))
    fireEvent.click(screen.getByRole('button', { name: '生成' }))
    await waitFor(() => expect(writes.filter((w) => w.op === 'briefingGenerate').map((w) => w.date)).toEqual(['2026-12-18']))
    vi.useRealTimers()
  })

  it('puts the date and count beside the title and shows five items until expanded', async () => {
    const items = ['一', '二', '三', '四', '五', '六', '七', '八'].map((n, i) => ({ id: `k${i}`, sentence: `第${n}句。`, title: `原文${n}`, url: `https://blog.mushroom.cv/blog/${i}/`, heard: false }))
    today = { ok: true, status: 200, data: { ...SAMPLE, items } }
    mount()
    expect(await screen.findByText('12 月 4 日 · 8 条')).toBeInTheDocument()
    expect(screen.queryByText('今天两件事。')).not.toBeInTheDocument()
    expect(screen.getByText('原文五')).toBeInTheDocument()
    expect(screen.queryByText('原文六')).not.toBeInTheDocument()
    // 「展开其余」是列表的第 6 格（右栏最后一格），收起时两栏各 3 格
    const more = screen.getByRole('button', { name: '展开其余 3 条' })
    const list = more.closest('ul')
    expect(list).not.toBeNull()
    expect(list!.children).toHaveLength(6)
    expect(list!.lastElementChild).toContainElement(more)
    fireEvent.click(more)
    expect(screen.getByText('原文八')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '收起' }))
    expect(screen.queryByText('原文六')).not.toBeInTheDocument()
  })

  it('speaks the opening, then each sentence, and marks that sentence heard', async () => {
    today = { ok: true, status: 200, data: SAMPLE }
    modules = [attached('attached')]
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '播报' }))
    await waitFor(() => expect(speaks.map((line) => line.text)).toEqual(['今天两件事。']))
    expect(screen.getByText('播报中 · 开场白')).toBeInTheDocument()
    expect(speaks[0]?.lang).toBe('zh-CN')
    emit(speaks[0]!.command_id, 'completed')
    await waitFor(() => expect(speaks.map((line) => line.text)).toEqual(['今天两件事。', '第一句。']))
    expect(screen.getByText('播报中 · 第 1 / 2 条')).toBeInTheDocument()
    expect(heardIds).toEqual([])
    emit(speaks[1]!.command_id, 'completed')
    await waitFor(() => expect(heardIds).toEqual(['a']))
    await waitFor(() => expect(speaks.map((line) => line.text)).toEqual(['今天两件事。', '第一句。', '第二句。']))
    emit(speaks[2]!.command_id, 'completed')
    await waitFor(() => expect(heardIds).toEqual(['a', 'b']))
    expect(screen.getByRole('button', { name: '原文甲' }).closest('li')).toHaveClass('sin90-briefing-heard')
  })

  it('does not speak the next sentence after stop', async () => {
    today = { ok: true, status: 200, data: SAMPLE }
    modules = [attached('attached')]
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '播报' }))
    await waitFor(() => expect(speaks).toHaveLength(1))
    fireEvent.click(screen.getByRole('button', { name: '停止' }))
    emit(speaks[0]!.command_id, 'completed')
    await waitFor(() => expect(stops).toBe(1))
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(speaks.map((line) => line.text)).toEqual(['今天两件事。'])
    expect(heardIds).toEqual([])
  })

  it('disables playback when AgentEar is not attached', async () => {
    today = { ok: true, status: 200, data: SAMPLE }
    modules = [attached('disabled')]
    mount()
    const play = await screen.findByRole('button', { name: '播报' })
    await waitFor(() => expect(play).toBeDisabled())
    expect(screen.getByText('AgentEar 未附着或已停用，不能播报。')).toBeInTheDocument()
  })

  it('enables playback once AgentEar attaches after the card is shown', async () => {
    today = { ok: true, status: 200, data: SAMPLE }
    modules = [attached('detached')]
    mount()
    const play = await screen.findByRole('button', { name: '播报' })
    await screen.findByText('AgentEar 未附着或已停用，不能播报。')
    modules = [attached('attached')]
    await waitFor(() => expect(play).toBeEnabled(), { timeout: 8000 })
    expect(screen.queryByText('AgentEar 未附着或已停用，不能播报。')).toBeNull()
  }, 10000)
})
