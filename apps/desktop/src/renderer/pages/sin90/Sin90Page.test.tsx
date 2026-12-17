// @vitest-environment jsdom
import { readFileSync } from 'node:fs'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest, BackendProxyResponse } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { Sin90Page } from './Sin90Page'
import { isoWeekUTC } from './model'
import type { CompletionEvidence } from './loop-model'
import { legalPlanParents, readPeriodPlans } from './model'

let areas: unknown[] = []
let directions: unknown[] = []
let tasks: unknown[] = []
let today: unknown = { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] }
let weeks: unknown[] = []
let blocks: unknown[] = []
let proposals: unknown[] = []
let reviews: unknown[] = []
let periodPlans: unknown | null = null
let priorities: Record<string, unknown> = {}
let completionDraft: unknown = {}
let reminders: unknown[] | null = null
let keyAvailable = true
let failToday = false
let failTasks = false
let holdBoard: Promise<void> | null = null
let dataStatus: unknown = {
  template: null,
  backups: [],
  counts: { areas: 0, directions: 0, tasks: 0, plans: 0, routines: 0 },
}
let templates: unknown = []
const getPaths: string[] = []
const sin90Write = vi.fn(async (_body: Record<string, unknown>) => ({ ok: true, status: 200, data: {} }))
const sin90ExportToFile = vi.fn(async (): Promise<BackendProxyResponse> => ({ ok: true, status: 200, data: { ok: true } }))
const sin90ImportFromFile = vi.fn(async () => ({ ok: true, status: 200, data: { ok: true } }))
function task(id: string, title: string, status = 'in_progress', created_at?: string) {
  return { id, title, status, direction_id: 'd1', week_id: null, ...(created_at ? { created_at } : {}) }
}

beforeEach(() => {
  priorities = {}; completionDraft = {}; keyAvailable = true
  reminders = null
  setLocale('zh'); areas = []; directions = []; tasks = []; weeks = []; blocks = []; proposals = []; reviews = []; periodPlans = null; failToday = false; failTasks = false; holdBoard = null; getPaths.length = 0
  today = { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] }
  dataStatus = {
    template: null,
    backups: [],
    counts: { areas: 0, directions: 0, tasks: 0, plans: 0, routines: 0 },
  }
  templates = []
  window.localStorage.clear()
  sin90Write.mockReset(); sin90Write.mockResolvedValue({ ok: true, status: 200, data: {} })
  sin90ExportToFile.mockReset(); sin90ExportToFile.mockResolvedValue({ ok: true, status: 200, data: { ok: true } })
  sin90ImportFromFile.mockReset(); sin90ImportFromFile.mockResolvedValue({ ok: true, status: 200, data: { ok: true } })
  Object.defineProperty(window, 'agent24', { configurable: true, value: {
    sin90Write, sin90KeyStatus: async () => ({ available: keyAvailable }),
    sin90ExportToFile, sin90ImportFromFile,
    onSin90Event: () => () => undefined,
    backendProxy: async (req: BackendProxyRequest) => {
      if (holdBoard && (req.path === '/api/v1/sin90/tasks' || req.path.endsWith('/priority') || req.path.includes('/review/weekly/draft?'))) await holdBoard
      getPaths.push(req.path)
      if (req.path.endsWith('/priority')) return priorities[req.path] ? { ok: true, status: 200, data: priorities[req.path] } : { ok: false, status: 404, data: {} }
      if (req.path.includes('/review/weekly/draft?')) return { ok: true, status: 200, data: completionDraft }
      if (req.path.endsWith('/tasks')) return failTasks ? { ok: false, status: 404, data: {} } : { ok: true, status: 200, data: { tasks } }
      if (req.path.endsWith('/today')) return failToday ? { ok: false, status: 500, data: { error: { message: '不可用' } } } : { ok: true, status: 200, data: today }
      if (req.path.endsWith('/areas')) return { ok: true, status: 200, data: { areas } }
      if (req.path.endsWith('/directions')) return { ok: true, status: 200, data: { directions } }
      if (req.path.endsWith('/weeks')) return { ok: true, status: 200, data: { weeks } }
      if (req.path.endsWith('/schedule-blocks')) return { ok: true, status: 200, data: { blocks } }
      if (req.path.endsWith('/routines')) return { ok: true, status: 200, data: { routines: [] } }
      if (req.path.endsWith('/rhythms')) return { ok: true, status: 200, data: { rhythms: [] } }
      if (req.path.endsWith('/proposals')) return { ok: true, status: 200, data: { proposals } }
      if (req.path.endsWith('/reviews')) return { ok: true, status: 200, data: { reviews } }
      if (req.path.includes('/progress?')) return { ok: true, status: 200, data: { progress: [{ plan_id: 'p1', actual: 1, expected: 5, status: 'at_risk', miss_streak: 3 }] } }
      if (req.path.endsWith('/settings/review')) return { ok: true, status: 200, data: { auto: true, cadence: 'weekly', weekday: 7, hour: 18 } }
      if (req.path.includes('/tasks?')) return { ok: true, status: 200, data: { tasks } }
      if (req.path.includes('/attention')) return { ok: true, status: 200, data: { planned_min: 120, actual_min: 60, deviation_min: -60 } }
      if (req.path.endsWith('/period-plans')) return periodPlans ? { ok: true, status: 200, data: periodPlans } : { ok: false, status: 404, data: {} }
      if (req.path.endsWith('/data/status')) return { ok: true, status: 200, data: dataStatus }
      if (req.path.endsWith('/templates')) return { ok: true, status: 200, data: templates }
      if (req.path.startsWith('/api/v1/sin90/briefings/today')) return { ok: false, status: 404, data: { error: 'no_briefing', date: '2026-12-04' } }
      if (req.path === '/api/v1/attached') return { ok: true, status: 200, data: { modules: [] } }
      if (req.path === '/api/v1/sin90/reminders') return reminders ? { ok: true, status: 200, data: { reminders } } : { ok: false, status: 404, data: { error: { code: 'not_found', message: 'not found' } } }
      if (req.path === '/api/v1/sin90/player') return { ok: true, status: 200, data: { state: 'stopped', mode: 'sequential', dir: null, track: null, error: null } }
      throw new Error(req.path)
    },
  } })
})
afterEach(() => { cleanup(); setLocale('en') })

describe('Sin90 writes', () => {
  it('accepts all classify suggestions one after another', async () => {
    today = { must_do: [], deep_block: null, inbox: [task('t9', '约牙医', 'backlog')], carry_over_candidates: [] }
    proposals = ['p1', 'p2'].map((id) => ({ id, status: 'pending', source: 'local_brain', ops: [{ op: 'assign_task_direction', task_id: 't9', direction_id: 'd1' }] }))
    let inFlight = 0
    let maxInFlight = 0
    sin90Write.mockImplementation(async () => {
      inFlight += 1; maxInFlight = Math.max(maxInFlight, inFlight)
      await new Promise((resolve) => setTimeout(resolve, 5))
      inFlight -= 1
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '全部采纳' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledTimes(2))
    expect(sin90Write.mock.calls.map((call) => call[0])).toEqual([
      { op: 'acceptProposal', id: 'p1' },
      { op: 'acceptProposal', id: 'p2' },
    ])
    expect(maxInFlight).toBe(1)
  })

  it('shows the plain delegation message for every permission-style refusal', async () => {
    for (const code of ['module_delegation_denied', 'presence_denied', 'presence_timeout', 'presence_unavailable']) {
      cleanup()
      today = { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] }
      sin90Write.mockResolvedValueOnce({ ok: false, status: 403, data: { error: { code, message: 'raw english' } } })
      render(<Sin90Page />)
      fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '一条' } })
      fireEvent.click(screen.getByRole('button', { name: '记下' }))
      expect(await screen.findByText('桌面还不能写入 Sin90。请在确认框里允许，然后再试一次。')).toBeInTheDocument()
      expect(screen.queryByText(/raw english/)).not.toBeInTheDocument()
    }
  })
})

