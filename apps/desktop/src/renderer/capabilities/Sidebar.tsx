import { useContext, useEffect, useState, useSyncExternalStore } from 'react'
import { Icon } from '../components/Icon'
import { NAV_ICON } from './icons'
import { useT } from '../i18n'
import { appMessages } from '../App.i18n'
import { capabilitiesMessages } from './capabilities.i18n'
import { CapabilitiesContext, NavPrefsContext, SLOT_MAX } from './types'
import { useDraftCount } from '../pages/chat/DraftInbox'
import { ChatHistoryList } from '../pages/chat/ChatHistoryList'
import { HistoryMenu, type MenuEntry } from '../pages/chat/HistoryMenu'
import { getHistoryState, openConversation, refreshHistory, showAssistantPanel, subscribeHistory } from '../pages/chat/history'
import { useMineCount } from '../pages/chat/proactive'

export function Sidebar({ activeId, navigate, showConversations = true }: { activeId: string; navigate: (page: string) => void; showConversations?: boolean }) {
  const { defs, open } = useContext(CapabilitiesContext)
  const { prefs, pinnedCount = prefs.pinned.length, setPrefs } = useContext(NavPrefsContext)
  const t = useT(appMessages)
  const c = useT(capabilitiesMessages)
  const pinned = prefs.pinned.flatMap(id => {
    const def = defs.find(d => d.id === id && !d.fixed)
    return def ? [def] : []
  })
  const save = (next: Parameters<typeof setPrefs>[0]) => { void Promise.resolve(setPrefs(next)).catch(() => { /* Nothing was saved, so the list stays as it is. */ }) }
  const [pinMenu, setPinMenu] = useState<{ x: number; y: number } | null>(null)
  // Pinning here past the limit set in Settings raises it, up to the most the sidebar holds.
  const full = pinnedCount >= SLOT_MAX
  const pinEntries: MenuEntry[] = [
    ...(full ? [{ kind: 'heading', key: 'max', label: c('pinMax', { n: SLOT_MAX }) } as const] : []),
    ...defs.filter(def => !def.fixed && !prefs.pinned.includes(def.id)).map((def): MenuEntry => ({
      kind: 'item', key: def.id, label: c(def.nameKey), disabled: full,
      onSelect: () => save(prev => prev.pinned.includes(def.id) || prev.pinned.length >= SLOT_MAX ? prev
        : { ...prev, pinned: [...prev.pinned, def.id], slotCount: Math.max(prev.slotCount, prev.pinned.length + 1) }),
    })),
    { kind: 'item', key: 'manage', label: c('pinManage'), focuses: true, onSelect: () => navigate('capabilities') },
  ]
  const item = (id: string, label: string, onClick: () => void, badge = 0) => <button
    key={id} className={`nav-item${activeId === id ? ' active' : ''}`}
    aria-label={badge > 0 ? `${label} ${badge}` : undefined}
    aria-current={activeId === id ? 'page' : undefined} onClick={onClick}
  ><Icon name={NAV_ICON[id] ?? 'box'} /><span className="nav-label">{label}</span>{badge > 0 && <span className="nav-badge">{badge}</span>}</button>
  return <nav className="sidebar-nav" aria-label={c('navigation')}>
    {prefs.showOverview && item('home', t('nav.home'), () => navigate('home'))}
    {/* M4 A6: approvals are decided in the assistant now (its task cards).
        The conversation list asks the daemon for run status, so it waits. */}
    {showConversations
      ? <SidebarConversations item={item} label={c('assistant.name')} />
      : <>{item('assistant', c('assistant.name'), () => open('assistant', 'sidebar'))}
          {window.agent24?.chatHistory && <OfflineConversations show={() => open('assistant', 'sidebar')} />}
        </>}
    {/* David 11-08: the group says what it is, not how full it is. 11-30: pinned and unpinned right here. */}
    <div className="nav-section">
      <span>{c('pinned')}</span>
      <button type="button" className="nav-section-action" aria-label={c('pinMore')} title={c('pinMore')} aria-haspopup="menu" aria-expanded={pinMenu !== null}
        onClick={e => { const box = e.currentTarget.getBoundingClientRect(); setPinMenu({ x: box.left, y: box.bottom + 4 }) }}><Icon name="plus" size={14} /></button>
    </div>
    {pinned.map(def => {
      const unpin = c('unpin', { name: c(def.nameKey) })
      return <div key={def.id} className="nav-row">
        {item(def.id, c(def.nameKey), () => open(def.id, 'sidebar'))}
        <button type="button" className="nav-row-action" aria-label={unpin} title={unpin}
          onClick={() => save(prev => ({ ...prev, pinned: prev.pinned.filter(id => id !== def.id) }))}><Icon name="pin" size={14} filled /></button>
      </div>
    })}
    {pinMenu && <HistoryMenu label={c('pinMore')} entries={pinEntries} at={pinMenu} onClose={refocus => {
      setPinMenu(null)
      if (refocus) document.querySelector<HTMLElement>('.nav-section-action')?.focus()
    }} />}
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
  const needsYou = useMineCount() + useDraftCount()
  return <>
    {item('assistant', label, () => { showAssistantPanel(); open('assistant', 'sidebar') }, needsYou)}
    <ChatHistoryList showChat={() => open('assistant', 'sidebar')} />
  </>
}


function OfflineConversations({ show }: { show: () => void }) {
  const { items, kernel } = useSyncExternalStore(subscribeHistory, getHistoryState)
  useEffect(() => { void refreshHistory() }, [])
  if (kernel !== false || !items.length) return null
  return <ul className="chat-history-list">
    {items.map(row => <li className="chat-history-item" key={row.id}>
      <button type="button" className="chat-history-open" onClick={() => { openConversation(row.id); show() }}>
        <span className="chat-history-name">{row.title || row.first_prompt}</span>
      </button>
    </li>)}
  </ul>
}
