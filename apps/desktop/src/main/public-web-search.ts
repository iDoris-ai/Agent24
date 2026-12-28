// UI-43: the desktop main process runs the installed agent-reach. The renderer
// names a short query; it does not name the program. Egress uses the same
// classification as a knowledge entry: main reads its own session history and
// asks the daemon about those runs. A missing floor is not a classified
// reply; main may then search only a query it rebuilds from the stored user
// words. An ordinary floor uses the caller's query only when those same
// stored user words contain it. A name that exists only in an assistant
// reply is not sent. Run ids on the IPC payload are not a decision. A
// payload may still carry `runIds` so a caller written against the previous
// argument keeps parsing.

import { execFile as execFileCb } from 'node:child_process'
import path from 'node:path'
import { promisify } from 'node:util'
import { CHAT_HISTORY_ID, type ChatHistoryMessage, type ChatHistoryRecord } from '../shared/chat-history'
import { classifyPublicWeb, cleanPublicQuery, confirmExplicitWeb, isLocalPublicWebTurn, parseAgentReachSearch, PUBLIC_WEB_OFFER, typedPublicText, type PublicWebSearchResult } from '../shared/public-web-answer'
import { classify, type AdmissionReader } from './knowledge-entry-admission'
import { defaultTickerFetch, fetchBtcUsdSpotQuote, isOrdinaryBtcUsdSpotQuery, type TickerFetch } from './spot-quote'

const LOCAL_OFFER = new Set<string>(Object.values(PUBLIC_WEB_OFFER))

/**
 * Query for a fresh session whose floor is `missing` because nothing was
 * classified. The words come only from user turns in the stored record.
 * An assistant turn is allowed only when it is the local offer; a run id,
 * a document, or any other reply blocks this path. Knowledge `classify`
 * is unchanged and still refuses `missing`.
 */
export function missingFloorPublicQuery(messages: readonly ChatHistoryMessage[]): string | null {
  if (messages.some(message => isLocalPublicWebTurn(message.content))) return null
  if (messages.some(message => message.role === 'assistant' && (Boolean(message.run_id) || !LOCAL_OFFER.has(message.content.trim())))) return null
  const users = messages.filter(message => message.role === 'user').map(message => ({ role: 'user' as const, content: typedPublicText(message.content) }))
  const last = users.at(-1)
  if (!last) return null
  const previous = messages.at(-2)
  const consent = confirmExplicitWeb(previous?.role === 'assistant' ? previous.content : undefined, last.content)
  const turns = consent ? [...users.slice(0, -1), { role: 'user', content: consent }] : users
  const decision = classifyPublicWeb(turns)
  if (decision.kind !== 'search' || !users.some(message => message.content.includes(decision.query))) return null
  return decision.query
}

/** The outbound query is words the user typed, after a document or knowledge prefix is removed. */
function coversTypedUserWords(messages: readonly ChatHistoryMessage[], query: string): boolean {
  return messages.some(message => message.role === 'user' && typedPublicText(message.content).includes(query))
}

const execFileDefault = promisify(execFileCb)

export type PublicWebExec = (
  file: string,
  args: readonly string[],
  options: { timeout: number; maxBuffer: number; env: NodeJS.ProcessEnv },
) => Promise<{ stdout: string; stderr: string }>

export function installedAgentReach(home: string): string {
  return path.join(home, '.local', 'bin', 'agent-reach')
}

const RUN_ID = /^[A-Za-z0-9_-]{1,80}$/

export type PublicWebSearchInput = { query: string; sessionId: string; runIds: string[] }

/** The only object the renderer may send. An executable field is refused. `runIds` is accepted and ignored. */
export function parsePublicWebSearchInput(input: unknown): PublicWebSearchInput | null {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) return null
  const keys = Object.keys(input)
  if (keys.some((key) => key !== 'query' && key !== 'sessionId' && key !== 'runIds')) return null
  const body = input as { query?: unknown; sessionId?: unknown; runIds?: unknown }
  if (typeof body.query !== 'string' || typeof body.sessionId !== 'string' || !CHAT_HISTORY_ID.test(body.sessionId)) return null
  const runIds = body.runIds === undefined ? [] : body.runIds
  if (!Array.isArray(runIds) || runIds.length > 64 || runIds.some((id) => typeof id !== 'string' || !RUN_ID.test(id))) return null
  return { query: body.query, sessionId: body.sessionId, runIds }
}

type Transcript = Pick<ChatHistoryRecord, 'id' | 'messages'> | null

export async function searchPublicWeb(
  input: PublicWebSearchInput,
  deps: {
    executable: string
    history: (sessionId: string) => Transcript | Promise<Transcript>
    reader: AdmissionReader
    execFile: PublicWebExec
    fetchTicker?: TickerFetch
    now?: () => number
  },
): Promise<PublicWebSearchResult> {
  let record: Pick<ChatHistoryRecord, 'id' | 'messages'> | null
  try {
    record = await deps.history(input.sessionId)
  } catch {
    return { ok: false, reason: 'refused' }
  }
  // No trusted transcript, or one that is not this session: nothing may leave.
  if (!record || record.id !== input.sessionId) return { ok: false, reason: 'refused' }
  const admission = await classify(record, deps.reader)
  const asked = cleanPublicQuery(input.query)
  // `missing` here is a session that never reached a classified reply. The
  // renderer query is not authority: main rebuilds it from the stored user words.
  let query = asked
  if (!admission.ok) {
    if (admission.reason !== 'floor_missing') return { ok: false, reason: 'refused' }
    const rebuilt = missingFloorPublicQuery(record.messages)
    if (!rebuilt || rebuilt !== asked) return { ok: false, reason: 'refused' }
    query = rebuilt
  } else if (!query || !coversTypedUserWords(record.messages, query)) {
    // The page asks for a public term. Do not search a subject taken from an assistant reply.
    return { ok: false, reason: 'no-query' }
  }
  if (!query) return { ok: false, reason: 'no-query' }
  // A live BTC-USD quote is one fixed public request. It does not fall through to web search.
  if (isOrdinaryBtcUsdSpotQuery(query)) return fetchBtcUsdSpotQuote(deps.fetchTicker ?? defaultTickerFetch(), deps.now ?? Date.now)
  let stdout = ''
  try {
    const homeBin = path.dirname(deps.executable)
    const result = await deps.execFile(deps.executable, ['web', 'search', query, '--limit', '5'], {
      timeout: 60_000,
      maxBuffer: 2_000_000,
      env: {
        HOME: process.env.HOME, TMPDIR: process.env.TMPDIR, LANG: process.env.LANG,
        HTTPS_PROXY: process.env.HTTPS_PROXY, HTTP_PROXY: process.env.HTTP_PROXY,
        NO_PROXY: process.env.NO_PROXY, SSL_CERT_FILE: process.env.SSL_CERT_FILE,
        EXA_API_KEY: process.env.EXA_API_KEY,
        PATH: `${homeBin}${path.delimiter}${process.env.PATH ?? '/usr/bin:/bin:/opt/homebrew/bin'}`,
      },
    })
    stdout = result.stdout
  } catch (error) {
    const missing = typeof error === 'object' && error !== null && 'code' in error && (error as { code?: string }).code === 'ENOENT'
    return { ok: false, reason: missing ? 'unavailable' : 'failed' }
  }
  return parseAgentReachSearch(stdout)
}

export function defaultPublicWebExec(): PublicWebExec {
  return (file, args, options) => execFileDefault(file, [...args], options)
}