describe('Sin90 three layers', () => {
  it('starts on Today and switches among the three tabs', async () => {
    render(<Sin90Page />)
    await screen.findByRole('tab', { name: '今天' })
    expect(screen.getByRole('tab', { name: '今天' })).toHaveAttribute('aria-selected', 'true')
    fireEvent.click(screen.getByRole('tab', { name: '方向' }))
    expect(await screen.findByText('人生系统')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('tab', { name: '节奏' }))
    expect(await screen.findByText('年度')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('tab', { name: '今天' }))
    expect(await screen.findByLabelText(/随手记/)).toBeInTheDocument()
  })

  it('opens the separate review view from the review button', async () => {
    render(<Sin90Page />)
    await screen.findByRole('button', { name: '复盘' })
    fireEvent.click(screen.getByRole('button', { name: '复盘' }))
    expect(await screen.findByText('最近的复盘')).toBeInTheDocument()
    expect(screen.getByLabelText('频率')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '今天' })).toHaveAttribute('aria-selected', 'false')
    expect(screen.getByRole('tab', { name: '方向' })).toHaveAttribute('aria-selected', 'false')
    expect(screen.getByRole('button', { name: '复盘' })).toHaveAttribute('aria-pressed', 'true')
    fireEvent.click(screen.getByRole('tab', { name: '方向' }))
    expect(await screen.findByText('人生系统')).toBeInTheDocument()
  })

  it('treats a weekly_review draft as this week’s review for summarize and the start guard', async () => {
    const period = isoWeekUTC(new Date())
    reviews = [
      { id: 'daily', kind: 'daily', period, status: 'draft', body: '' },
      { id: 'r1', kind: 'weekly_review', period, status: 'draft', body: '' },
    ]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '复盘' }))
    await screen.findByText('最近的复盘')
    expect(screen.getAllByRole('button', { name: '生成复盘建议' })).toHaveLength(1)
    expect(screen.getByRole('button', { name: '开始本周复盘' })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: '生成复盘建议' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'aiSummarize', reviewId: 'r1' }))
  })

  it('captures a quick note and completes a must-do item using the legal transition', async () => {
    today = { must_do: [task('t1', '写完方案')], deep_block: null, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '给同事回信' } })
    fireEvent.click(screen.getByRole('button', { name: '记下' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'capture', text: '给同事回信' }))
    const mustDo = screen.getByRole('heading', { name: '今天先做这三件' }).closest('section')
    expect(mustDo).not.toBeNull()
    fireEvent.click(within(mustDo as HTMLElement).getByRole('listitem', { name: '写完方案' }).querySelector('[aria-label="完成"]') as HTMLElement)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'transitionTask', id: 't1', to: 'done' }))
  })

  it('offers a demo language switch when the loaded template differs from the UI', async () => {
    dataStatus = { template: { id: 'graduate', lang: 'en', loaded_at: '2026-11-18T00:00:00Z', title: 'Graduate', guide: 'Guide' }, backups: [], counts: { areas: 1, directions: 1, tasks: 0, plans: 0, routines: 0 } }
    render(<Sin90Page />)
    const button = await screen.findByRole('button', { name: '换成 中文 版示范' })
    fireEvent.click(button)
    // Replaces all data, so it asks first like every other reset (#1917 M2).
    expect(await screen.findByText(/加载示范前会自动保存一份当前数据/)).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'dataReset', template: 'graduate', lang: 'zh' }))
  })

  it('places a must-do direction label below the full-width title', async () => {
    directions = [{ id: 'd1', area_id: null, title: '一个很长很长的方向名称', status: 'active', target_window: 'ongoing' }]
    today = { must_do: [task('t1', '必做事项标题')], deep_block: null, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    const mustDo = (await screen.findByRole('heading', { name: '今天先做这三件' })).closest('section')
    expect(mustDo).not.toBeNull()
    const row = within(mustDo as HTMLElement).getByRole('listitem', { name: '必做事项标题' })
    expect(within(row).getByText('一个很长很长的方向名称')).toHaveClass('sin90-task-direction')
    expect(row.querySelector('.sin90-task-direction')?.getAttribute('title')).toBe('一个很长很长的方向名称')
  })

  it('keeps area state read-only until edit is selected', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1, current_state: '偶尔散步', ideal_state: '规律运动' }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多运动', status: 'active', target_window: 'ongoing' }]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    expect(await screen.findByText('偶尔散步')).toBeInTheDocument()
    expect(screen.queryByLabelText('现在的状态')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '编辑' }))
    expect(screen.getByLabelText('现在的状态')).toHaveValue('偶尔散步')
    expect(screen.getByLabelText('想要的状态')).toHaveValue('规律运动')
  })

  it('uses clear placeholders where the server has no planning data', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多走路', status: 'active', target_window: 'ongoing' }]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    expect(await screen.findByText('三年目标：')).toBeInTheDocument()
    expect(screen.getByLabelText('三年目标').closest('details')).not.toHaveProperty('open', true)
    expect(screen.queryByText(/半马|40 周|300/)).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('tab', { name: '节奏' }))
    expect(await screen.findByText('年度')).toBeInTheDocument()
  })

  it('shows a three-year goal when the directions response contains one', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多走路', status: 'active', target_window: 'ongoing', goal_3y: '每年走 1000 公里' }]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    expect(await screen.findByText('每年走 1000 公里')).toBeInTheDocument()
    expect(screen.getByLabelText('三年目标').closest('details')).not.toHaveProperty('open', true)
  })

  it('saves an edited three-year goal through the registered write operation', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多走路', status: 'active', target_window: 'ongoing' }]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    fireEvent.click(await screen.findByText('编辑计划'))
    fireEvent.change(await screen.findByLabelText('三年目标'), { target: { value: '每周徒步一次' } })
    fireEvent.click(screen.getAllByRole('button', { name: '保存' }).at(-1)!)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'updateDirection', id: 'd1', goal3y: '每周徒步一次', goalFromYear: null }))
  })

  it('offers only same-direction plans at valid upper levels as parents', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多走路', status: 'active', target_window: 'ongoing' }]
    periodPlans = { period_plans: [
      { id: 'year1', direction_id: 'd1', kind: 'year', period: String(new Date().getFullYear()), target: '年度', metric: 'none', status: 'active' },
      { id: 'foreign', direction_id: 'd2', kind: 'year', period: String(new Date().getFullYear()), target: '别的方向', metric: 'none', status: 'active' },
      { id: 'half1', direction_id: 'd1', kind: 'half', period: `${new Date().getFullYear()}-H${new Date().getMonth() < 6 ? 1 : 2}`, target: '半年', metric: 'none', status: 'active' },
    ] }
    expect(readPeriodPlans(periodPlans)).toHaveLength(3)
    expect(legalPlanParents('quarter', `${new Date().getFullYear()}-Q${Math.floor(new Date().getMonth() / 3) + 1}`,  readPeriodPlans(periodPlans), 'd1')).toHaveLength(2)
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    fireEvent.click(await screen.findByText('编辑计划'))
    fireEvent.change(screen.getByLabelText('计划层级'), { target: { value: 'quarter' } })
    const parent = screen.getAllByRole('combobox')[1]!
    expect(within(parent).getByRole('option', { name: /年度/ })).toBeInTheDocument()
    expect(within(parent).getByRole('option', { name: /半年/ })).toBeInTheDocument()
    expect(within(parent).queryByRole('option', { name: /别的方向/ })).not.toBeInTheDocument()
  })

  it('shows real rhythm columns and a consecutive-miss risk marker', async () => {
    areas = [{ id: 'a1', title: '健康', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '多走路', status: 'active', target_window: 'ongoing' }]
    periodPlans = { period_plans: [{ id: 'p1', direction_id: 'd1', kind: 'month', period: '2026-11', target: '走路 20 次', metric: 'count', metric_target: 20, status: 'active' }] }
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '节奏' }))
    expect(await screen.findByText(/走路 20 次/)).toBeInTheDocument()
    expect(screen.getByText(/有风险/)).toBeInTheDocument()
    expect(screen.getByText('已连续 3 周未达标')).toBeInTheDocument()
    expect(document.querySelector('.sin90-rhythm-direction')).toBeInTheDocument()
    expect(document.querySelector('.sin90-rhythm-target')).toHaveClass('sin90-rhythm-target')
    expect(document.querySelector('.sin90-period-no-half .sin90-half-empty')).toBeInTheDocument()
  })

  it('saves review settings with PUT semantics through the dedicated write op', async () => {
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '复盘' }))
    fireEvent.change(await screen.findByLabelText('频率'), { target: { value: 'monthly' } })
    fireEvent.click(screen.getAllByRole('button', { name: '保存' }).at(-1)!)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'putReviewSettings', auto: true, cadence: 'monthly', weekday: 7, hour: 18 }))
  })

  it('offers to install the five systems when areas are empty', async () => {
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    expect(await screen.findByText('还没有人生系统')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /装上人生系统/ }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'installPack' }))
  })

  it('hides the seed triage direction and translates queued block status', async () => {
    const weekLabel = isoWeekUTC(new Date())
    areas = [{ id: 'a1', title: '工作', status: 'active', sort_key: 1 }]
    directions = [{ id: 'd1', area_id: 'a1', title: '交付', status: 'active', target_window: 'ongoing' }, { id: 'sin90-triage', area_id: null, title: '待定', status: 'active', target_window: 'n/a' }]
    tasks = [task('t1', '写方案')]
    weeks = [{ id: 'w1', status: 'planning', iso_week: weekLabel }]
    blocks = [{ id: 'b1', direction_id: 'd1', task_id: 't1', status: 'planned', planned_minutes: 40 }]
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('tab', { name: '方向' }))
    expect(await screen.findByText('交付')).toBeInTheDocument()
    expect(screen.queryByText('待定')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('tab', { name: '节奏' }))
    expect(await screen.findByText('排队中')).toBeInTheDocument()
    expect(screen.queryByText('planned')).not.toBeInTheDocument()
  })

  it('uses ErrorNotice when loading fails', async () => {
    failToday = true
    render(<Sin90Page />)
    expect(await screen.findByRole('alert')).toHaveTextContent('不可用')
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })
})

