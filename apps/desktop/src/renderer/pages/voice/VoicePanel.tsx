// A3-4 — desktop "语音" panel (design docs/design/A3-ATTACHED-MODULE.md §7.3/§10).
//
// Scope (frozen, prototype): display AgentEar's live transcript / turn phase /
// speech (playback) state / tier usage; a `speak` input and a `stop_playback`
// button. Explicitly OUT of scope for this panel (§10/§11 Q1): the model's
// reply text (P3), and any execution of a `proposal` (P3's confirm/execute
// gate) — `builtin` proposals are shown labeled "已在 AgentEar 本地执行" and
// never get an action button; non-builtin proposals are shown labeled
// "P3 前不执行" and likewise never get one.
//
// No persistence anywhere (§7.3/§8, Q4=a): the log this panel shows lives
// only in the main process's memory (main/agentear-log.ts, review M5) —
// nothing here or there touches localStorage/sessionStorage/IndexedDB/files.
// Closing Agent24 (not just this panel) loses it, by design. Review M5 also
// moved the sequencer + the 200-event cap OUT of this component and into
// main: switching to another sidebar page and back now keeps the list,
// because it was never this component's state to lose — this component
// just pulls a snapshot on mount and mirrors new arrivals from then on.

import { Component, useCallback, useEffect, useId, useRef, useState, type ErrorInfo, type ReactNode } from 'react'
import { truncateForDisplay } from './display'
import {
  AgentEarAdminError,
  getAgentEarAttachment,
  getAgentEarUsage,
  isBuiltinProposal,
  sendSpeak,
  sendStopPlayback,
  setAgentEarEnabled,
  totalCalls,
  unpairAgentEar,
  type AgentEarEventEnvelope,
  type AttachedView,
  type ByServedUsage,
} from './api'
import type { ModelCallEnvelope } from '../../../shared/ipc-types'
import { formatMs } from '../../../shared/format-latency'
import { MAX_EVENTS_IN_MEMORY, pushCapped } from '../../../shared/agentearSequencer'
import { translate, useLocale, useT } from '../../i18n'
import { voicePanelMessages } from './VoicePanel.i18n'
import { Button, PageHeader } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolGroup, ToolNotice } from '../toolParts'

/** Mirrors main/model-call-log.ts's own cap — the main process never sends
 *  more than this many anyway, but a defensive local cap keeps this
 *  component's own state bounded too if that ever changes. */
const MAX_MODEL_CALLS_SHOWN = 5

export { MAX_EVENTS_IN_MEMORY, pushCapped }

const ATTACH_POLL_MS = 3000
const USAGE_POLL_MS = 5000
/** AgentEar command schema's `speak.text` hard limit (contracts/schema/
 *  agentear.command.v1.schema.json: maxLength 2000) — enforced client-side
 *  too so a paste-in doesn't silently get rejected server-side with no
 *  visible reason. */
const SPEAK_TEXT_MAX_LENGTH = 2000

type SpeakLang = 'zh-CN' | 'en-US' | 'th-TH'
const SPEAK_LANGS: { value: SpeakLang; name: string; label: 'speak.langChinese' | 'speak.langEnglish' | 'speak.langThai'; hint: 'speak.suggestChinese' | 'speak.suggestEnglish' | 'speak.suggestThai' }[] = [
  { value: 'zh-CN', name: 'Chinese', label: 'speak.langChinese', hint: 'speak.suggestChinese' },
  { value: 'en-US', name: 'English', label: 'speak.langEnglish', hint: 'speak.suggestEnglish' },
  { value: 'th-TH', name: 'Thai', label: 'speak.langThai', hint: 'speak.suggestThai' },
]

function detectSpeakLanguage(text: string): typeof SPEAK_LANGS[number] | null {
  const letters = text.match(/\p{L}/gu) ?? []
  // Ignore punctuation, spaces and digits; avoid guessing on short or mixed text.
  if (letters.length < 6) return null
  const counts: Record<SpeakLang, number> = { 'zh-CN': 0, 'en-US': 0, 'th-TH': 0 }
  for (const letter of letters) {
    if (/\p{Script=Han}/u.test(letter)) counts['zh-CN']++
    else if (/\p{Script=Thai}/u.test(letter)) counts['th-TH']++
    else if (/\p{Script=Latin}/u.test(letter)) counts['en-US']++
  }
  return SPEAK_LANGS.find(({ value }) => counts[value] === letters.length) ?? null
}

