import { describe, it, expect, vi } from 'vitest'
import { askWithKnowledge, createChatSession, CROSS_HINT, KNOWLEDGE_HINT, knowledgeFirst, knowledgePrompt, MAX_WAIT_MS, mayUseKnowledge } from './chat-knowledge'

type Req = { method: string; path: string; body?: unknown }
const ok = (data: unknown) => ({ ok: true, status: 200, data })

function proxyWith(statuses: unknown[]) {
  const calls: Req[] = []
  let i = 0
  const proxy = vi.fn(async (req: Req) => {
    calls.push(req)
    if (req.method === 'POST' && req.path === '/api/v1/runs') return ok({ id: 'run_1' })
    if (req.method === 'POST' && req.path === '/api/v1/sessions') return { ok: true, status: 201, data: { id: 'sess_1' } }
    // S2: a completed run's document writes come from its trajectory.
    if (req.method === 'GET' && req.path.endsWith('/trajectory')) return ok({ messages: [] })
    if (req.method === 'GET') return ok(statuses[Math.min(i++, statuses.length - 1)])
    return ok({})
  })
  return { calls, proxy: proxy as unknown as Window['agent24']['backendProxy'] }
}

describe('chat-knowledge', () => {
  it('creates a real session for the conversation', async () => {
    const { calls, proxy } = proxyWith([])
    expect(await createChatSession(proxy)).toBe('sess_1')
    expect(calls[0]).toEqual({ method: 'POST', path: '/api/v1/sessions', body: { title: '', channel: 'desktop' } })
  })

  it('asks as a run in the session, naming no binding, and waits for the answer', async () => {
    const knowledge = { searched: true, read_chunks: [{ knowledge_id: 'doc-7', chunk_id: 'chk-71' }] }
    const { calls, proxy } = proxyWith([{ status: 'running' }, { status: 'completed', output: { text: '答案 [来源]' }, knowledge }])
    const turn = await askWithKnowledge('报销流程？', 'sess_1', { proxy, sleep: async () => {} })
    expect(turn).toEqual({ kind: 'answer', text: '答案 [来源]', knowledge, runId: 'run_1', documents: null })
    expect(calls[0]).toEqual({ method: 'POST', path: '/api/v1/runs', body: { prompt: '报销流程？', session_id: 'sess_1' } })
    expect(calls.filter((c) => c.method === 'GET').map((c) => c.path))
      .toEqual(['/api/v1/runs/run_1', '/api/v1/runs/run_1', '/api/v1/runs/run_1/trajectory'])
  })

  it('sends the iDoris headroom confirmation only when the user gave it', async () => {
    const plain = proxyWith([{ status: 'completed', output: { text: 'x' } }])
    await askWithKnowledge('q', 's', { proxy: plain.proxy, sleep: async () => {} })
    expect(plain.calls[0]?.body).not.toHaveProperty('headroom_confirmed')
    const confirmed = proxyWith([{ status: 'completed', output: { text: 'x' } }])
    await askWithKnowledge('q', 's', { proxy: confirmed.proxy, sleep: async () => {} }, true)
    expect(confirmed.calls[0]?.body).toEqual({ prompt: 'q', session_id: 's', headroom_confirmed: true })
    const chosen = proxyWith([{ status: 'completed', output: { text: 'x' } }])
    await askWithKnowledge('q', 's', { proxy: chosen.proxy, sleep: async () => {} }, false, null, null, 'direct')
    expect(chosen.calls[0]?.body).toEqual({ prompt: 'q', session_id: 's', thinking: 'direct' })
    expect(plain.calls[0]?.body).not.toHaveProperty('thinking')
  })

  it('reports an approval wait once, then its end', async () => {
    const seen: boolean[] = []
    const { proxy } = proxyWith([{ status: 'awaiting_approval' }, { status: 'awaiting_approval' }, { status: 'completed', output: { text: 'x' } }])
    await askWithKnowledge('q', 's', { proxy, sleep: async () => {}, onAwaitingApproval: (w) => seen.push(w) })
    expect(seen).toEqual([true, false])
  })

  it('returns the run failure and cancels a run it gives up on', async () => {
    const failed = proxyWith([{ status: 'failed', error: { code: 'model_unavailable', message: 'no model' } }])
    expect(await askWithKnowledge('q', 's', { proxy: failed.proxy, sleep: async () => {} }))
      .toEqual({ kind: 'failed', code: 'model_unavailable', message: 'no model' })

    // M4 A4: a run it never saw is not left running unseen.
    let t = 0
    const unseen = proxyWith([])
    const lost = vi.fn(async (req: Req) => (req.method === 'GET' ? { ok: false, status: 503, data: null } : (unseen.proxy as unknown as (r: Req) => Promise<unknown>)(req)))
    const turn = await askWithKnowledge('q', 's', { proxy: lost as unknown as Window['agent24']['backendProxy'], sleep: async (ms) => { t += ms }, now: () => t * (MAX_WAIT_MS / 3000) })
    expect(turn).toMatchObject({ kind: 'failed', code: 'run_timeout' })
    expect(lost.mock.calls.at(-1)?.[0]).toEqual({ method: 'POST', path: '/api/v1/runs/run_1/cancel' })
  })

  it.each(['queued', 'running', 'awaiting_approval'])('M4 A4: leaves a run still %s to go on when it stops waiting, as the conversation\'s task', async status => {
    let t = 0
    const slow = proxyWith([{ status }])
    const turn = await askWithKnowledge('q', 's', { proxy: slow.proxy, sleep: async (ms) => { t += ms }, now: () => t * (MAX_WAIT_MS / 3000) })
    expect(turn).toEqual({ kind: 'ongoing', runId: 'run_1', status })
    expect(slow.calls.some(c => c.path.endsWith('/cancel'))).toBe(false)
  })
})