describe('Sin90 demo banner & data panel', () => {
  it('shows demo banner when template is present, requires confirmation before clearing', async () => {
    dataStatus = {
      template: {
        id: 'graduate',
        lang: 'zh',
        loaded_at: '2026-11-19 09:00',
        title: '示范：刚毕业的第一年',
        guide: '欢迎体验 Sin90 示范数据。',
      },
      backups: [],
      counts: { areas: 5, directions: 6, tasks: 7, plans: 10, routines: 2 },
    }
    render(<Sin90Page />)
    expect(await screen.findByText('你正在看示范数据：示范：刚毕业的第一年')).toBeInTheDocument()
    expect(screen.getByText('欢迎体验 Sin90 示范数据。')).toBeInTheDocument()

    // Click clear button on banner
    fireEvent.click(screen.getByRole('button', { name: '清空，从我自己开始' }))
    expect(await screen.findByText(/清空前会自动保存一份当前数据/)).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()

    // Confirm
    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'dataReset' }))
  })

  it('dismisses demo banner on "Got it" and persists state to localStorage', async () => {
    dataStatus = {
      template: {
        id: 'graduate',
        lang: 'zh',
        loaded_at: '2026-11-19 09:00',
        title: '示范：刚毕业的第一年',
        guide: '欢迎体验 Sin90 示范数据。',
      },
      backups: [],
      counts: { areas: 5, directions: 6, tasks: 7, plans: 10, routines: 2 },
    }
    render(<Sin90Page />)
    expect(await screen.findByText('你正在看示范数据：示范：刚毕业的第一年')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '知道了' }))
    await waitFor(() => {
      expect(screen.queryByText('你正在看示范数据：示范：刚毕业的第一年')).not.toBeInTheDocument()
    })
    expect(window.localStorage.getItem('sin90:demo-banner-dismissed')).toBe('1')
  })

  it('data panel lists backups and triggers dataRestoreBackup after confirmation', async () => {
    dataStatus = {
      template: null,
      backups: [{ name: 'auto-20261119-01.json', at: '2026-11-19 10:00:00', bytes: 2048 }],
      counts: { areas: 5, directions: 4, tasks: 3, plans: 2, routines: 1 },
    }
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '数据' }))

    expect(await screen.findByText('Sin90 数据管理')).toBeInTheDocument()
    expect(screen.getByText(/5 个系统 · 4 个方向 · 2 条计划 · 3 个任务/)).toBeInTheDocument()
    expect(screen.getByText('当前为个人数据（非示范）')).toBeInTheDocument()
    expect(screen.getByText('auto-20261119-01.json')).toBeInTheDocument()

    // Click restore
    fireEvent.click(screen.getByRole('button', { name: '恢复到这个时间点' }))
    expect(await screen.findByText(/确定要恢复备份「auto-20261119-01.json」吗/)).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()

    // Confirm
    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'dataRestoreBackup', name: 'auto-20261119-01.json' }))
  })

  it('data panel triggers export and import IPCs', async () => {
    dataStatus = {
      template: null,
      backups: [],
      counts: { areas: 0, directions: 0, tasks: 0, plans: 0, routines: 0 },
    }
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '数据' }))

    // Export
    fireEvent.click(await screen.findByRole('button', { name: '导出备份' }))
    await waitFor(() => expect(sin90ExportToFile).toHaveBeenCalled())

    // Import
    fireEvent.click(screen.getByRole('button', { name: '从文件恢复' }))
    expect(await screen.findByText(/确定要从所选文件恢复吗/)).toBeInTheDocument()
    expect(sin90ImportFromFile).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90ImportFromFile).toHaveBeenCalled())
  })

  it('data panel supports loading demo with language and clearing to empty', async () => {
    dataStatus = {
      template: null,
      backups: [],
      counts: { areas: 0, directions: 0, tasks: 0, plans: 0, routines: 0 },
    }
    render(<Sin90Page />)
    fireEvent.click(await screen.findByRole('button', { name: '数据' }))

    // Load demo
    fireEvent.click(await screen.findByRole('button', { name: '加载示范数据' }))
    expect(await screen.findByText(/确定要加载示范数据吗/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'dataReset', template: 'graduate', lang: 'zh' }))

    // Clear to empty
    fireEvent.click(screen.getByRole('button', { name: '清空成空白' }))
    expect(await screen.findByText(/确定要清空为全新空白吗/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'dataReset' }))
  })
})


function cardByHeading(name: string) {
  const section = screen.getByRole('heading', { name }).closest('section')
  if (!section) throw new Error(name)
  return section
}
function isBefore(earlier: Element, later: Element) {
  return Boolean(earlier.compareDocumentPosition(later) & Node.DOCUMENT_POSITION_FOLLOWING)
}
function completedRegion() {
  return screen.queryByRole('region', { name: '已完成' }) ?? screen.getByRole('region', { name: '本周完成素材' })
}
function priorityCounts() {
  return within(screen.getByRole('region', { name: '优先级四象限' })).getByRole('list', { name: '优先级四象限' })
}
function countValue(label: string) {
  const item = [...priorityCounts().querySelectorAll(':scope > li')].find((node) => node.querySelector('span')?.textContent === label)
  if (!item) throw new Error(label)
  return item.querySelector('strong')?.textContent
}
function evidence(taskId: string, title: string, completedAt: string): CompletionEvidence {
  return { task_id: taskId, title, completed_at: completedAt, quadrant: 'do_first', note: null }
}

