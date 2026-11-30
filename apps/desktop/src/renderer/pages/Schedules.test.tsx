// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, screen, fireEvent, waitFor, act, within } from '@testing-library/react'
import SchedulesPage from './Schedules'
import { CapabilitiesContext } from '../capabilities/types'
import { registerChatPage, resetHistoryStore } from './chat/history'
import { formatDateTime, setLocale } from '../i18n'

const SCHEDULE = {
  id: 'sch_1',
  name: '每日晨报',
  enabled: true,
  spec: { type: 'cron', expr: '0 8 * * *', tz: 'UTC' },
  action: { type: 'agent_run', prompt: 'digest' },
  delivery: [],
  last_run_at: null,
  next_run_at: '2026-07-25T08:00:00Z',
  consecutive_failures: 0,
}

let calls: Array<{ method: string; path: string; body?: unknown }> = []

function mount(list: unknown[]) {
  calls = []
  const proxy = vi.fn((req: { method: string; path: string; body?: unknown }) => {
    calls.push(req)
    if (req.method === 'GET') return Promise.resolve({ ok: true, status: 200, data: { schedules: list } })
    if (req.path.endsWith('/run_now')) return Promise.resolve({ ok: true, status: 202, data: { run_id: 'run_9' } })
    if (req.method === 'POST') return Promise.resolve({ ok: true, status: 201, data: SCHEDULE })
    return Promise.resolve({ ok: true, status: 200, data: SCHEDULE })
  })
  window.agent24 = { backendProxy: proxy } as never
  return proxy
}

