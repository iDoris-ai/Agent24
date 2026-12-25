// Sin90's own player. These routes do not use the human actor key.
// Track index is 0-based; the page shows index + 1.

export const PLAYER_PATH = '/api/v1/sin90/player'
export const PLAYER_READY_MS = 15_000

export type PlayerRun = 'stopped' | 'playing' | 'paused'
export type PlayerMode = 'sequential' | 'shuffle' | 'repeat_one'
export type PlayerError = 'dir_unreadable' | 'no_tracks' | 'audio_unavailable' | 'decode_failed' | 'setup_failed'

export interface PlayerTrack {
  index: number
  total: number
  name: string
}

export interface PlayerState {
  state: PlayerRun
  mode: PlayerMode
  dir: string | null
  track: PlayerTrack | null
  error: PlayerError | null
}

export interface PlayerProxyResponse {
  ok: boolean
  data: unknown
}

export interface PlayerClient {
  proxy: (req: { method: 'GET' | 'POST' | 'PUT'; path: string; body?: unknown }) => Promise<PlayerProxyResponse>
  /** 主进程弹原生选目录和确认框，并完成授权；取消为 null，失败为 { code }。 */
  grantDirectory: () => Promise<{ dir: string | null } | null | { code: string }>
  sleep?: (ms: number) => Promise<void>
  now?: () => number
}

const MODES: readonly PlayerMode[] = ['sequential', 'shuffle', 'repeat_one']
const ERRORS: readonly PlayerError[] = ['dir_unreadable', 'no_tracks', 'audio_unavailable', 'decode_failed']

export function nextMode(mode: PlayerMode): PlayerMode {
  const at = MODES.indexOf(mode)
  return MODES[(at + 1) % MODES.length] ?? 'sequential'
}

export function trackLabel(track: PlayerTrack): string {
  return `${track.index + 1}/${track.total} · ${track.name}`
}

function asMode(value: unknown): PlayerMode | null {
  return MODES.includes(value as PlayerMode) ? value as PlayerMode : null
}

function asError(value: unknown): PlayerError | null {
  return ERRORS.includes(value as PlayerError) ? value as PlayerError : null
}

function errorCode(data: unknown): string | null {
  if (typeof data !== 'object' || data === null || !('error' in data)) return null
  const error = (data as { error?: unknown }).error
  if (typeof error === 'string') return error
  if (typeof error === 'object' && error !== null && 'code' in error) {
    const code = (error as { code?: unknown }).code
    return typeof code === 'string' ? code : null
  }
  return null
}

export function parsePlayer(data: unknown): PlayerState | null {
  if (typeof data !== 'object' || data === null) return null
  const row = data as Record<string, unknown>
  const state = row.state
  const mode = asMode(row.mode)
  if ((state !== 'stopped' && state !== 'playing' && state !== 'paused') || !mode) return null
  if (row.dir !== null && typeof row.dir !== 'string') return null
  let track: PlayerTrack | null = null
  if (row.track !== null && row.track !== undefined) {
    if (typeof row.track !== 'object') return null
    const item = row.track as Record<string, unknown>
    if (typeof item.index !== 'number' || typeof item.total !== 'number' || typeof item.name !== 'string') return null
    track = { index: item.index, total: item.total, name: item.name }
  }
  const error = row.error === null || row.error === undefined ? null : asError(row.error)
  if (row.error != null && !error) return null
  return { state, mode, dir: row.dir ?? null, track, error }
}

function failed(code: PlayerError): PlayerState {
  return { state: 'stopped', mode: 'sequential', dir: null, track: null, error: code }
}

async function send(client: PlayerClient, method: 'GET' | 'POST' | 'PUT', path: string, body?: unknown): Promise<PlayerState | null> {
  let res: PlayerProxyResponse
  try {
    res = await client.proxy({ method, path, body })
  } catch {
    return null
  }
  const parsed = parsePlayer(res.data)
  if (parsed) return parsed
  const code = asError(errorCode(res.data))
  return code ? failed(code) : null
}

export function readPlayer(client: PlayerClient): Promise<PlayerState | null> {
  return send(client, 'GET', PLAYER_PATH)
}