describe('Sin90 today one screen', () => {
  it('shows capture, focus, quadrants, unevaluated work and overview together', async () => {
    directions = [{ id: 'd1', title: '产品', status: 'active', target_window: 'ongoing' }]
    tasks = [task('t1', '写完方案'), task('t2', '访谈用户', 'backlog')]
    today = { must_do: [task('t1', '写完方案')], deep_block: null, inbox: [task('t2', '访谈用户', 'backlog')], carry_over_candidates: [] }
    render(<Sin90Page />)
    const capture = await screen.findByLabelText(/随手记/)
    expect(screen.queryByRole('tablist', { name: '今天视图' })).not.toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '今日概览' })).not.toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '四象限' })).not.toBeInTheDocument()
    await screen.findByRole('region', { name: '重要 · 紧急' })
    const focus = screen.getByRole('heading', { name: '下一段专注' })
    const board = screen.getByRole('region', { name: '优先级四象限' })
    const unassessed = screen.getByRole('region', { name: '未评估' })
    const briefing = screen.getByRole('heading', { name: '今日简报' })
    const mustDo = screen.getByRole('heading', { name: '今天先做这三件' })
    const week = screen.getByRole('heading', { name: '本周节奏' })
    const directionsHeading = screen.getByRole('heading', { name: '方向' })
    expect(briefing.closest('.sin90-cols2')).toBe(mustDo.closest('.sin90-cols2'))
    expect(isBefore(briefing, capture)).toBe(true)
    expect(isBefore(mustDo, capture)).toBe(true)
    expect(isBefore(capture, focus)).toBe(true)
    expect(isBefore(focus, board)).toBe(true)
    expect(isBefore(board, week)).toBe(true)
    expect(isBefore(unassessed, week)).toBe(true)
    expect(isBefore(completedRegion(), week)).toBe(true)
    expect(week.closest('.sin90-cols2')).toBe(directionsHeading.closest('.sin90-cols2'))
    expect(week.closest('.sin90-stack')).toBeNull()
    for (const name of ['重要 · 紧急', '重要 · 不紧急', '不重要 · 紧急', '不重要 · 不紧急']) {
      expect(within(board).getByRole('region', { name })).toBeInTheDocument()
    }
    expect(within(unassessed).getAllByText('写完方案')).toHaveLength(1)
    expect(within(unassessed).getAllByText('访谈用户')).toHaveLength(1)
    for (const title of ['本周节奏', '方向']) expect(screen.getAllByText(title).length).toBeGreaterThan(0)
    expect(screen.getByRole('button', { name: '看本周' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '重新评估优先级' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '开始评估' })).not.toBeInTheDocument()
    expect(screen.queryByLabelText('可选背景')).not.toBeInTheDocument()
    expect(screen.queryByLabelText(/评估建议/)).not.toBeInTheDocument()
    expect(screen.getByText(/当前模块未提供优先级评估/)).toBeInTheDocument()
    const catalog = screen.getByRole('region', { name: '全部任务' })
    expect(isBefore(directionsHeading, catalog)).toBe(true)
    expect(within(catalog).getByRole('button', { name: /全部任务 · 2/ })).toHaveAttribute('aria-expanded', 'false')
    expect(within(catalog).getByText(/创建日期 —/)).toBeInTheDocument()
    expect(within(catalog).queryByRole('list')).not.toBeInTheDocument()
    expect(getPaths.filter((path) => path === '/api/v1/sin90/tasks')).toHaveLength(1)
    expect(sin90Write).not.toHaveBeenCalled()
  })

  it('puts today’s briefing and must-do side by side', async () => {
    today = { must_do: [task('t1', '写完方案')], deep_block: null, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    const briefing = await screen.findByRole('heading', { name: '今日简报' })
    const mustDo = screen.getByRole('heading', { name: '今天先做这三件' })
    const row = briefing.closest('.sin90-cols2')
    expect(row).not.toBeNull()
    expect(mustDo.closest('.sin90-cols2')).toBe(row)
    expect(row?.children).toHaveLength(2)
    expect(isBefore(briefing, screen.getByLabelText(/随手记/))).toBe(true)
  })

  it('keeps the capture draft while moving across direction, rhythm and today', async () => {
    render(<Sin90Page />)
    fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '待整理的上下文' } })
    fireEvent.click(screen.getByRole('tab', { name: '方向' }))
    fireEvent.click(screen.getByRole('tab', { name: '节奏' }))
    fireEvent.click(screen.getByRole('tab', { name: '今天' }))
    expect(screen.getByLabelText(/随手记/)).toHaveValue('待整理的上下文')
    expect(screen.getByRole('region', { name: '优先级四象限' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: '下一段专注' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: '今天先做这三件' })).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()
  })

  it('completes an unevaluated backlog task without notes or AI', async () => {
    today = { must_do: [], deep_block: null, inbox: [task('t2', '访谈用户', 'backlog')], carry_over_candidates: [] }
    render(<Sin90Page />)
    const row = await within(await screen.findByRole('region', { name: '未评估' })).findByRole('listitem', { name: '访谈用户' })
    const done = within(row).getByRole('button', { name: '完成' })
    await waitFor(() => expect(done).toBeEnabled())
    fireEvent.click(done)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledTimes(3))
    expect(sin90Write.mock.calls.map(([body]) => body)).toEqual([
      { op: 'transitionTask', id: 't2', to: 'planned' },
      { op: 'transitionTask', id: 't2', to: 'in_progress' },
      { op: 'transitionTask', id: 't2', to: 'done' },
    ])
    expect(sin90Write.mock.calls.some(([body]) => body['op'] === 'evaluatePriority')).toBe(false)
  })

  it('lets an unevaluated task choose a quadrant and leaves classified tasks read-only', async () => {
    tasks = [task('t1', '写完方案'), task('t2', '访谈用户', 'backlog')]
    today = { must_do: [task('t1', '写完方案')], deep_block: null, inbox: [task('t2', '访谈用户', 'backlog')], carry_over_candidates: [] }
    const ai = { quadrant: 'do_first', rationale: '今天交付', importance: 'high', urgency: 'high', evaluated_at: '2026-11-24T00:00:00Z' }
    const human = { quadrant: 'schedule', rationale: '先访谈再交付' }
    priorities['/api/v1/sin90/tasks/t1/priority'] = { task_id: 't1', evaluation_status: 'evaluated', ai, human_override: human, effective: human }
    priorities['/api/v1/sin90/tasks/t2/priority'] = { task_id: 't2', evaluation_status: 'unevaluated', ai: null, human_override: null, effective: null }
    render(<Sin90Page />)
    const classified = within(await screen.findByRole('region', { name: '重要 · 不紧急' })).getByRole('listitem', { name: '写完方案' })
    expect(within(classified).getByRole('button', { name: '完成' })).toBeInTheDocument()
    expect(within(classified).getByText('写完方案')).toBeInTheDocument()
    expect(within(classified).getByText('你已归类')).toBeInTheDocument()
    expect(within(classified).queryByText('系统判断')).not.toBeInTheDocument()
    expect(classified.querySelector('select, textarea, input, summary')).toBeNull()
    expect(within(classified).queryByRole('button', { name: '保存我的判断' })).not.toBeInTheDocument()
    expect(within(classified).queryByRole('button', { name: '清除我的判断' })).not.toBeInTheDocument()
    const pending = within(screen.getByRole('region', { name: '未评估' })).getByRole('listitem', { name: '访谈用户' })
    const picker = within(pending).getByLabelText('手动选择象限')
    await waitFor(() => expect(picker).toBeEnabled())
    fireEvent.change(picker, { target: { value: 'do_first' } })
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'overridePriority', id: 't2', quadrant: 'do_first', rationale: '' }))
    expect(sin90Write.mock.calls.some(([body]) => body['op'] === 'evaluatePriority')).toBe(false)
  })
})


