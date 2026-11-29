import { useEffect, useState } from 'react'
import type { BackendStartupResult } from '../../shared/ipc-types'
import { STARTUP_GATE_SLOW_MS } from '../../shared/startup-gate'
import { App, daemonStartupHint } from '../App'
import { appMessages } from '../App.i18n'
import { Wordmark } from '../components/Brand'
import { Icon } from '../components/Icon'
import { useT } from '../i18n'
import { Button } from '../ui'
import logo from '../assets/brand/agent24-icon.svg'
import { startupMessages } from './startup-gate.i18n'
import './startup-gate.css'

const POLL_MS = 250

/** Once the usable connection has been seen, the business UI stays mounted. */
let opened = false

export function resetStartupGateForTests(): void {
  opened = false
}

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

const CLOSED: BackendStartupResult = { connected: false, startupFailure: null, refusal: null }

export function StartupGate(): JSX.Element {
  const [open, setOpen] = useState(opened)
  const [snap, setSnap] = useState<BackendStartupResult | null>(null)
  const [slow, setSlow] = useState(false)
  const [reduced, setReduced] = useState(prefersReducedMotion)
  const t = useT(startupMessages)
  const ta = useT(appMessages)

  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)')
    const onChange = () => setReduced(mq.matches)
    mq.addEventListener?.('change', onChange)
    return () => mq.removeEventListener?.('change', onChange)
  }, [])

  useEffect(() => {
    if (open) return
    let stop = false
    let poll = 0
    const arm = window.setTimeout(() => {
      if (!stop && !opened) setSlow(true)
    }, STARTUP_GATE_SLOW_MS)
    const finish = () => {
      stop = true
      window.clearTimeout(arm)
      window.clearInterval(poll)
    }
    const read = () => {
      if (stop || opened) return
      const ask = window.agent24?.backendStartup
      if (!ask) {
        if (!stop) setSnap(CLOSED)
        return
      }
      void ask().then((next) => {
        if (stop || opened) return
        if (next?.connected) {
          opened = true
          finish()
          setOpen(true)
          return
        }
        setSnap(next ?? CLOSED)
      }).catch(() => {
        if (!stop && !opened) setSnap(CLOSED)
      })
    }
    const unsubscribe = window.agent24?.onBackendReady?.(read)
    read()
    poll = window.setInterval(read, POLL_MS)
    return () => { unsubscribe?.(); finish() }
  }, [open])

  if (open) return <App rememberPage />

  const failure = snap?.startupFailure ?? null
  const refusal = snap?.refusal ?? null
  const showPrompt = slow || failure !== null || refusal !== null
  const hint = daemonStartupHint(failure)
  const detail = failure ? (failure.error || failure.code) : ''

  return (
    <div className={`startup-gate${reduced ? ' startup-gate--reduced' : ''}`} role="status" aria-busy={!showPrompt}>
      {/* VI 竖版组合：A 应用图标在上，正文色字标在下。 */}
      <div className="startup-brand">
        <img src={logo} alt="" />
        <Wordmark className="startup-wordmark" />
      </div>
      {/* The one gold on this screen: the sweep while it keeps trying. */}
      <div className="startup-mark" />
      {!showPrompt && <p className="startup-copy">{t('startup.waiting')}</p>}
      {showPrompt && (
        <>
          {slow && failure === null && refusal === null && <p className="startup-copy">{t('startup.slow')}</p>}
          {failure !== null && <p className="startup-copy startup-copy--error"><Icon name="warning" size={14} />{ta('backend.startFailed')}</p>}
          {hint === 'migration_newer' && <p className="startup-detail">{ta('backend.migrationNewer')}</p>}
          {detail !== '' && <p className="startup-detail startup-detail--raw">{detail}</p>}
          {refusal !== null && (
            <p className="startup-copy startup-copy--error">
              <Icon name="warning" size={14} />
              {ta(refusal.permanent ? 'backend.refused' : 'backend.enrolRetrying', { code: refusal.code })}
            </p>
          )}
          <div className="startup-actions">
            <Button type="button" onClick={() => { void window.agent24.retryBackend() }}><Icon name="refresh" size={14} />{ta('backend.retry')}</Button>
            <Button type="button" variant="ghost" onClick={() => { void window.agent24.revealDaemonLog() }}><Icon name="term" size={14} />{t('startup.logs')}</Button>
          </div>
        </>
      )}
    </div>
  )
}
