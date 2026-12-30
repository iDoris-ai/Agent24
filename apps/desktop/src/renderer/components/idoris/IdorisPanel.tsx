import { useCallback, useEffect, useId, useState } from 'react'
import { useT } from '../../i18n'
import { componentAction, listComponents, type ComponentView } from '../componentApi'
import { findModelGateway } from './api'
import { idorisMessages } from './IdorisPanel.i18n'
import { gatewayAction, gatewayLabelKey, gatewayTone } from './setupHint'
import { ServiceNotice } from './IdorisReadiness'
import { Icon } from '../Icon'
import { Button } from '../../ui'
import { SettingsNotice } from '../../pages/settings/parts'
import './idoris.css'

type PanelState = { kind: 'loading' } | { kind: 'ready'; component: ComponentView | null } | { kind: 'error' }

/** Core component status is read-only; daemon startup owns install and setup.
 *  The provider is the first row providing `model-gateway` (SW-5), never a
 *  component id. */
export default function IdorisPanel() {
  const t = useT(idorisMessages)
  const id = useId()
  const [panelState, setPanelState] = useState<PanelState>({ kind: 'loading' })
  const [pending, setPending] = useState(false)
  const [actionFailed, setActionFailed] = useState(false)

  const refresh = useCallback(async () => {
    try {
      const components = await listComponents()
      setPanelState({ kind: 'ready', component: findModelGateway(components) ?? null })
    } catch {
      setPanelState({ kind: 'error' })
    }
  }, [])
  useEffect(() => {
    void refresh()
    const timer = window.setInterval(() => void refresh(), 2000)
    return () => window.clearInterval(timer)
  }, [refresh])

  const component = panelState.kind === 'ready' ? panelState.component : null
  const action = component ? gatewayAction(component) : null

  const runAction = async () => {
    if (!component || !action || pending) return
    setPending(true)
    setActionFailed(false)
    try {
      await componentAction(component.id, action)
      await refresh()
    } catch {
      setActionFailed(true)
    } finally { setPending(false) }
  }

  return <section className="ui-card idoris-panel" aria-labelledby={`${id}-title`}>
    <header className="idoris-head">
      <div className="idoris-head-main">
        <h2 id={`${id}-title`}>
          {t('title')}
          {panelState.kind === 'ready' && component && <span className={`ui-badge ui-badge--${gatewayTone(component)}`} data-testid="idoris-state" data-state={component.state}>{t(gatewayLabelKey(component))}</span>}
          {panelState.kind === 'ready' && !component && <span className="ui-badge" data-testid="idoris-state" data-state="missing">{t('component.missing')}</span>}
        </h2>
        {component?.version && <p className="idoris-meta">{t('version', { version: component.version })}</p>}
      </div>
      <div className="idoris-actions">
        {component && action && <Button type="button" size="sm" disabled={pending} onClick={() => void runAction()}>{action === 'install' ? t('install') : t('start')}</Button>}
        <Button type="button" size="sm" variant="ghost" disabled={pending} onClick={() => void refresh()}><Icon name="refresh" size={14} />{t('retry')}</Button>
      </div>
    </header>
    {panelState.kind === 'error' && <SettingsNotice tone="danger" role="alert">{t('component.error')}</SettingsNotice>}
    {actionFailed && <SettingsNotice tone="danger" role="alert">{t('errorGeneric')}</SettingsNotice>}
    {panelState.kind === 'loading' && <p className="idoris-quiet">{t('loading')}</p>}
    {component && <ServiceNotice panel component={component} refresh={refresh} />}
    {component?.state === 'ready' && <p className="idoris-quiet">{t('managedHint')}</p>}
  </section>
}