describe('Sin90 priority counts', () => {
  const labels = ['重要 · 紧急', '重要 · 不紧急', '不重要 · 紧急', '不重要 · 不紧急', '未评估', '本周已完成']

  function boardTasks() {
    tasks = [
      task('a', '甲'), task('a', '甲-重复'), task('b', '乙'), task('c', '丙', 'backlog'), task('d', '丁', 'backlog'),
      task('e', '戊', 'done'), task('g', '庚', 'dropped'),
    ]
    today = {
      must_do: [task('a', '甲'), task('b', '乙')],
      deep_block: null,
      inbox: [task('c', '丙', 'backlog'), task('a', '甲')],
      carry_over_candidates: [task('d', '丁', 'backlog'), task('e', '戊', 'done')],
    }
    const ai = (quadrant: string) => ({ quadrant, importance: 'high', urgency: 'high', rationale: '依据', evaluated_at: '2026-11-24T00:00:00Z' })
    for (const [id, quadrant] of [['a', 'do_first'], ['b', 'schedule'], ['e', 'do_first'], ['g', 'delegate']] as const) {
      priorities[`/api/v1/sin90/tasks/${id}/priority`] = { task_id: id, evaluation_status: 'evaluated', ai: ai(quadrant), human_override: null, effective: ai(quadrant) }
    }
    priorities['/api/v1/sin90/tasks/c/priority'] = { task_id: 'c', evaluation_status: 'unevaluated', ai: null, human_override: null, effective: null }
    completionDraft = { completed_tasks: [
      evidence('e', '戊', '2026-11-24T00:00:00Z'),
      evidence('e', '戊', '2026-11-24T01:00:00Z'),
      evidence('f', '己', '2026-11-24T02:00:00Z'),
    ] }
  }

  it('shows six counts after the title, dedupes tasks, and follows the same lists', async () => {
    const priorityBoardCss = readFileSync('src/renderer/pages/sin90/sin90.css', 'utf8')
    const rule = priorityBoardCss.match(/\.sin90-priority-counts\s*\{[^}]+\}/)?.[0] ?? ''
    const itemRule = priorityBoardCss.match(/\.sin90-priority-counts li\s*\{[^}]+\}/)?.[0] ?? ''
    expect(rule).toMatch(/display:\s*flex/)
    expect(rule).toMatch(/flex-direction:\s*row/)
    expect(rule).toMatch(/flex-wrap:\s*wrap/)
    expect(itemRule).toMatch(/white-space:\s*nowrap/)
    let release!: () => void
    holdBoard = new Promise((resolve) => { release = resolve })
    boardTasks()
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'transitionTask' && body['id'] === 'b' && body['to'] === 'done') {
        tasks = [task('a', '甲'), task('c', '丙', 'backlog'), task('d', '丁', 'backlog'), task('e', '戊', 'done'), task('g', '庚', 'dropped')]
        today = { must_do: [task('a', '甲'), task('b', '乙', 'done')], deep_block: null, inbox: [task('c', '丙', 'backlog')], carry_over_candidates: [task('d', '丁', 'backlog')] }
        completionDraft = { completed_tasks: [
          evidence('e', '戊', '2026-11-24T00:00:00Z'),
          evidence('e', '戊', '2026-11-24T01:00:00Z'),
          evidence('f', '己', '2026-11-24T02:00:00Z'),
          evidence('b', '乙', '2026-11-24T03:00:00Z'),
          evidence('b', '乙', '2026-11-24T04:00:00Z'),
        ] }
      }
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    const board = await screen.findByRole('region', { name: '优先级四象限' })
    expect(board.querySelector('h2')?.nextElementSibling).toBe(priorityCounts())
    expect(within(priorityCounts()).getAllByRole('listitem').map((item) => item.querySelector('span')?.textContent)).toEqual(labels)
    expect(labels.map(countValue)).toEqual(['—', '—', '—', '—', '—', '—'])
    release()
    await waitFor(() => expect(labels.map(countValue)).toEqual(['1', '1', '0', '0', '2', '2']))
    expect(within(screen.getByRole('region', { name: '重要 · 紧急' })).getAllByRole('listitem')).toHaveLength(1)
    expect(within(screen.getByRole('region', { name: '重要 · 不紧急' })).getAllByRole('listitem')).toHaveLength(1)
    expect(within(screen.getByRole('region', { name: '未评估' })).getAllByRole('listitem')).toHaveLength(2)
    expect(within(screen.getByRole('region', { name: '已完成' })).getAllByRole('listitem')).toHaveLength(3)
    const row = within(screen.getByRole('region', { name: '重要 · 不紧急' })).getByRole('listitem', { name: '乙' })
    fireEvent.click(within(row).getByRole('button', { name: '完成' }))
    await waitFor(() => expect(labels.map(countValue)).toEqual(['1', '0', '0', '0', '2', '3']))
    expect(within(screen.getByRole('region', { name: '已完成' })).getAllByRole('listitem')).toHaveLength(5)
    expect(within(screen.getByRole('region', { name: '重要 · 不紧急' })).queryByRole('listitem', { name: '乙' })).not.toBeInTheDocument()
  })

  it('shows an em dash when this week’s completions are unavailable and zero when the week is empty', async () => {
    boardTasks()
    completionDraft = {}
    render(<Sin90Page />)
    await waitFor(() => expect(countValue('未评估')).toBe('2'))
    expect(countValue('本周已完成')).toBe('—')
    expect(screen.getByText('当前模块未提供完成证据。')).toBeInTheDocument()
    cleanup()
    completionDraft = { completed_tasks: [] }
    render(<Sin90Page />)
    await waitFor(() => expect(countValue('本周已完成')).toBe('0'))
    expect(screen.getByText('本周暂无完成事件。')).toBeInTheDocument()
  })
})

