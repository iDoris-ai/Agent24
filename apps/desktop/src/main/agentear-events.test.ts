import { describe, it, expect, vi } from 'vitest'
import { daemonConnection } from './backend-manager'
import {
  parseAgentEarFrame,
  parseModelCallFrame,
  parseRunFrame,
  parseScheduledRunFrame,
  parseModuleFrame,
  nextBackoffMs,
  AGENTEAR_MODULE_NAME,
  AGENTEAR_EVENT_KIND,
  AgentEarEventBridge,
} from './agentear-events'

const AGENTEAR_ENVELOPE = {
  schema: 'agentear.event/1',
  event_id: 'evt_1',
  session_id: 'ses_1',
  seq: 1,
  type: 'transcript',
  payload: { text: 'hi', lang: 'en-US', final: true },
}

function moduleFrame(overrides: Partial<{ type: string; module: string; kind: string; payload: unknown }> = {}): string {
  return JSON.stringify({
    v: 1,
    seq: 0,
    ts: '2026-09-27T00:00:00Z',
    type: overrides.type ?? 'module',
    payload: {
      module: overrides.module ?? AGENTEAR_MODULE_NAME,
      kind: overrides.kind ?? AGENTEAR_EVENT_KIND,
      payload: 'payload' in overrides ? overrides.payload : AGENTEAR_ENVELOPE,
    },
  })
}

describe('parseAgentEarFrame', () => {
  // Confirmed against a real agent24d E2E run (AgentEar session): the exact
  // outer WS wrapper is
  //   {"type":"module","payload":{"module":"agentear","kind":"agentear.event","payload":<envelope>}}
  // — moduleFrame() below reproduces this precise shape (not a guess from
  // the design doc's prose alone).
  it('unwraps a well-formed agentear module event to its inner envelope (real E2E-confirmed outer wrapper shape)', () => {
    expect(parseAgentEarFrame(moduleFrame())).toEqual(AGENTEAR_ENVELOPE)
  })

  it('returns null for a non-module WS event (e.g. run.started)', () => {
    const frame = JSON.stringify({ v: 1, seq: 0, ts: 't', type: 'run.started', payload: { run_id: 'r1' } })
    expect(parseAgentEarFrame(frame)).toBeNull()
  })

  it('returns null for a module event from a different module', () => {
    expect(parseAgentEarFrame(moduleFrame({ module: 'some-other-module' }))).toBeNull()
  })

  it('returns null for an agentear module event with an unrelated kind', () => {
    expect(parseAgentEarFrame(moduleFrame({ kind: 'agentear.debug' }))).toBeNull()
  })

  it('returns null for unparseable JSON', () => {
    expect(parseAgentEarFrame('{not json')).toBeNull()
  })

  it('returns null for a JSON array or scalar (not an object)', () => {
    expect(parseAgentEarFrame('[1,2,3]')).toBeNull()
    expect(parseAgentEarFrame('"just a string"')).toBeNull()
    expect(parseAgentEarFrame('42')).toBeNull()
  })

  it('returns null when payload is missing or not an object', () => {
    expect(parseAgentEarFrame(JSON.stringify({ type: 'module' }))).toBeNull()
    expect(parseAgentEarFrame(JSON.stringify({ type: 'module', payload: 'x' }))).toBeNull()
  })
})

function modelCallFrame(overrides: Partial<{ type: string; module: string }> = {}): string {
  return JSON.stringify({
    v: 1,
    seq: 0,
    ts: '2026-09-27T00:00:00Z',
    type: overrides.type ?? 'model.call',
    payload: {
      module: overrides.module ?? AGENTEAR_MODULE_NAME,
      model_id: 'Qwen3.6-35B-A3B-MLX-8bit',
      tier: 'local',
      served_by: 'omlx',
      ok: true,
      latency_ms: 842,
      prompt_tokens: 12,
      completion_tokens: 8,
    },
  })
}

