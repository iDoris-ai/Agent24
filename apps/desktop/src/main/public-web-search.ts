// UI-43: the desktop main process runs the installed agent-reach. The renderer
// names a short query; it does not name the program. Egress uses the same
// classification as a knowledge entry: main reads its own session history and
// asks the daemon about those runs. Run ids on the IPC payload are not a
// decision. A payload may still carry `runIds` so a caller written against
// the previous argument keeps parsing.

import { execFile as execFileCb } from 'node:child_process'
import path from 'node:path'
import { promisify } from 'node:util'
import type { ChatHistoryRecord } from '../shared/chat-history'
import { cleanPublicQuery, parseAgentReachSearch, type PublicWebSearchResult } from '../shared/public-web-answer'
import { classify, type AdmissionReader } from './knowledge-entry-admission'

const execFileDefault = promisify(execFileCb)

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

export type PublicWebSearchInput = { query: string; sessionId: string; runIds: string[] }

/** The only object the renderer may send. An executable field is refused. `runIds` is accepted and ignored. */
export function parsePublicWebSearchInput(input: unknown): PublicWebSearchInput | null {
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
  input: PublicWebSearchInput,
  deps: {
    executable: string
    history: (sessionId: string) => Pick<ChatHistoryRecord, 'id' | 'messages'> | null
    reader: AdmissionReader
    execFile: PublicWebExec
  },
): Promise<PublicWebSearchResult> {
  let record: Pick<ChatHistoryRecord, 'id' | 'messages'> | null
  try {
    record = deps.history(input.sessionId)
  } catch {
    return { ok: false, reason: 'refused' }
  }
  // No trusted transcript, or one that is not this session: nothing may leave.
  if (!record || record.id !== input.sessionId) return { ok: false, reason: 'refused' }
  const admission = await classify(record, deps.reader)
  if (!admission.ok) return { ok: false, reason: 'refused' }
  const query = cleanPublicQuery(input.query)
  if (!query) return { ok: false, reason: 'no-query' }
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