describe('Sin90 loop desktop contract', () => {
  it('shows a completed record read-only on today and still edits the note on review', async () => {
    const completed: CompletionEvidence = { task_id: 't1', title: '写完方案', completed_at: '2026-11-24T00:00:00Z', quadrant: 'schedule', note: '得到用户反馈' }
    completionDraft = { completed_tasks: [completed] }
    tasks = [task('t1', '写完方案', 'done')]
    today = { must_do: [task('t1', '写完方案', 'done')], deep_block: null, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    const done = await screen.findByRole('region', { name: '已完成' })
    const toggle = await within(done).findByRole('button', { name: /写完方案/ })
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(within(done).queryByText('得到用户反馈')).not.toBeInTheDocument()
    fireEvent.click(toggle)
    expect(within(done).getByText(/完成于/)).toBeInTheDocument()
    expect(within(done).getByText(/完成时分类/)).toBeInTheDocument()
    expect(within(done).getByText('得到用户反馈')).toBeInTheDocument()
    expect(within(done).queryByLabelText('完成备注')).not.toBeInTheDocument()
    expect(within(done).queryByRole('button', { name: '保存备注' })).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '复盘' }))
    const material = await screen.findByRole('region', { name: '本周完成素材' })
    fireEvent.change(within(material).getByLabelText('完成备注'), { target: { value: '补充访谈结论' } })
    fireEvent.click(within(material).getByRole('button', { name: '保存备注' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'completionNote', id: 't1', note: '补充访谈结论' }))
  })

  it('completes without a note, enriches the same weekly event and changes plans only on acceptance', async () => {
    const completed: CompletionEvidence = { task_id: 't1', title: '写完方案', completed_at: '2026-11-24T00:00:00Z', quadrant: null, note: null }
    tasks = [task('t1', '写完方案')]
    completionDraft = { completed_tasks: [] }
    today = { must_do: [task('t1', '写完方案')], deep_block: null, inbox: [], carry_over_candidates: [] }
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'transitionTask' && body['to'] === 'done') {
        tasks = [task('t1', '写完方案', 'done')]
        today = { must_do: [task('t1', '写完方案', 'done')], deep_block: null, inbox: [], carry_over_candidates: [] }
        completionDraft = { completed_tasks: [completed] }
      }
      if (body['op'] === 'completionNote') { completed.note = String(body['note']); today = { ...(today as Record<string, unknown>) } }
      if (body['op'] === 'createWeeklyReview') reviews = [{ id: 'r1', kind: 'weekly', period: isoWeekUTC(new Date()), status: 'draft', body: '' }]
      if (body['op'] === 'aiSummarize') proposals = [{ id: 'p1', status: 'pending', source: 'local_brain', ops: [{ op: 'reorder_week_tasks', week_id: 'w1', task_ids: ['t2'] }] }]
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    const openRow = await within(await screen.findByRole('region', { name: '未评估' })).findByRole('listitem', { name: '写完方案' })
    const finish = within(openRow).getByRole('button', { name: '完成' })
    await waitFor(() => expect(finish).toBeEnabled())
    fireEvent.click(finish)
    const done = await screen.findByRole('region', { name: '已完成' })
    const toggle = await within(done).findByRole('button', { name: /写完方案/ })
    fireEvent.click(toggle)
    expect(within(done).getByText(/完成时分类/)).toBeInTheDocument()
    expect(within(done).queryByText('尚无备注，不推断成效。')).not.toBeInTheDocument()
    expect(within(done).queryByLabelText('完成备注')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '复盘' }))
    const material = await screen.findByRole('region', { name: '本周完成素材' })
    expect(within(material).getByText('尚无备注，不推断成效。')).toBeInTheDocument()
    fireEvent.change(within(material).getByLabelText('完成备注'), { target: { value: '得到用户反馈' } })
    fireEvent.click(within(material).getByRole('button', { name: '保存备注' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'completionNote', id: 't1', note: '得到用户反馈' }))
    expect(within(material).getAllByRole('article')).toHaveLength(1)
    expect(await within(material).findByText('得到用户反馈', { selector: 'p' })).toBeInTheDocument()
    expect(sin90Write.mock.calls.map(([body]) => body['op'])).toEqual(['transitionTask', 'completionNote'])
    fireEvent.click(screen.getByRole('button', { name: '开始本周复盘' }))
    const summarize = await screen.findByRole('button', { name: '生成复盘建议' })
    await waitFor(() => expect(summarize).toBeEnabled())
    fireEvent.click(summarize)
    await screen.findByRole('button', { name: '采纳' })
    expect(sin90Write.mock.calls.map(([body]) => body['op'])).toEqual(['transitionTask', 'completionNote', 'createWeeklyReview', 'aiSummarize'])
    fireEvent.click(screen.getByRole('button', { name: '采纳' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'acceptProposal', id: 'p1' }))
    fireEvent.click(screen.getByRole('tab', { name: '今天' }))
    const finishedRow = within(cardByHeading('今天先做这三件')).getByRole('listitem', { name: '写完方案' })
    expect(within(finishedRow).getByRole('button', { name: '已完成' })).toBeDisabled()
  })

  it('keeps overview actions beside the quadrants when writing is unavailable', async () => {
    keyAvailable = false
    today = { must_do: [task('t1', '写完方案', 'planned')], deep_block: { id: 'b1', task_id: 't1', direction_id: 'd1', status: 'planned', planned_minutes: 90 }, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    await screen.findByRole('heading', { name: '今天先做这三件' })
    const overviewRow = within(cardByHeading('今天先做这三件')).getByRole('listitem', { name: '写完方案' })
    expect(screen.getByRole('region', { name: '优先级四象限' })).toBeInTheDocument()
    expect(within(overviewRow).getByRole('button', { name: '完成' })).toBeDisabled()
    expect(screen.getByText(/当前模块未提供优先级评估/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '重新评估优先级' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '开始专注' })).toBeDisabled()
    expect(within(overviewRow).getByLabelText('更多任务操作')).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()
  })

  it('evaluates only the captured task when capture returns its id', async () => {
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'capture') return { ok: true, status: 201, data: { id: 'task-captured', title: '给同事回信', status: 'backlog' } }
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '给同事回信' } })
    fireEvent.click(screen.getByRole('button', { name: '记下' }))
    await waitFor(() => expect(sin90Write.mock.calls.map(([body]) => body)).toEqual([
      { op: 'capture', text: '给同事回信' },
      { op: 'evaluatePriority', id: 'task-captured' },
    ]))
    expect(screen.getByLabelText(/随手记/)).toHaveValue('')
  })

  it('submits capture with enter and skips evaluation when there is no task id', async () => {
    render(<Sin90Page />)
    const field = await screen.findByLabelText(/随手记/)
    fireEvent.change(field, { target: { value: '给同事回信' } })
    fireEvent.submit(field.closest('form') as HTMLFormElement)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'capture', text: '给同事回信' }))
    expect(sin90Write.mock.calls.some(([body]) => body['op'] === 'evaluatePriority')).toBe(false)
    expect(screen.getByLabelText(/随手记/)).toHaveValue('')
  })

  it('keeps the draft when capture fails and does not evaluate everything', async () => {
    sin90Write.mockResolvedValueOnce({ ok: false, status: 500, data: { error: { message: '保存失败' } } })
    render(<Sin90Page />)
    fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '给同事回信' } })
    fireEvent.click(screen.getByRole('button', { name: '记下' }))
    expect(await screen.findByText('保存失败')).toBeInTheDocument()
    expect(screen.getByLabelText(/随手记/)).toHaveValue('给同事回信')
    expect(sin90Write).toHaveBeenCalledTimes(1)
    expect(sin90Write.mock.calls.some(([body]) => body['op'] === 'evaluatePriority')).toBe(false)
  })

  it('keeps the captured task when evaluation of that task fails', async () => {
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'capture') {
        today = { must_do: [], deep_block: null, inbox: [task('task-captured', '给同事回信', 'backlog')], carry_over_candidates: [] }
        return { ok: true, status: 201, data: { id: 'task-captured' } }
      }
      return { ok: false, status: 503, data: { error: { message: '模型不可用' } } }
    })
    render(<Sin90Page />)
    fireEvent.change(await screen.findByLabelText(/随手记/), { target: { value: '给同事回信' } })
    fireEvent.click(screen.getByRole('button', { name: '记下' }))
    await waitFor(() => expect(sin90Write.mock.calls.map(([body]) => body['op'])).toEqual(['capture', 'evaluatePriority']))
    expect(sin90Write.mock.calls[1]?.[0]).toEqual({ op: 'evaluatePriority', id: 'task-captured' })
    expect(sin90Write.mock.calls.filter(([body]) => body['op'] === 'evaluatePriority')).toHaveLength(1)
    expect(await screen.findByText('模型不可用')).toBeInTheDocument()
    expect(await within(screen.getByRole('region', { name: '未评估' })).findByText('给同事回信')).toBeInTheDocument()
    expect((screen.getByLabelText(/随手记/) as HTMLInputElement).value).toBe('')
  })
})

it('keeps focus, more task actions and classification proposals on the today screen', async () => {
  today = { must_do: [task('t1', '写完方案', 'planned')], deep_block: { id: 'b1', task_id: 't1', direction_id: 'd1', status: 'planned', planned_minutes: 90 }, inbox: [task('t2', '访谈用户', 'backlog')], carry_over_candidates: [] }
  proposals = [{ id: 'p1', status: 'pending', source: 'local_brain', ops: [{ op: 'assign_task_direction', task_id: 't2', direction_id: 'd1' }] }]
  render(<Sin90Page />)
  await screen.findByRole('region', { name: '未评估' })
  expect(screen.getByRole('heading', { name: '下一段专注' })).toBeInTheDocument()
  const row = within(cardByHeading('今天先做这三件')).getByRole('listitem', { name: '写完方案' })
  fireEvent.click(within(row).getByLabelText('更多任务操作'))
  fireEvent.click(within(row).getByRole('button', { name: '开始' }))
  await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'transitionTask', id: 't1', to: 'in_progress' }))
  await waitFor(() => expect(screen.getByRole('button', { name: '开始专注' })).toBeEnabled())
  fireEvent.click(screen.getByRole('button', { name: '开始专注' }))
  await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'transitionBlock', id: 'b1', to: 'started' }))
  const catalog = screen.getByRole('region', { name: '全部任务' })
  expect(within(catalog).getByRole('button', { name: /全部任务/ })).toHaveAttribute('aria-expanded', 'false')
  expect(isBefore(cardByHeading('AI 已经分好'), catalog)).toBe(true)
  fireEvent.click(screen.getByRole('button', { name: '逐条看看' }))
  const accept = await screen.findByRole('button', { name: '采纳' })
  await waitFor(() => expect(accept).toBeEnabled())
  fireEvent.click(accept)
  await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'acceptProposal', id: 'p1' }))
})

