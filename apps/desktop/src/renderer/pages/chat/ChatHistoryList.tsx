import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type DragEvent } from 'react'
import { useT } from '../../i18n'
import { chatMessages } from '../Chat.i18n'
import {
  archiveConversation,
  clearConversations,
  createGroup,
  deleteConversation,
  TASKS_NOT_STOPPED,
  deleteGroup,
  getHistoryState,
  moveConversation,
  openConversation,
  refreshGroups,
  refreshHistory,
  renameConversation,
  renameGroup,
  restoreConversation,
  setCollapsed,
  subscribeHistory,
} from './history'
import { graphemes, oneLine, renameTitle } from './title'
import { DRAG_TYPE, dropChange, groupOf, targetKey, type DropTarget } from './drop'
import { HistoryMenu, type MenuEntry } from './HistoryMenu'
import { useEntryMenu } from './knowledge-entry'
import { HISTORY_FILTERS, filtersOf, type HistoryFilter } from './filters'
import { useRunStatuses } from './run-status'
import type { ChatHistorySummary } from '../../../shared/chat-history'
import { Icon } from '../../components/Icon'
import { ConfirmDialog, TellDialog, type ConfirmAsk } from './ConfirmDialog'
import './chat.css'

/** UI-04 T3: with more conversations than this, the list offers a search. */
export const SEARCH_FROM = 8

/** Local time as `MM-DD HH:mm`, short enough for the sidebar. */
export function shortTime(iso: string): string {
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return ''
  const two = (n: number) => String(n).padStart(2, '0')
  return `${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}`
}

/** Text for matching: full- and half-width forms alike, case ignored (the
 *  final sigma folded too, which lowercasing alone leaves apart). */
const fold = (text: string): string => text.normalize('NFKC').toLowerCase().replace(/ς/g, 'σ')
const haystackOf = (item: ChatHistorySummary): string => fold(`${item.title}\n${item.first_prompt}`)

const clipped = (text: string, chars: number): string => {
  const g = graphemes(text)
  return g.length > chars ? `${g.slice(0, chars).join('')}…` : text
}

/** A one-line box for a group's name: Enter or leaving it keeps what was
 *  typed, Escape drops it; an input method's composition keys are its own. */
function NameBox({ label, initial, onDone }: {
  label: string
  initial: string
  /** `keyboard`: ended with Enter or Escape, so focus is the list's to place. */
  onDone: (name: string | null, keyboard: boolean) => void
}) {
  const [value, setValue] = useState(initial)
  const done = useRef(false)
  const finish = (name: string | null, keyboard: boolean) => {
    if (done.current) return
    done.current = true
    onDone(name, keyboard)
  }
  return <input className="chat-history-rename" aria-label={label} value={value} autoFocus
    onFocus={e => e.currentTarget.select()} onChange={e => setValue(e.target.value)}
    onKeyDown={e => {
      if (e.nativeEvent.isComposing || e.keyCode === 229) return
      if (e.key === 'Enter') { e.preventDefault(); finish(value, true) }
      else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); finish(null, true) }
    }}
    onBlur={() => finish(value, false)} />
}

type Menu = { kind: 'row' | 'group'; id: string; at: { x: number; y: number } }
type Opener = { currentTarget: HTMLElement; clientX?: number; clientY?: number }

/** UI-03: the main chat's recent conversations, listed in the sidebar under
 *  the assistant. Clicking one shows the chat page with that conversation.
 *  UI-04: each can be renamed (a double click, F2 or its menu). UI-06: the
 *  user's groups, folded or not, above the ungrouped conversations; a
 *  conversation moves by dragging it onto a group's heading (or onto
 *  "Recent", out of any) or through its ⋯ menu, also opened by a right
 *  click; the whole list folds. Deleting asks first, as clearing does.
 *  Archived conversations (UI-06 G3) are listed apart, at the bottom under
 *  "Archived (N)", folded at first; a conversation is archived from its menu
 *  or by dragging it there, and restored from its menu. A search looks
 *  through them too. */
