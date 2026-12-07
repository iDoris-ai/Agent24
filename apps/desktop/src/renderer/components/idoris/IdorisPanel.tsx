import { useCallback, useEffect, useId, useState } from 'react'
import { useLocale, useT } from '../../i18n'
import { listComponents, type ComponentView } from '../componentApi'
import { getEngines, getStatus, IdorisError, submitOperation, type IdorisEngine, type IdorisStatus } from './api'
import { idorisErrors, idorisErrorText, idorisMessages } from './IdorisPanel.i18n'
import { OMLX_RELEASES_URL, useSetupHint } from './setupHint'
import { Icon } from '../Icon'
import { Button } from '../../ui'
import { SettingsNotice } from '../../pages/settings/parts'
import './idoris.css'

type PanelState = { kind: 'loading' } | { kind: 'ready'; component: ComponentView | null } | { kind: 'error' }

const engineStates = ['starting', 'restarting', 'ready', 'absent', 'failed', 'unavailable', 'stopped'] as const

function stateText(t: (key: keyof typeof idorisMessages.en, vars?: Record<string, string | number>) => string, component: ComponentView): string {
  switch (component.state) {
    case 'absent': return t('state.not_installed')
    case 'installed': return component.reason === 'not_configured' ? t('state.not_configured') : t('state.installed')
    case 'ready': return t('state.running')
    case 'starting': return t('state.starting')
    case 'stopped': return t('state.stopped')
    case 'failed': return t('state.failed')
    case 'degraded': return t('state.degraded')
    default: return component.state
  }
}

type Tone = 'neutral' | 'success' | 'warning' | 'danger'
// State colour on a neutral tag; never gold (VI「状态」).
function componentTone(component: ComponentView): Tone {
  switch (component.state) {
    case 'ready': return 'success'
    case 'starting': case 'degraded': return 'warning'
    case 'failed': return 'danger'
    default: return 'neutral'
  }
}
const ENGINE_TONE: Record<(typeof engineStates)[number] | 'unknown', Tone> = {
  starting: 'warning', restarting: 'warning', ready: 'success', absent: 'neutral', failed: 'danger', unavailable: 'danger', stopped: 'neutral', unknown: 'neutral',
}

/** Core component status is read-only; daemon startup owns install and setup. */
export default function IdorisPanel() {
  const t = useT(idorisMessages)
  const locale = useLocale()
  const id = useId()
  const [engines, setEngines] = useState<IdorisEngine[] | null>()
  const [status, setStatus] = useState<IdorisStatus | null>(null)
  const [componentState, setComponentState] = useState<PanelState>({ kind: 'loading' })
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)
  const hint = useSetupHint(status)

  const refresh = useCallback(async () => {
    void getEngines().then(({ engines: next }) => setEngines(next), () => setEngines(null))
    try {
      const [next, components] = await Promise.all([getStatus(), listComponents()])
      setStatus(next)
      setComponentState({ kind: 'ready', component: components.find(item => item.id === 'idoris') ?? null })
    } catch (cause) {
      setError(cause instanceof IdorisError ? cause.code : 'invalid_response')
      setComponentState({ kind: 'error' })
    }
  }, [])
  useEffect(() => {
    void refresh()
    const timer = window.setInterval(() => void refresh(), 2000)
    return () => window.clearInterval(timer)
  }, [refresh])

  const reconnect = async () => {
    if (pending) return
    setPending(true); setError(null)
    try {
      await submitOperation('start')
      await refresh()
    } catch (cause) {
      setError(cause instanceof IdorisError ? cause.code : 'invalid_response')
    } finally { setPending(false) }
  }

  const component = componentState.kind === 'ready' ? componentState.component : null
  const errorCode = error ?? status?.last_error ?? null
  // A request that failed here has its own code; a daemon-reported one without a text is just "not ready".
  const message = idorisErrorText(errorCode, locale) ?? t(error ? 'errorGeneric' : 'readiness.notReady')
  // The daemon sets up and connects by itself; only an already connected service can be started from here.
  const startable = status !== null && status.roles.length > 0 && status.state !== 'not_configured' && status.state !== 'not_installed'
  const meta = status ? [
    status.version ? <span key="v">{t('version', { version: status.version })}</span> : null,
    status.data_port !== null || status.admin_port !== null ? <span key="p">{t('ports', { data: status.data_port ?? t('unknown'), admin: status.admin_port ?? t('unknown') })}</span> : null,
  ].filter(Boolean) : []
  return <section className="ui-card idoris-panel" aria-labelledby={`${id}-title`}>
    <header className="idoris-head">
      <div className="idoris-head-main">
        <h2 id={`${id}-title`}>
          {t('title')}
          {status && componentState.kind === 'ready' && component && <span className={`ui-badge ui-badge--${componentTone(component)}`} data-testid="idoris-state" data-state={component.state}>{stateText(t, component)}</span>}
          {status && componentState.kind === 'ready' && !component && <span className="ui-badge" data-testid="idoris-state" data-state="missing">{t('component.missing')}</span>}
        </h2>
        {meta.length > 0 && <p className="idoris-meta">{meta.flatMap((item, index) => index === 0 ? [item] : [' · ', item])}</p>}
      </div>
      {status && <div className="idoris-actions">
        {startable && <Button type="button" size="sm" disabled={pending} onClick={() => void reconnect()}>{pending ? t('phase.connecting') : t('connect')}</Button>}
        <Button type="button" size="sm" variant="ghost" disabled={pending} onClick={() => void refresh()}><Icon name="refresh" size={14} />{t('retry')}</Button>
      </div>}
    </header>
    {hint
      ? <SettingsNotice tone="warning" role="alert"
          action={hint === 'engine_not_installed' ? <Button type="button" size="sm" onClick={() => void window.agent24.openExternal(OMLX_RELEASES_URL)}>{t('setup.engineDownload')}</Button> : undefined}>
          {t(hint === 'engine_not_installed' ? 'setup.engineMissing' : 'setup.modelMissing')}
        </SettingsNotice>
      : errorCode && <SettingsNotice tone="danger" role="alert">{message}</SettingsNotice>}
    {status?.state === 'running' && <p className="idoris-quiet">{t('managedHint')}</p>}
    {!status && componentState.kind === 'loading' ? <p className="idoris-quiet">{t('loading')}</p> : !status ? <SettingsNotice tone="danger" role="alert">{t('component.error')}</SettingsNotice> : <>
      {componentState.kind === 'error' && <SettingsNotice tone="danger" role="alert">{t('component.error')}</SettingsNotice>}
      <section className="idoris-engines" aria-labelledby={`${id}-engines`}>
        <h3 id={`${id}-engines`}>{t('engines.title')}</h3>
        {engines === undefined ? <p className="idoris-quiet">{t('loading')}</p>
          : engines === null ? <p className="idoris-quiet">{idorisErrors.idoris_unavailable[locale]}</p>
          : engines.length === 0 ? <p className="idoris-quiet">{t('engines.empty')}</p>
          : <ul>{engines.map(engine => {
            const state = engineStates.find(value => value === engine.state) ?? 'unknown'
            return <li key={engine.id}>
              <div className="idoris-engine-main">
                <strong>{engine.id}</strong>
                {engine.reason && <span className="idoris-engine-reason">{engine.reason}</span>}
              </div>
              <span className={`ui-badge ui-badge--${ENGINE_TONE[state]} idoris-engine-state`} data-state={state}>{t(`engines.state.${state}`)}</span>
            </li>
          })}</ul>}
      </section>
    </>}
  </section>
}
