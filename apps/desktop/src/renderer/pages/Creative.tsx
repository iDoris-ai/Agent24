import { useEffect, useRef, useState, type ReactNode } from 'react'
import type { OpenDesignComponentStatusResult } from '../../shared/ipc-types'
import { Icon, type IconName } from '../components/Icon'
import { translate, useT } from '../i18n'
import { Button } from '../ui'
import { creativeMessages } from './Creative.i18n'
import './frame.css'

function rectOf(el: HTMLElement): { x: number; y: number; width: number; height: number } {
  const rect = el.getBoundingClientRect()
  return { x: rect.x, y: rect.y, width: rect.width, height: rect.height }
}

function formatMb(bytes: number | undefined): string {
  if (!bytes || bytes <= 0) return '?'
  return Math.max(1, Math.round(bytes / (1024 * 1024))).toString()
}

/** SD-01: user-visible transfer rate — waiting-for-network (not a bogus "0 KiB/s")
 * whenever the rolling-window estimator has no recent progress to measure. */
function formatSpeed(bytesPerSecond: number | undefined): string {
  if (!bytesPerSecond || bytesPerSecond <= 0) {
    return translate(creativeMessages, 'download.waitingNetwork')
  }
  if (bytesPerSecond >= 1024 * 1024) {
    return translate(creativeMessages, 'download.speedMib', {
      value: (bytesPerSecond / (1024 * 1024)).toFixed(1),
    })
  }
  return translate(creativeMessages, 'download.speedKib', {
    value: Math.max(1, Math.round(bytesPerSecond / 1024)),
  })
}

/** SD-01: '' (not a misleading ETA) whenever the rate is unknown/zero — the
 * speed text alone already says waiting-for-network in that case. */
function formatEta(etaSeconds: number | null | undefined): string {
  if (etaSeconds == null || !Number.isFinite(etaSeconds) || etaSeconds <= 0) return ''
  const totalSeconds = Math.round(etaSeconds)
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  return minutes > 0
    ? translate(creativeMessages, 'download.etaMinutesSeconds', { minutes, seconds })
    : translate(creativeMessages, 'download.etaSecondsOnly', { seconds })
}

const DOWNLOAD_FLOW_STATES = new Set(['not-installed', 'downloading', 'paused', 'verifying', 'failed'])

/** P3-F: the one card every state of the download is drawn in; display only. */
function StateCard({ icon, tone, override, children }: { icon: IconName | 'spinner'; tone?: 'danger'; override?: ReactNode; children: ReactNode }): JSX.Element {
  return (
    <div className="creative-download frame-state">
      {override}
      {icon === 'spinner'
        ? <span className="frame-spinner frame-spinner--large" aria-hidden="true" />
        : <span className={`frame-state-icon${tone === 'danger' ? ' frame-state-icon--danger' : ''}`} aria-hidden="true"><Icon name={icon} size={20} /></span>}
      {children}
    </div>
  )
}

/** The on-demand iDoris Design component card — shown instead of the Creative
 * WebContentsView whenever the component isn't installed yet. User-facing
 * copy says "iDoris Design" (the fork's own branding); internal identifiers,
 * directory names, and the tarball itself stay "open-design".
 *
 * PR #670 review (H1): `status` here is NEVER `installed` or `unavailable` —
 * see CreativePage below for why: both of those states attempt
 * `creativeShow` directly (possibly via a dev checkout CreativeServeWeb
 * knows about but this card doesn't), and only its `needsDownload` result
 * (synthesized back into a `not-installed`-shaped status) routes here. */
function ComponentCard({
  status,
  onInstall,
  onPause,
}: {
  status: OpenDesignComponentStatusResult
  onInstall: () => void
  onPause: () => void
}): JSX.Element {
  const t = useT(creativeMessages)
  const override = status.overrideActive
    ? <div className="creative-download-override ui-badge ui-badge--warning">{t('download.localOverride')}</div>
    : null
  if (status.state === 'downloading') {
    const total = status.total ?? 0
    const received = status.received ?? 0
    const pct = total > 0 ? Math.min(100, Math.round((received / total) * 100)) : 0
    const etaText = formatEta(status.etaSeconds)
    return (
      <StateCard icon="download" override={override}>
        <div className="frame-state-text">{t('download.progress')}</div>
        <progress className="frame-progress" value={pct} max={100} />
        <div className="creative-download-hint">
          {t('download.size', { received: formatMb(received), total: formatMb(total), percent: pct })}
          {` · ${formatSpeed(status.bytesPerSecond)}`}
          {etaText ? ` · ${etaText}` : ''}
        </div>
        <Button type="button" onClick={onPause}><Icon name="pause" size={14} />{t('action.pause')}</Button>
      </StateCard>
    )
  }

  if (status.state === 'paused') {
    const total = status.total ?? 0
    const received = status.received ?? 0
    return (
      <StateCard icon="pause" override={override}>
        <div className="frame-state-text">
          {t('download.paused', { received: formatMb(received), total: formatMb(total) })}
        </div>
        <Button type="button" variant="primary" onClick={onInstall}><Icon name="play" size={14} />{t('action.resume')}</Button>
      </StateCard>
    )
  }

  if (status.state === 'verifying') {
    return (
      <StateCard icon="spinner" override={override}>
        <div className="frame-state-text">{t('download.verifying')}</div>
      </StateCard>
    )
  }

  if (status.state === 'failed') {
    return (
      <StateCard icon="warning" tone="danger" override={override}>
        <div className="frame-state-text">{t('download.failed', { error: status.error ?? t('download.unknownError') })}</div>
        <Button type="button" variant="primary" onClick={onInstall}><Icon name="refresh" size={14} />{t('action.retry')}</Button>
      </StateCard>
    )
  }

  // 'not-installed' (also the synthesized shape for a needs-download result)
  return (
    <StateCard icon="download" override={override}>
      <div className="frame-state-text">{t('download.prompt', { size: formatMb(status.size) })}</div>
      <Button type="button" variant="primary" onClick={onInstall}><Icon name="download" size={14} />{t('action.download')}</Button>
    </StateCard>
  )
}

