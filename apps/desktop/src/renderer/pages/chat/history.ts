// UI-03: the main chat's history, between the sidebar list and the chat page.
// The list lives in the sidebar, the conversation in the always-mounted chat
// page; this module carries the list, which conversation is open, and "open
// that one" requests from the list to the page.

import {
  chatHistorySummary, type ChatGroupsState, type ChatHistoryOrganize, type ChatHistoryRecord, type ChatHistorySummary,
} from '../../../shared/chat-history'
import { renameTitle } from './title'

export interface HistoryState {
  kernel: boolean | null
  disconnected: boolean
  items: ChatHistorySummary[]
  /** The conversation the chat page shows, once it has been saved. Only the
   *  chat page sets it. */
  activeId: string | null
  /** A reply is in flight: the page cannot switch conversations, so the list
   *  does not offer to, nor to delete the open one or clear everything. */
  busy: boolean
  /** UI-06: the user's groups and which parts of the list are folded. */
  groups: ChatGroupsState
  /** UI-06 G3: conversations whose archiving main has not answered yet.
   *  The page treats them as archived already, so nothing is added to one
   *  meanwhile; a failed archive takes it off again. */
  archiving: string[]
}

const NO_GROUPS: ChatGroupsState = { groups: [], assistant_collapsed: false, archive_collapsed: true }
const initial: HistoryState = { kernel: null, disconnected: false, items: [], activeId: null, busy: false, groups: NO_GROUPS, archiving: [] }
let state: HistoryState = initial
const listeners = new Set<() => void>()
let opener: ((id: string) => void) | null = null
let starter: (() => void) | null = null
let panel: (() => void) | null = null

const api = () => (typeof window === 'undefined' ? undefined : window.agent24?.chatHistory)

function set(patch: Partial<HistoryState>): void {
  state = { ...state, ...patch }
  for (const l of listeners) l()
}

export const getHistoryState = (): HistoryState => state
export function subscribeHistory(listener: () => void): () => void {
  listenToMain()
  listeners.add(listener)
  return () => listeners.delete(listener)
}

/** M4 A2: main's own modules change a conversation's runs and waiting items
 *  (a schedule's run, a Knowledge confirmation); main tells the window, and
 *  the list is read again. Such changes are rare, and the read is ordered
 *  against saves and deletions like any other. */
let listening = false
function listenToMain(): void {
  if (listening) return
  const onChanged = api()?.onChanged
  if (!onChanged) return
  listening = true
  onChanged(() => { void refreshHistory() })
}

/** Reads the list again from main. Failures leave the list as it was. A
 *  read that started before a save or a deletion finished does not undo it:
 *  entries saved since it started are kept, ones removed since are dropped. */
export async function refreshHistory(): Promise<void> {
  const mark = seq
  const history = api()
  if (!history) return
  let list: ChatHistorySummary[]
  try {
    const kernel = history.kernel ? await history.kernel() : false
    if (kernel !== state.kernel) set({ kernel })
    list = await history.list()
  } catch {
    set({ disconnected: true })
    return
  }
  const newer = state.items.filter(item => (publishedAt.get(item.id) ?? 0) > mark)
  set({
    disconnected: false,
    items: byNewest([...newer, ...list.filter(item => !newer.some(n => n.id === item.id) && !removedSince(item.id, mark))]),
  })
}

/** Waits before each retry of a failed save. */
export const SAVE_RETRY_MS = [500, 1500]
/** Orders saves, deletions and clears. A retry still waiting gives up when
 *  a newer save of the same conversation was asked for (that one carries
 *  everything this one did, and must not be overwritten by it), or when
 *  that conversation was deleted or everything cleared since (it must not
 *  be written back). */
let seq = 0
const newestSave = new Map<string, number>()
const deletedAt = new Map<string, number>()
let clearedAt = 0
const removedSince = (id: string, mark: number): boolean => (deletedAt.get(id) ?? 0) > mark || clearedAt > mark
const superseded = (id: string, mine: number): boolean => newestSave.get(id) !== mine || removedSince(id, mine)
/** The newest record of each conversation whose save has not finished yet:
 *  what is on disk may be older (e.g. while a failed save waits to retry),
 *  so opening the conversation reads this first. */