type AdminErrorKey = 'admin.err.not_paired' | 'admin.err.busy' | 'admin.err.forbidden' | 'admin.err.backend' | 'admin.err.daemon'

/** A-3: which translated message an admin failure shows, by stable code. */
function adminErrorKey(e: unknown): AdminErrorKey {
  const code = e instanceof AgentEarAdminError ? e.code : 'daemon_error'
  switch (code) {
    case 'not_paired': return 'admin.err.not_paired'
    case 'busy': return 'admin.err.busy'
    case 'forbidden': return 'admin.err.forbidden'
    case 'backend_not_ready': case 'timeout': case 'proxy_failed': return 'admin.err.backend'
    default: return 'admin.err.daemon'
  }
}

function isAttached(attach: AttachedView | null): boolean {
  return attach?.attach_status === 'attached'
}

// ── AgentEar event payload guards ───────────────────────────────────────────
// `AgentEarEventEnvelope.payload` is `Record<string, unknown>` — it comes
// straight off the wire from AgentEar (a separate, untrusted process; the
// kernel relays it verbatim, see ipc-types.ts) and is never schema-validated
// before it reaches this panel. Two failure modes guarded here (Codex
// follow-up review, ME4/A3-4):
//
// 1. A malicious/malformed field value that isn't actually a string (e.g.
//    `phase: {}` or `text: 123`) must never be blindly coerced with
//    `String(x)` — coercion can produce misleading output, and more
//    generally any non-string must fail closed to a safe fallback rather
//    than being displayed as if it were real data.
// 2. A string value that collides with a JS Object.prototype member name —
//    `"__proto__"`, `"constructor"`, `"toString"`, ... — used as a lookup key
//    into a plain object label table (`TABLE[key]`) resolves to the
//    INHERITED prototype member, not `undefined`. For `"__proto__"` that's
//    `Object.prototype` itself: an object, which React then throws
//    rendering as a child ("Objects are not valid as a React child"),
//    unmounting this panel's whole subtree (and, absent an error boundary,
//    the rest of the desktop UI with it). `Object.hasOwn` restricts a hit to
//    keys this file itself put in the table.
function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

/** Only ever returns an actual string from the field, never a coerced one. */
function safeString(v: unknown): string | null {
  return typeof v === 'string' ? v : null
}

/** Label-table lookup for an untrusted enum-like field. `raw` must be an own
 *  string key of `table` to resolve to its label; anything else (wrong type,
 *  or a string that only resolves via the prototype chain, like
 *  `"__proto__"`) falls back to `unknownLabel` — never to the raw payload
 *  text (source of truth for the fallback is the caller-supplied label, not
 *  attacker-controlled input), and the lookup itself never returns anything
 *  but a string this file defined. */
function labelFor(table: Record<string, string>, raw: unknown, unknownLabel: string): string {
  const key = safeString(raw)
  if (key !== null && Object.hasOwn(table, key)) return table[key]!
  return unknownLabel
}

/** ME4-desktop-model-ui: the one line shown for EACH of AgentEar's recent
 * `_a24/model/complete` calls — which model, local/remote, how long it took
 * (shared `formatMs` rule: "1,234 ms" once >= 1000, never rounded to
 * seconds), and a failure marker when the call itself didn't succeed.
 * Exported for its unit test. */
export function formatModelCall(call: ModelCallEnvelope): string {
  const model = call.model_id ?? translate(voicePanelMessages, 'model.unknown')
  const tierLabels: Record<string, string> = {
    local: translate(voicePanelMessages, 'model.local'),
    remote: translate(voicePanelMessages, 'model.remote'),
  }
  const tier = call.tier ? (tierLabels[call.tier] ?? call.tier) : translate(voicePanelMessages, 'model.locationUnknown')
  const status = call.ok ? '' : ` · ${translate(voicePanelMessages, 'model.failed')}`
  return `${model} · ${tier} · ${formatMs(call.latency_ms)}${status}`
}