export function ChatHistoryList({ showChat }: { showChat: () => void }) {
  const t = useT(chatMessages)
  const entryItem = useEntryMenu()
  const { items, activeId, busy, groups: groupState, archiving } = useSyncExternalStore(subscribeHistory, getHistoryState)
  const groups = groupState.groups
  useEffect(() => { void refreshHistory(); void refreshGroups() }, [])
  const [query, setQuery] = useState('')
  const searchRef = useRef<HTMLInputElement>(null)
  // Where keyboard focus goes after a menu or a name box closes: the first
  // of these controls still in the list once it has re-rendered, ending
  // with the search box and the list's fold, which are always there.
  const sectionRef = useRef<HTMLElement>(null)
  const focusSoon = (...selectors: string[]) => requestAnimationFrame(() => {
    // Only focus that was lost (it was on the menu or box that closed): if
    // the user has put it somewhere since, it stays there.
    const active = document.activeElement
    if (active !== null && active !== document.body) return
    for (const selector of [...selectors, '.chat-history-search', '.chat-history-fold']) {
      const el = sectionRef.current?.querySelector<HTMLElement>(selector)
      if (el) { el.focus(); return }
    }
  })
  const rowMenuAt = (id: string) => `[data-row-menu="${id}"]`
  const groupMenuAt = (id: string) => `[data-group-menu="${id}"]`
  // Only conversations that are not archived can be dragged.
  const live = useMemo(() => items.filter(item => item.archived_at === null), [items])
  // What each row shows, worked out once per list, not on every keystroke
  // of a rename or a search. (`t` is new on every render; its text is not.)
  const untitled = t('newChat')
  const rows = useMemo(() => {
    // Titles shared by more than one conversation get their time beside them.
    const titleCount = new Map<string, number>()
    for (const item of items) {
      const name = item.title || untitled
      titleCount.set(name, (titleCount.get(name) ?? 0) + 1)
    }
    return items.map(item => {
      const name = item.title || untitled
      const when = shortTime(item.updated_at)
      const twin = (titleCount.get(name) ?? 0) > 1 && when !== ''
      return {
        item, name, when, twin,
        archived: item.archived_at !== null,
        group: groupOf(item, groups),
        // Buttons of conversations with the same title say which is which.
        title: twin ? `${name} ${when}` : name,
        tip: [name, item.first_prompt && item.first_prompt !== name ? clipped(item.first_prompt, 80) : '', when]
          .filter(Boolean).join(' · '),
        haystack: haystackOf(item),
      }
    })
  }, [items, groups, untitled])
  type Row = (typeof rows)[number]
  // Archived ones apart: never in a group's rows, count or Recent.
  const liveRows = rows.filter(row => !row.archived)
  const archivedRows = rows.filter(row => row.archived)
  // The search, and so its filter, only while the list is long enough to
  // have one; a query left when the box goes is dropped, so it does not
  // come back with the box (Low U-12). Archived conversations count: the
  // search finds them too (D5).
  const searchable = items.length > SEARCH_FROM
  useEffect(() => { if (!searchable) setQuery('') }, [searchable])
  const needle = fold(oneLine(query))
  const searching = searchable && needle !== ''
  const shown = searching ? rows.filter(row => row.haystack.includes(needle)) : rows

  // M4 A3: the four filters. Each task's status is asked of the daemon and
  // kept up to date by its events; archived conversations are under "all"
  // only. Another filter than "all" shows a flat list, searched too.
  const [filter, setFilter] = useState<HistoryFilter>('all')
  const taskIds = useMemo(() => live.flatMap(item => item.tasks.map(task => task.run_id)), [live])
  const statuses = useRunStatuses(taskIds)
  const under = useMemo(() => new Map(live.map(item => [item.id, filtersOf(item, id => statuses.get(id))])), [live, statuses])
  const count = (f: HistoryFilter) => live.filter(item => under.get(item.id)?.has(f)).length
  // Shown only once some conversation has a task or waits on the user:
  // before that every filter but "all" is empty. Gone, it leaves "all".
  const hasWork = live.some(item => item.tasks.length > 0 || item.pending.length > 0)
  useEffect(() => { if (!hasWork) setFilter('all') }, [hasWork])
  const filtering = hasWork && filter !== 'all'
  const filtered = filtering ? shown.filter(row => !row.archived && under.get(row.item.id)?.has(filter)) : shown

  // The conversation being renamed, the title it had when the box opened,
  // and what has been typed so far. The ref makes Enter followed by the
  // input's blur rename once, not twice.
  const [editing, setEditing] = useState<string | null>(null)
  const [draft, setDraft] = useState('')
  const editingRef = useRef<{ id: string; from: string } | null>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const entry = (id: string) => listRef.current?.querySelector<HTMLButtonElement>(`[data-history-id="${id}"]`)
  const startEdit = (id: string, title: string) => {
    // Archived conversations (or ones being archived) are restored or
    // deleted, not renamed.
    if (archiving.includes(id) || items.find(item => item.id === id)?.archived_at != null) return
    editingRef.current = { id, from: title }
    setEditing(id)
    setDraft(title)
  }
  // A rename open when its conversation is archived is dropped, unsaved.
  const editedArchived = editing !== null && (archiving.includes(editing)
    || items.find(item => item.id === editing)?.archived_at != null)
  useEffect(() => {
    if (!editedArchived || editing === null) return
    editingRef.current = null
    setEditing(null)
    // Focus that went with the box goes to its row's ⋯ (or the search box,
    // or the list's fold), not to nowhere.
    focusSoon(rowMenuAt(editing))
  }, [editedArchived])
  const endEdit = (save: boolean, refocus: boolean) => {
    const edit = editingRef.current
    if (edit === null) return
    const { id, from } = edit
    editingRef.current = null
    setEditing(null)
    // Only what the user changed: a box left as it opened renames nothing,
    // even if the title changed meanwhile (an earlier rename landing). Compared
    // before the cut to 80 characters, so shortening a longer title counts.
    const title = renameTitle(draft)
    const renamed = save && title && oneLine(draft) !== oneLine(from) ? renameConversation(id, title) : null
    // From the keyboard, focus goes back to the conversation's entry. When
    // the new title takes the row out of the results and focus went with it
    // (it was on the row, or on its buttons after Tab), it moves to the
    // search box.
    if (refocus) requestAnimationFrame(() => entry(id)?.focus())
    void renamed?.then(() => requestAnimationFrame(() => {
      const lost = document.activeElement === null || document.activeElement === document.body
      if (lost && !entry(id)) searchRef.current?.focus()
    }))
  }

  // A group's name being typed: a new group (`group` null), maybe asked for
  // from a conversation's menu to move it there, or a rename.
  const [naming, setNaming] = useState<{ group: string | null; moving: string | null } | null>(null)
  const nameDone = async (name: string | null, keyboard: boolean) => {
    const job = naming
    setNaming(null)
    if (!job) return
    // From the keyboard, focus goes back to what asked for the box: the
    // conversation's ⋯, the group's ⋯, or "+ Group" (the new group's ⋯
    // once it is made).
    const back = job.moving ? rowMenuAt(job.moving) : job.group ? groupMenuAt(job.group) : '.chat-history-new-group'
    const text = name === null ? '' : renameTitle(name)
    if (!text) {
      if (keyboard) focusSoon(back)
      return
    }
    if (job.group !== null) {
      if (text !== groups.find(g => g.id === job.group)?.name) await renameGroup(job.group, text)
      if (keyboard) focusSoon(back)
      return
    }
    const made = await createGroup(text)
    if (made && job.moving) await moveConversation(job.moving, made)
    if (keyboard) focusSoon(...(made && !job.moving ? [groupMenuAt(made)] : []), back)
  }
  const removeGroup = (id: string) => {
    const group = groups.find(g => g.id === id)
    if (!group) return
    // Its conversations stay (not archived ones back in Recent, archived
    // ones in Archived); only a group holding some asks. Counted over every
    // conversation, archived ones too.
    const count = items.filter(item => item.group_id === id).length
    if (count === 0) return deleteGroup(id)
    // P3-A: asked in ui/'s Dialog (was window.confirm); deleted only on its 「删除」.
    setAsking({
      title: t('dialog.groupTitle'), message: t('history.group.deleteConfirm', { name: group.name, count: String(count) }),
      confirmLabel: t('dialog.delete'), onConfirm: () => { void deleteGroup(id) },
    })
  }
  // M4 A6: deleting stops the tasks still going on (history.ts), and the
  // question says so when the list knows of some.
  const going = (tasks: readonly { run_id: string }[]) =>
    tasks.filter(task => ['queued', 'running', 'awaiting_approval'].includes(statuses.get(task.run_id) ?? '')).length
  const remove = (row: Row) => {
    const count = going(row.item.tasks)
    const ask = count > 0 ? t('history.deleteConfirmTasks', { title: row.title, count: String(count) }) : t('history.deleteConfirm', { title: row.title })
    const id = row.item.id
    setAsking({ title: t('dialog.deleteTitle'), message: ask, confirmLabel: t('dialog.delete'), onConfirm: () => { void deleteConversation(id).catch(notStopped) } })
  }
  // One that could not stop a task stays, and the user is told (Codex A6 C1).
  const notStopped = (err: unknown) => {
    if (err instanceof Error && err.message === TASKS_NOT_STOPPED) setTold(t('history.tasksNotStopped'))
  }

  const [menu, setMenu] = useState<Menu | null>(null)
  const [asking, setAsking] = useState<ConfirmAsk | null>(null)
  const [told, setTold] = useState<string | null>(null)
  /** Closed from the keyboard, focus goes to the ⋯ of the conversation or
   *  group the menu was for (wherever its row now is), once what was picked
   *  has been done; a right click's row or heading takes no focus itself. */
  const closeMenu = (refocus: boolean, after?: Promise<unknown>) => {
    const open = menu
    setMenu(null)
    if (!refocus || !open) return
    const back = open.kind === 'row' ? rowMenuAt(open.id) : groupMenuAt(open.id)
    void (after ?? Promise.resolve()).catch(() => {}).then(() => focusSoon(back))
  }
  /** From its ⋯ button, a menu opens under it; from a right click, where
   *  the pointer is. */
  const openMenu = (kind: Menu['kind'], id: string, e: Opener, pointer = false) => {
    const box = e.currentTarget.getBoundingClientRect()
    const at = pointer && e.clientX !== undefined && e.clientY !== undefined
      ? { x: e.clientX, y: e.clientY }
      : { x: box.left, y: box.bottom }
    setMenu({ kind, id, at })
  }
  const rowMenu = (row: Row): MenuEntry[] => row.archived ? [
    // Archived: brought back, or deleted. Its group is kept for its return.
    { kind: 'item', key: 'restore', label: t('history.menu.restore'), onSelect: () => restoreConversation(row.item.id) },
    ...entryItem(row.item.id),
    { kind: 'item', key: 'delete', label: t('history.menu.delete'), danger: true, focuses: true, onSelect: () => remove(row) },
  ] : [
    { kind: 'item', key: 'rename', label: t('history.menu.rename'), focuses: true, onSelect: () => startEdit(row.item.id, row.item.title) },
    { kind: 'heading', key: 'move-to', label: t('history.menu.moveTo') },
    ...groups.filter(g => g.id !== row.group).map((g): MenuEntry => ({
      kind: 'item', key: `group:${g.id}`, label: g.name, onSelect: () => moveConversation(row.item.id, g.id),
    })),
    { kind: 'item', key: 'new-group', label: t('history.menu.newGroup'), focuses: true,
      onSelect: () => setNaming({ group: null, moving: row.item.id }) },
    ...(row.group !== null
      ? [{ kind: 'item', key: 'ungroup', label: t('history.menu.ungroup'), onSelect: () => moveConversation(row.item.id, null) } as const]
      : []),
    ...entryItem(row.item.id),
    // The open conversation is not archived or deleted while its reply is
    // on its way: the reply would land in a conversation the list no longer
    // shows.
    { kind: 'item', key: 'archive', label: t('history.menu.archive'), disabled: busy && row.item.id === activeId,
      onSelect: () => archiveConversation(row.item.id) },
    { kind: 'item', key: 'delete', label: t('history.menu.delete'), danger: true, focuses: true, disabled: busy && row.item.id === activeId, onSelect: () => remove(row) },
  ]
  const groupMenu = (id: string): MenuEntry[] => [
    { kind: 'item', key: 'rename', label: t('history.group.rename'), focuses: true, onSelect: () => setNaming({ group: id, moving: null }) },
    // One holding conversations asks first: the dialog takes the focus then.
    { kind: 'item', key: 'delete', label: t('history.group.delete'), danger: true, focuses: items.some(item => item.group_id === id), onSelect: () => removeGroup(id) },
  ]

  // Dragging: the conversation being dragged (what a drag carries cannot be
  // read until the drop), and the target it is over.
  const [dragging, setDragging] = useState<string | null>(null)
  const [over, setOver] = useState<string | null>(null)
  // A drag ends with `dragend` on its row; when the row was re-rendered
  // elsewhere meanwhile (a group answer moved it), that never reaches us.
  // A `dragend` anywhere, or the next mouse press (none comes during a
  // drag), ends it then; whatever is dropped meanwhile is checked anyway.
  useEffect(() => {
    if (dragging === null) return
    const end = () => { setDragging(null); setOver(null) }
    window.addEventListener('mousedown', end, true)
    window.addEventListener('dragend', end, true)
    return () => {
      window.removeEventListener('mousedown', end, true)
      window.removeEventListener('dragend', end, true)
    }
  }, [dragging])
  /** Only our own drag: files or text dragged in from elsewhere are not. */
  const ours = (e: DragEvent): boolean => Array.from(e.dataTransfer?.types ?? []).includes(DRAG_TYPE)
  const dropProps = (target: DropTarget) => {
    const key = targetKey(target)
    const change = () => {
      const item = dragging === null ? undefined : live.find(i => i.id === dragging)
      if (!item) return null
      // The menu's rule: not the open conversation while its reply is on its way.
      if (target.kind === 'archive' && busy && item.id === activeId) return null
      return { id: item.id, patch: dropChange(target, item, groups) }
    }
    return {
      onDragOver: (e: DragEvent) => {
        // Only a drop that would change something is offered.
        if (!ours(e) || !change()?.patch) return
        e.preventDefault()
        if (e.dataTransfer) e.dataTransfer.dropEffect = 'move'
        if (over !== key) setOver(key)
      },
      onDragLeave: (e: DragEvent) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setOver(o => (o === key ? null : o))
      },
      onDrop: (e: DragEvent) => {
        const drop = change()
        setOver(null)
        setDragging(null)
        // The conversation dropped is the one this list started dragging.
        if (!drop?.patch || !ours(e) || e.dataTransfer.getData(DRAG_TYPE) !== drop.id) return
        e.preventDefault()
        // Moving and archiving are undone as easily as they are done: no
        // confirmation.
        if (drop.patch.archived) void archiveConversation(drop.id)
        else if (drop.patch.group_id !== undefined) void moveConversation(drop.id, drop.patch.group_id)
      },
    }
  }

  if (items.length === 0 && groups.length === 0) return null
  const folded = groupState.assistant_collapsed
  const archiveFolded = groupState.archive_collapsed

  const renderRow = (row: Row) => {
    const { item, name, when, twin, title, tip, archived } = row
    const renaming = editing === item.id
    return (
      <li key={item.id}
        className={`chat-history-item${item.id === activeId ? ' active' : ''}${dragging === item.id ? ' dragging' : ''}`}
        draggable={!renaming && !archived}
        onDragStart={e => {
          e.dataTransfer?.setData(DRAG_TYPE, item.id)
          if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move'
          setDragging(item.id)
        }}
        onDragEnd={() => { setDragging(null); setOver(null) }}
        onContextMenu={e => {
          if (renaming) return
          e.preventDefault()
          openMenu('row', item.id, e, true)
        }}>
        {renaming
          ? <input className="chat-history-rename" aria-label={t('history.renameInput')} value={draft}
            autoFocus onFocus={e => e.currentTarget.select()}
            onChange={e => setDraft(e.target.value)}
            onKeyDown={e => {
              // Enter and Escape during an input method's composition
              // pick or drop a candidate; they are not ours.
              if (e.nativeEvent.isComposing || e.keyCode === 229) return
              if (e.key === 'Enter') { e.preventDefault(); endEdit(true, true) }
              else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); endEdit(false, true) }
            }}
            onBlur={() => endEdit(true, false)} />
          : <button type="button" className="chat-history-open" title={tip} data-history-id={item.id}
            disabled={busy && item.id !== activeId}
            aria-current={item.id === activeId ? 'true' : undefined}
            onClick={() => { openConversation(item.id); showChat() }}
            onDoubleClick={() => startEdit(item.id, item.title)}
            onKeyDown={e => { if (e.key === 'F2') { e.preventDefault(); startEdit(item.id, item.title) } }}>
            <i className="chat-history-dot" data-state={under.get(item.id)?.has('mine') ? 'mine' : under.get(item.id)?.has('active') ? 'active' : undefined} aria-hidden="true" />
            <span className="chat-history-name">{name}</span>
            {twin && <>{' '}<span className="chat-history-when">{when}</span></>}
            {searching && row.group !== null && <>{' '}<span className="chat-history-tag">
              {groups.find(g => g.id === row.group)?.name}</span></>}
            {searching && archived && <>{' '}<span className="chat-history-tag">{t('history.tag.archived')}</span></>}
          </button>}
        {!renaming && (
          <button type="button" className="chat-history-action" aria-label={t('history.menu.label', { title })} data-row-menu={item.id}
            aria-haspopup="menu" aria-expanded={menu?.kind === 'row' && menu.id === item.id}
            onClick={e => openMenu('row', item.id, e)}><Icon name="more" /></button>
        )}
      </li>
    )
  }

  const menuRow = menu?.kind === 'row' ? rows.find(row => row.item.id === menu.id) : undefined
  const menuGroup = menu?.kind === 'group' ? groups.find(g => g.id === menu.id) : undefined
  return (
    <section className="chat-history" aria-label={t('history.label')} ref={sectionRef}>
      <div className={`chat-history-head${over === 'recent' ? ' drop-over' : ''}`} {...dropProps({ kind: 'recent' })}>
        <button type="button" className="chat-history-fold chat-history-title" aria-expanded={!folded}
          aria-label={t(folded ? 'history.fold.show' : 'history.fold.hide')}
          onClick={() => void setCollapsed('assistant', !folded)}>
          <span className="chat-history-head-label">{t('history.recent')}</span>
          <Icon name={folded ? 'chevronRight' : 'chevronDown'} size={12} /></button>
        {!folded && <>
          <button type="button" className="chat-history-clear chat-history-new-group" aria-label={t('history.group.new')} title={t('history.group.new')}
            onClick={() => setNaming({ group: null, moving: null })}><Icon name="folderPlus" size={14} /></button>
          <button type="button" className="chat-history-clear" aria-label={t('history.clear')} title={t('history.clear')} disabled={busy} onClick={() => {
            const count = going(items.flatMap(item => item.tasks))
            setAsking({
              title: t('dialog.clearTitle'), message: count > 0 ? t('history.clearConfirmTasks', { count: String(count) }) : t('history.clearConfirm'),
              confirmLabel: t('dialog.delete'), onConfirm: () => { void clearConversations().catch(notStopped) },
            })
          }}><Icon name="trash" size={14} /></button>
        </>}
      </div>
      {!folded && (searchable || hasWork) && <div className="chat-history-tools">
        {searchable && (
          <input type="search" className="chat-history-search" aria-label={t('history.search')} ref={searchRef}
            placeholder={t('history.search')} value={query} onChange={e => setQuery(e.target.value)}
            onKeyDown={e => {
              // Escape during an input method's composition drops the candidate.
              if (e.nativeEvent.isComposing || e.keyCode === 229) return
              if (e.key === 'Escape' && query !== '') { e.preventDefault(); e.stopPropagation(); setQuery('') }
            }} />
        )}
        {hasWork && (
          <select className="chat-history-filter" aria-label={t('history.filter.label')} data-on={filtering || undefined}
            value={filter} onChange={e => setFilter(e.target.value as HistoryFilter)}>
            {HISTORY_FILTERS.map(f => {
              const n = f === 'all' ? 0 : count(f)
              return <option key={f} value={f}>{`${t(`history.filter.${f}`)}${n > 0 ? ` (${n})` : ''}`}</option>
            })}
          </select>
        )}
      </div>}
      {!folded && <div className="chat-history-body" ref={listRef}>
        {naming?.group === null && (
          <div className="chat-history-group-head">
            <NameBox label={t('history.group.nameInput')} initial="" onDone={(name, keyboard) => void nameDone(name, keyboard)} />
          </div>
        )}
        {filtering || searching
          ? <>
            {filtered.length === 0 && <p className="chat-history-empty" role="status">
              {t(filtering && !searching ? 'history.filter.empty' : 'history.noMatch')}</p>}
            <ul className="chat-history-list">{filtered.map(renderRow)}</ul>
          </>
          : <>
            {groups.map(group => {
              const members = liveRows.filter(row => row.group === group.id)
              const key = targetKey({ kind: 'group', id: group.id })
              return (
                <div key={group.id} className="chat-history-group" role="group" aria-label={group.name}>
                  <div className={`chat-history-group-head${over === key ? ' drop-over' : ''}`}
                    {...dropProps({ kind: 'group', id: group.id })}
                    onContextMenu={e => {
                      if (naming?.group === group.id) return
                      e.preventDefault()
                      openMenu('group', group.id, e, true)
                    }}>
                    <button type="button" className="chat-history-fold" aria-expanded={!group.collapsed}
                      aria-label={t(group.collapsed ? 'history.group.show' : 'history.group.hide', { name: group.name })}
                      onClick={() => void setCollapsed(group.id, !group.collapsed)}><Icon name={group.collapsed ? 'chevronRight' : 'chevronDown'} size={14} /></button>
                    {naming?.group === group.id
                      ? <NameBox label={t('history.group.nameInput')} initial={group.name} onDone={(name, keyboard) => void nameDone(name, keyboard)} />
                      : <span className="chat-history-group-name"
                        onDoubleClick={() => setNaming({ group: group.id, moving: null })}>{group.name}</span>}
                    <span className="chat-history-when">{members.length}</span>
                    <button type="button" className="chat-history-action" aria-label={t('history.group.menu', { name: group.name })}
                      data-group-menu={group.id}
                      aria-haspopup="menu" aria-expanded={menu?.kind === 'group' && menu.id === group.id}
                      onClick={e => openMenu('group', group.id, e)}><Icon name="more" /></button>
                  </div>
                  {!group.collapsed && <ul className="chat-history-list">{members.map(renderRow)}</ul>}
                </div>
              )
            })}
            <ul className="chat-history-list">{liveRows.filter(row => row.group === null).map(renderRow)}</ul>
            <div className="chat-history-group chat-history-archive" role="group" aria-label={t('history.archive.label')}>
              <div className={`chat-history-group-head${over === 'archive' ? ' drop-over' : ''}`} {...dropProps({ kind: 'archive' })}>
                <button type="button" className="chat-history-fold" aria-expanded={!archiveFolded}
                  aria-label={t(archiveFolded ? 'history.archive.show' : 'history.archive.hide')}
                  onClick={() => void setCollapsed('archive', !archiveFolded)}><Icon name={archiveFolded ? 'chevronRight' : 'chevronDown'} size={14} /></button>
                <span className="chat-history-group-name">{t('history.archive.label')}</span>
                <span className="chat-history-when">{archivedRows.length}</span>
              </div>
              {!archiveFolded && <ul className="chat-history-list">{archivedRows.map(renderRow)}</ul>}
            </div>
          </>}
      </div>}
      {menu && menuRow && <HistoryMenu label={t('history.menu.label', { title: menuRow.title })}
        entries={rowMenu(menuRow)} at={menu.at} onClose={closeMenu} />}
      {menu && menuGroup && <HistoryMenu label={t('history.group.menu', { name: menuGroup.name })}
        entries={groupMenu(menuGroup.id)} at={menu.at} onClose={closeMenu} />}
      {asking && <ConfirmDialog ask={asking} onDone={() => setAsking(null)} />}
      {told !== null && <TellDialog message={told} onDone={() => setTold(null)} />}
    </section>
  )
}