export default function CreativePage(): JSX.Element {
  const t = useT(creativeMessages)
  const hostRef = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  const [notInstalled, setNotInstalled] = useState(false)
  const [restarting, setRestarting] = useState(false)
  const [component, setComponent] = useState<OpenDesignComponentStatusResult>({ state: 'not-installed' })
  // PR #670 review (H1): set once `creativeShow` itself reports
  // `needsDownload` — this is the ONLY thing that puts up the download card
  // for a component snapshot of `installed` or `unavailable`, because only
  // CreativeServeWeb (not this page, not the component installer) knows
  // whether a dev checkout makes the download unnecessary.
  const [needsDownloadSize, setNeedsDownloadSize] = useState<number | undefined>(undefined)

  const applyComponentStatus = (status: OpenDesignComponentStatusResult): void => {
    setComponent(status)
    if (status.state === 'installed') setNeedsDownloadSize(undefined)
  }

  const installComponent = (): void => {
    void window.agent24.openDesignComponentInstall().then(applyComponentStatus)
  }

  const pauseComponent = (): void => {
    void window.agent24.openDesignComponentPause().then(applyComponentStatus)
  }

  useEffect(() => {
    let cancelled = false
    void window.agent24.openDesignComponentStatus().then((status) => {
      if (!cancelled) applyComponentStatus(status)
    })
    const unsubscribe = window.agent24.onOpenDesignComponentProgress((status) => {
      if (!cancelled) applyComponentStatus(status)
    })
    return () => {
      cancelled = true
      unsubscribe()
    }
  }, [])

  const showDownloadCard = needsDownloadSize !== undefined || DOWNLOAD_FLOW_STATES.has(component.state)
  // Try Creative whenever we're NOT showing the download/verify/failed card
  // — i.e. for `installed` and `unavailable`. CreativeServeWeb (not this
  // page) decides whether `unavailable` still works via a dev checkout.
  const tryCreative = !showDownloadCard

  useEffect(() => {
    const host = hostRef.current
    if (!host || !tryCreative) return

    let cancelled = false
    const syncBounds = () => {
      if (!cancelled) void window.agent24.creativeBounds(rectOf(host))
    }
    const observer = new ResizeObserver(syncBounds)
    observer.observe(host)

    void window.agent24.creativeShow(rectOf(host)).then(
      (result) => {
        if (cancelled) return
        if (result.ok) { setError(null); setNotInstalled(false); return }
        if (result.notInstalled) { setError(null); setNotInstalled(true); return }
        if (result.needsDownload) { setNeedsDownloadSize(result.size ?? 0); return }
        setError(result.error ?? translate(creativeMessages, 'error.start'))
      },
      (reason) => {
        if (!cancelled) setError(reason instanceof Error ? reason.message : translate(creativeMessages, 'error.start'))
      },
    )

    window.addEventListener('resize', syncBounds)
    return () => {
      cancelled = true
      observer.disconnect()
      window.removeEventListener('resize', syncBounds)
      void window.agent24.creativeHide()
    }
  }, [tryCreative])

  const restart = async (): Promise<void> => {
    const host = hostRef.current
    if (!host || restarting) return
    setRestarting(true)
    try {
      const result = await window.agent24.creativeRestart(rectOf(host))
      setNotInstalled(!result.ok && result.notInstalled === true)
      setError(result.ok || result.notInstalled ? null : (result.error ?? translate(creativeMessages, 'error.start')))
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : translate(creativeMessages, 'error.start'))
    } finally {
      setRestarting(false)
    }
  }

  // When `showDownloadCard` is true only because of `needsDownloadSize` (the
  // component snapshot itself was `installed`/`unavailable`, both stale by
  // definition here), synthesize a `not-installed`-shaped status for the card.
  const cardStatus: OpenDesignComponentStatusResult = DOWNLOAD_FLOW_STATES.has(component.state)
    ? component
    : { state: 'not-installed', size: needsDownloadSize }

  return (
    <div ref={hostRef} className="creative-host">
      {showDownloadCard && <ComponentCard status={cardStatus} onInstall={installComponent} onPause={pauseComponent} />}
      {tryCreative && notInstalled && !error && (
        <div className="creative-error frame-state" role="status">
          <span className="frame-state-icon" aria-hidden="true"><Icon name="box" size={20} /></span>
          <div className="frame-state-text">{t('notInstalled')}</div>
        </div>
      )}
      {tryCreative && error && (
        <div className="creative-error frame-state">
          <span className="frame-state-icon frame-state-icon--danger" aria-hidden="true"><Icon name="warning" size={20} /></span>
          <div className="frame-state-text">{t('error.unavailable', { error })}</div>
          <Button type="button" variant="primary" disabled={restarting} onClick={() => void restart()}>
            {restarting ? t('action.starting') : t('action.retry')}
          </Button>
        </div>
      )}
    </div>
  )
}
