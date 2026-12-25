import { useContext, useEffect, useId, useRef, useState } from 'react'
import {
  CAPABILITY_GROUPS,
  CapabilitiesContext,
  NavPrefsContext,
  type CapabilityDef,
  type CapabilityGroup,
  type CapabilityId,
  type NavPrefsApi,
} from '../capabilities/types'
import { useT } from '../i18n'
import { capabilitiesMessages } from './Capabilities.i18n'
import { capabilitiesMessages as catalogMessages } from '../capabilities/capabilities.i18n'
import SkillBar from './skills/SkillBar'
import { IsolationTag } from '../components/IsolationTag'
import type { ComponentIsolation } from '../components/componentApi'
import type { KernelConsentClass } from '../kernel-consent/kernelConsentApi'
import { KernelConsentCard, kernelCapabilityPhrase } from '../kernel-consent/KernelConsentCard'
import { kernelConsentMessages } from '../kernel-consent/kernelConsent.i18n'
import {
  documentsModuleStatus,
  installBundledDocumentsModule,
  listOsModules,
  setOsModuleEnabled,
  uninstallDocumentsModule,
  type DomainOsView,
} from './agent/api'
import type { DocumentsModuleStatus } from '../../shared/ipc-types'
import { Badge, Button, PageHeader } from '../ui'
import { Icon } from '../components/Icon'
import { NAV_ICON } from '../capabilities/icons'
import { ToolGroup, ToolNotice } from './toolParts'

/** Row that shows the pending-approval count. Matches the capability id. */

const GROUP_COPY = {
  office: { title: 'group.office', blurb: 'group.office.blurb' },
  knowledge: { title: 'group.knowledge', blurb: 'group.knowledge.blurb' },
  creative: { title: 'group.creative', blurb: 'group.creative.blurb' },
  domainOs: { title: 'group.domainOs', blurb: 'group.domainOs.blurb' },
  services: { title: 'group.services', blurb: 'group.services.blurb' },
} as const satisfies Record<CapabilityGroup, {
  title: keyof typeof capabilitiesMessages.en
  blurb: keyof typeof capabilitiesMessages.en
}>

export interface CapabilitiesPageProps {
  /**
   * Later status seam. A returned string replaces the default label for that
   * id; `undefined` keeps Built-in (builtin) or Open (everything else).
   */
  statusFor?: (id: CapabilityId) => string | undefined
  /**
   * Kernel capabilities the matching component was actually granted.
   * `undefined` hides the line. An empty list reads as none.
   */
  grantsFor?: (id: CapabilityId) => readonly string[] | undefined
  /**
   * Sandbox status of the component behind this card. `undefined` hides the tag
   * (no matching component, or an older daemon that omits `isolation`).
   */
  isolationFor?: (id: CapabilityId) => ComponentIsolation | undefined
  /**
   * Host-only. `exempt` is a bundled module and has no stop button.
   * `granted` can be revoked. Absent on a redacted view.
   */
  consentFor?: (id: CapabilityId) => KernelConsentClass | undefined
  /** Same daemon route as `agent24 os consent revoke`. */
  onRevoke?: (id: CapabilityId) => void
  /**
   * Slots-full note. Settings is not a capability id, so the link cannot go
   * through `open`.
   */
  onOpenSettings?: () => void
}

const DOCUMENTS = 'documents'