const unsaved = new Map<string, { mine: number; record: ChatHistoryRecord }>()
/** The save whose summary the list shows, per conversation, and when (in
 *  the same order as `seq`) that summary went into the list. */
const listedAt = new Map<string, number>()
const publishedAt = new Map<string, number>()
const byNewest = (items: ChatHistorySummary[]): ChatHistorySummary[] =>
  items.sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at))
const realSleep = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms))
let sleep = realSleep
/** For tests: how a failed save waits before its retry. */
export function setRetrySleepForTests(wait: (ms: number) => Promise<void>): void {
  sleep = wait
}

/** The chat page saves a conversation after each change and refreshes the
 *  list. A failed save is tried again a few times; false when it still
 *  failed (the page then writes it again on its next change). History is
 *  best effort; the chat itself goes on. */
export async function saveConversation(record: ChatHistoryRecord): Promise<boolean> {
  const history = api()
  if (!history) return true
  const mine = ++seq
  newestSave.set(record.id, mine)
  unsaved.set(record.id, { mine, record })
  const done = () => { if (unsaved.get(record.id)?.mine === mine) unsaved.delete(record.id) }
  let written: ChatHistorySummary | undefined
  for (let attempt = 0; ; attempt++) {
    try {
      written = await history.save(record)
      break
    } catch {
      if (attempt >= SAVE_RETRY_MS.length) {
        done()
        return false
      }
      await sleep(SAVE_RETRY_MS[attempt])
      if (superseded(record.id, mine)) return true
    }
  }
  done()
  // Listed unless a newer save already listed it, or it was deleted or
  // everything cleared since this save was asked for.
  if ((listedAt.get(record.id) ?? 0) > mine || removedSince(record.id, mine)) return true
  listedAt.set(record.id, mine)
  publishedAt.set(record.id, ++seq)
  // The list is updated from what main wrote (which keeps a rename over the
  // first prompt's title), not by reading every conversation again from
  // disk: that would cost a full scan per chat turn.
  const summary = written ?? chatHistorySummary(record)
  set({ items: byNewest([summary, ...state.items.filter(item => item.id !== record.id)]) })
  const waiting = promoteAfterSave.get(record.id)
  promoteAfterSave.delete(record.id)
  for (const runId of waiting ?? []) void promoteRun(record.id, runId)
  return true
}

/** UI-04: renames a saved conversation. Main keeps it over the first
 *  prompt's title and the model's, so later saves do not undo it. False when
 *  there was nothing to keep, or the rename failed; a conversation deleted
 *  meanwhile stays deleted. */
export function renameConversation(id: string, input: string): Promise<boolean> {
  return retitle(id, renameTitle(input), 'user')
}

/** UI-04 T2: gives a saved conversation the title the model wrote. Main
 *  refuses it over a rename, however late it arrives. */
export function titleConversation(id: string, title: string, source: 'prompt' | 'model' = 'model'): Promise<boolean> {
  return retitle(id, title, source)
}

/** UI-06: moves a saved conversation into a group, or out of any (null). */
export function moveConversation(id: string, groupId: string | null): Promise<boolean> {
  return organize(id, { group_id: groupId })
}

/** UI-06: archives a saved conversation. Not the open one while its reply is
 *  in flight: the reply would land in a conversation the list no longer
 *  shows. Once main has archived it, the page leaves it for a new chat if it
 *  is still open and idle; a failed archive leaves it open (PR-Daemon #1647
 *  L2). Should a reply have started meanwhile, it stays open, read-only. */
export async function archiveConversation(id: string): Promise<boolean> {
  if (state.busy && state.activeId === id) return false
  set({ archiving: [...state.archiving, id] })
  const done = await organize(id, { archived: true }).finally(() => {
    const at = state.archiving.indexOf(id)
    if (at >= 0) set({ archiving: state.archiving.filter((_, i) => i !== at) })
  })
  if (done && state.activeId === id && !state.busy) {
    starter?.()
    set({ activeId: null })
  }
  return done
}

/** UI-06: brings an archived conversation back, into its group if that
 *  still exists. */
export function restoreConversation(id: string): Promise<boolean> {
  return organize(id, { archived: false })
}