describe('SchedulesPage (English default)', () => {
  it('renders English copy by default', async () => {
    mount([])
    render(<SchedulesPage />)
    expect(screen.getByText('Proactive')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Create' })).toBeInTheDocument()
    expect(await screen.findByText('No schedules yet')).toBeInTheDocument()
  })
})

describe('SchedulesPage', () => {
  beforeEach(() => { setLocale('zh') })

  it('renders a live cron next-fire preview that updates with the expression', async () => {
    mount([])
    render(<SchedulesPage />)
    // default expr "0 8 * * *" → preview shows a UTC time
    const preview = screen.getByTestId('preview')
    expect(preview.textContent).toMatch(/下次触发：\d{4}-\d{2}-\d{2} 08:00:00 UTC/)
    // switch to "every" 3600 → preview changes to +1h from now
    fireEvent.click(screen.getByRole('button', { name: '每隔' }))
    expect(screen.getByTestId('preview').textContent).toMatch(/下次触发：/)
  })

  it('marks a non-UTC cron preview approximate', () => {
    mount([])
    render(<SchedulesPage />)
    fireEvent.change(screen.getByLabelText('时区'), { target: { value: 'Asia/Shanghai' } })
    expect(screen.getByTestId('preview').textContent).toContain('近似')
  })

  it('blocks create when name/prompt are empty', async () => {
    const proxy = mount([])
    render(<SchedulesPage />)
    fireEvent.click(screen.getByRole('button', { name: '创建' }))
    expect(screen.getByText('名称和 prompt 必填')).toBeInTheDocument()
    // no POST issued
    expect(proxy.mock.calls.every((c) => c[0].method !== 'POST')).toBe(true)
  })

  it('creates a schedule with the built spec', async () => {
    mount([])
    render(<SchedulesPage />)
    fireEvent.change(screen.getByLabelText('名称'), { target: { value: '晨报' } })
    fireEvent.change(screen.getByLabelText('prompt'), { target: { value: '抓取 RSS' } })
    fireEvent.click(screen.getByRole('button', { name: '创建' }))
    await waitFor(() =>
      expect(calls).toContainEqual(
        expect.objectContaining({
          method: 'POST',
          path: '/api/v1/schedules',
          body: expect.objectContaining({
            name: '晨报',
            spec: { type: 'cron', expr: '0 8 * * *', tz: 'UTC' },
            action: { type: 'agent_run', prompt: '抓取 RSS' },
          }),
        }),
      ),
    )
  })

  it('at-type preview and invalid-spec create are blocked', async () => {
    const proxy = mount([])
    render(<SchedulesPage />)
    fireEvent.change(screen.getByLabelText('名称'), { target: { value: 'once' } })
    fireEvent.change(screen.getByLabelText('prompt'), { target: { value: 'do it' } })
    fireEvent.click(screen.getByRole('button', { name: '一次性' }))
    // past timestamp → preview error → create blocked
    fireEvent.change(screen.getByLabelText('触发时间'), { target: { value: '2000-01-01T00:00' } })
    expect(screen.getByTestId('preview').textContent).toContain('已过')
    fireEvent.click(screen.getByRole('button', { name: '创建' }))
    expect(screen.getByText(/调度规格无效/)).toBeInTheDocument()
    expect(proxy.mock.calls.every((c) => c[0].method !== 'POST')).toBe(true)
  })

  // QA 真机：一次性日程只能手输 ISO 8601，很难输对。改成原生日期时间选择器，
  // 按本机时区选，提交时换成后端接受的 UTC ISO 8601（不带毫秒）。
  it('picks a one-time fire time with a local date-time picker and sends it as UTC ISO 8601', async () => {
    mount([])
    render(<SchedulesPage />)
    fireEvent.change(screen.getByLabelText('名称'), { target: { value: 'once' } })
    fireEvent.change(screen.getByLabelText('prompt'), { target: { value: 'do it' } })
    fireEvent.click(screen.getByRole('button', { name: '一次性' }))
    const picker = screen.getByLabelText('触发时间')
    expect(picker).toHaveAttribute('type', 'datetime-local')
    fireEvent.change(picker, { target: { value: '2099-03-04T05:06' } })
    const utc = new Date(2099, 2, 4, 5, 6).toISOString().replace(/\.\d{3}Z$/, 'Z')
    expect(screen.getByTestId('preview').textContent).toContain(utc.slice(0, 16).replace('T', ' '))
    fireEvent.click(screen.getByRole('button', { name: '创建' }))
    await waitFor(() =>
      expect(calls).toContainEqual(expect.objectContaining({
        method: 'POST',
        path: '/api/v1/schedules',
        body: expect.objectContaining({ spec: { type: 'at', ts: utc } }),
      })),
    )
  })

  it('a one-time schedule with no time picked says to pick one, not ISO 8601', () => {
    mount([])
    render(<SchedulesPage />)
    fireEvent.click(screen.getByRole('button', { name: '一次性' }))
    expect(screen.getByTestId('preview').textContent).toContain('请选择触发时间')
    expect(screen.getByTestId('preview').textContent).not.toContain('ISO')
  })

  it('summarizes every / at / cron spec types in the list', async () => {
    mount([
      { ...SCHEDULE, id: 's1', name: 'A', spec: { type: 'every', secs: 300 } },
      { ...SCHEDULE, id: 's2', name: 'B', spec: { type: 'at', ts: '2026-08-01T00:00:00Z' }, next_run_at: null },
      { ...SCHEDULE, id: 's3', name: 'C', spec: { type: 'cron', expr: '0 8 * * *', tz: null }, consecutive_failures: 2, last_run_at: '2026-07-24T08:00:00Z' },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('A')).toBeInTheDocument())
    expect(screen.getByText('每 300s')).toBeInTheDocument()
    // P4: shown in the UI's language and local time, not as the ISO string
    expect(screen.getByText(`一次性 ${formatDateTime('2026-08-01T00:00:00Z', 'zh')}`, { exact: false })).toBeInTheDocument()
    expect(screen.getByText('cron 0 8 * * *')).toBeInTheDocument()
    // failure counter + "no further trigger" branch
    expect(screen.getByText('连续失败 2')).toBeInTheDocument()
    expect(screen.getByText('（无后续触发）')).toBeInTheDocument()
  })

  it('non-Error rejections still surface a message', async () => {
    const proxy = vi.fn((req: { method: string }) =>
      req.method === 'GET'
        ? Promise.resolve({ ok: true, status: 200, data: { schedules: [SCHEDULE] } })
        : Promise.reject('string failure'),
    )
    window.agent24 = { backendProxy: proxy } as never
    render(<SchedulesPage />)
    await waitFor(() => screen.getByText('每日晨报'))
    fireEvent.click(screen.getByRole('button', { name: '删除' }))
    await waitFor(() => expect(screen.getByText('string failure')).toBeInTheDocument())
  })

  it('surfaces a create error from the server', async () => {
    const proxy = vi.fn((req: { method: string }) =>
      req.method === 'GET'
        ? Promise.resolve({ ok: true, status: 200, data: { schedules: [] } })
        : Promise.resolve({ ok: false, status: 400, data: { error: { message: 'server said no' } } }),
    )
    window.agent24 = { backendProxy: proxy } as never
    render(<SchedulesPage />)
    fireEvent.change(screen.getByLabelText('名称'), { target: { value: 'x' } })
    fireEvent.change(screen.getByLabelText('prompt'), { target: { value: 'p' } })
    fireEvent.click(screen.getByRole('button', { name: '创建' }))
    await waitFor(() => expect(screen.getByText('server said no')).toBeInTheDocument())
  })

  it('lists schedules and supports run_now / toggle / delete', async () => {
    mount([SCHEDULE])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每日晨报')).toBeInTheDocument())

    fireEvent.click(screen.getByRole('button', { name: '立即运行' }))
    await waitFor(() =>
      expect(calls).toContainEqual(expect.objectContaining({ path: '/api/v1/schedules/sch_1/run_now' })),
    )
    expect(screen.getByText(/已触发运行 run_9/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '禁用' }))
    await waitFor(() =>
      expect(calls).toContainEqual(
        expect.objectContaining({ method: 'PATCH', path: '/api/v1/schedules/sch_1', body: { enabled: false } }),
      ),
    )

    fireEvent.click(screen.getByRole('button', { name: '删除' }))
    await waitFor(() =>
      expect(calls).toContainEqual(
        expect.objectContaining({ method: 'DELETE', path: '/api/v1/schedules/sch_1' }),
      ),
    )
  })

  // ME4-1.2.2d — desktop forward-compat for the v3 protocol's module schedule
  // rows (design ME4-S1-scheduler-callback.md §8.2, judgement C2.10).

  it('a new-shape user row (owner null) behaves exactly as before: eff === enabled', async () => {
    mount([{ ...SCHEDULE, owner: null, effective_enabled: true, disabled_by: null, user_suspended: false, system_disabled_reason: null }])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每日晨报')).toBeInTheDocument())
    expect(screen.getByRole('button', { name: '禁用' })).toBeInTheDocument()
    // no module-only affordances leak onto a user row
    expect(screen.queryByText(/来自模块/)).not.toBeInTheDocument()
    expect(screen.queryByText(/处理$/)).not.toBeInTheDocument()
  })

  it('old-shape row (no effective_enabled/disabled_by/owner at all) still renders by enabled — forward compat', async () => {
    // SCHEDULE as-is is exactly what a pre-1.2.2 daemon sends: no owner,
    // effective_enabled, disabled_by, user_suspended, system_disabled_reason.
    mount([{ ...SCHEDULE, enabled: true }])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每日晨报')).toBeInTheDocument())
    // Mutation check: reading only `effective_enabled` (undefined here) would
    // be falsy and flip this to '启用' — this assertion goes red under that
    // mutation (§13 1.2.2d).
    expect(screen.getByRole('button', { name: '禁用' })).toBeInTheDocument()
  })

  it('a module row user-suspended by the user shows the reason, module source, and toggles via {enabled:true}', async () => {
    const proxy = mount([
      {
        ...SCHEDULE,
        id: 'sch_mod_1',
        name: '天气播报',
        action: null,
        owner: { module: 'weather', key: 'daily' },
        enabled: true,
        effective_enabled: false,
        disabled_by: 'user',
        user_suspended: true,
        system_disabled_reason: null,
      },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('天气播报')).toBeInTheDocument())
    expect(screen.getByText('已被你暂停')).toBeInTheDocument()
    expect(screen.getByText('来自模块 weather')).toBeInTheDocument()
    expect(screen.getByText('由模块 weather 处理')).toBeInTheDocument()
    // effectively off → button offers to turn it back on
    fireEvent.click(screen.getByRole('button', { name: '启用' }))
    await waitFor(() =>
      expect(calls).toContainEqual(
        expect.objectContaining({ method: 'PATCH', path: '/api/v1/schedules/sch_mod_1', body: { enabled: true } }),
      ),
    )
    expect(proxy).toHaveBeenCalled()
  })

  it('a module row disabled by the system shows the system reason', async () => {
    mount([
      {
        ...SCHEDULE,
        id: 'sch_mod_2',
        name: '库存同步',
        action: null,
        owner: { module: 'inventory', key: 'sync' },
        enabled: true,
        effective_enabled: false,
        disabled_by: 'system',
        user_suspended: false,
        system_disabled_reason: 'consecutive_failures',
      },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('库存同步')).toBeInTheDocument())
    expect(screen.getByText('系统因连续失败禁用')).toBeInTheDocument()
  })

  it('a module row that disabled itself shows the module reason (resume would hit 0 rows, v3.1 L5)', async () => {
    mount([
      {
        ...SCHEDULE,
        id: 'sch_mod_3',
        name: '每周报表',
        action: null,
        owner: { module: 'reports', key: 'weekly' },
        enabled: false,
        effective_enabled: false,
        disabled_by: 'module',
        user_suspended: false,
        system_disabled_reason: null,
      },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每周报表')).toBeInTheDocument())
    expect(screen.getByText('模块自己停用')).toBeInTheDocument()
  })

  it('a healthy, enabled module row shows the source and "handled by module" line but no reason', async () => {
    mount([
      {
        ...SCHEDULE,
        id: 'sch_mod_4',
        name: '健康检查',
        action: null,
        owner: { module: 'health', key: 'check' },
        enabled: true,
        effective_enabled: true,
        disabled_by: null,
        user_suspended: false,
        system_disabled_reason: null,
      },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('健康检查')).toBeInTheDocument())
    expect(screen.getByText('来自模块 health')).toBeInTheDocument()
    expect(screen.getByText('由模块 health 处理')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '禁用' })).toBeInTheDocument()
    // no leftover reason text for a row nothing is holding back
    expect(screen.queryByText('已被你暂停')).not.toBeInTheDocument()
    expect(screen.queryByText('系统因连续失败禁用')).not.toBeInTheDocument()
    expect(screen.queryByText('模块自己停用')).not.toBeInTheDocument()
  })

  it('run_now on a module row shows the fire_id notice, not "已触发运行 undefined"', async () => {
    const proxy = vi.fn((req: { method: string; path: string }) => {
      if (req.method === 'GET') {
        return Promise.resolve({
          ok: true,
          status: 200,
          data: {
            schedules: [
              { ...SCHEDULE, id: 'sch_mod_5', action: null, owner: { module: 'weather', key: 'daily' } },
            ],
          },
        })
      }
      if (req.path.endsWith('/run_now')) {
        return Promise.resolve({ ok: true, status: 202, data: { fire_id: 'fire_xyz789' } })
      }
      return Promise.resolve({ ok: true, status: 200, data: SCHEDULE })
    })
    window.agent24 = { backendProxy: proxy } as never
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每日晨报')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: '立即运行' }))
    await waitFor(() => expect(screen.getByText('已投递给模块（fire_id fire_xyz789）')).toBeInTheDocument())
  })
})

