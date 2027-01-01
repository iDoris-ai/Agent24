// A main-chat turn with Knowledge on (decision 2026-10-30-main-chat-knowledge-path,
// David chose A): `/api/v1/chat` offers no tools, so the turn goes to
// `/api/v1/runs`, the agent loop, where the Knowledge tools are. Main sets the
// run's Knowledge binding on the way (backend-proxy.ts `withKnowledgeBinding`);
// nothing here names one. A run needs a session that exists, so the
// conversation gets a real one first.

import type { RunKnowledge } from './knowledge-grounding'
import { asksAcrossLibraries } from './chat/cross-knowledge'
import { runDocumentsOfRun, type RunDocuments } from './chat/DocumentsOutcome'

/** David 2026-12-01 (2026-11-30-scene1-d1, C): the model decides whether to
 * search. Searching every plain turn first put what it found into the
 * conversation, which then could not use the network or run commands.
 * David 2026-12-02 (2026-12-02-d1-kb-not-searched, D): it decides on its own
 * first (`knowledgeFirst`). UI-24: the wording is the one measured: with 「还没有
 * 检索结果就先用 knowledge_search 查」 a 4-bit model searched on 16 of 60 first
 * turns that need none (「红楼梦的作者是谁」), with this one on 1. */
export const KNOWLEDGE_HINT = '（知识库已开启：问题涉及用户自己的资料、所在单位的文件或制度，或者要求给出处时，先用 knowledge_search 查，'
  + '依据查到的内容回答并注明出处；没查到就说明没查到，再按常识回答。常识、闲聊、写作、翻译，以及要联网或运行命令的事不用查。回答里不要提工具名。）'

/** 「记住…」 is kept as the user said it: personal memory takes only a turn that
 * starts with it (agent24-agent retain.rs), so nothing goes in front. */
const REMEMBER = /^\s*(请你|麻烦你|你帮我|请帮我|帮我|请|麻烦|你)?\s*(记一下|记住|记好|记着)/

/** The run's prompt for a plain turn with Knowledge in effect. */
export function knowledgePrompt(text: string): string {
  if (REMEMBER.test(text)) return text
  return `${KNOWLEDGE_HINT}\n${asksAcrossLibraries(text) ? `${CROSS_HINT}\n` : ''}${text}`
}

/** L7-K1: a question across libraries (cross-knowledge.ts). Scope is not
 * touched: the search already covers every library the user may use. */
export const CROSS_HINT = '（这句话涉及不止一个知识库：用 knowledge_search 查，检索结果里每条带 knowledge_base_id，按它分组，'
  + '分别说明各库怎么说，再对照；每一点都要来自检索结果，哪个库没有就写没有，不要编。）'

/** Asked to write something new (「写一篇八百字散文」「帮我起草一段介绍」): the
 * knowledge bases have nothing to add, so the turn gets no hint (General,
 * 0.6.75). The model can still search if it wants to. */
const WRITE = /^(请|麻烦)?(你)?(帮我|给我)?(写|起草|创作|编写|编一|作一)/

/** A question the knowledge bases may answer: not a 「记住…」 turn, not a
 * request to write something new. */
export function mayUseKnowledge(text: string): boolean {
  const q = text.trim()
  return q.length > 0 && !REMEMBER.test(q) && !WRITE.test(q)
}

/** What the daemon searches first, and the words it asks the model about
 * before it does (RunCreate `knowledge_query`, `knowledge_judge`). */
export interface KnowledgeFirst { query: string; judge: string }

/** A follow-up says too little to search with (「那住宿呢？」), so the user's
 * words before it go along. A whole question is searched as said. */
const FOLLOW_UP_MAX = 12
const BEFORE_MAX = 200

export function knowledgeFirst(text: string, before: string | null): KnowledgeFirst {
  const q = text.trim()
  const said = before?.trim().replace(/\s+/g, ' ').slice(0, BEFORE_MAX) || null
  return {
    query: said !== null && q.length <= FOLLOW_UP_MAX ? `${said} ${q}` : q,
    judge: said !== null ? `上一句：${said}\n用户：${q}` : `用户：${q}`,
  }
}

export const POLL_MS = 1_000
/** As long as `/api/v1/chat` may take for one reply (backend-proxy.ts). */
export const MAX_WAIT_MS = 10 * 60_000

type Proxy = Window['agent24']['backendProxy']

/** `knowledge`: what the run's Knowledge tools did, as the daemon tells it
 * (null when the run had no binding). */
