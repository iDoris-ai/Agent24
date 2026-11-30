import type { DaemonStartupFailure } from '../../shared/ipc-types'
import { daemonStartupHint } from '../App'
import { Button } from '../ui'
import { Icon } from '../components/Icon'
import { appMessages } from '../App.i18n'
import { useT } from '../i18n'
import { startupMessages } from './startup-gate.i18n'

export interface StartupPendingProps {
  pageTitle: string
  slow: boolean
  failure: DaemonStartupFailure | null
  refusal: { code: string; permanent: boolean } | null
  reduced: boolean
}

/** The selected item's own pending. The shell around it stays mounted. */
export function StartupPending({ pageTitle, slow, failure, refusal, reduced }: StartupPendingProps): JSX.Element {
  const t = useT(startupMessages)
  const ta = useT(appMessages)
  const showPrompt = slow || failure !== null || refusal !== null
  const hint = daemonStartupHint(failure)
  const detail = failure ? (failure.error || failure.code) : ''
  return (
    <section
      className={`startup-pending${reduced ? ' startup-gate--reduced' : ''}`}
      role="status"
      aria-live="polite"
      aria-busy={!showPrompt}
      aria-label={pageTitle}
    >
      <p className="startup-pending-title">{pageTitle}</p>
      <div className="startup-mark" />
      {!showPrompt && <p className="startup-copy">{t('startup.waiting')}</p>}
      {showPrompt && (
        <>
          {slow && failure === null && refusal === null && <p className="startup-copy">{t('startup.slow')}</p>}
          {failure !== null && <p className="startup-copy">{ta('backend.startFailed')}</p>}
          {hint === 'migration_newer' && <p className="startup-detail">{ta('backend.migrationNewer')}</p>}
          {detail !== '' && <p className="startup-detail">{detail}</p>}
          {refusal !== null && (
            <p className="startup-copy">
              {ta(refusal.permanent ? 'backend.refused' : 'backend.enrolRetrying', { code: refusal.code })}
            </p>
          )}
          <div className="startup-actions">
            <Button type="button" variant="ghost" onClick={() => { void window.agent24.retryBackend() }}><Icon name="refresh" size={14} />{ta('backend.retry')}</Button>
            <Button type="button" variant="ghost" onClick={() => { void window.agent24.revealDaemonLog() }}><Icon name="term" size={14} />{t('startup.logs')}</Button>
          </div>
        </>
      )}
    </section>
  )
}