function EventRow({ envelope }: { envelope: AgentEarEventEnvelope }): JSX.Element {
  const t = useT(voicePanelMessages)
  const { type } = envelope
  // Guard against `payload` itself not even being an object (null, an
  // array, a primitive) — a malformed envelope from off the wire, not just
  // a malformed field inside an otherwise-normal payload object. Reading a
  // property off `null`/`undefined` throws before any of the per-field
  // guards below would ever run.
  const payload = isPlainRecord(envelope.payload) ? envelope.payload : {}

  if (type === 'transcript') {
    const text = safeString(payload.text) ?? ''
    const lang = safeString(payload.lang) ?? 'und'
    const { shown, truncated, fullLength } = truncateForDisplay(text)
    return (
      <div className="voice-row voice-row-transcript">
        <span className="tag voice-row-badge">{t('event.transcript', { lang })}</span>
        <span className="voice-row-text">
          {shown}
          {truncated && (
            <span className="voice-row-truncated" title={t('event.truncatedTitle', { total: fullLength, shown: shown.length })}>
              {' '}{t('event.truncated', { total: fullLength })}
            </span>
          )}
        </span>
      </div>
    )
  }

  if (type === 'turn') {
    const phaseLabel = labelFor({ listening: t('turn.listening'), thinking: t('turn.thinking'), speaking: t('turn.speaking'), idle: t('turn.idle'), failed: t('turn.failed') }, payload.phase, t('turn.unknown'))
    // AgentEar PR #102 / agent-speaker v0.26.0: an idle/failed turn may carry
    // a `timings` object — `to_first_audio_ms` ("说完到听到") is the one
    // number worth surfacing right here, next to the turn itself; the fuller
    // per-step breakdown lands in the timing ledger (GET /api/v1/timings),
    // not this row.
    const timings = payload.timings
    const toFirstAudioMs = isPlainRecord(timings) ? timings.to_first_audio_ms : undefined
    return (
      <div className="voice-row voice-row-turn">
        <span className="tag voice-row-badge">{t('event.turn')}</span>
        <span className="voice-row-text">
          {phaseLabel}
          {typeof toFirstAudioMs === 'number' && ` · ${t('event.turnLatency', { duration: formatMs(toFirstAudioMs) })}`}
        </span>
      </div>
    )
  }

  if (type === 'speech') {
    const stateLabel = labelFor({ started: t('speech.started'), completed: t('speech.completed'), stopped: t('speech.stopped'), failed: t('speech.failed') }, payload.state, t('speech.unknown'))
    const reason = safeString(payload.reason)
    const ttsHint = payload.state === 'failed'
      ? labelFor({
        tts_unavailable: t('speech.ttsUnavailable'),
        sidecar_not_running: t('speech.ttsNotRunning'),
        start_failed: t('speech.ttsStartFailed'),
        start_timeout: t('speech.ttsStartTimeout'),
      }, reason, payload.code === 'tts_unavailable' ? t('speech.ttsUnavailable') : '')
      : ''
    return (
      <div className="voice-row voice-row-speech">
        <span className="tag voice-row-badge">{t('event.speech')}</span>
        <span className="voice-row-text">
          {stateLabel}
          {reason && ` · ${reason}`}
          {ttsHint && <span className="voice-row-hint">{ttsHint}</span>}
        </span>
      </div>
    )
  }

  if (type === 'error') {
    const code = safeString(payload.code) ?? t('event.unknownErrorCode')
    const message = safeString(payload.message) ?? ''
    return (
      <div className="voice-row voice-row-error">
        <span className="tag voice-row-badge">{t('event.error', { code })}</span>
        <span className="voice-row-text">{message}</span>
      </div>
    )
  }

  if (type === 'proposal') {
    const text = safeString(payload.text) ?? ''
    const builtin = isBuiltinProposal(envelope)
    return (
      <div className="voice-row voice-row-proposal">
        <span className="tag voice-row-badge">{t('event.proposal')}</span>
        <span className="voice-row-text">{text}</span>
        <span className="voice-row-note">
          {builtin ? t('proposal.builtin') : t('proposal.pending')}
        </span>
      </div>
    )
  }

  if (type === 'confirm_reply') {
    const reply = safeString(payload.reply) ?? ''
    return (
      <div className="voice-row voice-row-confirm">
        <span className="tag voice-row-badge">{t('event.confirm')}</span>
        <span className="voice-row-text">{reply}</span>
      </div>
    )
  }

  return (
    <div className="voice-row">
      <span className="tag voice-row-badge">{type}</span>
    </div>
  )
}