describe('SchedulesPage fired one-time rows', () => {
  beforeEach(() => { setLocale('zh') })
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })

  const FIRED = (id: string) => ({
    ...SCHEDULE,
    id,
    name: 'self-wake',
    completed: true,
    spec: { type: 'at', ts: '2026-07-28T18:00:00Z' },
    next_run_at: null,
    last_run_at: '2026-09-09T15:38:48Z',
  })

  it('folds fired one-time rows out of the main list into a collapsed 已完成 group', async () => {
    mount([SCHEDULE, FIRED('wake_1'), FIRED('wake_2')])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('每日晨报')).toBeInTheDocument())
    expect(screen.getByText('已完成 2 条')).toBeInTheDocument()
    // collapsed by default: no self-wake card, no per-row Run now for them
    expect(screen.queryByText('self-wake')).not.toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: '立即运行' })).toHaveLength(1)
    // expanding reveals the audit rows
    fireEvent.click(screen.getByRole('button', { name: '展开' }))
    expect(screen.getAllByText('self-wake')).toHaveLength(2)
  })

  it('a not-yet-fired one-time row and a failed-before-fire row stay in the main list', async () => {
    mount([
      { ...FIRED('pending'), name: 'pending-once', completed: false, next_run_at: '2099-01-01T00:00:00Z', last_run_at: null },
      { ...FIRED('never'), name: 'never-fired', completed: false, last_run_at: null },
    ])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('pending-once')).toBeInTheDocument())
    expect(screen.getByText('never-fired')).toBeInTheDocument()
    expect(screen.queryByText(/已完成/)).not.toBeInTheDocument()
  })

  it('清理已完成 deletes exactly the fired one-time rows and nothing else', async () => {
    const proxy = mount([SCHEDULE, FIRED('wake_1'), FIRED('wake_2')])
    render(<SchedulesPage />)
    await waitFor(() => expect(screen.getByText('已完成 2 条')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    fireEvent.click(screen.getByRole('button', { name: '确认清理' }))
    await waitFor(() => {
      const dels = proxy.mock.calls.map((c) => c[0]).filter((r) => r.method === 'DELETE').map((r) => r.path)
      expect(dels.sort()).toEqual(['/api/v1/schedules/wake_1?only_if_completed=true', '/api/v1/schedules/wake_2?only_if_completed=true'])
    })
  })
  it.each([
    ['模块行', { owner: { module: 'weather', key: 'once' }, action: null }],
    ['every 停用行', { spec: { type: 'every', secs: 60 }, enabled: false, completed: false }],
    ['仍有下次触发', { next_run_at: '2099-01-01T00:00:00Z', completed: false }],
    ['触发失败', { consecutive_failures: 2, completed: false }],
    ['PATCH 到未来并停用', { spec: { type: 'at', ts: '2099-01-01T00:00:00Z' }, enabled: false, completed: false }],
  ])('%s 留在主列表且不会被清理', async (name, fields) => {
    const proxy = mount([FIRED('done'), { ...FIRED('keep'), name, ...fields }])
    render(<SchedulesPage />)
    await screen.findByText(name)
    expect(screen.getByText('已完成 1 条')).toBeInTheDocument()
    if (name === '触发失败') expect(screen.getByText('连续失败 2')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    fireEvent.click(screen.getByRole('button', { name: '确认清理' }))
    await waitFor(() => expect(proxy.mock.calls.filter(([r]) => r.method === 'DELETE').map(([r]) => r.path))
      .toEqual(['/api/v1/schedules/done?only_if_completed=true']))
  })

  it('全部完成时主列表显示空态，清理需确认且取消不会删除', async () => {
    const proxy = mount([FIRED('done')])
    render(<SchedulesPage />)
    await screen.findByText('已完成 1 条')
    expect(screen.getByText('暂无进行中的调度')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    expect(screen.getByText('确定清理 1 条已完成调度？运行记录会保留。')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    expect(screen.queryByRole('button', { name: '确认清理' })).not.toBeInTheDocument()
    expect(proxy.mock.calls.some(([r]) => r.method === 'DELETE')).toBe(false)
  })

  it('每个 DELETE 成功后旧轮询失效，即使另一条 DELETE 尚未完成', async () => {
    const original = [FIRED('ok'), FIRED('slow')]
    let finishPoll = (_value: unknown) => {}
    const oldPoll = new Promise((resolve) => { finishPoll = resolve })
    let finishDelete = (_value: unknown) => {}
    const slowDelete = new Promise((resolve) => { finishDelete = resolve })
    let gets = 0
    const proxy = vi.fn((r: { method: string; path: string }) => {
      if (r.method === 'GET') {
        ++gets
        if (gets === 2) return oldPoll
        return Promise.resolve({ ok: true, status: 200, data: { schedules: gets === 1 ? original : [] } })
      }
      if (r.path.includes('/slow?')) return slowDelete
      return Promise.resolve({ ok: true, status: 204, data: null })
    })
    window.agent24 = { backendProxy: proxy } as never
    vi.useFakeTimers()
    await act(async () => { render(<SchedulesPage />) })
    await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '确认清理' })) })
    expect(screen.getByText('已完成 1 条')).toBeInTheDocument()
    await act(async () => { finishPoll({ ok: true, status: 200, data: { schedules: original } }) })
    expect(screen.getByText('已完成 1 条')).toBeInTheDocument()
    await act(async () => { finishDelete({ ok: true, status: 204, data: null }) })
    expect(screen.queryByText(/已完成 \d 条/)).not.toBeInTheDocument()
  })

  it('清理中按钮禁用，重复点击不会再次 DELETE', async () => {
    let finishDelete = (_value: unknown) => {}
    const pending = new Promise((resolve) => { finishDelete = resolve })
    const proxy = vi.fn((r: { method: string }) => r.method === 'GET'
      ? Promise.resolve({ ok: true, status: 200, data: { schedules: [FIRED('slow')] } })
      : pending)
    window.agent24 = { backendProxy: proxy } as never
    render(<SchedulesPage />)
    await screen.findByText('已完成 1 条')
    const clear = screen.getByRole('button', { name: '清理已完成' })
    fireEvent.click(clear)
    const confirm = screen.getByRole('button', { name: '确认清理' })
    fireEvent.click(confirm)
    expect(clear).toBeDisabled()
    expect(confirm).toBeDisabled()
    expect(screen.getByRole('button', { name: '取消' })).toBeDisabled()
    fireEvent.click(clear)
    fireEvent.click(confirm)
    expect(proxy.mock.calls.filter(([r]) => r.method === 'DELETE')).toHaveLength(1)
    await act(async () => { finishDelete({ ok: true, status: 204, data: null }) })
  })

  it('条件清理冲突保留调度并显示可操作的本地化提示', async () => {
    const proxy = vi.fn((r: { method: string }) => Promise.resolve(r.method === 'GET'
      ? { ok: true, status: 200, data: { schedules: [FIRED('changed')] } }
      : { ok: false, status: 409, data: { error: { message: '/private/details' } } }))
    window.agent24 = { backendProxy: proxy } as never
    render(<SchedulesPage />)
    await screen.findByText('已完成 1 条')
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    fireEvent.click(screen.getByRole('button', { name: '确认清理' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('调度已变更，请刷新后重试')
    expect(screen.getByText('已完成 1 条')).toBeInTheDocument()
  })

  it('部分清理失败立即移除成功行，操作错误经刷新和轮询仍保留且可关闭', async () => {
    let rows = [FIRED('ok'), FIRED('bad')]
    let holdRefresh = false
    let unblockRefresh = () => {}
    const refreshGate = new Promise<void>((resolve) => { unblockRefresh = resolve })
    const proxy = vi.fn(async (r: { method: string; path: string }) => {
      if (r.method === 'GET') {
        if (holdRefresh) await refreshGate
        return { ok: true, status: 200, data: { schedules: rows } }
      }
      if (r.path.includes('/bad?')) return { ok: false, status: 500, data: { error: { code: 'internal', message: 'storage error /private/secret/db.sqlite' } } }
      holdRefresh = true
      rows = rows.filter((row) => row.id !== 'ok')
      return { ok: true, status: 204, data: null }
    })
    window.agent24 = { backendProxy: proxy } as never
    vi.useFakeTimers()
    await act(async () => { render(<SchedulesPage />) })
    expect(screen.getByText('已完成 2 条')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '清理已完成' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '确认清理' })) })
    const error = () => screen.getByRole('alert')
    expect(error()).toHaveTextContent('1 条清理失败')
    expect(error()).toHaveTextContent('服务暂时不可用，请稍后重试')
    expect(error()).not.toHaveTextContent('/private/')
    expect(screen.getByText('已完成 1 条')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '展开' }))
    expect(screen.getAllByText('self-wake')).toHaveLength(1)
    await act(async () => { holdRefresh = false; unblockRefresh() })
    expect(error()).toHaveTextContent('1 条清理失败')
    const gets = proxy.mock.calls.filter(([r]) => r.method === 'GET').length
    await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
    expect(proxy.mock.calls.filter(([r]) => r.method === 'GET')).toHaveLength(gets + 1)
    expect(error()).toHaveTextContent('1 条清理失败')
    fireEvent.click(within(error()).getByRole('button', { name: '关闭' }))
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

})

