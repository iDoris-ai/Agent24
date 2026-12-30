import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest, BackendProxyResponse } from '../shared/ipc-types'
import {
  exportSin90ToFile, importSin90FromFile, performSin90Write,
  type Sin90Caller, type Sin90DialogBridge, type Sin90FsBridge,
} from './sin90-write'
import { parseOsModules, resolveOperation, type DeclaredModule } from './module-operations'
import { osBody } from './__fixtures__/sin90-0.13.1-operations'

const HUMAN = 'h'.repeat(48)

const SIN90 = parseOsModules(osBody()) as DeclaredModule[]

function caller(keyOk: boolean, modules: DeclaredModule[] | null = SIN90) {
  const request = vi.fn(async (): Promise<BackendProxyResponse> => ({ ok: true, status: 201, data: { id: 't1' } }))
  const api: Sin90Caller = {
    key: () => (keyOk ? { ok: true, human: HUMAN } : { ok: false }),
    operation: async (method, path) => (modules ? resolveOperation(modules, method, path) : { ok: false, reason: 'unavailable' }),
    request,
  }
  return { api, request }
}

describe('performSin90Write', () => {
  it('does not send when the human key is missing', async () => {
    const { api, request } = caller(false)
    const out = await performSin90Write({ op: 'capture', text: 'a note' }, api)
    expect(out.ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
    expect(JSON.stringify(out)).not.toContain(HUMAN)
  })

  it('starts briefing generation on Sin90 itself with the human key and the normal deadline', async () => {
    const { api, request } = caller(true)
    const out = await performSin90Write({ op: 'briefingGenerate', date: '2026-12-04' }, api)
    expect(out.ok).toBe(true)
    // No third argument: the start returns 202 at once, so no long deadline (R-19).
    expect(request).toHaveBeenCalledWith({
      method: 'POST', path: '/api/v1/sin90/briefings/generate', body: { date: '2026-12-04' },
    }, HUMAN)
    expect(request.mock.calls[0]).toHaveLength(2)
    expect((await performSin90Write({ op: 'briefingGenerate', date: 'today' }, api)).ok).toBe(false)
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('cancels the briefing of one date on Sin90 with the human key', async () => {
    const { api, request } = caller(true)
    const out = await performSin90Write({ op: 'briefingCancel', date: '2026-12-04' }, api)
    expect(out.ok).toBe(true)
    expect(request).toHaveBeenCalledWith({
      method: 'POST', path: '/api/v1/sin90/briefings/cancel', body: { date: '2026-12-04' },
    }, HUMAN)
    expect((await performSin90Write({ op: 'briefingCancel' }, api)).ok).toBe(false)
    expect((await performSin90Write({ op: 'briefingCancel', date: '12-04' }, api)).ok).toBe(false)
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('marks briefing sentences heard with the human key', async () => {
    const { api, request } = caller(true)
    const out = await performSin90Write({ op: 'briefingHeard', date: '2026-12-04', ids: ['post_1'] }, api)
    expect(out.ok).toBe(true)
    expect(request).toHaveBeenCalledWith({
      method: 'POST', path: '/api/v1/sin90/briefings/heard', body: { date: '2026-12-04', ids: ['post_1'] },
    }, HUMAN)
    expect((await performSin90Write({ op: 'briefingHeard', date: '12-04', ids: ['post_1'] }, api)).ok).toBe(false)
    expect((await performSin90Write({ op: 'briefingHeard', date: '2026-12-04', ids: [] }, api)).ok).toBe(false)
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('posts capture and a task transition with the human key', async () => {
    const { api, request } = caller(true)
    await performSin90Write({ op: 'capture', text: 'a note' }, api)
    await performSin90Write({ op: 'transitionTask', id: 'task_1', to: 'planned' }, api)
    expect(request).toHaveBeenNthCalledWith(1, {
      method: 'POST', path: '/api/v1/sin90/capture', body: { text: 'a note' },
    }, HUMAN)
    expect(request).toHaveBeenNthCalledWith(2, {
      method: 'PATCH', path: '/api/v1/sin90/tasks/task_1', body: { to: 'planned' },
    }, HUMAN)
  })

  it('installs the default life systems pack through the human-key write path', async () => {
    const { api, request } = caller(true)
    expect((await performSin90Write({ op: 'installPack' }, api)).ok).toBe(true)
    expect(request).toHaveBeenCalledWith({ method: 'POST', path: '/api/v1/sin90/packs/install', body: {} }, HUMAN)
  })

  it('refuses an unknown operation and a bad transition without sending', async () => {
    const { api, request } = caller(true)
    expect((await performSin90Write({ op: 'transitionTask', id: 'task_1', to: 'carried_over' }, api)).ok).toBe(false)
    expect((await performSin90Write({ op: 'transitionTask', id: '../x', to: 'done' }, api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
  })

  it('validates every new Sin90 write before sending and maps accepted payloads', async () => {
    const { api, request } = caller(true)
    for (const value of [
      { op: 'updateArea', id: 'a1' }, { op: 'updateArea', id: 'a1', ideal_state: '' },
      { op: 'updateDirection', id: '../d', goal3y: 'goal' }, { op: 'updateDirection', id: 'd1' },
      { op: 'createPeriodPlan', directionId: 'd1', kind: 'century', period: 'x', target: 'goal' },
      { op: 'createPeriodPlan', directionId: 'd1', kind: 'year', period: '2026', target: 'goal', parentId: 'p1' },
      { op: 'updatePeriodPlan', id: 'p1' }, { op: 'updatePeriodPlan', id: 'p1', status: 'active-ish' },
      { op: 'putReviewSettings', auto: true, cadence: 'daily', weekday: 8, hour: 25 },
    ]) expect((await performSin90Write(value, api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
    await performSin90Write({ op: 'updateDirection', id: 'd1', goal3y: '旅行', goalFromYear: 2026 }, api)
    await performSin90Write({ op: 'createPeriodPlan', directionId: 'd1', kind: 'year', period: '2026', target: '健康', metric: 'count', metricTarget: 12 }, api)
    await performSin90Write({ op: 'putReviewSettings', auto: false, cadence: 'monthly', weekday: 1, hour: 9 }, api)
    expect(request).toHaveBeenNthCalledWith(1, { method: 'PATCH', path: '/api/v1/sin90/directions/d1', body: { goal_3y: '旅行', goal_from_year: 2026 } }, HUMAN)
    expect(request).toHaveBeenNthCalledWith(2, { method: 'POST', path: '/api/v1/sin90/period-plans', body: { direction_id: 'd1', kind: 'year', period: '2026', parent_id: null, target: '健康', metric: 'count', metric_target: 12, routine_id: null, status: 'draft' } }, HUMAN)
    expect(request).toHaveBeenNthCalledWith(3, { method: 'PUT', path: '/api/v1/sin90/settings/review', body: { auto: false, cadence: 'monthly', weekday: 1, hour: 9 } }, HUMAN)
  })

  it('carries a task over by creating the week when it is missing, then a proposal', async () => {
    const calls: BackendProxyRequest[] = []
    const keys: Array<string | null> = []
    const request = vi.fn(async (req: BackendProxyRequest, actorKey: string | null): Promise<BackendProxyResponse> => {
      calls.push(req)
      keys.push(actorKey)
      if (req.path === '/api/v1/sin90/weeks' && req.method === 'GET') return { ok: true, status: 200, data: { weeks: [] } }
      if (req.method === 'POST' && req.path === '/api/v1/sin90/weeks') return { ok: true, status: 201, data: { id: 'week_1', iso_week: '2026-W47' } }
      return { ok: true, status: 202, data: { id: 'p1', status: 'pending' } }
    })
    const out = await performSin90Write({ op: 'carryOver', taskId: 'task_1', isoWeek: '2026-W47' }, {
      key: () => ({ ok: true, human: HUMAN }),
      operation: async (method, path) => resolveOperation(SIN90, method, path),
      request,
    })
    expect(out.ok).toBe(true)
    expect(keys).toEqual([null, HUMAN, HUMAN])
    expect(calls[2]?.path).toBe('/api/v1/sin90/proposals')
    const body = calls[2]?.body as { ops: { op: string; to_week: string }[]; source: string; status: string }
    expect(body.ops).toEqual([{ op: 'carry_over_task', task_id: 'task_1', to_week: 'week_1' }])
    expect(body.source).toBe('rule')
    expect(body.status).toBe('pending')
  })

  it('validates and performs dataReset and dataRestoreBackup; whole-database ops are not on sin90:write', async () => {
    const { api, request } = caller(true)

    // Illegal requests
    for (const badReq of [
      { op: 'dataReset', template: 'freshman' },
      { op: 'dataReset', template: 'graduate', lang: 'fr' },
      { op: 'dataReset', lang: 'zh' }, // missing template
      { op: 'dataRestoreBackup', name: '../escape.json' },
      { op: 'dataRestoreBackup', name: 'notjson.txt' },
      { op: 'dataRestoreBackup', name: '' },
      { op: 'dataRestoreBackup' },
      // Export/import only exist behind the native file dialogs (#1917 M1).
      { op: 'dataExport' },
      { op: 'dataImport', backup: { format: 'sin90-backup', schema: 18, tables: {} } },
    ]) {
      expect((await performSin90Write(badReq, api)).ok).toBe(false)
    }
    expect(request).not.toHaveBeenCalled()

    // Valid dataReset (empty)
    await performSin90Write({ op: 'dataReset' }, api)
    expect(request).toHaveBeenNthCalledWith(1, { method: 'POST', path: '/api/v1/sin90/data/reset', body: {} }, HUMAN)

    // Valid dataReset (template + lang)
    await performSin90Write({ op: 'dataReset', template: 'graduate', lang: 'zh' }, api)
    expect(request).toHaveBeenNthCalledWith(2, { method: 'POST', path: '/api/v1/sin90/data/reset', body: { template: 'graduate', lang: 'zh' } }, HUMAN)

    // Valid dataRestoreBackup
    await performSin90Write({ op: 'dataRestoreBackup', name: 'auto-20261119-1234.json' }, api)
    expect(request).toHaveBeenNthCalledWith(3, { method: 'POST', path: '/api/v1/sin90/data/restore-backup', body: { name: 'auto-20261119-1234.json' } }, HUMAN)

  })

  it('replaces the selected backup with a complete, importable snapshot', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'sin90-export-'))
    try {
      const file = join(dir, 'backup.json')
      await writeFile(file, 'previous backup')
      const dialogs = {
        showSaveDialog: async () => ({ canceled: false, filePath: file }),
        showOpenDialog: async () => ({ canceled: false, filePaths: [file] }),
      }
      const { api, request } = caller(true)
      const snapshot = { format: 'sin90-backup', tables: { sin90_tasks: [{ id: 't1', status: 'done' }] } }
      request.mockResolvedValueOnce({ ok: true, status: 200, data: snapshot })
      expect((await exportSin90ToFile(api, dialogs)).ok).toBe(true)
      expect(JSON.parse(await readFile(file, 'utf8'))).toEqual(snapshot)
      expect(await readdir(dir)).toEqual(['backup.json'])
      expect((await importSin90FromFile(api, dialogs)).ok).toBe(true)
      expect(request).toHaveBeenLastCalledWith({
        method: 'POST', path: '/api/v1/sin90/data/import', body: { backup: snapshot },
      }, HUMAN)
    } finally {
      await rm(dir, { recursive: true, force: true })
    }
  })

  it('exportSin90ToFile handles success, cancel, and failures', async () => {
    const { api, request } = caller(true)
    const written: Record<string, string> = {}
    const dialogBridge: Sin90DialogBridge = {
      showSaveDialog: vi.fn(async () => ({ canceled: false, filePath: '/tmp/test-backup.json' })),
      showOpenDialog: vi.fn(),
    }
    const fsBridge: Sin90FsBridge = {
      readFile: vi.fn(),
      writeFile: vi.fn(async (p, c) => { written[p] = c }),
    }

    // Success
    request.mockResolvedValueOnce({ ok: true, status: 200, data: { format: 'sin90-backup', exported_at: '2026-11-19' } })
    const res = await exportSin90ToFile(api, dialogBridge, fsBridge)
    expect(res.ok).toBe(true)
    expect(written['/tmp/test-backup.json']).toContain('sin90-backup')

    // User canceled
    dialogBridge.showSaveDialog = vi.fn(async () => ({ canceled: true }))
    request.mockResolvedValueOnce({ ok: true, status: 200, data: { format: 'sin90-backup' } })
    const cancelRes = await exportSin90ToFile(api, dialogBridge, fsBridge)
    expect(cancelRes.ok).toBe(false)
    expect(cancelRes.status).toBe(499)

    // Write file failed
    dialogBridge.showSaveDialog = vi.fn(async () => ({ canceled: false, filePath: '/tmp/bad.json' }))
    fsBridge.writeFile = vi.fn(async () => { throw new Error('disk full') })
    request.mockResolvedValueOnce({ ok: true, status: 200, data: { format: 'sin90-backup' } })
    const writeErrRes = await exportSin90ToFile(api, dialogBridge, fsBridge)
    expect(writeErrRes.ok).toBe(false)
    expect(writeErrRes.status).toBe(500)
  })

  it('importSin90FromFile handles success, cancel, invalid JSON, and bad format', async () => {
    const { api, request } = caller(true)
    request.mockResolvedValue({ ok: true, status: 200, data: { ok: true } })

    const dialogBridge: Sin90DialogBridge = {
      showSaveDialog: vi.fn(),
      showOpenDialog: vi.fn(async () => ({ canceled: false, filePaths: ['/tmp/import.json'] })),
    }
    let fileContent = JSON.stringify({ format: 'sin90-backup', schema: 18 })
    const fsBridge: Sin90FsBridge = {
      readFile: vi.fn(async () => fileContent),
      writeFile: vi.fn(),
    }

    // Success
    const res = await importSin90FromFile(api, dialogBridge, fsBridge)
    expect(res.ok).toBe(true)
    expect(request).toHaveBeenCalledWith({
      method: 'POST',
      path: '/api/v1/sin90/data/import',
      body: { backup: { format: 'sin90-backup', schema: 18 } },
    }, HUMAN)

    // Cancel
    dialogBridge.showOpenDialog = vi.fn(async () => ({ canceled: true, filePaths: [] }))
    const cancelRes = await importSin90FromFile(api, dialogBridge, fsBridge)
    expect(cancelRes.ok).toBe(false)
    expect(cancelRes.status).toBe(499)

    // Invalid JSON
    dialogBridge.showOpenDialog = vi.fn(async () => ({ canceled: false, filePaths: ['/tmp/corrupt.json'] }))
    fileContent = '{ bad json'
    const jsonErrRes = await importSin90FromFile(api, dialogBridge, fsBridge)
    expect(jsonErrRes.ok).toBe(false)
    expect(jsonErrRes.status).toBe(400)

    // Bad format
    fileContent = JSON.stringify({ format: 'random-format' })
    const formatErrRes = await importSin90FromFile(api, dialogBridge, fsBridge)
    expect(formatErrRes.ok).toBe(false)
    expect(formatErrRes.status).toBe(400)
  })
})


describe('Sin90 loop contract writes', () => {
  it('sends evaluation, human override, clear and retrospective note through the human key', async () => {
    const { api, request } = caller(true)
    await performSin90Write({ op: 'evaluatePriority' }, api)
    await performSin90Write({ op: 'overridePriority', id: 't1', quadrant: 'schedule', rationale: '用户访谈优先' }, api)
    await performSin90Write({ op: 'clearPriorityOverride', id: 't1' }, api)
    await performSin90Write({ op: 'completionNote', id: 't1', note: '拿到了反馈' }, api)
    expect(request.mock.calls).toEqual([
      [{ method: 'POST', path: '/api/v1/sin90/ai/priority/evaluate', body: {} }, HUMAN],
      [{ method: 'PUT', path: '/api/v1/sin90/tasks/t1/priority/override', body: { quadrant: 'schedule', rationale: '用户访谈优先' } }, HUMAN],
      [{ method: 'DELETE', path: '/api/v1/sin90/tasks/t1/priority/override' }, HUMAN],
      [{ method: 'PUT', path: '/api/v1/sin90/tasks/t1/completion-note', body: { note: '拿到了反馈' } }, HUMAN],
    ])
  })
  it('forwards optional evaluation advice with the human key', async () => {
    const { api, request } = caller(true)
    await performSin90Write({ op: 'evaluatePriority', advice: '先安排用户访谈，再写方案' }, api)
    expect(request).toHaveBeenCalledWith({
      method: 'POST', path: '/api/v1/sin90/ai/priority/evaluate',
      body: { advice: '先安排用户访谈，再写方案' },
    }, HUMAN)
  })

  it('rejects non-string evaluation advice before sending a request', async () => {
    const { api, request } = caller(true)
    expect((await performSin90Write({ op: 'evaluatePriority', advice: 42 }, api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
  })

  it('evaluates only the captured task ids and still attaches the human key', async () => {
    const { api, request } = caller(true)
    await performSin90Write({ op: 'evaluatePriority', id: 'task_1' }, api)
    await performSin90Write({ op: 'evaluatePriority', id: 'task_1', advice: '先安排用户访谈' }, api)
    expect(request.mock.calls).toEqual([
      [{ method: 'POST', path: '/api/v1/sin90/ai/priority/evaluate', body: { task_ids: ['task_1'] } }, HUMAN],
      [{ method: 'POST', path: '/api/v1/sin90/ai/priority/evaluate', body: { task_ids: ['task_1'], advice: '先安排用户访谈' } }, HUMAN],
    ])
  })

  it('refuses a targeted evaluation that would fall back to every unfinished task', async () => {
    const { api, request } = caller(true)
    for (const body of [
      { op: 'evaluatePriority', id: '' },
      { op: 'evaluatePriority', id: '../x' },
      { op: 'evaluatePriority', id: 'task_1', taskIds: ['task_2'] },
      { op: 'evaluatePriority', taskIds: [] },
      { op: 'evaluatePriority', task_ids: [] },
    ]) expect((await performSin90Write(body, api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
  })

  it('rejects invalid quadrants and refuses loop writes without a human key', async () => {
    const { api, request } = caller(true)
    expect((await performSin90Write({ op: 'overridePriority', id: 't1', quadrant: 'urgent', rationale: '' }, api)).ok).toBe(false)
    const locked = caller(false)
    for (const op of ['evaluatePriority', 'overridePriority', 'clearPriorityOverride', 'completionNote']) expect((await performSin90Write({ op, id: 't1' }, locked.api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
    expect(locked.request).not.toHaveBeenCalled()
  })
})


it('starts a weekly review without changing plans and requests advisory summarization', async () => {
  const { api, request } = caller(true)
  expect((await performSin90Write({ op: 'createWeeklyReview', isoWeek: 'bad' }, api)).ok).toBe(false)
  await performSin90Write({ op: 'createWeeklyReview', isoWeek: '2026-W48' }, api)
  await performSin90Write({ op: 'aiSummarize', reviewId: 'r1' }, api)
  expect(request.mock.calls).toEqual([
    [{ method: 'POST', path: '/api/v1/sin90/reviews', body: { kind: 'weekly', period: '2026-W48' } }, HUMAN],
    [{ method: 'POST', path: '/api/v1/sin90/ai/summarize', body: { review_id: 'r1' } }, HUMAN],
  ])
})

describe('reminder writes', () => {
  const good = { op: 'createReminder', title: '找 F 哥', note: '收本月费用', repeat: 'monthly', at: '2026-12-15T10:00:00+07:00', tz: 'Asia/Bangkok' }

  it('creates, cancels and deletes a reminder with the human key', async () => {
    const { api, request } = caller(true)
    await performSin90Write(good, api)
    await performSin90Write({ op: 'createReminder', title: ' 交电费 ', note: '  ', repeat: 'none', at: '2026-12-20T08:30:00Z', tz: 'UTC' }, api)
    await performSin90Write({ op: 'cancelReminder', id: 'rem_1' }, api)
    await performSin90Write({ op: 'deleteReminder', id: 'rem_1' }, api)
    expect(request.mock.calls).toEqual([
      [{ method: 'POST', path: '/api/v1/sin90/reminders', body: { title: '找 F 哥', note: '收本月费用', repeat: 'monthly', at: '2026-12-15T10:00:00+07:00', tz: 'Asia/Bangkok' } }, HUMAN],
      [{ method: 'POST', path: '/api/v1/sin90/reminders', body: { title: '交电费', repeat: 'none', at: '2026-12-20T08:30:00Z', tz: 'UTC' } }, HUMAN],
      [{ method: 'PATCH', path: '/api/v1/sin90/reminders/rem_1', body: { status: 'cancelled' } }, HUMAN],
      [{ method: 'DELETE', path: '/api/v1/sin90/reminders/rem_1' }, HUMAN],
    ])
  })

  it('refuses unknown fields and bad values without sending', async () => {
    const { api, request } = caller(true)
    for (const body of [
      { ...good, cron: '0 10 15 * *' },
      { ...good, status: 'done' },
      { ...good, task_id: 't1' },
      { ...good, title: '' },
      { ...good, title: 'x'.repeat(201) },
      { ...good, note: 'x'.repeat(2001) },
      { ...good, note: 7 },
      { ...good, repeat: 'hourly' },
      { ...good, at: '2026-12-15 10:00' },
      { ...good, at: '2026-12-15T10:00:00' },
      { ...good, at: '2026-13-45T10:00:00+07:00' },
      { ...good, tz: '../etc/passwd' },
      { ...good, tz: undefined },
      { op: 'cancelReminder', id: '../tasks/t1' },
      { op: 'cancelReminder', id: 'rem_1', status: 'done' },
      { op: 'cancelReminder' },
      { op: 'deleteReminder', id: 'a/b' },
      { op: 'deleteReminder', id: 'rem_1', all: true },
      { op: 'updateReminder', id: 'rem_1', title: 'x' },
    ]) expect((await performSin90Write(body, api)).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
  })

  it('does not send a reminder write when the human key is missing', async () => {
    const { api, request } = caller(false)
    for (const body of [good, { op: 'cancelReminder', id: 'rem_1' }, { op: 'deleteReminder', id: 'rem_1' }]) {
      expect((await performSin90Write(body, api)).ok).toBe(false)
    }
    expect(request).not.toHaveBeenCalled()
  })
})

describe('Sin90 writes follow the module declaration', () => {
  it('sends with the human key what Sin90 declares as write or confirm', async () => {
    const { api, request } = caller(true)
    expect((await performSin90Write({ op: 'capture', text: 'a' }, api)).ok).toBe(true)
    expect((await performSin90Write({ op: 'dataReset' }, api)).ok).toBe(true)
    expect(request.mock.calls.map((c) => c[1])).toEqual([HUMAN, HUMAN])
  })

  it('refuses without sending when the module list is unavailable', async () => {
    const { api, request } = caller(true, null)
    const out = await performSin90Write({ op: 'capture', text: 'a' }, api)
    expect(out.ok).toBe(false)
    expect(out.status).toBe(403)
    expect(request).not.toHaveBeenCalled()
  })

  it('refuses an operation the declaration does not list', async () => {
    const without = SIN90.map((m) => ({ ...m, operations: (m.operations ?? []).filter((op) => op.name !== 'capture') }))
    const { api, request } = caller(true, without)
    expect((await performSin90Write({ op: 'capture', text: 'a' }, api)).ok).toBe(false)
    expect((await performSin90Write({ op: 'createTask', title: 'x' }, api)).ok).toBe(true)
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('refuses when Sin90 is not mounted or declares no operations', async () => {
    for (const modules of [
      parseOsModules(osBody({ state: 'disabled' })) as DeclaredModule[],
      parseOsModules(osBody({ operations: null })) as DeclaredModule[],
      [],
    ]) {
      const { api, request } = caller(true, modules)
      expect((await performSin90Write({ op: 'capture', text: 'a' }, api)).ok).toBe(false)
      expect(request).not.toHaveBeenCalled()
    }
  })

  it('export and import refuse without the declaration', async () => {
    const { api, request } = caller(true, null)
    expect((await exportSin90ToFile(api, { showSaveDialog: vi.fn(), showOpenDialog: vi.fn() }, { readFile: vi.fn(), writeFile: vi.fn() })).ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
  })
})