// ── Panel-level error boundary ──────────────────────────────────────────────
// Codex follow-up review: AgentEar payloads are untrusted (see the guards
// above), and until this fix a bad payload could throw during render with no
// boundary anywhere above this panel — React then unmounts the WHOLE
// desktop UI, not just 语音. This boundary is local to VoicePanel on
// purpose (§ task scope): a crash inside this panel's subtree now degrades
// to a fallback message inside 语音's own page, leaving every other sidebar
// page untouched. There's no repo-wide ErrorBoundary component to reuse yet
// (checked: no `componentDidCatch`/`getDerivedStateFromError` elsewhere in
// apps/desktop/src), so it's implemented right here, scoped to this panel.
interface VoicePanelBoundaryState {
  error: Error | null
}

function VoicePanelFallback(): JSX.Element {
  const t = useT(voicePanelMessages)
  return (
    <div className="content tl-page">
      <PageHeader title={t('title')} />
      <ToolNotice tone="danger">{t('boundary.message')}</ToolNotice>
    </div>
  )
}

class VoicePanelErrorBoundary extends Component<{ children: ReactNode }, VoicePanelBoundaryState> {
  constructor(props: { children: ReactNode }) {
    super(props)
    this.state = { error: null }
  }

  static getDerivedStateFromError(error: Error): VoicePanelBoundaryState {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    // eslint-disable-next-line no-console -- best-effort diagnostics only; no telemetry pipeline here
    console.error('[VoicePanel] render error, panel degraded:', error, info.componentStack)
  }

  render(): ReactNode {
    if (this.state.error) {
      return <VoicePanelFallback />
    }
    return this.props.children
  }
}

export default function VoicePanel(): JSX.Element {
  return (
    <VoicePanelErrorBoundary>
      <VoicePanelInner />
    </VoicePanelErrorBoundary>
  )
}