// M4 A6: each schedule's runs go to a conversation of its own (A5); its
// page opens it.
describe('a schedule\'s conversation (M4 A6)', () => {
  beforeEach(() => { setLocale('zh'); resetHistoryStore() })

  it('opens the schedule\'s conversation in the assistant, and offers none for a schedule without one yet', async () => {
    mount([SCHEDULE, { ...SCHEDULE, id: 'sch_2', name: '月报' }])
    const ofSchedule = vi.fn(async (id: string) => (id === 'sch_1' ? 'chat_home' : null))
    ;(window.agent24 as unknown as { chatHistory: unknown }).chatHistory = { ofSchedule, list: vi.fn(async () => []) }
    const open = vi.fn()
    const opened = vi.fn()
    registerChatPage(opened, vi.fn())
    render(<CapabilitiesContext.Provider value={{ defs: [], open }}><SchedulesPage /></CapabilitiesContext.Provider>)
    const button = await screen.findByRole('button', { name: '打开它的对话' })
    expect(screen.getAllByRole('button', { name: '打开它的对话' })).toHaveLength(1)
    expect(ofSchedule).toHaveBeenCalledWith('sch_1')
    expect(ofSchedule).toHaveBeenCalledWith('sch_2')
    fireEvent.click(button)
    expect(opened).toHaveBeenCalledWith('chat_home')
    expect(open).toHaveBeenCalledWith('assistant', 'other')
  })
})
