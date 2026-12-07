// UI-59: the ordinary `/api/v1/chat` turn. The packaged preload has `chatStream`.
// A window that only stubs `backendProxy` (older tests) still posts once.

import type { BackendProxyResponse, ChatStreamEvent, ChatStreamStartResult } from '../../../shared/ipc-types'

export type OrdinaryChatHooks = {
  alive: () => boolean
  onDelta: (full: string) => void
  /** Called once, before the request is in flight, so a switch can cancel it. */
  arm: (cancel: () => void) => void
}

function isProxyResponse(value: ChatStreamStartResult): value is BackendProxyResponse {
  return typeof value === 'object' && value !== null && 'ok' in value
}

/** One ordinary reply. `'cancelled'` when this turn was dropped (switch, unmount). */
export async function takeOrdinaryChat(body: unknown, hooks: OrdinaryChatHooks): Promise<BackendProxyResponse | 'cancelled'> {
  const bridge = window.agent24.chatStream
  if (!bridge) {
    if (!hooks.alive()) return 'cancelled'
    return window.agent24.backendProxy({ method: 'POST', path: '/api/v1/chat', body })
  }
  let id: string | null = null
  let full = ''
  let settled = false
  const queued: ChatStreamEvent[] = []
  let finish!: (value: BackendProxyResponse | 'cancelled') => void
  const done = new Promise<BackendProxyResponse | 'cancelled'>((resolve) => { finish = resolve })
  const stop = (value: BackendProxyResponse | 'cancelled'): void => {
    if (settled) return
    settled = true
    unsub()
    finish(value)
  }
  const apply = (ev: ChatStreamEvent): void => {
    if (!hooks.alive()) return stop('cancelled')
    if (ev.kind === 'delta') {
      full += ev.text
      hooks.onDelta(full)
      return
    }
    if (ev.kind === 'done') stop({ ok: true, status: 200, data: ev.data })
    else if (ev.kind === 'error') stop({ ok: false, status: 502, data: ev.data })
    else stop(ev.response)
  }
  const unsub = bridge.onEvent((ev) => {
    if (id === null) queued.push(ev)
    else if (ev.id === id) apply(ev)
  })
  const cancel = (): void => {
    const current = id
    stop('cancelled')
    if (current) void bridge.cancel(current)
  }
  hooks.arm(cancel)
  let started: ChatStreamStartResult
  try {
    started = await bridge.start(body)
  } catch (err) {
    stop('cancelled')
    throw err
  }
  if (!hooks.alive()) {
    if (!isProxyResponse(started)) void bridge.cancel(started.id)
    stop('cancelled')
    return 'cancelled'
  }
  if (isProxyResponse(started)) {
    stop('cancelled')
    return started
  }
  id = started.id
  for (const ev of queued) if (ev.id === id && !settled) apply(ev)
  return done
}
