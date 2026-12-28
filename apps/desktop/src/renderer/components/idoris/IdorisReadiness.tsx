import { useEffect, useState } from 'react'
import { useLocale, useT } from '../../i18n'
import { Button, Notice } from '../../ui'
import { getEngines, getStatus, IdorisError, submitOperation, type IdorisEngine, type IdorisStatus } from './api'
import { idorisErrors, idorisErrorText, idorisMessages } from './IdorisPanel.i18n'
import { useSetupHint } from './setupHint'
import './idoris.css'

const READY_POLL_MS = 30_000
const WAITING_POLL_MS = 5_000
const OMLX_RELEASES_URL = 'https://github.com/jundot/omlx/releases'

export function ServiceNotice({ status, engines, onOpenSettings, refresh, panel = false }: {
  status: IdorisStatus
  engines?: IdorisEngine[] | null
  onOpenSettings?: () => void
  refresh: () => void
  panel?: boolean
}) {
  const t = useT(idorisMessages)
  const locale = useLocale()
  const hint = useSetupHint(status, engines)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const preparing = hint?.key === 'readiness.starting' || hint?.key === 'readiness.preparing'
  const retrying = hint?.retrying
  const failedStart = !preparing && status.state === 'failed' && status.last_error === 'start_failed'
  const code = status.state === 'not_installed' ? null : status.last_error
  const reason = idorisErrorText(code, locale)
  // The panel already shows the retry advice next to the affected engine.
  if (panel && retrying) return null
  if (!hint && status.state === 'running' && !(panel && code)) return null

  async function retry() {
    setPending(true)
    setError(null)
    try {
      await submitOperation('start')
      refresh()
    } catch (cause) {
      setError(cause instanceof IdorisError ? cause.code : 'invalid_response')
    } finally { setPending(false) }
  }

  const settings = onOpenSettings
    ? <Button type="button" size="sm" onClick={onOpenSettings}>{t('readiness.openSettings')}</Button>
    : undefined
  if (status.next_retry_at) {
    const time = new Date(status.next_retry_at).toLocaleTimeString(locale)
    return (
      <Notice tone="info" role={panel ? 'alert' : 'status'} className="idoris-readiness" action={settings}>
        {t('readiness.retryAt', { time })}
      </Notice>
    )
  }
  const action = hint?.key === 'setup.engineMissing' ? <>
    <Button type="button" size="sm" onClick={() => void window.agent24.openExternal(OMLX_RELEASES_URL)}>{t('setup.engineDownload')}</Button>
    {settings}
  </> : failedStart ? <>
    <Button type="button" size="sm" disabled={pending} onClick={() => void retry()}>{t('readiness.retry')}</Button>
    {settings}
  </> : settings
  return (
    <Notice tone={preparing || retrying ? 'info' : 'warning'} role={panel ? 'alert' : 'status'} className="idoris-readiness" action={retrying ? undefined : action}>
      {failedStart ? <>
        {idorisErrors.start_failed[locale]}
        <details><summary>{t('readiness.details')}</summary>{status.state} / {status.last_error}</details>
        {error && <p>{idorisErrorText(error, locale) ?? t('errorGeneric')}</p>}
      </> : hint ? <>{t(hint.key)}{hint.reason && <p>{hint.reason}</p>}</>
        : panel && reason ? reason
        : reason ? `${t('readiness.notReadyReason', { reason })}${code === 'contract_mismatch' ? '' : ` ${t('readiness.autoRetry')}`}`
        : t('readiness.notReady')}
    </Notice>
  )
}

export default function IdorisReadiness({ onOpenSettings, onState }: {
  onOpenSettings?: () => void
  onState?: (state: IdorisStatus['state'] | null) => void
}) {
  const [status, setStatus] = useState<IdorisStatus | null>(null)
  const [engines, setEngines] = useState<IdorisEngine[]>()
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    let alive = true
    let timer: number | undefined
    const poll = async (): Promise<void> => {
      const next = await getStatus().catch(() => null)
      if (!alive) return
      setStatus(next)
      onState?.(next?.state ?? null)
      if (next?.state === 'running' || next?.state === 'degraded') {
        const health = await getEngines().catch(() => null)
        if (!alive) return
        setEngines(health?.engines)
      } else setEngines(undefined)
      timer = window.setTimeout(() => void poll(), next?.state === 'running' ? READY_POLL_MS : WAITING_POLL_MS)
    }
    void poll()
    return () => { alive = false; window.clearTimeout(timer) }
  }, [revision, onState])

  return status && <ServiceNotice status={status} engines={engines} onOpenSettings={onOpenSettings} refresh={() => setRevision(n => n + 1)} />
}