/** M4 A2: a run of a saved conversation becomes a task (`promotionDue`, or
 *  the user handed it over). False when there was no such conversation, or
 *  it failed; a conversation deleted meanwhile stays deleted. */
export async function promoteRun(id: string, runId: string): Promise<boolean> {
  const history = api()
  if (!history) return false
  const mine = ++seq
  // Asked while a save of it was on its way: main may answer that save (even
  // its last failed try) before this (Codex A2 r2).
  const saving = unsaved.has(id)
  // undefined: main could not be asked or could not read the file; null:
  // no such conversation on file.
  const summary = await history.promoteRun(id, runId).catch(() => undefined)
  if (removedSince(id, mine)) return false
  if (!summary) {
    // Not done: tried again once a save of it lands (a run is not seen
    // waiting on its approval twice). Not on file only matters while a save
    // of it is on its way (Codex A2 C2); a failure always does.
    if (summary === undefined || saving || unsaved.has(id)) promoteAfterSave.set(id, [...(promoteAfterSave.get(id) ?? []), runId])
    return false
  }
  publishedAt.set(id, ++seq)
  set({ items: byNewest([summary, ...state.items.filter(item => item.id !== id)]) })
  return true
}
/** Runs whose promotion found their conversation not on file while a save
 *  of it was still on its way. */
const promoteAfterSave = new Map<string, string[]>()

/** M4 A4: a run whose promotion failed and that was stopped for it is not
 *  promoted by a later save either (Codex A4 r2 C1). */
export function forgetPromotion(id: string, runId: string): void {
  const waiting = (promoteAfterSave.get(id) ?? []).filter(r => r !== runId)
  if (waiting.length > 0) promoteAfterSave.set(id, waiting)
  else promoteAfterSave.delete(id)
}

async function organize(id: string, patch: ChatHistoryOrganize): Promise<boolean> {
  const history = api()
  if (!history) return false
  const mine = ++seq
  const summary = await history.organize(id, patch).catch(() => null)
  if (!summary || removedSince(id, mine)) return false
  // Ordered against saves, deletions and list reads as a rename is.
  publishedAt.set(id, ++seq)
  set({ items: byNewest([summary, ...state.items.filter(item => item.id !== id)]) })
  return true
}

const groupsApi = () => (typeof window === 'undefined' ? undefined : window.agent24?.chatGroups)

/** Main answers each group call with the groups as they then stand, in the
 *  order it handled them: the last answer is the newest. `groupSeq` counts
 *  the changes asked for. */
let groupSeq = 0

/** UI-06: reads the groups again from main; a failure leaves them as they
 *  were. An answer is shown only when no change was asked for since: that
 *  change's own answer comes later and is newer. */
export async function refreshGroups(): Promise<void> {
  const mark = groupSeq
  const groups = await groupsApi()?.get().catch(() => null)
  if (groups && mark === groupSeq) set({ groups })
}

async function changeGroups(change: () => Promise<ChatGroupsState> | undefined): Promise<boolean> {
  return (await groupChange(change)) !== null
}

/** A group change; main's answer, or null when it failed. */
async function groupChange(change: () => Promise<ChatGroupsState> | undefined): Promise<ChatGroupsState | null> {
  const mine = ++groupSeq
  const groups = await Promise.resolve(change()).catch(() => undefined)
  // Only the newest call's answer is shown: it carries every change main
  // handled before it, and showing an older one first would flicker a fold.
  // When the newest call fails, the groups are read again, so neither an
  // older change that did land nor a fold shown before main kept it is lost.
  if (!groups) {
    if (mine === groupSeq) await refreshGroups()
    return null
  }
  if (mine === groupSeq) set({ groups })
  return groups
}

/** Adds a group at the end; its id, or null when nothing was made. */
export async function createGroup(name: string): Promise<string | null> {
  const text = renameTitle(name)
  if (!text) return null
  const groups = await groupChange(() => groupsApi()?.create(text))
  // Main appends: the new one is the last group it answers with.
  return groups?.groups[groups.groups.length - 1]?.id ?? null
}

