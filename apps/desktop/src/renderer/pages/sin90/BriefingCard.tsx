import { useEffect, useRef, useState } from 'react'
import type { AgentEarEventEnvelope } from '../../../shared/ipc-types'
import { Button, Card, EmptyState, ErrorNotice } from '../../ui'
import { useT } from '../../i18n'
import { errorMessage } from '../agent/api'
import { getAgentEarAttachment, sendSpeak, sendStopPlayback } from '../voice/api'
import { sin90Write, WriteFailed } from './api'
import { briefingMessages } from './Briefing.i18n'

interface BriefingItem {
  id: string
  sentence: string
  title: string
  url: string
  heard: boolean
}

interface Briefing {
  date: string
  opening: string
  items: BriefingItem[]
  reason: string | null
}

function localDate(now = new Date()): string {
  const month = String(now.getMonth() + 1).padStart(2, '0')
  const day = String(now.getDate()).padStart(2, '0')
  return `${now.getFullYear()}-${month}-${day}`
}

function isBriefing(value: unknown): value is Briefing {
  if (typeof value !== 'object' || value === null) return false
  const row = value as Record<string, unknown>
  if (typeof row['opening'] !== 'string' || !Array.isArray(row['items'])) return false
  return row['items'].every((item) => {
    if (typeof item !== 'object' || item === null) return false
    const line = item as Record<string, unknown>
    return typeof line['id'] === 'string' && typeof line['sentence'] === 'string'
      && typeof line['title'] === 'string' && typeof line['url'] === 'string'
  })
}

function readBriefing(value: unknown): Briefing | null {
  if (!isBriefing(value)) return null
  const row = value as unknown as Record<string, unknown>
  return {
    date: typeof row['date'] === 'string' ? row['date'] : '',
    opening: row['opening'] as string,
    reason: typeof row['reason'] === 'string' ? row['reason'] : null,
    items: (row['items'] as BriefingItem[]).map((item) => ({ ...item, heard: item.heard === true })),
  }
}

function isNoBriefing(data: unknown): boolean {
  const error = (data as { error?: unknown } | null)?.error
  if (error === 'no_briefing') return true
  return typeof error === 'object' && error !== null && (error as { code?: unknown }).code === 'no_briefing'
}

const TERMINAL = new Set(['completed', 'stopped', 'failed', 'error'])

// briefing.rs codes, plus Sin90's body (returned unchanged), including `unavailable.<cause>`.
const GENERATE_FAILURE = {
  no_provider: 'fail.model', model_unavailable: 'fail.model', unavailable: 'fail.model',
  request_rejected: 'fail.rejected', backend_config: 'fail.config', response_too_large: 'fail.too_large',
  invalid_request: 'fail.invalid_request', feed_unavailable: 'fail.feed', internal: 'fail.internal',
  upstream_timeout: 'fail.timeout', module_unavailable: 'fail.module', invalid_output: 'fail.output',
} as const
type GenerateFailureKey = (typeof GENERATE_FAILURE)[keyof typeof GENERATE_FAILURE] | 'fail.generic'

function generateFailureKey(code: string, message: string): GenerateFailureKey {
  for (const value of [code, message]) {
    if (!value || value.includes(' ')) continue
    const dot = value.indexOf('.')
    const head = dot === -1 ? value : value.slice(0, dot)
    const reason = dot === -1 ? '' : value.slice(dot + 1)
    const hit = (reason && GENERATE_FAILURE[reason as keyof typeof GENERATE_FAILURE])
      || GENERATE_FAILURE[head as keyof typeof GENERATE_FAILURE]
    if (hit) return hit
    if (value.includes('no_provider')) return 'fail.model'
  }
  return 'fail.generic'
}

const EAR_RECHECK_MS = 5000
const PROGRESS_POLL_MS = 1000

const DOMAIN_KEYS = {
  world: 'domain.world',
  'ai-coding-agents': 'domain.ai-coding-agents',
  'local-llm': 'domain.local-llm',
  agent: 'domain.agent',
  ethereum: 'domain.ethereum',
} as const

interface DomainCount {
  domain: string
  count: number
}

interface BriefingProgress {
  date: string
  stage: string
  elapsed_ms: number
  stage_elapsed_ms: number
  total: number | null
  by_domain: DomainCount[]
  missing: string[]
  error: string | null
}

type StepState = 'pending' | 'current' | 'done' | 'failed'