export default function CapabilitiesPage({ statusFor, grantsFor, isolationFor, consentFor, onRevoke, onOpenSettings }: CapabilitiesPageProps) {
  const { defs, open } = useContext(CapabilitiesContext)
  const { prefs, pinnedCount = prefs.pinned.length, setPrefs } = useContext(NavPrefsContext)
  const t = useT(capabilitiesMessages)
  const consentText = useT(kernelConsentMessages)
  const c = useT(catalogMessages)
  const baseId = useId()
  const slotsFull = pinnedCount >= prefs.slotCount
  const [osModules, setOsModules] = useState<DomainOsView[]>([])
  const [osError, setOsError] = useState<string | null>(null)
  // True once the module list has been read; until then a missing entry says nothing.
  const [osLoaded, setOsLoaded] = useState(false)
  const [osRegistryError, setOsRegistryError] = useState<string | null>(null)
  const [osToggling, setOsToggling] = useState<string | null>(null)
  const [docStatus, setDocStatus] = useState<DocumentsModuleStatus | null>(null)
  const [docBusy, setDocBusy] = useState(false)
  const [docError, setDocError] = useState<string | null>(null)
  const [asking, setAsking] = useState<string | null>(null)
  const loadOsSeq = useRef(0)

  useEffect(() => {
    const bridge = window.agent24
    if (!bridge?.backendProxy || !bridge.documents?.moduleStatus || !bridge.osModuleSetEnabled) return
    void loadOs()
  }, [])

  async function loadOs() {
    const seq = ++loadOsSeq.current
    setOsError(null)
    const status = await documentsModuleStatus().catch(() => null)
    if (seq === loadOsSeq.current) setDocStatus(status)
    try {
      const list = await listOsModules()
      if (seq === loadOsSeq.current) {
        setOsModules(list.modules)
        setOsRegistryError(list.registry_error ?? null)
        setOsLoaded(true)
      }
    } catch {
      if (seq === loadOsSeq.current) {
        setOsModules([])
        setOsLoaded(false)
        setOsError(t('error.loadOs'))
      }
    }
  }

  async function toggleOs(mod: DomainOsView) {
    setOsToggling(mod.name)
    setOsError(null)
    try {
      const turningOn = !mod.enabled
      const list = await setOsModuleEnabled(mod.name, turningOn)
      setOsModules(list.modules)
      setOsRegistryError(list.registry_error ?? null)
      setAsking(turningOn ? mod.name : null)
    } catch (e) {
      setOsError(t('error.toggleOs', { action: t(mod.enabled ? 'action.disable' : 'action.enable'), name: mod.name, msg: e instanceof Error ? e.message : String(e) }))
    } finally {
      setOsToggling(null)
    }
  }

  async function documentsAction(kind: 'uninstall' | 'install') {
    setDocBusy(true)
    setDocError(null)
    try {
      await (kind === 'uninstall' ? uninstallDocumentsModule() : installBundledDocumentsModule())
    } catch (e) {
      setDocError(t('error.docmod', {
        action: t(kind === 'uninstall' ? 'docmod.uninstall' : 'docmod.install'),
        msg: e instanceof Error ? e.message : String(e),
      }))
    } finally {
      setDocBusy(false)
      void loadOs()
    }
  }

  const removedPending = (mod: DomainOsView): boolean =>
    mod.name === DOCUMENTS && docStatus !== null && !docStatus.installed

  const restartHint = (): string => t(docStatus?.externalDaemon ? 'docmod.restartCli' : 'docmod.restartTray')

  const stateMeta = (state: string): { label: string; tone: 'success' | 'neutral' | 'warning' | 'danger' } => {
    if (state === 'mounted') return { label: t('os.state.mounted'), tone: 'success' }
    if (state === 'disabled') return { label: t('os.state.disabled'), tone: 'neutral' }
    if (state === 'degraded') return { label: t('os.state.degraded'), tone: 'warning' }
    if (state === 'refused') return { label: t('os.state.refused'), tone: 'danger' }
    return { label: state, tone: 'neutral' }
  }

  function commit(next: Parameters<NavPrefsApi['setPrefs']>[0]): void {
    void Promise.resolve(setPrefs(next)).catch(() => {
      // Persistence and any error surface belong to the context owner.
    })
  }

  function statusText(def: CapabilityDef): string {
    const custom = statusFor?.(def.id)
    if (custom) return custom
    return def.builtin ? t('status.builtin') : t('status.open')
  }

  function pinOf(def: CapabilityDef): { label: string; pressed: boolean; disabled: boolean; next: Parameters<NavPrefsApi['setPrefs']>[0] | null } {
    if (def.fixed) return { label: t('pin.fixed'), pressed: false, disabled: true, next: null }
    if (prefs.pinned.includes(def.id)) {
      return {
        label: t('pin.pinned'),
        pressed: true,
        disabled: false,
        next: prev => ({ ...prev, pinned: prev.pinned.filter((id) => id !== def.id) }),
      }
    }
    if (slotsFull) return { label: t('pin.full'), pressed: false, disabled: true, next: null }
    return {
      label: t('pin.pin'),
      pressed: false,
      disabled: false,
      next: prev => prev.pinned.includes(def.id) || prev.pinned.length >= prev.slotCount
        ? prev : { ...prev, pinned: [...prev.pinned, def.id] },
    }
  }

  const groups = CAPABILITY_GROUPS
    .map((group) => ({ group, items: defs.filter((def) => def.group === group) }))
    .filter((group) => group.items.length > 0)

  return (
    <main className="content tl-page">
      <PageHeader title={t('page.title')} subtitle={t('page.subtitle')} />

      <div className="tl-card">
        <div className="tl-row">
          <label className="tl-row-main tl-row-title" htmlFor={`${baseId}-overview`}>{t('overview.show')}</label>
          <input
            id={`${baseId}-overview`}
            type="checkbox"
            className="tl-switch"
            checked={prefs.showOverview}
            onChange={(event) => {
              const showOverview = event.target.checked
              commit(prev => ({ ...prev, showOverview }))
            }}
          />
        </div>
      </div>

      {slotsFull && (
        <ToolNotice icon="pin" className="cap-banner">
          {t('banner.before')}
          <a
            href="#settings"
            onClick={(event) => {
              event.preventDefault()
              onOpenSettings?.()
            }}
          >
            {t('banner.settings')}
          </a>
          {t('banner.after')}
        </ToolNotice>
      )}

      {osError && (
        <ToolNotice tone="danger" action={<Button type="button" size="sm" variant="ghost" onClick={() => void loadOs()}>{t('refresh')}</Button>}>
          {osError}
        </ToolNotice>
      )}
      {docError && <ToolNotice tone="danger" role="alert" className="tl-pre-line">{docError}</ToolNotice>}
      {osRegistryError && <ToolNotice tone="warning">{osRegistryError}</ToolNotice>}

      {groups.map(({ group, items }) => {
        const copy = GROUP_COPY[group]
        const headingId = `${baseId}-${group}`
        return (
          <ToolGroup key={group} role="region" title={t(copy.title)} titleId={headingId} description={t(copy.blurb)}>
            <ul className="tl-card tl-list">
              {items.map((def) => {
                const name = c(def.nameKey)
                const pin = pinOf(def)
                const grants = grantsFor?.(def.id)
                const grantText = grants === undefined ? undefined
                  : t('grants.line', {
                    grants: grants.length === 0
                      ? t('grants.none')
                      : grants.map((id) => kernelCapabilityPhrase(consentText, id)).join(t('grants.sep')),
                  })
                const consent = consentFor?.(def.id)
                const canStop = consent === 'granted' || consent === 'missing'
                const mod = osModules.find((item) => item.name === def.id)
                const meta = mod ? stateMeta(mod.state) : null
                const shownStatus = statusText(def)
                const version = mod?.version.replace(/^v/, '')
                const showVersion = Boolean(version) && !shownStatus.includes(version ?? '')
                const documentsHere = def.id === DOCUMENTS
                const documentsGone = documentsHere && docStatus !== null && !docStatus.installed && mod !== undefined
                const documentsAbsent = documentsHere && osLoaded && docStatus !== null && mod === undefined
                  && (docStatus.installed || docStatus.bundled)
                return (
                  <li key={def.id} className={`tl-row${mod && !mod.enabled ? ' tl-row--muted' : ''}`} aria-label={name}>
                    <span className="tl-row-icon"><Icon name={NAV_ICON[def.id] ?? 'box'} /></span>
                    <div className="tl-row-main">
                      <div className="tl-row-title">
                        <button type="button" className="tl-title-button" onClick={() => open(def.id, 'capabilities')}>
                          {name}
                        </button>
                        {meta && <Badge tone={meta.tone}>{meta.label}</Badge>}
                        {mod?.restart_required && <span title={t('os.restartTitle')} className="ui-badge ui-badge--warning">{t('os.restartRequired')}</span>}
                      </div>
                      <p className="tl-row-desc">{c(def.descKey)}</p>
                      {showVersion && <p className="tl-row-desc">v{version}</p>}
                      {mod?.detail && <p className="tl-row-desc">{mod.detail}</p>}
                      {documentsGone && <p className="tl-row-desc">{restartHint()}</p>}
                      {documentsAbsent && (
                        <p className="tl-row-desc">{docStatus?.installed ? t('docmod.installedPending') : t('docmod.notInstalled')}</p>
                      )}
                      {documentsAbsent && docStatus?.installed && <p className="tl-row-desc">{restartHint()}</p>}
                      {mod && mod.missing_models.length > 0 && (
                        <p className="tl-row-desc tl-bad">{t('os.missingModels', { models: mod.missing_models.join(', ') })}</p>
                      )}
                      {grantText !== undefined && <p className="tl-row-desc">{grantText}</p>}
                    </div>
                    <div className="tl-row-side">
                      <IsolationTag isolation={isolationFor?.(def.id)} />
                      {/* 默认状态「打开」和旁边的「打开」按钮同字，不重复显示 */}
                      {shownStatus !== t('status.open') && <span className="tag cap-status">{shownStatus}</span>}
                      {documentsHere && docStatus !== null && mod && (
                        docStatus.installed ? (
                          <Button type="button" size="sm" variant="danger" onClick={() => void documentsAction('uninstall')} disabled={docBusy}>
                            {docBusy ? '…' : t('docmod.uninstallButton')}
                          </Button>
                        ) : (
                          <span title={restartHint()} className="ui-badge ui-badge--warning">{t('docmod.removedPending')}</span>
                        )
                      )}
                      {documentsAbsent && (
                        docStatus?.installed ? (
                          <span title={restartHint()} className="ui-badge ui-badge--warning">{t('os.restartRequired')}</span>
                        ) : (
                          <Button type="button" size="sm" onClick={() => void documentsAction('install')} disabled={docBusy}>
                            {docBusy ? '…' : t('docmod.installButton')}
                          </Button>
                        )
                      )}
                      {mod && !removedPending(mod) && (
                        <Button type="button" size="sm" variant="secondary"
                          onClick={() => void toggleOs(mod)} disabled={osToggling === mod.name}>
                          {osToggling === mod.name ? '…' : mod.enabled ? t('os.disable') : t('os.enable')}
                        </Button>
                      )}
                      <Button type="button" size="sm" onClick={() => open(def.id, 'capabilities')}>
                        {t('action.open')}
                      </Button>
                      {canStop && (
                        <Button type="button" size="sm" variant="ghost" onClick={() => onRevoke?.(def.id)}>
                          {consentText('stop')}
                        </Button>
                      )}
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="tl-pin"
                        aria-pressed={pin.pressed}
                        aria-label={`${pin.label} ${name}`}
                        disabled={pin.disabled}
                        onClick={() => {
                          if (pin.disabled || !pin.next) return
                          commit(pin.next)
                        }}
                      >
                        <Icon name="pin" filled={pin.pressed} />
                        {pin.label}
                      </Button>
                    </div>
                  </li>
                )
              })}
            </ul>
            {asking && items.some((def) => def.id === asking) && (
              <KernelConsentCard name={asking} onDecided={() => setAsking(null)} />
            )}
          </ToolGroup>
        )
      })}
      <SkillBar />
    </main>
  )
}