export function renameGroup(id: string, name: string): Promise<boolean> {
  const text = renameTitle(name)
  return text ? changeGroups(() => groupsApi()?.rename(id, text)) : Promise.resolve(false)
}

/** Deletes a group; its conversations stay, listed with the others. */
export function deleteGroup(id: string): Promise<boolean> {
  return changeGroups(() => groupsApi()?.delete(id))
}

/** Folds or unfolds a group, the whole list ('assistant') or the archived
 *  conversations ('archive'). The list folds at once; main keeps it. */
export function setCollapsed(target: 'assistant' | 'archive' | string, collapsed: boolean): Promise<boolean> {
  const g = state.groups
  if (target === 'assistant') set({ groups: { ...g, assistant_collapsed: collapsed } })
  else if (target === 'archive') set({ groups: { ...g, archive_collapsed: collapsed } })
  else set({ groups: { ...g, groups: g.groups.map(x => (x.id === target ? { ...x, collapsed } : x)) } })
  return changeGroups(() => groupsApi()?.setCollapsed(target, collapsed))
}

/** Whether conversations are kept at all (there is a history bridge). */
export const historyAvailable = (): boolean => api() !== undefined

async function retitle(id: string, title: string, source: 'user' | 'model' | 'prompt'): Promise<boolean> {
  const history = api()
  if (!title || !history) return false
  const mine = ++seq
  const summary = await history.setTitle(id, title, source).catch(() => null)
  if (!summary || removedSince(id, mine)) return false
  // Main answers in the order it handled the calls, so a save handled before
  // this one has already updated the list and one handled after it returns
  // this title too.
  publishedAt.set(id, ++seq)
  set({ items: byNewest([summary, ...state.items.filter(item => item.id !== id)]) })
  return summary.title_source === source
}

/** Reads a conversation to open it: its newest record not yet saved if
 *  there is one, else the file. Null when it is gone, or was deleted or
 *  everything cleared while it was being read. */
export async function loadConversation(id: string): Promise<ChatHistoryRecord | null> {
  const pending = unsaved.get(id)
  if (pending) return pending.record
  const mark = seq
  const record = await api()?.get(id)
  return record && !removedSince(id, mark) ? record : null
}

/** M6 C1 (docs/ui/ASSISTANT-C.md §4): the page opened a saved conversation,
 *  so nothing of it is unseen any more: main is asked to mark it seen, and
 *  the list takes the summary main answers. Best effort: when the bridge
 *  has no markSeen or the call fails, it stays unseen until it is opened
 *  again; a conversation deleted or cleared meanwhile stays gone. */
export async function markConversationSeen(id: string): Promise<void> {
  // As `retitle` does: the list takes main's answer, unless the conversation
  // was deleted or everything cleared since; a failure leaves it unseen.
  const history = api()
  if (!history || typeof history.markSeen !== 'function' || state.items.some(item => item.id === id && item.legacy_readonly)) return
  const mine = ++seq
  const summary = await history.markSeen(id).catch(() => null)
  if (!summary || removedSince(id, mine)) return
  publishedAt.set(id, ++seq)
  set({ items: byNewest([summary, ...state.items.filter(item => item.id !== id)]) })
}

export function setActiveConversation(id: string | null): void {
  if (state.activeId !== id) set({ activeId: id })
}

export function setChatBusy(busy: boolean): void {
  if (state.busy !== busy) set({ busy })
}

/** The chat page registers how to open a conversation, start a new one, and
 *  go back to the assistant's own panel (the page with no conversation). */
export function registerChatPage(open: (id: string) => void, start: () => void, showPanel?: () => void): () => void {
  opener = open
  starter = start
  panel = showPanel ?? null
  return () => {
    if (opener === open) opener = null
    if (starter === start) starter = null
    if (panel === (showPanel ?? null)) panel = null
  }
}

let revealer: ((id: string) => void) | null = null
/** 历史列表登记：把一个会话展开、滚到看得见的地方。 */
export function registerReveal(reveal: (id: string) => void): () => void {
  revealer = reveal
  return () => { if (revealer === reveal) revealer = null }
}
export function revealConversation(id: string): void {
  revealer?.(id)
}

export function openConversation(id: string): void {
  opener?.(id)
}