describe('parseModelCallFrame', () => {
  it('unwraps a well-formed model.call event scoped to agentear', () => {
    expect(parseModelCallFrame(modelCallFrame())).toEqual({
      module: AGENTEAR_MODULE_NAME,
      model_id: 'Qwen3.6-35B-A3B-MLX-8bit',
      tier: 'local',
      served_by: 'omlx',
      ok: true,
      latency_ms: 842,
      prompt_tokens: 12,
      completion_tokens: 8,
    })
  })

  it('returns null for a model.call event from a different module', () => {
    expect(parseModelCallFrame(modelCallFrame({ module: 'some-other-module' }))).toBeNull()
  })

  it('returns null for a non-model.call WS event (e.g. run.started)', () => {
    const frame = JSON.stringify({ v: 1, seq: 0, ts: 't', type: 'run.started', payload: { run_id: 'r1' } })
    expect(parseModelCallFrame(frame)).toBeNull()
  })

  it('returns null for the module-namespaced envelope (a different, unrelated wrapper)', () => {
    expect(parseModelCallFrame(moduleFrame())).toBeNull()
  })

  it('returns null for unparseable JSON or a non-object payload', () => {
    expect(parseModelCallFrame('{not json')).toBeNull()
    expect(parseModelCallFrame(JSON.stringify({ type: 'model.call', payload: 'x' }))).toBeNull()
  })
})

describe('nextBackoffMs', () => {
  it('doubles', () => {
    expect(nextBackoffMs(1000)).toBe(2000)
    expect(nextBackoffMs(2000)).toBe(4000)
  })

  it('caps at 30s', () => {
    expect(nextBackoffMs(20000)).toBe(30000)
    expect(nextBackoffMs(30000)).toBe(30000)
  })
})

// ── M4: stop() while the socket is still CONNECTING must not throw ─────────
// Real `ws` sockets emit a synchronous 'error' when close()d before the
// handshake finishes. This fake reproduces exactly that behavior (and
// nothing else) so the test exercises the real bug without a real socket.
// Defined inside vi.hoisted() — vi.mock's factory below is hoisted above
// this file's own statements, so a plain `class FakeWebSocket {}` declared
// later would still be in its temporal dead zone when the factory runs.
const FakeWebSocket = vi.hoisted(() => {
  // node:events via require(), not the top-of-file `import` — vi.hoisted's
  // callback runs even before this file's own import bindings are live.
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  const { EventEmitter: EE } = require('node:events') as typeof import('node:events')
  return class FakeWebSocket extends EE {
    static readonly CONNECTING = 0
    static readonly OPEN = 1
    static readonly CLOSED = 3
    readyState = 0
    url: string
    opts?: unknown
    constructor(url: string, opts?: unknown) {
      super()
      this.url = url
      this.opts = opts
    }
    close(): void {
      if (this.readyState === FakeWebSocket.CONNECTING) {
        // Mirrors real `ws`: aborting mid-handshake surfaces as an error.
        // EventEmitter THROWS synchronously here if nothing is listening for
        // 'error' — that's the exact crash M4 fixes.
        this.emit('error', new Error('WebSocket was closed before the connection was established'))
      }
      this.readyState = FakeWebSocket.CLOSED
      this.emit('close')
    }
  }
})

vi.mock('ws', () => ({ default: FakeWebSocket }))
vi.mock('./backend-manager', () => ({
  daemonConnection: vi.fn(() => ({ port: 12345, authHeaders: { Authorization: 'Bearer test-token' } })),
}))

describe('AgentEarEventBridge connects with main\'s daemon credential (KB-HOST-01 PR-A1)', () => {
  it('opens the events socket on the announced port with the bearer header', () => {
    const bridge = new AgentEarEventBridge(() => {})
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    expect(socket.url).toBe('ws://127.0.0.1:12345/api/v1/events')
    expect(socket.opts).toEqual({ headers: { Authorization: 'Bearer test-token' } })
    bridge.stop()
  })

  it('opens no socket while there is no connection', () => {
    vi.mocked(daemonConnection).mockReturnValueOnce(null)
    const bridge = new AgentEarEventBridge(() => {})
    bridge.start()
    expect((bridge as unknown as { socket: FakeWebSocket | null }).socket).toBeNull()
    bridge.stop()
  })
})

describe('AgentEarEventBridge.stop() — M4', () => {
  it('does not throw when the socket is still CONNECTING', () => {
    const bridge = new AgentEarEventBridge(() => {})
    bridge.start()
    expect(() => bridge.stop()).not.toThrow()
  })

  it('is safe to call twice in a row', () => {
    const bridge = new AgentEarEventBridge(() => {})
    bridge.start()
    bridge.stop()
    expect(() => bridge.stop()).not.toThrow()
  })

  it('does not throw when stop() races an already-OPEN socket either', () => {
    const bridge = new AgentEarEventBridge(() => {})
    bridge.start()
    // Reach into the fake to simulate a completed handshake before stopping.
    const openSocket = (bridge as unknown as { socket: FakeWebSocket | null }).socket
    if (openSocket) openSocket.readyState = FakeWebSocket.OPEN
    expect(() => bridge.stop()).not.toThrow()
  })
})

