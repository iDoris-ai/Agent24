import { useState, useEffect, useRef } from 'react'
import {
  documentsModuleStatus,
  installBundledDocumentsModule,
  listOsModules,
  setOsModuleEnabled,
  uninstallDocumentsModule,
  type DomainOsView,
} from './agent/api'
import type { DocumentsModuleStatus } from '../../shared/ipc-types'
import { useT } from '../i18n'
import { modulesManagerMessages } from './ModulesManager.i18n'
import { KernelConsentCard } from '../kernel-consent/KernelConsentCard'
import { Badge, Button, PageHeader } from '../ui'
import { Icon } from '../components/Icon'
import { ToolGroup, ToolLoading, ToolNotice } from './toolParts'
import { ArkCard } from './ark/ArkCard'

// REV-01 (ADR-037 decision 1): the node-daemon-era npm module list / install /
// marketplace sections are gone; this page now manages only the kernel-mounted
// domain-OS modules (`GET`/`PATCH /api/v1/os`, e.g. Sin90).
//
// T1-2: the documents module the mac app carries can also be uninstalled and
// installed again here. That changes what is on disk; the daemon lists what
// it mounted when it started, so until it restarts the two can differ, and
// the row says so.
const DOCUMENTS = 'documents'
export default function ModulesManagerPage() {
  const t = useT(modulesManagerMessages)
  const [osModules, setOsModules] = useState<DomainOsView[]>([])
  const [osLoading, setOsLoading] = useState(true)
  const [osError, setOsError] = useState<string | null>(null)
  const [osRegistryError, setOsRegistryError] = useState<string | null>(null)
  const [osToggling, setOsToggling] = useState<string | null>(null)
  const [docStatus, setDocStatus] = useState<DocumentsModuleStatus | null>(null)
  const [docBusy, setDocBusy] = useState(false)
  // An uninstall/install failure: shown on its own, so it does not hide the
  // list (or the Install row) the way a failed list read does.
  const [docError, setDocError] = useState<string | null>(null)
  // Enabling a module that still has no consent asks on this page. Turning it
  // off does not. The card itself checks the daemon and stays quiet when the
  // module is exempt.
  const [asking, setAsking] = useState<string | null>(null)

  const loadOsSeq = useRef(0)

  useEffect(() => {
    void loadOs()
  }, [])

  async function loadOs() {
    const seq = ++loadOsSeq.current
    setOsLoading(true)
    setOsError(null)
    // Read before the list: a stale `installed` would offer the wrong button.
    const status = await documentsModuleStatus().catch(() => null)
    if (seq === loadOsSeq.current) setDocStatus(status)
    try {
      const list = await listOsModules()
      if (seq === loadOsSeq.current) {
        setOsModules(list.modules)
        setOsRegistryError(list.registry_error ?? null)
      }
    } catch {
      if (seq === loadOsSeq.current) {
        setOsModules([])
        setOsError(t('error.loadOs'))
      }
    } finally {
      if (seq === loadOsSeq.current) setOsLoading(false)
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

  /** Uninstalled, but the daemon still serves what it mounted at start. Its
   * on/off switch is gone too: turning it off now would write an os.json
   * entry for a module that no longer exists, which degrades every module at
   * the next start. */
  const removedPending = (mod: DomainOsView): boolean =>
    mod.name === DOCUMENTS && docStatus !== null && !docStatus.installed

  const restartHint = (): string => t(docStatus?.externalDaemon ? 'docmod.restartCli' : 'docmod.restartTray')

  /** The documents row's own controls: Uninstall while installed; once
   *  removed, what the daemon still lists goes away when it restarts. */
  function documentsControls(mod: DomainOsView) {
    if (mod.name !== DOCUMENTS || docStatus === null) return null
    if (!docStatus.installed) return <span title={restartHint()} className="ui-badge ui-badge--warning">{t('docmod.removedPending')}</span>
    return (
      <Button type="button" size="sm" variant="danger" onClick={() => void documentsAction('uninstall')} disabled={docBusy}>
        {docBusy ? '…' : t('docmod.uninstallButton')}
      </Button>
    )
  }

  /** Documents when the daemon does not list it: installable, or installed
   *  and waiting for the daemon to restart. */
  function renderDocumentsAbsent() {
    if (docStatus === null || osModules.some((m) => m.name === DOCUMENTS)) return null
    if (!docStatus.installed && !docStatus.bundled) return null
    return (
      <div key={DOCUMENTS} className="tl-card tl-card--dashed">
        <div className="tl-row">
          <span className="tl-row-icon"><Icon name="box" /></span>
          <div className="tl-row-main">
            <div className="tl-row-title">{DOCUMENTS}</div>
            <div className="tl-row-desc">
              {docStatus.installed ? t('docmod.installedPending') : t('docmod.notInstalled')}
            </div>
            {docStatus.installed && <div className="tl-row-desc">{restartHint()}</div>}
          </div>
          <div className="tl-row-side">
            {docStatus.installed ? (
              <span title={restartHint()} className="ui-badge ui-badge--warning">{t('os.restartRequired')}</span>
            ) : (
              <Button type="button" size="sm" onClick={() => void documentsAction('install')} disabled={docBusy}>
                {docBusy ? '…' : t('docmod.installButton')}
              </Button>
            )}
          </div>
        </div>
      </div>
    )
  }

  const OS_STATE_META: Record<string, { label: string; tone: 'success' | 'neutral' | 'warning' | 'danger' }> = {
    mounted: { label: t('os.state.mounted'), tone: 'success' },
    disabled: { label: t('os.state.disabled'), tone: 'neutral' },
    degraded: { label: t('os.state.degraded'), tone: 'warning' },
    refused: { label: t('os.state.refused'), tone: 'danger' },
  }

  function renderOsModule(mod: DomainOsView) {
    const meta = OS_STATE_META[mod.state] ?? { label: mod.state, tone: 'neutral' as const }
    return (
      <li key={mod.name} className={`tl-row tl-row--top${mod.enabled ? '' : ' tl-row--muted'}`}>
        <span className="tl-row-icon"><Icon name="box" /></span>
        <div className="tl-row-main">
          <div className="tl-row-title">
            <span>{mod.name}</span>
            <Badge tone={meta.tone}>{meta.label}</Badge>
            {mod.restart_required && <span title={t('os.restartTitle')} className="ui-badge ui-badge--warning">{t('os.restartRequired')}</span>}
          </div>
          <div className="tl-row-desc">{mod.namespace} · v{mod.version}</div>
          {mod.detail && <div className="tl-row-desc">{mod.detail}</div>}
          {mod.name === DOCUMENTS && docStatus !== null && !docStatus.installed && (
            <div className="tl-row-desc">{restartHint()}</div>
          )}
          {mod.granted.length > 0 && (
            <div className="tl-row-tags">
              {mod.granted.map((g) => <span key={g} title={t('os.grantedTitle')} className="tag">{g}</span>)}
            </div>
          )}
          {mod.missing_models.length > 0 && (
            <div className="tl-row-desc tl-bad">
              {t('os.missingModels', { models: mod.missing_models.join(', ') })}
            </div>
          )}
        </div>
        <div className="tl-row-side">
          {documentsControls(mod)}
          {!removedPending(mod) && (
            <Button type="button" size="sm" variant="secondary"
              onClick={() => void toggleOs(mod)} disabled={osToggling === mod.name}>
              {osToggling === mod.name ? '…' : mod.enabled ? t('os.disable') : t('os.enable')}
            </Button>
          )}
        </div>
      </li>
    )
  }

  const refresh = <Button type="button" size="sm" variant="ghost" onClick={() => void loadOs()}><Icon name="refresh" />{t('refresh')}</Button>
  const absent = !osLoading && !osError ? renderDocumentsAbsent() : null

  return (
    <div className="content tl-page">
      <PageHeader title={t('title')} subtitle={t('sub')} actions={refresh} />

      {/* ── FU-90: OS 模块（内核挂载的进程外 domain-OS 模块，如 Sin90）── */}
      <ToolGroup title={t('os.title')}>
        {osError && <ToolNotice tone="danger">{osError}</ToolNotice>}
        {docError && <ToolNotice tone="danger" role="alert" className="tl-pre-line">{docError}</ToolNotice>}
        {osRegistryError && <ToolNotice tone="warning">{osRegistryError}</ToolNotice>}
        {osLoading ? (
          <ToolLoading>{t('loading')}</ToolLoading>
        ) : (
          <>
            {osModules.length === 0 ? (
              <div className="tl-card"><p className="tl-empty">{t('os.empty')}</p></div>
            ) : (
              <ul className="tl-card tl-list">{osModules.map((m) => renderOsModule(m))}</ul>
            )}
            {absent}
            {asking && <KernelConsentCard name={asking} onDecided={() => setAsking(null)} />}
          </>
        )}
      </ToolGroup>

      {/* 方舟 Ark：可选的离线求生知识库，阅读器与资料运行时从 Kiwix 官方下载 */}
      <ToolGroup title={t('optional.title')}>
        <ArkCard />
      </ToolGroup>
    </div>
  )
}
