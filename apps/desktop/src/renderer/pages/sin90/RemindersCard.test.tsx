// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyResponse } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { RemindersCard } from './RemindersCard'
import { toLocalRfc3339 } from './reminders'

// Monday 14 December 2026, 09:20 on this machine's clock.
const NOW = new Date(2026, 11, 14, 9, 20, 0, 0)
const now = () => NOW

function reminder(id: string, title: string, repeat: string, date: string, time: string, note = '') {
  return {
    id, title, note, task_id: null, repeat, at: toLocalRfc3339(date, time), tz: 'Asia/Bangkok', cron: null,
    status: 'active', last_fired_at: null, created_at: '2026-12-01T00:00:00Z', updated_at: '2026-12-01T00:00:00Z',
  }
}

const TWO = [
  reminder('rem_1', '找 F 哥', 'monthly', '2026-11-15', '10:00', '收本月费用；谈卖掉闲置 API'),
  reminder('rem_2', '交电费', 'none', '2026-12-20', '15:30'),
]

let list: BackendProxyResponse
let gets = 0
let onEvent: ((event: { kind: string; payload: unknown }) => void) | null = null
const sin90Write = vi.fn(async (_body: Record<string, unknown>): Promise<BackendProxyResponse> => ({ ok: true, status: 200, data: {} }))
const onError = vi.fn()

function mount(enabled = true, rotateMs = 4000): void {
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    value: {
      sin90Write,
      backendProxy: async (req: { method: string; path: string }) => {
        if (req.method === 'GET' && req.path === '/api/v1/sin90/reminders') { gets += 1; return list }
        throw new Error(req.path)
      },
      onSin90Event: (cb: (event: { kind: string; payload: unknown }) => void) => {
        onEvent = cb
        return () => { if (onEvent === cb) onEvent = null }
      },
    },
  })
  render(<RemindersCard enabled={enabled} onError={onError} now={now} rotateMs={rotateMs} />)
}

/** Step the strip's setInterval. Only that timer is fake, so findBy / waitFor keep real time. */
async function rotate(ms: number): Promise<void> {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
  setLocale('zh')
  list = { ok: true, status: 200, data: { reminders: TWO } }
  gets = 0
  onEvent = null
  onError.mockReset()
  sin90Write.mockReset()
  sin90Write.mockResolvedValue({ ok: true, status: 201, data: {} })
})

afterEach(() => { vi.useRealTimers(); cleanup(); setLocale('en') })

