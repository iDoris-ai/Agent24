import { useEffect, useRef, useState } from 'react'
import type { AgentEarEventEnvelope } from '../../../shared/ipc-types'
import { Button, Card, EmptyState, ErrorNotice } from '../../ui'
import { useT } from '../../i18n'
import { errorMessage } from '../agent/api'
import { getAgentEarAttachment, sendSpeak, sendStopPlayback } from '../voice/api'
import { sin90Write } from './api'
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

export function BriefingCard() {
  const t = useT(briefingMessages)
  const [date] = useState(localDate)
  const [view, setView] = useState<Briefing | null>(null)
  const [empty, setEmpty] = useState(false)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<'generate' | 'play' | null>(null)
  const [error, setError] = useState<string | null>(null)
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
          setError(isNoBriefing(res.data) ? null : errorMessage(res))
          return
        }
        const briefing = readBriefing(res.data)
        setView(briefing)
        setEmpty(briefing === null)
        setError(briefing === null ? errorMessage(res) : null)
      } catch (caught) {
        if (!cancelled) setError(caught instanceof Error ? caught.message : String(caught))
      } finally {
        if (!cancelled) setLoading(false)
      }
    })()
    void getAgentEarAttachment()
      .then((attached) => {
        if (!cancelled) setEar(attached?.attach_status === 'attached' ? 'ready' : 'off')
      })
      .catch(() => {
        if (!cancelled) setEar('off')
      })
    return () => { cancelled = true }
  }, [date])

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
    setError(null)
    try {
      // Through the Sin90 write channel: main attaches the human key Sin90 asks for.
      const briefing = readBriefing(await sin90Write({ op: 'briefingGenerate', date }))
      if (!briefing) {
        setEmpty(true)
        return
      }
      setView(briefing)
      setEmpty(false)
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught))
    } finally {
      setBusy(null)
    }
  }

  async function play(): Promise<void> {
    if (!view || playing.current || ear !== 'ready') return
    playing.current = true
    stopRef.current = false
    setBusy('play')
    setError(null)
    const lines: Array<{ text: string; id?: string }> = []
    if (view.opening.trim()) lines.push({ text: view.opening })
    for (const item of view.items) lines.push({ text: item.sentence, id: item.id })
    const unsubscribe = window.agent24.onAgentEarEvent((raw) => {
      const envelope = raw as AgentEarEventEnvelope
      if (envelope?.type === 'speech' || envelope?.type === 'error') noteSpeech(envelope)
    })
    try {
      for (const line of lines) {
        if (stopRef.current) break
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
      setError(caught instanceof Error ? caught.message : String(caught))
    } finally {
      unsubscribe()
      for (const resolve of waiters.current.values()) resolve('stopped')
      waiters.current.clear()
      playing.current = false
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
      setError(caught instanceof Error ? caught.message : String(caught))
    }
  }

  const reason = view?.reason === 'no_new_items'
    ? t('reason.no_new_items')
    : view?.reason === 'nothing_matched'
      ? t('reason.nothing_matched')
      : null
  const canPlay = ear === 'ready' && busy === null && view !== null && (view.opening.trim() !== '' || view.items.length > 0)

  return (
    <Card title={t('title')} actions={
      <Button type="button" size="sm" disabled={busy !== null} onClick={() => void generate()}>{t('generate')}</Button>
    }>
      {error && <ErrorNotice message={error} actionLabel={t('dismiss')} onAction={() => setError(null)} />}
      {busy === 'generate' && <p className="sin90-muted">{t('generating')}</p>}
      {busy === 'play' && <p className="sin90-muted">{t('playing')}</p>}
      {reason && <p className="sin90-muted">{reason}</p>}
      {!loading && empty && !view && <EmptyState description={t('empty')} />}
      {view && view.opening.trim() !== '' && <p className="sin90-briefing-opening">{view.opening}</p>}
      {view && view.items.length > 0 && (
        <ul className="sin90-list">
          {view.items.map((item) => (
            <li key={item.id} className={item.heard ? 'sin90-briefing-heard' : undefined}>
              <p className="sin90-row-title">{item.sentence}</p>
              <Button type="button" variant="ghost" size="sm" className="sin90-briefing-link" onClick={() => void window.agent24.openExternal(item.url)}>{item.title}</Button>
            </li>
          ))}
        </ul>
      )}
      <div className="sin90-actions">
        <Button type="button" size="sm" variant="primary" disabled={!canPlay} onClick={() => void play()}>{t('play')}</Button>
        <Button type="button" size="sm" disabled={busy !== 'play'} onClick={() => void stop()}>{t('stop')}</Button>
        {ear === 'off' && <p className="sin90-muted">{t('earOff')}</p>}
      </div>
    </Card>
  )
}