function VoicePanelInner(): JSX.Element {
  const t = useT(voicePanelMessages)
  const locale = useLocale()
  const [attach, setAttach] = useState<AttachedView | null>(null)
  const [attachChecked, setAttachChecked] = useState(false)
  const [attachError, setAttachError] = useState<string | null>(null)
  const [usage, setUsage] = useState<ByServedUsage | null>(null)
  const [events, setEvents] = useState<AgentEarEventEnvelope[]>([])
  const [modelCalls, setModelCalls] = useState<ModelCallEnvelope[]>([])
  const [speakText, setSpeakText] = useState('')
  const [speakLang, setSpeakLang] = useState<SpeakLang>('zh-CN')
  const detectedLanguage = detectSpeakLanguage(speakText)
  const languageSuggestion = detectedLanguage?.value !== speakLang ? detectedLanguage : null
  const [commandError, setCommandError] = useState<string | null>(null)
  const [lastCommandId, setLastCommandId] = useState<string | null>(null)
  const [adminBusy, setAdminBusy] = useState(false)
  const [adminError, setAdminError] = useState<AdminErrorKey | null>(null)
  const speakTitleId = useId()
  // A synchronous guard on top of `adminBusy`: two clicks in the same frame
  // both see the old state, the ref does not.
  const adminInFlight = useRef(false)
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])

  // Review M5: sequencing/de-dup/the 200-cap all happen in the main process
  // now (main/agentear-log.ts) — this component just pulls whatever the log
  // already holds once on mount (so switching pages and back doesn't lose
  // it), then mirrors each NEW envelope as it's pushed, applying the same
  // cap locally too (defense in depth for a very long-lived mount).
  useEffect(() => {
    let cancelled = false
    window.agent24.agentearSnapshot()
      .then((initial) => {
        if (!cancelled) setEvents(initial as AgentEarEventEnvelope[])
      })
      .catch(() => {
        /* snapshot is best-effort — live events still arrive via the subscription below */
      })
    const unsubscribe = window.agent24.onAgentEarEvent((envelope) => {
      setEvents((prev) => pushCapped(prev, [envelope as AgentEarEventEnvelope]))
    })
    return () => {
      cancelled = true
      unsubscribe()
    }
  }, [])

  // ME4-desktop-model-ui: same pull(snapshot)+push(ongoing) shape as the
  // AgentEar event log above, for main/model-call-log.ts's ring buffer — each
  // recent call is shown (not just the latest), oldest first, capped the
  // same way the main-process log already is.
  useEffect(() => {
    let cancelled = false
    window.agent24.modelCallSnapshot()
      .then((calls) => {
        if (!cancelled) setModelCalls(calls.slice(-MAX_MODEL_CALLS_SHOWN))
      })
      .catch(() => {
        /* best-effort, same as the AgentEar snapshot above */
      })
    const unsubscribe = window.agent24.onModelCallEvent((call) => {
      setModelCalls((prev) => [...prev, call].slice(-MAX_MODEL_CALLS_SHOWN))
    })
    return () => {
      cancelled = true
      unsubscribe()
    }
  }, [])

  // Attach status poll (GET /api/v1/attached). Also called right after an
  // A-3 disable/enable/unpair so the panel does not wait for the next tick.
  const refreshAttach = useCallback(async (): Promise<void> => {
    try {
      const view = await getAgentEarAttachment()
      if (!mounted.current) return
      setAttach(view)
      setAttachError(null)
    } catch (e: unknown) {
      if (!mounted.current) return
      setAttachError(e instanceof Error ? e.message : String(e))
    }
    setAttachChecked(true)
  }, [])

  useEffect(() => {
    void refreshAttach()
    const timer = setInterval(() => void refreshAttach(), ATTACH_POLL_MS)
    return () => clearInterval(timer)
  }, [refreshAttach])

  // Tier usage poll (GET /api/v1/usage?module=agentear).
  useEffect(() => {
    let cancelled = false
    const poll = () => {
      getAgentEarUsage()
        .then((by) => {
          if (!cancelled) setUsage(by)
        })
        .catch(() => {
          /* usage is a nice-to-have display — never block the panel on it */
        })
    }
    poll()
    const timer = setInterval(poll, USAGE_POLL_MS)
    return () => {
      cancelled = true
      clearInterval(timer)
    }
  }, [])

  const attached = isAttached(attach)

  const onSpeak = async (): Promise<void> => {
    const text = speakText.trim()
    if (!text) return
    try {
      const id = await sendSpeak({ text, lang: speakLang })
      setLastCommandId(id)
      setCommandError(null)
      setSpeakText('')
    } catch (e: unknown) {
      setCommandError(e instanceof Error ? e.message : String(e))
    }
  }

  const onStop = async (): Promise<void> => {
    try {
      const id = await sendStopPlayback()
      setLastCommandId(id)
      setCommandError(null)
    } catch (e: unknown) {
      setCommandError(e instanceof Error ? e.message : String(e))
    }
  }

  // A-3: main shows the native confirmation and enforces one request at a
  // time; the panel just disables its buttons meanwhile and refreshes after.
  const runAdmin = async (op: () => Promise<'done' | 'cancelled'>): Promise<void> => {
    if (adminInFlight.current) return
    adminInFlight.current = true
    setAdminBusy(true)
    setAdminError(null)
    try {
      await op()
    } catch (e: unknown) {
      if (mounted.current) setAdminError(adminErrorKey(e))
    } finally {
      await refreshAttach()
      adminInFlight.current = false
      if (mounted.current) setAdminBusy(false)
    }
  }
  const attachDisabled = attach?.attach_status === 'disabled'

  const statusLabel = !attachChecked
    ? t('attachment.checking')
    : attach === null
      ? t('attachment.unpaired')
      : attach.attach_status === 'attached'
        ? t('attachment.attached')
        : attach.attach_status === 'disabled'
          ? t('attachment.disabled')
          : t('attachment.detached')

  const adminActions = !attachError && attach !== null ? <>
    <Button
      type="button"
      size="sm"
      disabled={adminBusy}
      onClick={() => void runAdmin(() => setAgentEarEnabled(attachDisabled))}
    >
      {attachDisabled ? t('admin.enable') : t('admin.disable')}
    </Button>
    <Button
      type="button"
      size="sm"
      variant="danger"
      disabled={adminBusy}
      onClick={() => void runAdmin(unpairAgentEar)}
    >
      {t('admin.unpair')}
    </Button>
  </> : undefined

  return (
    <div className="content tl-page">
      <PageHeader title={t('title')} subtitle={t('subtitle', { count: MAX_EVENTS_IN_MEMORY })} actions={adminActions} />

      {adminError && <ToolNotice tone="danger" role="alert">{t(adminError)}</ToolNotice>}

      {(!attachError || usage) && (
        <div className="tl-card">
          <div className="tl-row">
            {!attachError && <>
              <span
                className={`status-dot voice-dot ${attached ? 'online' : attach?.attach_status === 'disabled' ? '' : 'offline'}`}
              />
              <div className="tl-row-main">
                <div className="tl-row-title">{t('attachment.label', { status: statusLabel })}</div>
                {(attach?.generation !== undefined || attach) && (
                  <div className="tl-row-desc voice-meta">
                    {attach?.generation !== undefined && (
                      <span>{t('attachment.generation', { value: attach.generation })}</span>
                    )}
                    {attach && (
                      <span>
                        {t('attachment.pairedAt')}{' '}
                        <time dateTime={attach.created_at}>{new Date(attach.created_at).toLocaleString(locale)}</time>
                      </span>
                    )}
                  </div>
                )}
              </div>
            </>}
            {attachError && <div className="tl-row-main" />}
            {usage && (
              <span className="tl-hint tl-num">
                {t('usage.summary', { local: totalCalls(usage.local), remote: totalCalls(usage.remote) })}
              </span>
            )}
          </div>
        </div>
      )}

      {attachChecked && !attachError && attach === null && (
        <section aria-label={t('pairing.title')} className="tl-card tl-card--pad voice-pairing">
          <h2 className="tl-card-title">{t('pairing.title')}</h2>
          <ol>
            <li><Button type="button" variant="primary" size="sm" onClick={() => void window.agent24.openExternal('https://github.com/iDoris-ai/AgentEar/releases/latest')}>{t('pairing.download')}</Button></li>
            <li>{t('pairing.menu')}</li>
            <li>{t('pairing.allow')}</li>
          </ol>
        </section>
      )}
      {!attachError && attach?.attach_status === 'detached' && (
        <ToolNotice tone="warning">{t('attachment.detachedHint')}</ToolNotice>
      )}

      {attachError && (
        <ToolNotice tone="warning">{t('attachment.errorHint', { error: attachError })}</ToolNotice>
      )}

      <section className="tl-card tl-card--pad" aria-labelledby={speakTitleId}>
        <h2 className="tl-card-title" id={speakTitleId}>{t('speak.title')}</h2>
        {commandError && <ToolNotice tone="danger">{commandError}</ToolNotice>}
        <div className="voice-speak">
          <select
            aria-label={t('speak.language')}
            value={speakLang}
            onChange={(e) => {
              const language = SPEAK_LANGS.find(({ value }) => value === e.target.value)
              if (language) setSpeakLang(language.value)
            }}
            disabled={!attached}
          >
            {SPEAK_LANGS.map((l) => (
              <option key={l.value} value={l.value}>{t(l.label)}</option>
            ))}
          </select>
          <input
            aria-label={t('speak.label')}
            aria-describedby={languageSuggestion ? 'voice-language-hint' : undefined}
            placeholder={t('speak.placeholder')}
            value={speakText}
            maxLength={SPEAK_TEXT_MAX_LENGTH}
            onChange={(e) => setSpeakText(e.target.value)}
            disabled={!attached}
          />
          {/* The one gold button of this page while paired; the pairing guide's download takes it otherwise. */}
          <Button
            type="button"
            variant={attached ? 'primary' : 'secondary'}
            disabled={!attached || speakText.trim() === ''}
            onClick={() => void onSpeak()}
          >
            {t('speak.action')}
          </Button>
          <Button
            type="button"
            variant="ghost"
            disabled={!attached}
            onClick={() => void onStop()}
          >
            <Icon name="stop" />
            {t('speak.stop')}
          </Button>
        </div>
        {languageSuggestion && (
          <ToolNotice role="status" action={
            <Button type="button" size="sm" disabled={!attached} onClick={() => setSpeakLang(languageSuggestion.value)}>
              {t('speak.switchLanguage', { language: languageSuggestion.name })}
            </Button>
          }>
            <span id="voice-language-hint">{t(languageSuggestion.hint)}</span>
          </ToolNotice>
        )}
        {lastCommandId && (
          <p className="tl-hint">
            {t('speak.lastCommand')}<code className="tl-mono">{lastCommandId}</code>
          </p>
        )}
      </section>

      <div className={`voice-columns${modelCalls.length > 0 ? ' has-calls' : ''}`}>
        <ToolGroup title={t('events.title')}>
          <div className="tl-card voice-events">
            {events.length === 0 && <p className="tl-empty">{t('events.empty')}</p>}
            {events.map((e) => (
              <EventRow key={`${e.session_id}:${e.seq}:${e.event_id}`} envelope={e} />
            ))}
          </div>
        </ToolGroup>

        {modelCalls.length > 0 && (
          <ToolGroup title={t('model.recent')}>
            <div className="tl-card voice-calls">
              {[...modelCalls].reverse().map((c, i) => (
                <div key={i} className="tl-row voice-call">{formatModelCall(c)}</div>
              ))}
            </div>
          </ToolGroup>
        )}
      </div>
    </div>
  )
}
