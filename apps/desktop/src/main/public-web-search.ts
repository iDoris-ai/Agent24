// UI-43: the desktop main process runs the installed agent-reach. The renderer
// names a short query; it does not name the program. The session floor is the
// existing egress check: restricted or unknown sources do not leave the machine.

import { execFile as execFileCb } from 'node:child_process'
import path from 'node:path'
import { promisify } from 'node:util'
import { cleanPublicQuery, parseAgentReachSearch, type PublicWebSearchResult } from '../shared/public-web-answer'
import { defaultTickerFetch, fetchBtcUsdSpotQuote, isOrdinaryBtcUsdSpotQuery, type TickerFetch } from './spot-quote'

const execFileDefault = promisify(execFileCb)

export type PublicWebFloor = 'ordinary' | 'missing' | 'restricted' | 'unknown'

export type PublicWebExec = (
  file: string,
  args: readonly string[],
  options: { timeout: number; maxBuffer: number; env: NodeJS.ProcessEnv },
) => Promise<{ stdout: string; stderr: string }>

export function installedAgentReach(home: string): string {
  return path.join(home, '.local', 'bin', 'agent-reach')
}

const SESSION_ID = /^chat_[a-z0-9_]{1,80}$/
const RUN_ID = /^[A-Za-z0-9_-]{1,80}$/

/** The only object the renderer may send. An executable field is refused. */
export function parsePublicWebSearchInput(input: unknown): { query: string; sessionId: string; runIds: string[] } | null {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) return null
  const keys = Object.keys(input)
  if (keys.some((key) => key !== 'query' && key !== 'sessionId' && key !== 'runIds')) return null
  const body = input as { query?: unknown; sessionId?: unknown; runIds?: unknown }
  if (typeof body.query !== 'string' || typeof body.sessionId !== 'string' || !SESSION_ID.test(body.sessionId)) return null
  const runIds = body.runIds === undefined ? [] : body.runIds
  if (!Array.isArray(runIds) || runIds.length > 64 || runIds.some((id) => typeof id !== 'string' || !RUN_ID.test(id))) return null
  return { query: body.query, sessionId: body.sessionId, runIds }
}

export async function searchPublicWeb(
  input: { query: string; sessionId: string; runIds: string[] },
  deps: {
    executable: string
    floor: (sessionId: string, runIds: readonly string[]) => Promise<PublicWebFloor>
    execFile: PublicWebExec
    fetchTicker?: TickerFetch
    now?: () => number
  },
): Promise<PublicWebSearchResult> {
  let floor: PublicWebFloor
  try {
    floor = await deps.floor(input.sessionId, input.runIds)
  } catch {
    return { ok: false, reason: 'refused' }
  }
  // `missing` has no recorded source. `unknown` and `restricted` stay on device.
  if (floor === 'restricted' || floor === 'unknown') return { ok: false, reason: 'refused' }
  const query = cleanPublicQuery(input.query)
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
