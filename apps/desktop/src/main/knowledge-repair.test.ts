import { describe, expect, it, vi } from 'vitest'
import { KnowledgeRepair, REOPEN_WINDOW_MS } from './knowledge-repair'
import type { KnowledgeStatus, LiteKnowledgeStatus } from '../shared/ipc-types'

type Reach = NonNullable<KnowledgeStatus['reachability']>['state']

function rig(init: { source?: 'local' | 'remote'; enabled?: boolean; lite?: LiteKnowledgeStatus; reach?: Reach; binding?: string | null; http?: Record<string, number> } = {}) {
  const s = {
    source: init.source ?? 'local', enabled: init.enabled ?? true, lite: init.lite ?? ({ phase: 'ready' } as LiteKnowledgeStatus),
    reach: init.reach ?? ('ok' as Reach), binding: init.binding === undefined ? 'b#1' : init.binding,
    http: init.http ?? {}, now: 0, duringCheck: undefined as (() => void) | undefined,
  }
  const status = () => ({ enabled: s.enabled, source: s.source, reachability: { state: s.reach, checkedAt: null } }) as KnowledgeStatus
  const lite = {
    status: () => s.lite,
    enable: vi.fn(async () => {}),
    restart: vi.fn(async () => {}),
  }
  const asked: string[] = []
  const repair = new KnowledgeRepair({
    controller: () => ({
      status, checkReachability: async () => { s.duringCheck?.(); return status() }, viewBinding: () => s.binding,
      activeTarget: () => ({ endpoint: 'http://127.0.0.1:5000/api/v1', knowledgeBaseIds: ['kb'] }),
    }),
    lite: () => lite,
    fetch: async (url) => {
      asked.push(url)
      const path = new URL(url).pathname
      return new Response(null, { status: s.http[path] ?? (path.startsWith('/embed-admin') ? 200 : 401) })
    },
    now: () => s.now,
    sleep: async (ms) => { s.now += ms },
  })
  return { s, lite, repair, asked }
}

describe('KnowledgeRepair', () => {
  it('a Lite that gave up is started again, then the page may be reopened', async () => {
    const t = rig({ lite: { phase: 'failed', reason: 'start_failed' } })
    t.lite.enable.mockImplementation(async () => { t.s.lite = { phase: 'ready' } })
    expect(await t.repair.run(false)).toEqual({ cause: null, tried: ['local_start_failed'], local: true, reopen: true })
    expect(t.lite.enable).toHaveBeenCalledTimes(1)
  })

  it('a Lite that does not answer is restarted; a remote service never is', async () => {
    const t = rig({ reach: 'unreachable' })
    t.lite.restart.mockImplementation(async () => { t.s.reach = 'ok' })
    expect(await t.repair.run(false)).toMatchObject({ cause: null, tried: ['unreachable'], reopen: true })

    const r = rig({ source: 'remote', reach: 'unreachable' })
    expect(await r.repair.run(false)).toEqual({ cause: 'unreachable', tried: ['unreachable'], local: false, reopen: false })
    expect(r.lite.restart).not.toHaveBeenCalled()
    expect(r.lite.enable).not.toHaveBeenCalled()
  })

  it('waits for a Lite still starting, bounded', async () => {
    const t = rig({ lite: { phase: 'starting' } })
    expect(await t.repair.run(false)).toEqual({ cause: 'local_starting', tried: ['local_starting'], local: true, reopen: false })
    expect(t.s.now).toBeLessThanOrEqual(61_000)
  })

  it('each fix is tried once: no model service stays the cause, named', async () => {
    const t = rig({ lite: { phase: 'failed', reason: 'embedding_unavailable' } })
    expect(await t.repair.run(false)).toEqual({ cause: 'local_embedding', tried: ['local_embedding'], local: true, reopen: false })
    expect(t.lite.enable).toHaveBeenCalledTimes(1)
  })

  it.each([
    ['/embed-admin/knowledge-bases'],
    ['/api/v1/agent24/knowledge/ui/session'],
  ])('a service up but without %s is page_missing, not unreachable, and is not restarted (the 11-29 case)', async (path) => {
    const t = rig({ http: { [path]: 404 } })
    expect(await t.repair.run(false)).toEqual({ cause: 'page_missing', tried: [], local: true, reopen: false })
    expect(t.lite.restart).not.toHaveBeenCalled()
  })

  it('a remote key is the user’s: unauthorized is reported, nothing is tried', async () => {
    const t = rig({ source: 'remote', reach: 'unauthorized' })
    expect(await t.repair.run(false)).toMatchObject({ cause: 'unauthorized', tried: [] })
  })

  it('Knowledge off: says so and touches nothing', async () => {
    const t = rig({ enabled: false, lite: { phase: 'off' }, binding: null })
    expect(await t.repair.run(false)).toMatchObject({ cause: 'off', tried: [] })
    expect(t.lite.enable).not.toHaveBeenCalled()
    expect(t.asked).toEqual([])
  })

  it.each([
    ['turned off', { enabled: false }],
    ['switched to remote', { source: 'remote' as const }],
  ])('%s while it is being looked into: the Lite is not started again', async (_name, change) => {
    const t = rig({ reach: 'unreachable' })
    t.s.duringCheck = () => Object.assign(t.s, change)
    const report = await t.repair.run(false)
    expect(t.lite.restart).not.toHaveBeenCalled()
    expect(t.lite.enable).not.toHaveBeenCalled()
    expect(report.reopen).toBe(false)
    expect(report.local).toBe(t.s.source === 'local')
  })

  it('reopens on its own once per binding in the window; asked by the user, always', async () => {
    const t = rig()
    expect((await t.repair.run(false)).reopen).toBe(true)
    expect((await t.repair.run(false)).reopen).toBe(false)
    expect((await t.repair.run(true)).reopen).toBe(true)
    expect((await t.repair.run(false)).reopen).toBe(false)
    t.s.binding = 'b#2'
    expect((await t.repair.run(false)).reopen).toBe(true)
    t.s.now += REOPEN_WINDOW_MS
    expect((await t.repair.run(false)).reopen).toBe(true)
  })
})