describe('knowledgePrompt', () => {
  it('says when to search the knowledge bases, in front of a plain question', () => {
    expect(knowledgePrompt('烧开水要多久')).toBe(`${KNOWLEDGE_HINT}\n烧开水要多久`)
  })
  it('leaves 「记住…」 as said, so personal memory still takes it', () => {
    for (const text of ['记住我家的猫叫豆豆，今年三岁。', '记住：我每周三下午去游泳', '请帮我记一下明天交报告', '你记着我不吃香菜']) {
      expect(knowledgePrompt(text)).toBe(text)
    }
  })
})

describe('mayUseKnowledge', () => {
  it('not a 「记住…」 turn, not an empty one, not a request to write something new', () => {
    for (const text of ['记住：我最喜欢的水果是芒果。', '   ', '写一篇八百字散文', '帮我写一段公司介绍', '请帮我起草一封邮件', '给我写首诗']) expect(mayUseKnowledge(text)).toBe(false)
    for (const text of ['烧开水要多久', '高血压每天吃多少盐', '这份合同的押金是多少', '红楼梦这本小说的作者是谁', '这首诗是谁写的', '散文和小说有什么区别', '合同里写一个月押金对吗']) expect(mayUseKnowledge(text)).toBe(true)
  })
})

describe('retrieval is the model\'s decision, asked on its own (David 2026-12-02)', () => {
  it('names what to search and what to judge only on a turn that has them', async () => {
    const run = proxyWith([{ status: 'completed', output: { text: 'ok' } }])
    await askWithKnowledge(knowledgePrompt('烧开水要多久'), 's1', { proxy: run.proxy, sleep: async () => {} }, false, null, knowledgeFirst('烧开水要多久', null))
    expect(run.calls[0]?.body).toEqual({ prompt: `${KNOWLEDGE_HINT}\n烧开水要多久`, session_id: 's1', knowledge_query: '烧开水要多久', knowledge_judge: '用户：烧开水要多久' })
    const plain = proxyWith([{ status: 'completed', output: { text: 'ok' } }])
    await askWithKnowledge('写一首诗', 's1', { proxy: plain.proxy, sleep: async () => {} })
    expect(plain.calls[0]?.body).toEqual({ prompt: '写一首诗', session_id: 's1' })
    expect(KNOWLEDGE_HINT).not.toMatch(/已先|已经查/)
  })
  it('searches a follow-up with the words before it, a whole question as said', () => {
    expect(knowledgeFirst('那住宿呢？', '公司的出差\n餐费标准是多少？')).toEqual({ query: '公司的出差 餐费标准是多少？ 那住宿呢？', judge: '上一句：公司的出差 餐费标准是多少？\n用户：那住宿呢？' })
    expect(knowledgeFirst('公司的出差餐费标准是每天多少？', '你好')).toEqual({ query: '公司的出差餐费标准是每天多少？', judge: '上一句：你好\n用户：公司的出差餐费标准是每天多少？' })
    expect(knowledgeFirst('那住宿呢？', '  ').query).toBe('那住宿呢？')
    expect(knowledgeFirst('那住宿呢？', '长'.repeat(500)).query).toHaveLength(200 + 1 + 5)
  })
})

describe('knowledgePrompt, L7-K1: across libraries', () => {
  it('adds the by-library hint only to a question that spans libraries', () => {
    const across = '公司制度库和项目库里，差旅报销的规定各是怎么说的'
    expect(knowledgePrompt(across)).toBe(`${KNOWLEDGE_HINT}\n${CROSS_HINT}\n${across}`)
    // A plain single-library or general question is not rerouted.
    expect(knowledgePrompt('项目库里的验收标准是什么')).toBe(`${KNOWLEDGE_HINT}\n项目库里的验收标准是什么`)
    expect(knowledgePrompt('烧开水要多久')).toBe(`${KNOWLEDGE_HINT}\n烧开水要多久`)
    // 「记住…」 stays as said even when it names libraries.
    expect(knowledgePrompt('记住各个库里的报销规定不同')).toBe('记住各个库里的报销规定不同')
  })
})