describe('AgentEarEventBridge — dispatches each frame to its own callback (ME4-desktop-model-ui)', () => {
  it('routes an agentear module frame to onEnvelope, not onModelCall', () => {
    const onEnvelope = vi.fn()
    const onModelCall = vi.fn()
    const bridge = new AgentEarEventBridge(onEnvelope, onModelCall)
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    socket.emit('message', Buffer.from(moduleFrame()))
    expect(onEnvelope).toHaveBeenCalledWith(AGENTEAR_ENVELOPE)
    expect(onModelCall).not.toHaveBeenCalled()
    bridge.stop()
  })

  it('routes a model.call frame to onModelCall, not onEnvelope', () => {
    const onEnvelope = vi.fn()
    const onModelCall = vi.fn()
    const bridge = new AgentEarEventBridge(onEnvelope, onModelCall)
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    socket.emit('message', Buffer.from(modelCallFrame()))
    expect(onModelCall).toHaveBeenCalledWith(
      expect.objectContaining({ module: AGENTEAR_MODULE_NAME, model_id: 'Qwen3.6-35B-A3B-MLX-8bit' }),
    )
    expect(onEnvelope).not.toHaveBeenCalled()
    bridge.stop()
  })

  it('routes a run frame to onRunEvent (M4 A3), and nothing else to it', () => {
    const onRunEvent = vi.fn()
    const bridge = new AgentEarEventBridge(() => {}, undefined, undefined, onRunEvent)
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    socket.emit('message', Buffer.from(JSON.stringify({ type: 'approval.required', payload: { id: 'ap_1', run_id: 'run_1' } })))
    socket.emit('message', Buffer.from(modelCallFrame()))
    expect(onRunEvent).toHaveBeenCalledTimes(1)
    expect(onRunEvent).toHaveBeenCalledWith({ type: 'approval.required', run_id: 'run_1' })
    bridge.stop()
  })

  it('is safe to omit onModelCall entirely (every pre-existing call site)', () => {
    const onEnvelope = vi.fn()
    const bridge = new AgentEarEventBridge(onEnvelope)
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    expect(() => socket.emit('message', Buffer.from(modelCallFrame()))).not.toThrow()
    bridge.stop()
  })
})

describe('parseModuleFrame: any module\'s event', () => {
  it('unwraps module, kind and payload, whichever module sent it', () => {
    const payload = { job_id: 'job_1' }
    expect(parseModuleFrame(moduleFrame({ module: 'documents', kind: 'job.finished', payload }))).toEqual({
      module: 'documents',
      kind: 'job.finished',
      payload,
    })
    expect(parseModuleFrame(moduleFrame())).toEqual({ module: AGENTEAR_MODULE_NAME, kind: AGENTEAR_EVENT_KIND, payload: AGENTEAR_ENVELOPE })
  })

  it('returns null for anything else', () => {
    expect(parseModuleFrame('{')).toBeNull()
    expect(parseModuleFrame(moduleFrame({ type: 'run.started' }))).toBeNull()
    expect(parseModuleFrame(moduleFrame({ payload: [1] }))).toBeNull()
    expect(parseModuleFrame(moduleFrame({ payload: null }))).toBeNull()
    expect(parseModuleFrame(JSON.stringify({ type: 'module', payload: { module: 1, kind: 'k', payload: {} } }))).toBeNull()
    expect(parseModuleFrame(JSON.stringify({ type: 'module', payload: { module: 'm', payload: {} } }))).toBeNull()
  })

  it('the bridge hands every module event to onModuleEvent, and AgentEar\'s still to onEnvelope', () => {
    const onEnvelope = vi.fn()
    const onModuleEvent = vi.fn()
    const bridge = new AgentEarEventBridge(onEnvelope, undefined, onModuleEvent)
    bridge.start()
    const socket = (bridge as unknown as { socket: FakeWebSocket }).socket
    socket.emit('message', Buffer.from(moduleFrame({ module: 'documents', kind: 'job.finished', payload: { job_id: 'j' } })))
    socket.emit('message', Buffer.from(moduleFrame()))
    expect(onModuleEvent.mock.calls.map(([e]) => e.module)).toEqual(['documents', AGENTEAR_MODULE_NAME])
    expect(onEnvelope).toHaveBeenCalledTimes(1)
    bridge.stop()
  })
})

