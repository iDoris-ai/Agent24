import { useContext, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { CapabilitiesContext, NavPrefsContext } from '../capabilities/types'
import { capabilitiesMessages } from '../capabilities/capabilities.i18n'
import { NAV_ICON } from '../capabilities/icons'
import { useT } from '../i18n'
import { searchFold, searchWords, type ChatHistoryHit } from '../../shared/chat-search'
import { getHistoryState, openConversation, revealConversation, showAssistantPanel, subscribeHistory } from '../pages/chat/history'
import { modalOpen } from '../ui/modal'
import { Icon } from './Icon'
import { sidebarSearchMessages } from './SidebarSearch.i18n'
import './SidebarSearch.css'

/** 停顿这么久再搜正文，打字时不每个字都搜。 */
export const CONTENT_DELAY_MS = 150
const MAX_CONVERSATIONS = 100

/** 搜索词在文字里加粗标色，一眼看到命中在哪。 */
function Marked({ text, query }: { text: string; query: string }) {
  const words = query.trim().split(/\s+/).filter(Boolean)
  if (words.length === 0) return <>{text}</>
  const pattern = new RegExp(`(${words.map(w => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'gi')
  // 带捕获组的 split：奇数位是命中的词
  return <>{text.split(pattern).map((part, i) => i % 2 === 1 ? <mark key={i}>{part}</mark> : part)}</>
}

/** 左栏顶部的搜索：平时是一颗胶囊，点它或按 ⌘K 变成搜索框，结果占满左栏。
 *  搜会话的标题、所在分组和正文（含已归档），也能跳到能力和设置。 */
export function SidebarSearch({ active, setActive, openSidebar, showChat, shortcut }: {
  active: boolean
  setActive: (active: boolean) => void
  /** 左栏收起时按 ⌘K：先展开。 */
  openSidebar: () => void
  showChat: () => void
  shortcut: string
}): JSX.Element {
  const { defs, open } = useContext(CapabilitiesContext)
  const { prefs } = useContext(NavPrefsContext)
  const { items, groups, activeId, busy } = useSyncExternalStore(subscribeHistory, getHistoryState)
  const t = useT(sidebarSearchMessages)
  const name = useT(capabilitiesMessages)
  const [query, setQuery] = useState('')
  const [index, setIndex] = useState(0)
  // 正文命中属于哪个搜索词：和输入框不一致就是还在搜
  const [content, setContent] = useState<{ query: string; hits: ReadonlyMap<string, ChatHistoryHit> }>({ query: '', hits: new Map() })
  const input = useRef<HTMLInputElement>(null)
  const pill = useRef<HTMLButtonElement>(null)
  const id = useId()
  const trimmed = query.trim()

  const start = () => { setQuery(''); setIndex(0); openSidebar(); setActive(true) }
  const stop = (refocus: boolean) => {
    setActive(false)
    setQuery('')
    if (refocus) requestAnimationFrame(() => pill.current?.focus())
  }
  useEffect(() => { if (active) input.current?.focus() }, [active])

  const onShortcut = useRef<() => void>(() => {})
  onShortcut.current = () => {
    if (!active) start()
    else if (document.activeElement !== input.current) { openSidebar(); input.current?.focus() }
    else stop(false)
  }
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== 'k' || !(event.metaKey || event.ctrlKey) || event.altKey || event.isComposing || modalOpen()) return
      event.preventDefault()
      if (!event.repeat) onShortcut.current()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [])

  useEffect(() => {
    if (!active || trimmed === '') return
    let live = true
    const timer = setTimeout(() => {
      const search = window.agent24?.chatHistory?.search
      void Promise.resolve(search?.(trimmed) ?? []).catch(() => []).then((found: ChatHistoryHit[]) => {
        if (live) setContent({ query: trimmed, hits: new Map(found.map(hit => [hit.id, hit])) })
      })
    }, CONTENT_DELAY_MS)
    return () => { live = false; clearTimeout(timer) }
  }, [active, trimmed])
  const looking = trimmed !== '' && content.query !== trimmed

  const groupNames = useMemo(() => new Map(groups.groups.map(g => [g.id, g.name])), [groups])
  const conversations = useMemo(() => {
    const words = searchWords(trimmed)
    if (!active || words.length === 0) return []
    const hits = content.query === trimmed ? content.hits : new Map<string, ChatHistoryHit>()
    return items.flatMap(item => {
      const group = item.group_id === null ? undefined : groupNames.get(item.group_id)
      const hay = searchFold(`${item.title} ${group ?? ''}`)
      const hit = hits.get(item.id)
      return hit || words.every(w => hay.includes(w)) ? [{ item, group, hit }] : []
    }).slice(0, MAX_CONVERSATIONS)
  }, [active, trimmed, content, items, groupNames])

  const needle = searchFold(trimmed)
  const places = [
    ...defs.map(def => ({ id: def.id, icon: NAV_ICON[def.id] ?? 'box' as const, label: name(def.nameKey), detail: t(prefs.pinned.includes(def.id) ? 'pinned' : 'unpinned') })),
    { id: 'capabilities', icon: 'grid' as const, label: t('capabilities'), detail: t('action') },
    { id: 'settings/general', icon: 'sliders' as const, label: t('general'), detail: t('action') },
    { id: 'settings/activity', icon: 'sliders' as const, label: t('activity'), detail: t('action') },
  ].map(place => {
    const terms = [place.label, place.id].map(searchFold)
    return { ...place, rank: terms.some(term => term.startsWith(needle)) ? 0 : 1, match: terms.some(term => term.includes(needle)) }
  }).filter(place => place.match).sort((a, b) => a.rank - b.rank)

  const rows: { key: string; disabled?: boolean; current?: boolean; run: () => void; body: ReactNode }[] = [
    ...conversations.map(({ item, group, hit }) => ({
      key: item.id, disabled: busy && item.id !== activeId, current: item.id === activeId,
      run: () => { openConversation(item.id); showChat(); stop(false); revealConversation(item.id) },
      body: <>
        <span className="sidebar-search-title"><Marked text={item.title || t('untitled')} query={trimmed} /></span>
        {hit && <span className="sidebar-search-snippet">{hit.role === 'user' ? t('you') : ''}<Marked text={hit.snippet} query={trimmed} /></span>}
        <span className="sidebar-search-detail">{[
          group ?? t('conversations'), item.archived_at !== null ? t('archived') : '', hit && hit.hits > 1 ? t('hits', { n: String(hit.hits) }) : '',
        ].filter(Boolean).join(' · ')}</span>
      </>,
    })),
    ...places.map(place => ({
      key: `go:${place.id}`,
      run: () => { if (place.id === 'assistant') showAssistantPanel(); open(place.id, 'switcher'); stop(false) },
      body: <><Icon name={place.icon} /><span className="sidebar-search-title">{place.label}</span>{' '}<span className="sidebar-search-detail">{place.detail}</span></>,
    })),
  ]
  const at = Math.min(index, rows.length - 1)
  const activeOption = active && at >= 0 ? `${id}-${at}` : undefined
  useEffect(() => {
    if (activeOption) document.getElementById(activeOption)?.scrollIntoView?.({ block: 'nearest' })
  }, [activeOption, trimmed])

  if (!active) {
    return <button type="button" className="sidebar-search" ref={pill} onClick={start}>
      <Icon name="search" size={14} /><span>{t('open')}</span><kbd>{shortcut}</kbd>
    </button>
  }
  const option = (i: number) => {
    const row = rows[i]
    return <div key={row.key} role="option" id={`${id}-${i}`} aria-selected={i === at} aria-disabled={row.disabled || undefined}
      aria-current={row.current ? 'true' : undefined}
      className={`sidebar-search-option${i < conversations.length ? ' sidebar-search-card' : ''}`}
      onMouseDown={e => e.preventDefault()} onClick={() => { if (!row.disabled) row.run() }}>{row.body}</div>
  }
  return <>
    <div className="sidebar-search sidebar-search--on">
      <Icon name="search" size={14} />
      <input ref={input} role="combobox" aria-label={t('search')} placeholder={t('search')} aria-expanded="true" aria-autocomplete="list"
        aria-controls={`${id}-list`} aria-activedescendant={activeOption} value={query}
        onChange={e => { setQuery(e.target.value); setIndex(0) }}
        onKeyDown={e => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return
          if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); stop(true) }
          else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault()
            if (rows.length) setIndex((at + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length)
          } else if (e.key === 'Enter') {
            e.preventDefault()
            if (at >= 0 && !rows[at].disabled) rows[at].run()
          }
        }} />
      <button type="button" aria-label={t('close')} title={t('close')} onClick={() => stop(true)}><Icon name="close" size={12} /></button>
    </div>
    <p className="sidebar-search-status" role="status">
      {trimmed === '' ? t('hint') : conversations.length > 0 ? '' : looking ? t('looking') : rows.length === 0 ? t('empty') : ''}
    </p>
    <div className="sidebar-search-results" role="listbox" id={`${id}-list`} aria-label={t('results')}>
      {conversations.length > 0 && <div role="group" aria-label={t('conversations')}>{conversations.map((_, i) => option(i))}</div>}
      {places.length > 0 && <div role="group" aria-label={t('go')}>
        <div className="nav-section" aria-hidden="true">{t('go')}</div>
        {places.map((_, i) => option(conversations.length + i))}
      </div>}
    </div>
  </>
}