describe('Sin90 full task inbox', () => {
  function day(iso: string, locale: string) {
    return new Intl.DateTimeFormat(locale, { year: 'numeric', month: 'numeric', day: 'numeric' }).format(Date.parse(iso))
  }

  it('shows status totals and exports the whole database with the archive collapsed', async () => {
    tasks = [task('a', '安排中的任务', 'planned'), task('b', '做完的任务', 'done')]
    sin90ExportToFile.mockResolvedValue({ ok: true, status: 200, data: { path: '/backup/sin90.json' } })
    render(<Sin90Page />)
    const region = await screen.findByRole('region', { name: '全部任务' })
    const archive = within(region)
    expect(await archive.findByText('待办 1')).toBeInTheDocument()
    expect(archive.getByText('已完成 1')).toBeInTheDocument()
    fireEvent.click(archive.getByRole('button', { name: '导出完整备份' }))
    expect(await archive.findByText('备份已保存到 /backup/sin90.json')).toBeInTheDocument()
    expect(sin90ExportToFile).toHaveBeenCalledTimes(1)
    expect(archive.queryByRole('list')).not.toBeInTheDocument()
  })

  it('pages the shared task list by created time, ten at a time', async () => {
    tasks = Array.from({ length: 11 }, (_, index) => {
      const dayNum = String(index + 1).padStart(2, '0')
      const status = index === 10 ? 'done' : index % 2 === 0 ? 'backlog' : 'planned'
      return task(`t${dayNum}`, `任务${dayNum}`, status, `2026-01-${dayNum}T00:00:00Z`)
    })
    today = { must_do: [], deep_block: null, inbox: [task('t02', '任务02', 'planned')], carry_over_candidates: [] }
    render(<Sin90Page />)
    const catalog = await screen.findByRole('region', { name: '全部任务' })
    const toggle = within(catalog).getByRole('button', { name: /全部任务 · 11/ })
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(within(catalog).getByText(`全部状态 · 创建日期 ${day('2026-01-01T00:00:00Z', 'zh')} – ${day('2026-01-11T00:00:00Z', 'zh')}`)).toBeInTheDocument()
    expect(within(catalog).queryByRole('list')).not.toBeInTheDocument()
    expect(getPaths.filter((path) => path === '/api/v1/sin90/tasks')).toHaveLength(1)
    fireEvent.click(toggle)
    const items = within(catalog).getAllByRole('listitem')
    expect(items).toHaveLength(10)
    expect(items[0]).toHaveAccessibleName('任务11')
    expect(within(items[0]).getByText('已完成')).toBeInTheDocument()
    expect(within(items[0]).getByText(day('2026-01-11T00:00:00Z', 'zh'))).toBeInTheDocument()
    expect(within(catalog).queryByRole('listitem', { name: '任务01' })).not.toBeInTheDocument()
    expect(within(catalog).getByText('第 1 页，共 2 页')).toBeInTheDocument()
    expect(within(catalog).getByRole('button', { name: '上一页' })).toBeDisabled()
    fireEvent.click(within(catalog).getByRole('button', { name: '下一页' }))
    expect(within(catalog).getByRole('listitem', { name: '任务01' })).toBeInTheDocument()
    expect(within(catalog).getByText('待办')).toBeInTheDocument()
    expect(within(catalog).getAllByRole('listitem')).toHaveLength(1)
    expect(within(catalog).getByText('第 2 页，共 2 页')).toBeInTheDocument()
    expect(within(catalog).getByRole('button', { name: '下一页' })).toBeDisabled()
    fireEvent.click(within(catalog).getByRole('button', { name: '上一页' }))
    expect(within(catalog).getByRole('listitem', { name: '任务11' })).toBeInTheDocument()
    expect(getPaths.filter((path) => path === '/api/v1/sin90/tasks')).toHaveLength(1)
  })

  it('shows an empty first page when the module returns no tasks', async () => {
    render(<Sin90Page />)
    const catalog = await screen.findByRole('region', { name: '全部任务' })
    fireEvent.click(within(catalog).getByRole('button', { name: /全部任务 · 0/ }))
    expect(within(catalog).getByText('暂时没有内容。')).toBeInTheDocument()
    expect(within(catalog).getByText('第 1 页，共 1 页')).toBeInTheDocument()
    expect(within(catalog).getByRole('button', { name: '上一页' })).toBeDisabled()
    expect(within(catalog).getByRole('button', { name: '下一页' })).toBeDisabled()
  })

  it('keeps the unsupported state when the module has no task list, and reloads after a save', async () => {
    failTasks = true
    today = { must_do: [task('t1', '写完方案', 'backlog')], deep_block: null, inbox: [task('t2', '访谈用户', 'backlog')], carry_over_candidates: [] }
    proposals = [{ id: 'p1', status: 'pending', source: 'local_brain', ops: [{ op: 'assign_task_direction', task_id: 't2', direction_id: 'd1' }] }]
    render(<Sin90Page />)
    const missing = await screen.findByRole('region', { name: '全部任务' })
    expect(within(missing).getByRole('button', { name: /全部任务 · —/ })).toBeInTheDocument()
    expect(within(missing).getByText('当前模块未提供全部任务。')).toBeInTheDocument()
    fireEvent.click(within(missing).getByRole('button', { name: /全部任务/ }))
    expect(within(missing).queryByRole('list')).not.toBeInTheDocument()
    expect(within(missing).queryByText('暂时没有内容。')).not.toBeInTheDocument()
    expect(await screen.findByRole('region', { name: '未评估' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '逐条看看' })).toBeInTheDocument()
    cleanup()
    failTasks = false
    tasks = [task('old', '旧任务', 'backlog', '2026-01-01T00:00:00Z')]
    today = { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] }
    proposals = []
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'capture') {
        tasks = [
          task('old', '旧任务', 'backlog', '2026-01-01T00:00:00Z'),
          task('new', '新任务', 'planned', '2026-06-01T00:00:00Z'),
        ]
        today = { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] }
        return { ok: true, status: 201, data: { id: 'new' } }
      }
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    expect(await screen.findByRole('button', { name: /全部任务 · 1/ })).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText(/随手记/), { target: { value: '新任务' } })
    fireEvent.click(screen.getByRole('button', { name: '记下' }))
    const toggle = await screen.findByRole('button', { name: /全部任务 · 2/ })
    fireEvent.click(toggle)
    const reloaded = screen.getByRole('region', { name: '全部任务' })
    expect(within(reloaded).getAllByRole('listitem')[0]).toHaveAccessibleName('新任务')
    expect(within(within(reloaded).getByRole('listitem', { name: '新任务' })).getByText('待办')).toBeInTheDocument()
    expect(within(reloaded).getByText(day('2026-06-01T00:00:00Z', 'zh'))).toBeInTheDocument()
  })

  it('uses the same inbox words in English and Thai', async () => {
    tasks = [task('t1', 'Write spec', 'done', '2026-04-02T00:00:00Z')]
    const cases = [
      ['en', 'All tasks', /All tasks · 1/, 'Page 1 of 1', 'Previous', 'Next', 'Done'],
      ['th', 'งานทั้งหมด', /งานทั้งหมด · 1/, 'หน้า 1 จาก 1', 'ก่อนหน้า', 'ถัดไป', 'เสร็จแล้ว'],
    ] as const
    for (const [locale, region, title, page, prev, next, status] of cases) {
      cleanup()
      setLocale(locale)
      render(<Sin90Page />)
      const catalog = await screen.findByRole('region', { name: region })
      fireEvent.click(within(catalog).getByRole('button', { name: title }))
      const row = within(catalog).getByRole('listitem', { name: 'Write spec' })
      expect(within(catalog).getByText(page)).toBeInTheDocument()
      expect(within(catalog).getByRole('button', { name: prev })).toBeDisabled()
      expect(within(catalog).getByRole('button', { name: next })).toBeDisabled()
      expect(within(row).getByText(status)).toBeInTheDocument()
      expect(within(row).getByText(day('2026-04-02T00:00:00Z', locale))).toBeInTheDocument()
    }
  })
})

