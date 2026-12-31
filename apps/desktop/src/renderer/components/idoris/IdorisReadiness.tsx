import { useEffect, useState } from 'react'
import { useT } from '../../i18n'
import { Button, Notice } from '../../ui'
import { componentAction, listComponents, type ComponentView } from '../componentApi'
import { findModelGateway } from './api'
import { idorisMessages } from './IdorisPanel.i18n'
import { gatewayAction, gatewayHint, gatewayLabelKey } from './setupHint'
import './idoris.css'

const READY_POLL_MS = 30_000
const WAITING_POLL_MS = 5_000
const OMLX_RELEASES_URL = 'https://github.com/jundot/omlx/releases'

/** The readiness line for the model-gateway component row. Ready renders
 *  nothing; every other state reads from the row alone (SW-5). */
export function ServiceNotice({ component, onOpenSettings, refresh, panel = false }: {
  component: ComponentView
  onOpenSettings?: () => void
  refresh: () => void
  /** The panel header already carries the action button; the notice then
   *  only states the status. */
  panel?: boolean
}) {
  const t = useT(idorisMessages)
  const [pending, setPending] = useState(false)
  const [failed, setFailed] = useState(false)
  const hint = gatewayHint(component)
  const action = gatewayAction(component)

  async function run(next: 'install' | 'start') {
    if (pending) return
    setPending(true)
    setFailed(false)
    try {
      await componentAction(component.id, next)
      refresh()
    } catch {
      setFailed(true)
    } finally { setPending(false) }
  }

  if (component.state === 'ready') return null

  const settings = onOpenSettings
    ? <Button type="button" size="sm" onClick={onOpenSettings}>{t('readiness.openSettings')}</Button>
    : undefined
  const actionButton = !panel && action
    ? <Button type="button" size="sm" disabled={pending} onClick={() => void run(action)}>{action === 'install' ? t('install') : t('start')}</Button>
    : undefined
  const omlxButton = hint === 'engineMissing'
    ? <Button type="button" size="sm" onClick={() => void window.agent24.openExternal(OMLX_RELEASES_URL)}>{t('setup.engineDownload')}</Button>
    : undefined
  const buttons = [omlxButton, actionButton, settings].filter(Boolean)
  const error = failed ? <p>{t('errorGeneric')}</p> : null

  if (hint === 'preparing') {
    return (
      <Notice tone="info" role={panel ? 'alert' : 'status'} className="idoris-readiness" action={buttons.length > 0 ? buttons : undefined}>
        {component.state === 'starting' ? t('readiness.starting') : t('readiness.preparing')}
        {error}
      </Notice>
    )
  }
  if (hint === 'engineMissing') {
    return (
      <Notice tone="warning" role={panel ? 'alert' : 'status'} className="idoris-readiness" action={buttons.length > 0 ? buttons : undefined}>
        {t('setup.engineMissing')}
        {error}
      </Notice>
    )
  }
  if (action) {
    return (
      <Notice tone="warning" role={panel ? 'alert' : 'status'} className="idoris-readiness" action={buttons.length > 0 ? buttons : undefined}>
        {t(gatewayLabelKey(component))}{component.reason ? ` · ${component.reason}` : ''}
        {error}
      </Notice>
    )
  }
  return (
    <Notice tone={component.state === 'stopping' ? 'info' : 'warning'} role={panel ? 'alert' : 'status'} className="idoris-readiness" action={settings}>
      {t(gatewayLabelKey(component))}
      {error}
    </Notice>
  )
}

export default function IdorisReadiness({ onOpenSettings, onState }: {
  onOpenSettings?: () => void
  onState?: (component: ComponentView | null) => void
}) {
  const [component, setComponent] = useState<ComponentView | null>(null)
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    let alive = true
    let timer: number | undefined
    const poll = async (): Promise<void> => {
      const next = await listComponents().then(
        (components) => findModelGateway(components) ?? null,
        () => null,
      )
      if (!alive) return
      setComponent(next)
      onState?.(next)
      timer = window.setTimeout(() => void poll(), next?.state === 'ready' ? READY_POLL_MS : WAITING_POLL_MS)
    }
    void poll()
    return () => { alive = false; window.clearTimeout(timer) }
  }, [revision, onState])

  return component ? <ServiceNotice component={component} onOpenSettings={onOpenSettings} refresh={() => setRevision(n => n + 1)} /> : null
}