function readProgress(data: unknown): BriefingProgress | null {
  if (typeof data !== 'object' || data === null) return null
  const progress = (data as { progress?: unknown }).progress
  if (typeof progress !== 'object' || progress === null) return null
  const row = progress as Record<string, unknown>
  if (typeof row['stage'] !== 'string') return null
  const byDomain = Array.isArray(row['by_domain'])
    ? row['by_domain'].flatMap((item) => {
      if (typeof item !== 'object' || item === null) return []
      const entry = item as Record<string, unknown>
      if (typeof entry['domain'] !== 'string' || typeof entry['count'] !== 'number') return []
      return [{ domain: entry['domain'], count: entry['count'] }]
    })
    : []
  const missing = Array.isArray(row['missing'])
    ? row['missing'].filter((item): item is string => typeof item === 'string' && item !== '')
    : []
  return {
    date: typeof row['date'] === 'string' ? row['date'] : '',
    stage: row['stage'],
    elapsed_ms: typeof row['elapsed_ms'] === 'number' ? row['elapsed_ms'] : 0,
    stage_elapsed_ms: typeof row['stage_elapsed_ms'] === 'number' ? row['stage_elapsed_ms'] : 0,
    total: typeof row['total'] === 'number' ? row['total'] : null,
    by_domain: byDomain,
    missing,
    error: typeof row['error'] === 'string' && row['error'] !== '' ? row['error'] : null,
  }
}

function domainLabel(lookup: (key: (typeof DOMAIN_KEYS)[keyof typeof DOMAIN_KEYS]) => string, domain: string): string {
  const key = DOMAIN_KEYS[domain as keyof typeof DOMAIN_KEYS]
  return key ? lookup(key) : domain
}

/** 每条只占一行，默认显示 5 条（两列，左三右二）；其余点「展开」再看。 */
const SHOWN = 5
const DATE_RECHECK_MS = 60_000

