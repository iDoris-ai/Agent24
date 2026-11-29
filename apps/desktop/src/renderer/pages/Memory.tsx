import { useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../i18n'
import { memoryMessages } from './Memory.i18n'
import { Button, PageHeader, Switch } from '../ui'
import { Icon } from '../components/Icon'
import { ToolNotice } from './toolParts'
import {
  listMemoryAssertions,
  forgetMemoryAssertion,
  getMemorySettings,
  putMemorySettings,
  type MemoryAssertion,
} from './agent/api'

/** `YYYY-MM-DD HH:mm` from an ISO timestamp — falls back to the raw string
 *  for anything this build cannot parse, so a surprising value is still
 *  shown rather than silently hidden. */
function formatRecordedAt(iso: string): string {
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

export default function MemoryPage() {
  const t = useT(memoryMessages)
  const [assertions, setAssertions] = useState<MemoryAssertion[]>([])
  const [query, setQuery] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState(false)
  const [confirmingId, setConfirmingId] = useState<string | null>(null)
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [settingsError, setSettingsError] = useState<string | null>(null)
  // Review Low: disabled while a PUT is in flight, so a slow request cannot
  // be fired twice by an impatient double-click.
  const [togglePending, setTogglePending] = useState(false)

  // Monotonic request token: only the latest list refresh may land, same
  // pattern as Schedules.tsx (review C7) — a slow/superseded fetch must not
  // overwrite fresher state.
  const reqSeq = useRef(0)
  const refresh = useCallback((q: string) => {
    const seq = ++reqSeq.current
    listMemoryAssertions(q)
      .then((rows) => {
        if (seq !== reqSeq.current) return
        setAssertions(rows)
        setError(null)
      })
      .catch((e: unknown) => {
        if (seq !== reqSeq.current) return
        // A failed refresh shows the error but does NOT clear what is
        // already on screen — a transient daemon hiccup must not look like
        // "all your memories are gone".
        setError(e instanceof Error ? e.message : String(e))
      })
  }, [])

  useEffect(() => {
    // Review Low: ~250ms debounce — a fresh GET per keystroke is wasted work
    // the user never sees (superseded by the next keystroke's request
    // anyway, via `reqSeq`'s own staleness check).
    const timer = setTimeout(() => refresh(query), 250)
    return () => clearTimeout(timer)
  }, [query, refresh])

  useEffect(() => {
    getMemorySettings()
      .then((s) => setEnabled(s.enabled))
      .catch((e: unknown) => setSettingsError(e instanceof Error ? e.message : String(e)))
  }, [])

  const onTogglePause = async () => {
    if (enabled === null || togglePending) return
    const next = !enabled
    setTogglePending(true)
    try {
      const s = await putMemorySettings(next)
      setEnabled(s.enabled)
      setSettingsError(null)
    } catch (e: unknown) {
      setSettingsError(e instanceof Error ? e.message : String(e))
    } finally {
      setTogglePending(false)
    }
  }

  const onConfirmForget = async (id: string) => {
    try {
      await forgetMemoryAssertion(id)
      setAssertions((prev) => prev.filter((a) => a.id !== id))
      // Review M3: a GET issued before this retract (e.g. an earlier
      // search keystroke) may still be in flight. Bump the request token
      // so its stale, pre-retract result is discarded when it lands
      // instead of overwriting the filter above, then ask for a fresh
      // list to re-sync with the server.
      reqSeq.current += 1
      refresh(query)
      setConfirmingId(null)
      setNotice(true)
      setError(null)
    } catch (e: unknown) {
      // Failure: keep the item in the list (and the confirmation open) —
      // never silently drop something that was not actually retracted.
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  const emptyText = enabled === false ? t('empty.paused') : query.trim() === '' ? t('empty.prompt') : t('empty.noMatches')

  return (
    <div className="content tl-page">
      <PageHeader title={t('title')} subtitle={t('subtitle')} />

      {/* 暂停记忆 */}
      <div className="tl-card">
        <div className="tl-row">
          <div className="tl-row-main">
            <div className="tl-row-title">{t('pause.title')}</div>
            <div className="tl-row-desc">{t('pause.hint')}</div>
          </div>
          <div className="tl-row-side">
            <span className="tl-hint" aria-hidden="true">
              {enabled === null ? '…' : enabled ? t('pause.notPaused') : t('pause.paused')}
            </span>
            {/* Review H4: this switch's label and meaning are "暂停记忆" — checked
                means PAUSED is on, i.e. `enabled === false`. `enabled === true`
                (the earlier version) had it backwards: a screen reader would
                have announced "暂停记忆: checked" while memory was actually ON. */}
            <Switch
              checked={enabled === false}
              label={t('pause.title')}
              disabled={enabled === null || togglePending}
              onChange={() => { void onTogglePause() }}
            />
          </div>
        </div>
      </div>
      {settingsError && <ToolNotice tone="danger">{settingsError}</ToolNotice>}

      {/* 搜索 */}
      <label className="tl-search">
        <Icon name="search" />
        <input
          aria-label={t('search.label')}
          placeholder={t('search.placeholder')}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </label>

      {error && <ToolNotice tone="danger">{error}</ToolNotice>}
      {notice && <ToolNotice tone="success" role="status">{t('notice.retracted')}</ToolNotice>}

      {/* Review Low: never show an empty-state copy while `error` is set —
          an empty list because the load FAILED is not the same fact as an
          empty list because there is truly nothing there, and the former
          must not be mistaken for the latter. */}
      {!error && assertions.length === 0 && (
        <div className="tl-card"><p className="tl-empty">{emptyText}</p></div>
      )}

      {assertions.length > 0 && (
        <ul className="tl-card tl-list">
          {assertions.map((a) => (
            <li key={a.id} className="tl-row tl-row--top mem-row">
              <span className="tl-row-icon"><Icon name="mark" /></span>
              <div className="tl-row-main">
                <div className="mem-text">{a.text}</div>
                <div className="tl-row-desc">
                  {a.session ? t('source.session', { session: a.session }) : t('source.unknown')} ·{' '}
                  {t('source.recordedAt', { date: formatRecordedAt(a.recorded_at) })}
                </div>
                {confirmingId === a.id && (
                  <div className="mem-confirm">
                    <p>{t('retract.hint')}</p>
                    <div className="tl-form-actions">
                      <Button type="button" size="sm" variant="danger" onClick={() => onConfirmForget(a.id)}>
                        {t('retract.confirm')}
                      </Button>
                      <Button type="button" size="sm" variant="ghost" onClick={() => setConfirmingId(null)}>
                        {t('retract.cancel')}
                      </Button>
                    </div>
                  </div>
                )}
              </div>
              {confirmingId !== a.id && (
                <div className="tl-row-side">
                  <Button type="button" size="sm" variant="ghost" onClick={() => setConfirmingId(a.id)}>
                    {t('retract.action')}
                  </Button>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