// M4 A3: runs' and approvals' changes, for the history list's filters.
describe('parseRunFrame', () => {
  const frame = (type: string, payload: unknown) => JSON.stringify({ v: 1, seq: 7, ts: '2026-11-09T00:00:00Z', type, payload })

  it('identifies draft reminders without forwarding their contents', () => {
    expect(parseRunFrame(frame('approval.required', { run_id: 'r', kind: 'scheduled_draft', payload: { body: 'text' } })))
      .toEqual({ type: 'approval.required', run_id: 'r', draft: true })
    expect(parseRunFrame(frame('approval.required', { run_id: 'r', kind: 'exec' })))
      .toEqual({ type: 'approval.required', run_id: 'r' })
  })

  it.each(['run.started', 'run.completed', 'run.failed', 'run.cancelled', 'approval.required', 'approval.resolved'])('passes on %s with only its type and run', type => {
    expect(parseRunFrame(frame(type, { run_id: 'run_1', output: { text: 'secret' }, prompt: 'p' }))).toEqual({ type, run_id: 'run_1' })
  })

  it.each([
    ['another event', frame('model.delta', { run_id: 'run_1' })],
    ['a module event', frame('module', { run_id: 'run_1' })],
    ['no run id', frame('run.completed', {})],
    ['an empty run id', frame('run.completed', { run_id: '' })],
    ['a run id that is no string', frame('run.completed', { run_id: 7 })],
    ['no payload', JSON.stringify({ type: 'run.completed' })],
    ['no JSON', 'not json'],
  ])('ignores %s', (_name, raw) => {
    expect(parseRunFrame(raw)).toBeNull()
  })
})

// M4 A5: a schedule's run starting, for the schedule's conversation.
describe('parseScheduledRunFrame', () => {
  const frame = (type: string, payload: unknown) => JSON.stringify({ v: 1, seq: 7, ts: '2026-11-09T00:00:00Z', type, payload })

  it('passes on the schedule and the run of a run.started a schedule started', () => {
    expect(parseScheduledRunFrame(frame('run.started', { run_id: 'run_1', session_id: 'sess_1', schedule_id: 'sch_1' })))
      .toEqual({ schedule_id: 'sch_1', run_id: 'run_1' })
  })

  it.each([
    ['a run no schedule started', frame('run.started', { run_id: 'run_1', session_id: 'sess_1', schedule_id: null })],
    ['another event of a schedule\'s run', frame('run.completed', { run_id: 'run_1', schedule_id: 'sch_1' })],
    ['schedule.fired (run_now does not send it)', frame('schedule.fired', { run_id: 'run_1', schedule_id: 'sch_1' })],
    ['no run id', frame('run.started', { schedule_id: 'sch_1' })],
    ['an empty schedule id', frame('run.started', { run_id: 'run_1', schedule_id: '' })],
    ['no payload', JSON.stringify({ type: 'run.started' })],
    ['not JSON', '{'],
  ])('passes on nothing for %s', (_what, raw) => {
    expect(parseScheduledRunFrame(raw)).toBeNull()
  })

  it('tells onConnected of each connection, the first and every one after a cut', () => {
    const onConnected = vi.fn()
    const bridge = new AgentEarEventBridge(() => {}, undefined, undefined, undefined, undefined, onConnected)
    bridge.start()
    const socket = (bridge as unknown as { socket: { emit(e: string, d?: unknown): void } }).socket
    expect(onConnected).not.toHaveBeenCalled()
    socket.emit('open')
    expect(onConnected).toHaveBeenCalledTimes(1)
    bridge.stop()
  })

  it('routes it to onScheduledRun, besides onRunEvent', () => {
    const onRunEvent = vi.fn()
    const onScheduledRun = vi.fn()
    const bridge = new AgentEarEventBridge(() => {}, undefined, undefined, onRunEvent, onScheduledRun)
    bridge.start()
    const socket = (bridge as unknown as { socket: { emit(e: string, d: unknown): void } }).socket
    socket.emit('message', Buffer.from(frame('run.started', { run_id: 'run_1', schedule_id: 'sch_1' })))
    socket.emit('message', Buffer.from(frame('run.started', { run_id: 'run_2', schedule_id: null })))
    expect(onScheduledRun).toHaveBeenCalledTimes(1)
    expect(onScheduledRun).toHaveBeenCalledWith({ schedule_id: 'sch_1', run_id: 'run_1' })
    // The window still hears only the type and the run.
    expect(onRunEvent).toHaveBeenCalledWith({ type: 'run.started', run_id: 'run_1' })
    bridge.stop()
  })
})
