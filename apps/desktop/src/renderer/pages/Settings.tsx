import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { LOCALES, isLocale, setLocale, useLocale, useT } from '../i18n'
import { InColumn } from '../components/Columns'
import { Icon, type IconName } from '../components/Icon'
import { PageHeader } from '../ui'
import { settingsMessages } from './Settings.i18n'
import { SettingRow, SettingsCard, SettingsGroup } from './settings/parts'
import { ActivityTab } from './settings/ActivityTab'
import { CliToolSettings } from './settings/CliToolSettings'
import { ResidentServiceSettings } from './settings/ResidentServiceSettings'
import { KnowledgeSettings } from './settings/KnowledgeSettings'
import { ModelServiceSettings } from './settings/ModelServiceSettings'
import { SidebarPrefs } from './settings/SidebarPrefs'
import { AboutTab } from './settings/AboutTab'

// Tab ownership of the blocks that used to be one scrolling page:
// General — language. Models — AI model service. Command line tool — the
// CLI installer. Connections holds the Knowledge (WeKnora) settings.
// Voice lives on the Voice capability, not here. A stored tab of "voice" or
// "advanced" fails isSettingsTab and readStoredTab opens General.

export const SETTINGS_TABS = ['general', 'models', 'activity', 'cli', 'connections', 'about'] as const
export type SettingsTab = (typeof SETTINGS_TABS)[number]
export const SETTINGS_TAB_STORAGE_KEY = 'agent24:settings-tab'

const TAB_LABEL: Record<SettingsTab, 'tabs.general' | 'tabs.models' | 'tabs.activity' | 'tabs.cli' | 'tabs.connections' | 'tabs.about'> = {
  general: 'tabs.general',
  models: 'tabs.models',
  activity: 'tabs.activity',
  cli: 'tabs.cli',
  connections: 'tabs.connections',
  about: 'tabs.about',
}

const TAB_ICON: Record<SettingsTab, IconName> = {
  general: 'sliders', models: 'spark', activity: 'pulse', cli: 'term', connections: 'plug', about: 'info',
}

function isSettingsTab(v: string | null | undefined): v is SettingsTab {
  return SETTINGS_TABS.some(tab => tab === v)
}

function readStoredTab(): SettingsTab {
  try {
    const v = localStorage.getItem(SETTINGS_TAB_STORAGE_KEY)
    if (isSettingsTab(v)) return v
  } catch { /* storage unavailable — open General */ }
  return 'general'
}

function rememberTab(tab: SettingsTab) {
  try { localStorage.setItem(SETTINGS_TAB_STORAGE_KEY, tab) } catch { /* the choice still applies this visit */ }
}

export default function SettingsPage({ initialTab }: { initialTab?: string } = {}) {
  const t = useT(settingsMessages)
  const [tab, setTab] = useState(() => isSettingsTab(initialTab) ? initialTab : readStoredTab())
  useEffect(() => {
    if (isSettingsTab(initialTab)) {
      setTab(initialTab)
      rememberTab(initialTab)
    }
  }, [initialTab])
  const tabRefs = useRef<Partial<Record<SettingsTab, HTMLButtonElement | null>>>({})
  // Keep the models block mounted after the first visit so a selection survives tab switches.
  const keepModels = useRef(tab === 'models')
  if (tab === 'models') keepModels.current = true

  function activate(next: SettingsTab, focus: boolean) {
    setTab(next)
    rememberTab(next)
    if (focus) tabRefs.current[next]?.focus()
  }

  function onTabKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    const i = SETTINGS_TABS.indexOf(tab)
    let nextIndex = -1
    if (e.key === 'ArrowRight' || e.key === 'ArrowDown') nextIndex = (i + 1) % SETTINGS_TABS.length
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') nextIndex = (i - 1 + SETTINGS_TABS.length) % SETTINGS_TABS.length
    else return
    e.preventDefault()
    activate(SETTINGS_TABS[nextIndex], true)
  }

  return (
    <div className="content settings-page">
      <PageHeader title={t(TAB_LABEL[tab])} />

      <InColumn side="left">
      <div className="settings-tabs" role="tablist" aria-label={t('tabs.label')} onKeyDown={onTabKeyDown}>
        {SETTINGS_TABS.map((id) => (
          <button
            key={id}
            ref={(el) => { tabRefs.current[id] = el }}
            type="button"
            role="tab"
            id={`settings-tab-${id}`}
            aria-selected={tab === id}
            aria-controls="settings-panel"
            tabIndex={tab === id ? 0 : -1}
            onClick={() => activate(id, false)}
          >
            <Icon name={TAB_ICON[id]} />{t(TAB_LABEL[id])}
          </button>
        ))}
      </div>
      </InColumn>

      <div role="tabpanel" id="settings-panel" aria-labelledby={`settings-tab-${tab}`}>
        {tab === 'general' && <GeneralTab />}
        {keepModels.current && (
          <div hidden={tab !== 'models'}>
            <ModelServiceSettings />
          </div>
        )}
        {tab === 'activity' && <ActivityTab />}
        {tab === 'cli' && <CliToolSettings />}
        {tab === 'connections' && <ConnectionsTab />}
        {tab === 'about' && <AboutTab />}
      </div>
    </div>
  )
}

function GeneralTab() {
  const t = useT(settingsMessages)
  const locale = useLocale()
  return (
    <>
      <SettingsGroup title={t('appearance.title')}>
        <SettingsCard>
          <SettingRow title={t('appearance.language')} htmlFor="settings-language" hint={t('appearance.languageHint')}
            control={(
              <select id="settings-language" value={locale}
                onChange={(e) => { if (isLocale(e.target.value)) setLocale(e.target.value) }}>
                {LOCALES.map((l) => <option key={l.id} value={l.id}>{l.label}</option>)}
              </select>
            )} />
        </SettingsCard>
      </SettingsGroup>
      <ResidentServiceSettings />
      <SidebarPrefs />
    </>
  )
}

function ConnectionsTab() {
  return <KnowledgeSettings />
}