export type KnowledgeTurn =
  | { kind: 'answer'; text: string; knowledge: RunKnowledge | null; runId: string; documents: RunDocuments | null | undefined }
  | { kind: 'failed'; code: string; message: string }
  /** M4 A4: the turn stopped waiting, the run goes on: it is the
   *  conversation's task from now on, its card shows how it does. */
  | { kind: 'ongoing'; runId: string; status: string }

export interface TurnDeps {
  proxy: Proxy
  /** M4 A2: told the run's id once the daemon has made it. */
  onRunStarted?: (runId: string) => void
  /** Told each time the run waits on an approval, and once it no longer does. */
  onAwaitingApproval?: (waiting: boolean) => void
  sleep?: (ms: number) => Promise<void>
  now?: () => number
}

const sleepFor = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))

function failure(data: unknown, fallback: string): KnowledgeTurn {
  const err = (data as { error?: { code?: string; message?: string } } | null)?.error
  return { kind: 'failed', code: err?.code ?? fallback, message: err?.message ?? fallback }
}

/** A session for the conversation, created once. */
export async function createChatSession(proxy: Proxy): Promise<string | null> {
  const res = await proxy({ method: 'POST', path: '/api/v1/sessions', body: { title: '', channel: 'desktop' } })
  const id = (res.data as { id?: unknown } | null)?.id
  return res.ok && typeof id === 'string' ? id : null
}

/** Asks `prompt` as a run in `sessionId` and waits for its answer.
 * `headroomConfirmed`: the user confirmed iDoris's reserved memory for this
 * turn (RunCreate `headroom_confirmed`), as on `/api/v1/chat`. */
export async function askWithKnowledge(
  prompt: string,
  sessionId: string,
  deps: TurnDeps,
  headroomConfirmed = false,
  skillId: string | null = null,
  first: KnowledgeFirst | null = null,
  thinking: 'direct' | 'deep' | null = null,
): Promise<KnowledgeTurn> {
  const sleep = deps.sleep ?? sleepFor
  const now = deps.now ?? Date.now
  const body: { prompt: string; session_id: string; headroom_confirmed?: boolean; skill_id?: string; knowledge_query?: string; knowledge_judge?: string; thinking?: 'direct' | 'deep' } =
    headroomConfirmed ? { prompt, session_id: sessionId, headroom_confirmed: true } : { prompt, session_id: sessionId }
  if (thinking) body.thinking = thinking
  // Every round of this conversation names the skill again. The daemon does not remember it.
  if (skillId) body.skill_id = skillId
  if (first) {
    body.knowledge_query = first.query
    body.knowledge_judge = first.judge
  }
  const created = await deps.proxy({ method: 'POST', path: '/api/v1/runs', body })
  const runId = (created.data as { id?: unknown } | null)?.id
  if (!created.ok || typeof runId !== 'string') return failure(created.data, 'run_not_started')
  deps.onRunStarted?.(runId)
  const deadline = now() + MAX_WAIT_MS
  let waiting = false
  let last: string | null = null
  while (now() < deadline) {
    await sleep(POLL_MS)
    const res = await deps.proxy({ method: 'GET', path: `/api/v1/runs/${encodeURIComponent(runId)}` })
    if (!res.ok) continue
    const run = res.data as { status?: string; output?: { text?: string } | null; error?: { code?: string; message?: string } | null; knowledge?: RunKnowledge | null }
    if (typeof run.status === 'string') last = run.status
    const approval = run.status === 'awaiting_approval'
    if (approval !== waiting) {
      waiting = approval
      deps.onAwaitingApproval?.(approval)
    }
    if (run.status === 'completed') {
      // M1: the daemon no longer tells the run's document writes on
      // `GET /runs/{id}`; the page tells them from its trajectory.
      const documents = await runDocumentsOfRun(deps.proxy, runId)
      return { kind: 'answer', text: run.output?.text ?? '', knowledge: run.knowledge ?? null, runId, documents }
    }
    if (run.status === 'failed' || run.status === 'cancelled') return failure(run, `run_${run.status}`)
  }
  // M4 A4: a run still going on is left to go on, as the conversation's
  // task with a card; one never seen is not left running unseen.
  if (last === 'queued' || last === 'running' || last === 'awaiting_approval') return { kind: 'ongoing', runId, status: last }
  await deps.proxy({ method: 'POST', path: `/api/v1/runs/${encodeURIComponent(runId)}/cancel` })
  return { kind: 'failed', code: 'run_timeout', message: 'run_timeout' }
}