async function waitReady(client: PlayerClient): Promise<PlayerState | null> {
  const now = client.now ?? Date.now
  const sleep = client.sleep ?? ((ms: number) => new Promise((resolve) => { setTimeout(resolve, ms) }))
  const deadline = now() + PLAYER_READY_MS
  for (;;) {
    const ready = await readPlayer(client)
    if (ready) return ready
    const left = deadline - now()
    if (left <= 0) return null
    await sleep(Math.min(500, left))
  }
}

/** Pick and grant a folder in the main process, wait for the module, scan, then play. Cancel returns null. */
export async function chooseDirectoryAndPlay(client: PlayerClient): Promise<PlayerState | null> {
  let granted: Awaited<ReturnType<PlayerClient['grantDirectory']>>
  try {
    granted = await client.grantDirectory()
  } catch {
    return failed('setup_failed')
  }
  if (granted === null) return null
  // 授权失败，或模块重启后一直没就绪：给一句「没能打开这个目录」，别让按钮像没反应。
  if (!('dir' in granted) || !granted.dir) return failed('setup_failed')
  const picked = granted.dir
  const ready = await waitReady(client)
  if (!ready) return failed('setup_failed')
  // 模块刚重启，第一次扫描可能撞上旧进程退出，失败就再试一次。
  const loaded = await send(client, 'POST', `${PLAYER_PATH}/library`, { dir: picked })
    ?? (await waitReady(client), await send(client, 'POST', `${PLAYER_PATH}/library`, { dir: picked }))
  if (!loaded) return failed('setup_failed')
  if (loaded.error) return loaded
  return send(client, 'POST', `${PLAYER_PATH}/play`)
}

/** First play with an empty dir opens the folder dialog. Later clicks pause or resume. */
export async function togglePlay(client: PlayerClient): Promise<PlayerState | null> {
  const current = await readPlayer(client)
  if (!current) return null
  if (!current.dir) return chooseDirectoryAndPlay(client)
  const action = current.state === 'playing' ? 'pause' : 'play'
  return send(client, 'POST', `${PLAYER_PATH}/${action}`)
}

export function skipTrack(client: PlayerClient): Promise<PlayerState | null> {
  return send(client, 'POST', `${PLAYER_PATH}/next`)
}

export function cycleMode(client: PlayerClient, mode: PlayerMode): Promise<PlayerState | null> {
  return send(client, 'POST', `${PLAYER_PATH}/mode`, { mode: nextMode(mode) })
}

export interface PlayerTrackItem {
  index: number
  name: string
}

/** null = could not read (proxy failed / bad shape); [] = no folder or no songs. */
export async function listTracks(client: PlayerClient): Promise<PlayerTrackItem[] | null> {
  let res: PlayerProxyResponse
  try {
    res = await client.proxy({ method: 'GET', path: `${PLAYER_PATH}/tracks` })
  } catch {
    return null
  }
  const data = res.data
  if (typeof data !== 'object' || data === null) return null
  const tracks = (data as { tracks?: unknown }).tracks
  if (!Array.isArray(tracks)) return null
  const out: PlayerTrackItem[] = []
  for (const item of tracks) {
    if (typeof item !== 'object' || item === null) return null
    const row = item as Record<string, unknown>
    if (typeof row.index !== 'number' || typeof row.name !== 'string') return null
    out.push({ index: row.index, name: row.name })
  }
  return out
}

/** Play the track at `index`; same result convention as skipTrack. */
export function playTrack(client: PlayerClient, index: number): Promise<PlayerState | null> {
  return send(client, 'POST', `${PLAYER_PATH}/play-track`, { index })
}

/** Case-insensitive match on the name without its .mp3 extension; blank query returns all, input order kept, at most `limit`. */
export function filterTracks(tracks: readonly PlayerTrackItem[], query: string, limit = 50): PlayerTrackItem[] {
  const q = query.trim().toLowerCase()
  const out: PlayerTrackItem[] = []
  for (const track of tracks) {
    if (out.length >= limit) break
    const name = track.name.replace(/\.mp3$/i, '').toLowerCase()
    if (q === '' || name.includes(q)) out.push(track)
  }
  return out
}