describe('提醒卡片', () => {
  it('shows one reminder at a time and moves to the next after a few seconds', async () => {
    mount(true, 4_000)
    await screen.findByRole('listitem', { name: '找 F 哥' })
    expect(screen.getAllByRole('listitem')).toHaveLength(1)
    expect(screen.getByText('1/2')).toBeInTheDocument()
    await rotate(4_000)
    expect(screen.getByRole('listitem', { name: '交电费' })).toBeInTheDocument()
    expect(screen.getAllByRole('listitem')).toHaveLength(1)
    expect(screen.getByText('2/2')).toBeInTheDocument()
    await rotate(4_000)
    expect(screen.getByRole('listitem', { name: '找 F 哥' })).toBeInTheDocument()
    expect(screen.getByText('1/2')).toBeInTheDocument()
  })

  it('stays on the same reminder while the pointer is on the strip, its menu is open, or the form is open', async () => {
    mount(true, 4_000)
    const row = await screen.findByRole('listitem', { name: '找 F 哥' })
    const strip = row.closest('section') as HTMLElement
    fireEvent.mouseEnter(strip)
    await rotate(12_000)
    expect(screen.getByRole('listitem', { name: '找 F 哥' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '新建提醒' }))
    fireEvent.mouseLeave(strip)
    await rotate(12_000)
    expect(screen.getByRole('listitem', { name: '找 F 哥' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    await rotate(4_000)
    expect(screen.getByRole('listitem', { name: '交电费' })).toBeInTheDocument()
  })

  it('shows no counter when there is only one reminder', async () => {
    list = { ok: true, status: 200, data: { reminders: [TWO[0]] } }
    mount(true, 4_000)
    await screen.findByRole('listitem', { name: '找 F 哥' })
    await rotate(12_000)
    expect(screen.getByRole('listitem', { name: '找 F 哥' })).toBeInTheDocument()
    expect(screen.queryByText('1/1')).toBeNull()
  })

  it('lists each reminder with its time in plain words and the next time for a repeating one', async () => {
    mount(true, 4_000)
    const monthly = await screen.findByRole('listitem', { name: '找 F 哥' })
    expect(within(monthly).getByText('每月 15 日 10:00')).toBeInTheDocument()
    expect(within(monthly).getByText('下次：12 月 15 日 周二 10:00')).toBeInTheDocument()
    expect(within(monthly).getByText('收本月费用；谈卖掉闲置 API')).toBeInTheDocument()
    await rotate(4_000)
    const once = screen.getByRole('listitem', { name: '交电费' })
    expect(within(once).getByText('12 月 20 日 15:30')).toBeInTheDocument()
    expect(within(once).queryByText(/下次/)).toBeNull()
    expect(screen.getByRole('button', { name: '新建提醒' })).toBeEnabled()
  })

  it('describes daily and weekly reminders, and names the year when it is not this one', async () => {
    list = { ok: true, status: 200, data: { reminders: [
      reminder('d', '吃药', 'daily', '2026-12-01', '08:30'),
      reminder('w', '周会', 'weekly', '2026-12-02', '14:00'),
      reminder('y', '续签', 'none', '2027-01-05', '09:00'),
    ] } }
    mount(true, 4_000)
    expect(await screen.findByText('每天 08:30')).toBeInTheDocument()
    expect(screen.getByText('下次：12 月 15 日 周二 08:30')).toBeInTheDocument()
    await rotate(4_000)
    expect(screen.getByText('每周三 14:00')).toBeInTheDocument()
    expect(screen.getByText('下次：12 月 16 日 周三 14:00')).toBeInTheDocument()
    await rotate(4_000)
    expect(screen.getByText('2027 年 1 月 5 日 09:00')).toBeInTheDocument()
  })

  it('reads in English and Thai', async () => {
    setLocale('en')
    mount(true, 4_000)
    expect(await screen.findByText('Monthly on day 15, 10:00')).toBeInTheDocument()
    expect(screen.getByText('Next: Tuesday, Dec 15 10:00')).toBeInTheDocument()
    await rotate(4_000)
    expect(screen.getByText('Dec 20 15:30')).toBeInTheDocument()
    cleanup()
    setLocale('th')
    mount()
    expect(await screen.findByText('ทุกวันที่ 15 ของเดือน 10:00')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'สร้างการเตือน' })).toBeInTheDocument()
  })

  it('says so when there are no reminders', async () => {
    list = { ok: true, status: 200, data: { reminders: [] } }
    mount()
    expect(await screen.findByText('还没有提醒。到点时后台会弹通知并响铃，关掉窗口也会提醒。')).toBeInTheDocument()
    expect(screen.queryByRole('listitem')).toBeNull()
  })

  it('shows one quiet line when this Sin90 has no reminder routes', async () => {
    list = { ok: false, status: 404, data: { error: { code: 'not_found', message: 'no route' } } }
    mount()
    expect(await screen.findByText('当前 Sin90 版本还不支持提醒，升级后可用')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(document.body.textContent).not.toContain('no route')
    expect(screen.getByRole('button', { name: '新建提醒' })).toBeDisabled()
    expect(onError).not.toHaveBeenCalled()
  })

  it('opens the form with today, the next whole hour and no repeat', async () => {
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '新建提醒' }))
    expect(screen.getByLabelText('日期')).toHaveValue('2026-12-14')
    expect(screen.getByLabelText('时间')).toHaveValue('10:00')
    expect(screen.getByLabelText('重复')).toHaveValue('none')
    expect(screen.getByRole('button', { name: '保存' })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    expect(screen.queryByLabelText('事项')).toBeNull()
  })

  it('sends title, note, repeat, at and tz when the form is saved, then reloads the list', async () => {
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '新建提醒' }))
    fireEvent.change(screen.getByLabelText('事项'), { target: { value: ' 找 F 哥 ' } })
    fireEvent.change(screen.getByLabelText('备注'), { target: { value: '收本月费用' } })
    fireEvent.change(screen.getByLabelText('日期'), { target: { value: '2026-12-15' } })
    fireEvent.change(screen.getByLabelText('时间'), { target: { value: '10:00' } })
    fireEvent.change(screen.getByLabelText('重复'), { target: { value: 'monthly' } })
    const before = gets
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledTimes(1))
    const body = sin90Write.mock.calls[0]![0]
    expect(body).toEqual({
      op: 'createReminder', title: '找 F 哥', note: '收本月费用', repeat: 'monthly',
      at: toLocalRfc3339('2026-12-15', '10:00'), tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
    })
    expect(String(body['at'])).toMatch(/^2026-12-15T10:00:00[+-]\d{2}:\d{2}$/)
    expect(String(body['tz'])).not.toBe('')
    await waitFor(() => expect(gets).toBe(before + 1))
    await waitFor(() => expect(screen.queryByLabelText('事项')).toBeNull())
  })

  it('leaves the note out when it is empty', async () => {
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '新建提醒' }))
    fireEvent.change(screen.getByLabelText('事项'), { target: { value: '交电费' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledTimes(1))
    expect(sin90Write.mock.calls[0]![0]).toEqual({
      op: 'createReminder', title: '交电费', repeat: 'none',
      at: toLocalRfc3339('2026-12-14', '10:00'), tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
    })
  })

  it('stops a one-off reminder whose time has passed, but lets a repeating one through', async () => {
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '新建提醒' }))
    fireEvent.change(screen.getByLabelText('事项'), { target: { value: '交电费' } })
    fireEvent.change(screen.getByLabelText('时间'), { target: { value: '09:00' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByText('时间已经过了')).toBeInTheDocument()
    expect(sin90Write).not.toHaveBeenCalled()
    expect(screen.getByLabelText('事项')).toHaveValue('交电费')
    fireEvent.change(screen.getByLabelText('重复'), { target: { value: 'daily' } })
    expect(screen.queryByText('时间已经过了')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledTimes(1))
    expect(sin90Write.mock.calls[0]![0]).toMatchObject({ op: 'createReminder', repeat: 'daily' })
  })

  it('cancels and deletes the reminder on show from its menu', async () => {
    mount(true, 4_000)
    const row = await screen.findByRole('listitem', { name: '找 F 哥' })
    const strip = row.closest('section') as HTMLElement
    fireEvent.mouseEnter(strip)
    fireEvent.click(within(row).getByRole('button', { name: '取消提醒' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'cancelReminder', id: 'rem_1' }))
    fireEvent.mouseLeave(strip)
    await rotate(4_000)
    const other = screen.getByRole('listitem', { name: '交电费' })
    fireEvent.mouseEnter(strip)
    await waitFor(() => expect(within(other).getByRole('button', { name: '删除' })).toBeEnabled())
    fireEvent.click(within(other).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(sin90Write).toHaveBeenCalledWith({ op: 'deleteReminder', id: 'rem_2' }))
    expect(sin90Write).toHaveBeenCalledTimes(2)
  })

  it('keeps moving after the reminder whose menu was open is deleted', async () => {
    sin90Write.mockImplementation(async () => {
      list = { ok: true, status: 200, data: { reminders: [TWO[1], reminder('rem_3', '周会', 'weekly', '2026-12-02', '14:00')] } }
      return { ok: true, status: 200, data: {} }
    })
    mount(true, 4_000)
    const row = await screen.findByRole('listitem', { name: '找 F 哥' })
    const menu = row.querySelector('details') as HTMLDetailsElement
    menu.open = true
    fireEvent(menu, new Event('toggle'))
    fireEvent.click(within(row).getByRole('button', { name: '删除' }))
    await screen.findByRole('listitem', { name: '交电费' })
    await rotate(4_000)
    expect(screen.getByRole('listitem', { name: '周会' })).toBeInTheDocument()
  })

  it('hands a failed write to the page and keeps the form open', async () => {
    sin90Write.mockResolvedValue({ ok: false, status: 400, data: { error: { code: 'invalid_request', message: 'bad time' } } })
    mount()
    fireEvent.click(await screen.findByRole('button', { name: '新建提醒' }))
    fireEvent.change(screen.getByLabelText('事项'), { target: { value: '交电费' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(onError).toHaveBeenCalledTimes(1))
    expect((onError.mock.calls[0]![0] as Error).message).toBe('bad time')
    expect(screen.getByLabelText('事项')).toHaveValue('交电费')
  })

  it('disables every write when the page cannot write', async () => {
    mount(false)
    const row = await screen.findByRole('listitem', { name: '找 F 哥' })
    expect(screen.getByRole('button', { name: '新建提醒' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '取消提醒' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '删除' })).toBeDisabled()
  })

  it('reloads the list when a reminder comes due, and ignores unrelated events', async () => {
    mount(true, 4_000)
    await screen.findByRole('listitem', { name: '找 F 哥' })
    await rotate(4_000)
    expect(screen.getByRole('listitem', { name: '交电费' })).toBeInTheDocument()
    expect(gets).toBe(1)
    onEvent?.({ kind: 'task.transitioned', payload: {} })
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(gets).toBe(1)
    list = { ok: true, status: 200, data: { reminders: [TWO[0]] } }
    onEvent?.({ kind: 'reminder.due', payload: { id: 'rem_2' } })
    await waitFor(() => expect(gets).toBe(2))
    await waitFor(() => expect(screen.queryByRole('listitem', { name: '交电费' })).toBeNull())
    for (const kind of ['reminder.created', 'reminder.updated', 'reminder.deleted']) onEvent?.({ kind, payload: {} })
    await waitFor(() => expect(gets).toBe(5))
  })
})