describe('Sin90 schedule the next focus block', () => {
  const product = { id: 'd1', title: '产品', status: 'active', target_window: 'ongoing' }

  async function openSchedule() {
    await screen.findByRole('heading', { name: '下一段专注' })
    const card = cardByHeading('下一段专注')
    const open = within(card).getByRole('button', { name: '安排专注' })
    expect(open).toHaveTextContent('安排专注')
    expect(open.querySelector('svg')).toBeTruthy()
    await waitFor(() => expect(open).toBeEnabled())
    fireEvent.click(open)
    return cardByHeading('下一段专注')
  }

  it('writes a block from the today card and refreshes that card', async () => {
    directions = [product]
    sin90Write.mockImplementation(async (body) => {
      if (body['op'] === 'createBlock') {
        const planned = body['plannedMinutes']
        today = { must_do: [], deep_block: { id: 'b-new', direction_id: 'd1', task_id: null, status: 'planned', planned_minutes: planned }, inbox: [], carry_over_candidates: [] }
        blocks = [{ id: 'b-new', direction_id: 'd1', task_id: null, status: 'planned', planned_minutes: planned }]
      }
      return { ok: true, status: 200, data: {} }
    })
    render(<Sin90Page />)
    const card = await openSchedule()
    expect(within(card).queryByRole('button', { name: '开始专注' })).not.toBeInTheDocument()
    const minutes = within(card).getByLabelText('分钟')
    await waitFor(() => expect(minutes).toHaveFocus())
    fireEvent.change(minutes, { target: { value: '40' } })
    fireEvent.change(within(card).getByLabelText('归到方向'), { target: { value: 'd1' } })
    fireEvent.click(within(card).getByRole('button', { name: '加一块' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'createBlock', directionId: 'd1', plannedMinutes: 40 }))
    await waitFor(() => {
      const next = cardByHeading('下一段专注')
      expect(within(next).getByText(/40 分钟/)).toBeInTheDocument()
      expect(within(next).getByRole('button', { name: '开始专注' })).toBeInTheDocument()
      expect(within(next).queryByLabelText('分钟')).not.toBeInTheDocument()
    })
  })

  it('keeps start focus beside the schedule button when a block is already next', async () => {
    directions = [product]
    tasks = [task('t1', '写完方案', 'planned')]
    today = { must_do: [task('t1', '写完方案', 'planned')], deep_block: { id: 'b1', task_id: 't1', direction_id: 'd1', status: 'planned', planned_minutes: 90 }, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    await screen.findByRole('heading', { name: '下一段专注' })
    const card = cardByHeading('下一段专注')
    await waitFor(() => expect(within(card).getByRole('button', { name: '开始专注' })).toBeEnabled())
    expect(within(card).getByRole('button', { name: '安排专注' })).toBeEnabled()
    expect(within(card).getByText('写完方案')).toBeInTheDocument()
  })

  it('keeps the form and the minutes when scheduling fails', async () => {
    directions = [product]
    sin90Write.mockResolvedValueOnce({ ok: false, status: 500, data: { error: { message: '排不进去' } } })
    render(<Sin90Page />)
    const card = await openSchedule()
    fireEvent.change(within(card).getByLabelText('分钟'), { target: { value: '25' } })
    fireEvent.click(within(card).getByRole('button', { name: '加一块' }))
    expect(await screen.findByText('排不进去')).toBeInTheDocument()
    const still = cardByHeading('下一段专注')
    expect(within(still).getByLabelText('分钟')).toHaveValue('25')
    expect(within(still).getByText('接下来还没有专注安排。')).toBeInTheDocument()
    expect(sin90Write).toHaveBeenCalledTimes(1)
  })

  it('explains a missing direction and opens the direction layer', async () => {
    directions = []
    render(<Sin90Page />)
    const card = await openSchedule()
    expect(within(card).getByText('还没有方向。先去方向里定一个，再安排专注。')).toBeInTheDocument()
    expect(within(card).queryByLabelText('分钟')).not.toBeInTheDocument()
    const go = within(card).getByRole('button', { name: '去方向' })
    go.focus()
    expect(go).toHaveFocus()
    fireEvent.click(go)
    expect(await screen.findByRole('heading', { name: '还没有人生系统' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '方向' })).toHaveAttribute('aria-selected', 'true')
  })

  it('submits with Enter and closes with Escape', async () => {
    directions = [product]
    render(<Sin90Page />)
    const card = await openSchedule()
    const minutes = within(card).getByLabelText('分钟')
    fireEvent.change(minutes, { target: { value: '15' } })
    fireEvent.keyDown(minutes, { key: 'Escape' })
    expect(within(cardByHeading('下一段专注')).queryByLabelText('分钟')).not.toBeInTheDocument()
    fireEvent.click(within(cardByHeading('下一段专注')).getByRole('button', { name: '安排专注' }))
    const again = within(cardByHeading('下一段专注')).getByLabelText('分钟')
    fireEvent.change(again, { target: { value: '15' } })
    fireEvent.submit(again.closest('form') as HTMLFormElement)
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'createBlock', directionId: 'd1', plannedMinutes: 15 }))
  })

  it('names the schedule action in English and Thai', async () => {
    const cases = [
      ['en', 'Schedule focus', 'No direction yet. Set one, then schedule a focus block.', 'Go to directions'],
      ['th', 'จัดช่วงจดจ่อ', 'ยังไม่มีทิศทาง กำหนดทิศทางก่อน แล้วค่อยจัดช่วงจดจ่อ', 'ไปที่ทิศทาง'],
    ] as const
    for (const [locale, action, explanation, go] of cases) {
      cleanup()
      setLocale(locale)
      directions = []
      render(<Sin90Page />)
      const open = await screen.findByRole('button', { name: action })
      expect(open).toHaveTextContent(action)
      await waitFor(() => expect(open).toBeEnabled())
      fireEvent.click(open)
      expect(screen.getByText(explanation)).toBeInTheDocument()
      expect(screen.getByRole('button', { name: go })).toBeInTheDocument()
    }
  })
})

describe('Sin90 reminders on the today layer', () => {
  it('puts the reminders card between the quick note row and the priority board', async () => {
    reminders = [{ id: 'rem_1', title: '交电费', note: '', task_id: null, repeat: 'daily', at: '2026-12-01T08:30:00+07:00', tz: 'Asia/Bangkok', status: 'active' }]
    render(<Sin90Page />)
    const row = await screen.findByRole('listitem', { name: '交电费' })
    const card = row.closest('section') as HTMLElement
    expect(within(card).getByRole('heading', { name: '提醒' })).toBeInTheDocument()
    const capture = screen.getByLabelText('随手记 · 先记下来，之后再整理')
    const board = screen.getByRole('heading', { name: '优先级四象限' })
    expect(capture.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(card.compareDocumentPosition(board) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    await waitFor(() => expect(within(card).getByRole('button', { name: '新建提醒' })).toBeEnabled())
  })

  it('keeps the rest of the page working when this Sin90 has no reminders', async () => {
    today = { must_do: [task('t1', '写周报')], deep_block: null, inbox: [], carry_over_candidates: [] }
    render(<Sin90Page />)
    expect(await screen.findByText('当前 Sin90 版本还不支持提醒，升级后可用')).toBeInTheDocument()
    expect(screen.getAllByRole('listitem', { name: '写周报' }).length).toBeGreaterThan(0)
    expect(screen.queryByRole('alert')).toBeNull()
  })
})