export function BriefingCard() {
  const t = useT(briefingMessages)
  // 窗口可能跨天一直开着：每分钟和点「生成」时都按当前时间重算「今天」，
  // 不能只取挂载那一刻的日期，否则过了零点还在重生成昨天的。
  const [date, setDate] = useState(localDate)
  const [view, setView] = useState<Briefing | null>(null)
  const [empty, setEmpty] = useState(false)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<'generate' | 'play' | null>(null)
  const [progress, setProgress] = useState<BriefingProgress | null>(null)
  const [holdSteps, setHoldSteps] = useState(false)
  const [speechAt, setSpeechAt] = useState<string | null>(null)
  const [playingId, setPlayingId] = useState<string | null>(null)
  const [expanded, setExpanded] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [errorCode, setErrorCode] = useState('')
  function report(text: string | null, code = ''): void {
    setError(text)
    setErrorCode(code)
  }
  const [ear, setEar] = useState<'unknown' | 'ready' | 'off'>('unknown')
  const stopRef = useRef(false)
  const playing = useRef(false)
  const waiters = useRef(new Map<string, (state: string) => void>())
  const seen = useRef(new Map<string, string>())

  useEffect(() => {
    let cancelled = false
    setLoading(true)
    void (async () => {
      try {
        const res = await window.agent24.backendProxy({
          method: 'GET',
          path: `/api/v1/sin90/briefings/today?date=${date}`,
        })
        if (cancelled) return
        if (!res.ok) {
          setView(null)
          setEmpty(isNoBriefing(res.data))
          report(isNoBriefing(res.data) ? null : errorMessage(res))
          return
        }
        const briefing = readBriefing(res.data)
        setView(briefing)
        setEmpty(briefing === null)
        report(briefing === null ? errorMessage(res) : null)
      } catch (caught) {
        if (!cancelled) report(caught instanceof Error ? caught.message : String(caught))
      } finally {
        if (!cancelled) setLoading(false)
      }
    })()
    return () => { cancelled = true }
  }, [date])

  useEffect(() => {
    const timer = window.setInterval(() => setDate(localDate()), DATE_RECHECK_MS)
    return () => window.clearInterval(timer)
  }, [])

  useEffect(() => {
    if (busy !== 'generate') return
    let cancelled = false
    const tick = (): void => {
      void window.agent24.backendProxy({ method: 'GET', path: '/api/v1/briefings/progress' })
        .then((res) => {
          if (!cancelled && res.ok) setProgress(readProgress(res.data))
        })
        .catch(() => { /* the generate result still reports the failure */ })
    }
    tick()
    const timer = window.setInterval(tick, PROGRESS_POLL_MS)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [busy])

  // AgentEar 可能在这张卡片出现之后才启动或重新配对，所以定时重查附着状态，
  // 不能只在挂载时查一次。
  useEffect(() => {
    let cancelled = false
    const check = (): void => {
      void getAgentEarAttachment()
        .then((attached) => {
          if (!cancelled) setEar(attached?.attach_status === 'attached' ? 'ready' : 'off')
        })
        .catch(() => {
          if (!cancelled) setEar('off')
        })
    }
    check()
    const timer = window.setInterval(check, EAR_RECHECK_MS)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [])

  function noteSpeech(envelope: AgentEarEventEnvelope): void {
    const commandId = envelope.payload['command_id']
    if (typeof commandId !== 'string') return
    const state = envelope.type === 'error' ? 'error' : envelope.payload['state']
    if (typeof state !== 'string' || !TERMINAL.has(state)) return
    const waiter = waiters.current.get(commandId)
    if (waiter) {
      waiters.current.delete(commandId)
      waiter(state)
    } else {
      seen.current.set(commandId, state)
    }
  }

  function waitSpeech(commandId: string): Promise<string> {
    const ready = seen.current.get(commandId)
    if (ready) {
      seen.current.delete(commandId)
      return Promise.resolve(ready)
    }
    return new Promise((resolve) => { waiters.current.set(commandId, resolve) })
  }

  async function generate(): Promise<void> {
    setBusy('generate')
    setHoldSteps(true)
    setProgress(null)
    report(null)
    const today = localDate()
    setDate(today)
    try {
      // Through the Sin90 write channel: main attaches the human key Sin90 asks for.
      const briefing = readBriefing(await sin90Write({ op: 'briefingGenerate', date: today }))
      setHoldSteps(false)
      if (!briefing) {
        setEmpty(true)
        return
      }
      setView(briefing)
      setEmpty(false)
    } catch (caught) {
      const code = caught instanceof WriteFailed ? caught.code : ''
      const message = caught instanceof Error ? caught.message : ''
      const raw = code || (message.includes(' ') ? '' : message)
      report(t(generateFailureKey(code, message)), raw)
    } finally {
      setBusy(null)
    }
  }

  async function play(): Promise<void> {
    if (!view || playing.current || ear !== 'ready') return
    playing.current = true
    stopRef.current = false
    setBusy('play')
    report(null)
    const lines: Array<{ text: string; id?: string }> = []
    if (view.opening.trim()) lines.push({ text: view.opening })
    for (const item of view.items) lines.push({ text: item.sentence, id: item.id })
    const unsubscribe = window.agent24.onAgentEarEvent((raw) => {
      const envelope = raw as AgentEarEventEnvelope
      if (envelope?.type === 'speech' || envelope?.type === 'error') noteSpeech(envelope)
    })
    let itemNo = 0
    try {
      for (const line of lines) {
        if (stopRef.current) break
        if (line.id) {
          itemNo += 1
          setSpeechAt(t('play.item', { index: String(itemNo), total: String(view.items.length) }))
          setPlayingId(line.id)
        } else {
          setSpeechAt(t('play.opening'))
        }
        const commandId = await sendSpeak({ text: line.text, lang: 'zh-CN' })
        if (stopRef.current) break
        const state = await waitSpeech(commandId)
        if (stopRef.current || state !== 'completed') break
        if (!line.id) continue
        const updated = readBriefing(await sin90Write({ op: 'briefingHeard', date, ids: [line.id] }))
        setView((current) => {
          if (updated) return updated
          if (!current || !line.id) return current
          return {
            ...current,
            items: current.items.map((item) => item.id === line.id ? { ...item, heard: true } : item),
          }
        })
      }
    } catch (caught) {
      report(caught instanceof Error ? caught.message : String(caught))
    } finally {
      unsubscribe()
      for (const resolve of waiters.current.values()) resolve('stopped')
      waiters.current.clear()
      playing.current = false
      setSpeechAt(null)
      setPlayingId(null)
      setBusy(null)
    }
  }

  async function stop(): Promise<void> {
    stopRef.current = true
    for (const resolve of waiters.current.values()) resolve('stopped')
    waiters.current.clear()
    try {
      await sendStopPlayback()
    } catch (caught) {
      report(caught instanceof Error ? caught.message : String(caught))
    }
  }

  function nameOf(domain: string): string {
    return domainLabel((key) => t(key), domain)
  }

  function fetchedDetail(): string | null {
    if (progress?.total == null) return null
    const domains = progress.by_domain
      .map((row) => `${nameOf(row.domain)} ${row.count}`)
      .join(t('listSep'))
    const head = domains
      ? t('step.fetched', { total: String(progress.total), domains })
      : t('step.fetchedPlain', { total: String(progress.total) })
    if (progress.missing.length === 0) return head
    const names = progress.missing.map((domain) => nameOf(domain)).join(t('listSep'))
    return `${head} ${t('step.missing', { names })}`
  }

  function failedSteps(code: string): [StepState, StepState, StepState] {
    if (code === 'feed_unavailable' || code.endsWith('.feed_unavailable')) return ['failed', 'pending', 'pending']
    return ['done', 'failed', 'pending']
  }

  function stepStates(): [StepState, StepState, StepState] {
    // After a failed generate, the error decides; a stale progress stage must not.
    if (busy !== 'generate' && (errorCode || error)) return failedSteps(errorCode)
    if (progress?.stage === 'done') return ['done', 'done', 'done']
    if (progress?.stage === 'distilling') return ['done', 'current', 'pending']
    if (progress?.stage === 'failed') return failedSteps(progress.error ?? errorCode)
    return ['current', 'pending', 'pending']
  }

  const seconds = String(Math.max(0, Math.floor((progress?.stage_elapsed_ms ?? 0) / 1000)))
  const states = stepStates()
  const stepCopy: Array<{ label: string; detail: string | null }> = [
    { label: t('step.fetch'), detail: states[0] === 'done' || states[0] === 'failed' ? fetchedDetail() : states[0] === 'current' ? t('step.wait', { seconds }) : null },
    { label: t('step.distill'), detail: states[1] === 'current' ? t('step.distillWait', { seconds }) : null },
    { label: t('step.save'), detail: null },
  ]
  const showSteps = busy === 'generate' || holdSteps

  const reason = view?.reason === 'no_new_items'
    ? t('reason.no_new_items')
    : view?.reason === 'nothing_matched'
      ? t('reason.nothing_matched')
      : null
  const [, , month, day] = /^(\d{4})-(\d{2})-(\d{2})$/.exec(view?.date ?? '') ?? []
  const metaText = view && month && day ? t('meta', { month: String(Number(month)), day: String(Number(day)), count: String(view.items.length) }) : null
  // 折叠时只露五条（两列，左三右二）；播报念到后面时，这五条跟着往下走，保证正在念的那条看得见。
  const playingIndex = view && playingId ? view.items.findIndex((item) => item.id === playingId) : -1
  const windowStart = view && playingIndex >= SHOWN ? Math.min(playingIndex - 1, view.items.length - SHOWN) : 0
  const canPlay = ear === 'ready' && busy === null && view !== null && (view.opening.trim() !== '' || view.items.length > 0)

  return (
    <Card className="sin90-today-card" title={<>{t('title')}{metaText && <span className="sin90-title-meta">{metaText}</span>}</>} actions={
      <Button type="button" size="sm" disabled={busy !== null} onClick={() => void generate()}>{t('generate')}</Button>
    }>
      {error && <div title={errorCode || undefined}><ErrorNotice message={error} actionLabel={t('dismiss')} onAction={() => { report(null); setHoldSteps(false) }} /></div>}
      {showSteps && (
        <ol className="sin90-briefing-steps">
          {stepCopy.map((step, index) => {
            const state = states[index] ?? 'pending'
            const mark = state === 'done' ? '✓ ' : state === 'failed' ? `${t('step.failed')} ` : state === 'current' ? '● ' : ''
            return (
              <li key={step.label} className={state === 'failed' ? 'sin90-briefing-step-failed' : undefined} aria-current={state === 'current' ? 'step' : undefined}>
                <span>{mark}{step.label}</span>
                {step.detail && <span className="sin90-briefing-step-detail">{step.detail}</span>}
              </li>
            )
          })}
        </ol>
      )}
      {reason && <p className="sin90-muted">{reason}</p>}
      {!loading && empty && !view && !showSteps && <EmptyState description={t('empty')} />}
      {view && view.items.length > 0 && (
        <ul className="sin90-list sin90-briefing-list">
          {(expanded ? view.items : view.items.slice(windowStart, windowStart + SHOWN)).map((item) => (
            <li key={item.id} className={item.id === playingId ? 'sin90-briefing-current' : item.heard ? 'sin90-briefing-heard' : undefined} aria-current={item.id === playingId ? 'true' : undefined}>
              <button type="button" className="sin90-briefing-link" title={item.sentence} onClick={() => void window.agent24.openExternal(item.url)}>{item.title}</button>
            </li>
          ))}
          {/* 「展开其余」占右栏最后一格：收起时左 3 条、右 2 条加这一格，两栏等高 */}
          {view.items.length > SHOWN && (
            <li className="sin90-briefing-more">
              <Button type="button" variant="ghost" size="sm" className="sin90-more" aria-expanded={expanded} onClick={() => setExpanded((open) => !open)}>
                {expanded ? t('less') : t('more', { count: String(view.items.length - SHOWN) })}
              </Button>
            </li>
          )}
        </ul>
      )}
      <div className="sin90-actions sin90-card-foot">
        <Button type="button" size="sm" variant="primary" disabled={!canPlay} onClick={() => void play()}>{t('play')}</Button>
        <Button type="button" size="sm" disabled={busy !== 'play'} onClick={() => void stop()}>{t('stop')}</Button>
        {busy === 'play' && speechAt && <p className="sin90-muted" aria-live="polite">{speechAt}</p>}
        {ear === 'off' && <p className="sin90-muted">{t('earOff')}</p>}
      </div>
    </Card>
  )
}
