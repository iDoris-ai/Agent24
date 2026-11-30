import { useContext } from 'react'
import { Icon } from '../components/Icon'
import { NAV_ICON } from './icons'
import { useT } from '../i18n'
import { appMessages } from '../App.i18n'
import { capabilitiesMessages } from './capabilities.i18n'
import { CapabilitiesContext, NavPrefsContext } from './types'
import { ChatHistoryList } from '../pages/chat/ChatHistoryList'
import { useMineCount } from '../pages/chat/proactive'

export function Sidebar({ activeId, navigate, showConversations = true }: { activeId: string; navigate: (page: string) => void; showConversations?: boolean }) {
  const { defs, open } = useContext(CapabilitiesContext)
  const { prefs, pinnedCount = prefs.pinned.length } = useContext(NavPrefsContext)
  const t = useT(appMessages)
  const c = useT(capabilitiesMessages)
  const pinned = prefs.pinned.flatMap(id => {
    const def = defs.find(d => d.id === id && !d.fixed)
    return def ? [def] : []
  })
  const item = (id: string, label: string, onClick: () => void, badge = 0) => <button
    key={id} className={`nav-item${activeId === id ? ' active' : ''}`}
    aria-current={activeId === id ? 'page' : undefined} onClick={onClick}
  ><Icon name={NAV_ICON[id] ?? 'box'} /><span className="nav-label">{label}</span>{badge > 0 && <span className="nav-badge">{badge}</span>}</button>
  return <nav className="sidebar-nav" aria-label={c('navigation')}>
    {prefs.showOverview && item('home', t('nav.home'), () => navigate('home'))}
    {/* M4 A6: approvals are decided in the assistant now (its task cards).
        The conversation list asks the daemon for run status, so it waits. */}
    {showConversations
      ? <SidebarConversations item={item} label={c('assistant.name')} />
      : item('assistant', c('assistant.name'), () => open('assistant', 'sidebar'))}
    {/* David 11-08: the group says what it is, not how full it is; the
        limit shows only where it stops a pin (Capabilities, Settings). */}
    <div className="nav-section">{c('pinned')}</div>
    {pinned.map(def => item(def.id, c(def.nameKey), () => open(def.id, 'sidebar')))}
    {pinnedCount < prefs.slotCount && (
      <button className="nav-pin-more" onClick={() => navigate('capabilities')}>{c('pinMore')}</button>
    )}
    <div className="nav-bottom">
      {item('capabilities', t('nav.capabilities'), () => navigate('capabilities'))}
      {item('settings', t('nav.settings'), () => navigate('settings'))}
    </div>
  </nav>
}

function SidebarConversations({ item, label }: {
  label: string
  item: (id: string, label: string, onClick: () => void, badge?: number) => JSX.Element
}): JSX.Element {
  const { open } = useContext(CapabilitiesContext)
  // M6 C2 (T-1): the conversations under the list's "Needs you".
  const needsYou = useMineCount()
  return <>
    {item('assistant', label, () => open('assistant', 'sidebar'), needsYou)}
    <ChatHistoryList showChat={() => open('assistant', 'sidebar')} />
  </>
}