/** The sidebar's 「助理」: the assistant's panel, not the conversation opened
 *  last (that one is in the list). While a reply is in flight the page cannot
 *  switch, so the conversation being answered stays. */
export function showAssistantPanel(): void {
  panel?.()
}

/** M4 A6: a conversation's tasks are stopped before it goes, so none is
 *  left running with its conversation gone: its card was the only place it
 *  showed (the runs page is no more; PR-Daemon #1700 L2). Each is cancelled
 *  as it is: the daemon's cancel is idempotent and valid in any state
 *  (openapi `cancelRun`), so no status is asked first that could change in
 *  between (Codex A6 C4). A run the daemon no longer has is not running.
 *  Resolves false when one could not be cancelled. */
async function stopTasks(runIds: readonly string[]): Promise<boolean> {
  const proxy = typeof window === 'undefined' ? undefined : window.agent24?.backendProxy
  if (!proxy) return false
  const left = [...new Set(runIds)]
  let stopped = true
  const next = async (): Promise<void> => {
    for (let runId = left.shift(); runId !== undefined; runId = left.shift()) {
      const res = await proxy({ method: 'POST', path: `/api/v1/runs/${encodeURIComponent(runId)}/cancel` }).catch(() => null)
      if (!res || (!res.ok && res.status !== 404)) stopped = false
    }
  }
  await Promise.all(Array.from({ length: STOP_AT_ONCE }, next))
  return stopped
}
/** How many cancels go at once. */
const STOP_AT_ONCE = 4
/** What a deletion that could not stop a task of it throws: the
 *  conversation stays, and so do its cards (Codex A6 C1). */
export const TASKS_NOT_STOPPED = 'tasks_not_stopped'

/** Deletes one conversation, once its tasks are stopped; deleting the open
 *  one starts a new chat. The open one is not deleted while its reply is in
 *  flight: the reply would save it again. Throws TASKS_NOT_STOPPED, and
 *  deletes nothing, when a task could not be stopped. */
export async function deleteConversation(id: string): Promise<void> {
  if (state.busy && state.activeId === id) return
  const tasks = state.items.find(item => item.id === id)?.tasks ?? []
  if (tasks.length > 0) {
    if (!(await stopTasks(tasks.map(task => task.run_id)))) throw new Error(TASKS_NOT_STOPPED)
    // A reply sent while the tasks were stopped: kept, as above.
    if (state.busy && state.activeId === id) return
  }
  if (state.kernel) await api()?.delete(id)
  deletedAt.set(id, ++seq)
  promoteAfterSave.delete(id)
  unsaved.delete(id)
  // The page leaves the conversation first, synchronously, so nothing sent
  // while the deletion is on its way can land in it and save it again.
  if (state.activeId === id) {
    starter?.()
    set({ activeId: null })
  }
  if (!state.kernel) await api()?.delete(id).catch(() => {})
  await refreshHistory()
}

/** Deletes every conversation, once their tasks are stopped, and starts a
 *  new chat; not while a reply is in flight, for the same reason. The new
 *  chat starts only then, so nothing asked in it while the tasks are
 *  stopped goes with the rest (Codex A6 C2). */
export async function clearConversations(): Promise<void> {
  if (state.busy) return
  const tasks = state.items.flatMap(item => item.tasks)
  if (tasks.length > 0) {
    if (!(await stopTasks(tasks.map(task => task.run_id)))) throw new Error(TASKS_NOT_STOPPED)
    if (state.busy) return
  }
  if (state.kernel) {
    try { await api()?.clear() } catch (error) {
      await refreshHistory()
      if (state.activeId && !state.items.some(row => row.id === state.activeId)) {
        starter?.()
        set({ activeId: null })
      }
      throw error
    }
  }
  clearedAt = ++seq
  promoteAfterSave.clear()
  unsaved.clear()
  starter?.()
  set({ activeId: null })
  if (!state.kernel) await api()?.clear().catch(() => {})
  await refreshHistory()
}

/** For tests: forget everything. */
export function resetHistoryStore(): void {
  state = initial
  unsaved.clear()
  sleep = realSleep
  opener = null
  starter = null
  panel = null
  listening = false
  promoteAfterSave.clear()
}
