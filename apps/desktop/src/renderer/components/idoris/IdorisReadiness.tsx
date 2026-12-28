import { useEffect, useState } from 'react'
import { useLocale, useT } from '../../i18n'
import { Button, Notice } from '../../ui'
import { getStatus, type IdorisStatus } from './api'
import { idorisErrorText, idorisMessages } from './IdorisPanel.i18n'
import { OMLX_RELEASES_URL, useSetupHint } from './setupHint'
import './idoris.css'

const READY_POLL_MS = 30_000
const WAITING_POLL_MS = 5_000
// The states whose `last_error` says why the service is not up yet.
const EXPLAINED: readonly IdorisStatus['state'][] = ['failed', 'not_configured', 'stopped', 'degraded']

/** One line while the local model service (iDoris) is not ready: what is going
 *  on and whether it retries by itself. Nothing while it runs, and nothing when
 *  the status cannot be read (the daemon is not up; that has its own message). */
export default function IdorisReadiness({ onOpenSettings }: { onOpenSettings?: () => void }) {
  const t = useT(idorisMessages)
  const locale = useLocale()
  const [status, setStatus] = useState<IdorisStatus | null>(null)
  const hint = useSetupHint(status)

  useEffect(() => {
    let alive = true
    let timer: number | undefined
    const poll = async (): Promise<void> => {
      const next = await getStatus().catch(() => null)
      if (!alive) return
      setStatus(next)
      timer = window.setTimeout(() => void poll(), next?.state === 'running' ? READY_POLL_MS : WAITING_POLL_MS)
    }
    void poll()
    return () => { alive = false; window.clearTimeout(timer) }
  }, [])

  if (!status || status.state === 'running') return null
  const preparing = status.state === 'starting' || Boolean(status.current_operation)
  const code = !preparing && EXPLAINED.includes(status.state) ? status.last_error : null
  const reason = idorisErrorText(code, locale)
  const settings = onOpenSettings
    ? <Button type="button" size="sm" onClick={onOpenSettings}>{t('readiness.openSettings')}</Button>
    : undefined
  if (status.next_retry_at) {
    const time = new Date(status.next_retry_at).toLocaleTimeString(locale)
    return (
      <Notice tone="info" role="status" className="idoris-readiness" action={settings}>
        {t('readiness.retryAt', { time })}
      </Notice>
    )
  }
  if (!preparing && hint) {
    const download = hint === 'engine_not_installed'
      ? <Button type="button" size="sm" onClick={() => void window.agent24.openExternal(OMLX_RELEASES_URL)}>{t('setup.engineDownload')}</Button>
      : undefined
    return (
      <Notice tone="warning" role="status" className="idoris-readiness" action={download || settings ? <>{download}{settings}</> : undefined}>
        {t(hint === 'engine_not_installed' ? 'setup.engineMissing' : 'setup.modelMissing')}
      </Notice>
    )
  }
  return (
    <Notice tone={preparing ? 'info' : 'warning'} role="status" className="idoris-readiness" action={settings}>
      {preparing ? t('readiness.preparing')
        : reason ? `${t('readiness.notReadyReason', { reason })}${code === 'contract_mismatch' ? '' : ` ${t('readiness.autoRetry')}`}`
        : t('readiness.notReady')}
    </Notice>
  )
}
