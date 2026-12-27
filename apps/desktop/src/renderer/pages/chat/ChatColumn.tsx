// The right column of the assistant: what is known of the open conversation.
// Only what the page, its history entry or the daemon's record of its runs
// says. Nothing here decides an approval: that stays on the task card.
import { useState, useSyncExternalStore } from 'react'
import { ColumnFacts, ColumnSection } from '../../components/Columns'
import { Icon } from '../../components/Icon'
import { useLocale, useT } from '../../i18n'
import { chatMessages } from '../Chat.i18n'
import { archiveConversation, deleteConversation, getHistoryState, moveConversation, renameConversation, subscribeHistory, TASKS_NOT_STOPPED } from './history'
import { useRunViews } from './run-status'
import { DocumentsOutcome, type RunDocuments } from './DocumentsOutcome'
import type { KnowledgeFacts } from '../knowledge-grounding'
import { ConfirmDialog, TellDialog, type ConfirmAsk } from './ConfirmDialog'

const GOING = ['queued', 'running', 'awaiting_approval']
const LABELS = {
  queued: 'task.status.queued', running: 'task.status.running', awaiting_approval: 'task.status.awaiting',
  completed: 'task.status.completed', failed: 'task.status.failed', cancelled: 'task.status.cancelled', missing: 'task.status.missing',
} as const

export interface ChatColumnProps {
  conversation: string
  /** The last reply's own model, as its server reported it. */
  model: string | null
  document: string | null
  /** The last answer's searches. */
  facts: KnowledgeFacts | null
  documents: RunDocuments[]
}

export function ChatColumn({ conversation, model, document, facts, documents }: ChatColumnProps) {
  const t = useT(chatMessages)
  const when = new Intl.DateTimeFormat(useLocale(), { dateStyle: 'short', timeStyle: 'short' })
  const { items, groups, busy, archiving } = useSyncExternalStore(subscribeHistory, getHistoryState)
  const item = items.find(i => i.id === conversation)
  const tasks = item?.tasks ?? []
  const views = useRunViews(tasks.map(task => task.run_id))
  const statusOf = (id: string) => views.get(id)?.status
  const label = (status: string | undefined) => t(status !== undefined && status in LABELS ? LABELS[status as keyof typeof LABELS] : 'task.status.unknown')
  const [draft, setDraft] = useState<{ id: string; title: string } | null>(null)
  const editing = draft !== null && draft.id === conversation ? draft : null
  const archived = item?.archived_at != null || archiving.includes(conversation)
  const going = tasks.filter(task => GOING.includes(statusOf(task.run_id) ?? '')).length
  const made = [...documents, ...tasks.flatMap(task => views.get(task.run_id)?.documents ?? [])].filter(d => d.attempted)
  const date = (iso: string) => (Number.isFinite(Date.parse(iso)) ? when.format(new Date(iso)) : '—')

  // P3-A: asked in ui/'s Dialog (was window.confirm); deleted only on its 「删除」.
  const [asking, setAsking] = useState<ConfirmAsk | null>(null)
  const [told, setTold] = useState<string | null>(null)
  const remove = () => {
    if (!item) return
    const id = item.id
    const ask = going > 0
      ? t('history.deleteConfirmTasks', { title: item.title, count: String(going) })
      : t('history.deleteConfirm', { title: item.title })
    setAsking({
      title: t('dialog.deleteTitle'), message: ask, confirmLabel: t('dialog.delete'),
      onConfirm: () => {
        deleteConversation(id).catch((err: unknown) => {
          if (err instanceof Error && err.message === TASKS_NOT_STOPPED) setTold(t('history.tasksNotStopped'))
          else setTold(t(String(err).includes('session_conflict') ? 'history.deleteConflict' : 'history.deleteFailed'))
        })
      },
    })
  }
  const rename = () => {
    if (editing && item && editing.title.trim() && editing.title.trim() !== item.title) void renameConversation(item.id, editing.title)
    setDraft(null)
  }

  const facts_: Array<readonly [string, string]> = []
  if (model) facts_.push([t('column.model'), model])
  if (document) facts_.push([t('column.document'), document])
  if (item) facts_.push([t('column.created'), date(item.created_at)])
  return (
    <>
      <ColumnSection title={t('column.about')}>
        {item && <p className="column-title">{item.title}</p>}
        {facts_.length > 0 ? <ColumnFacts rows={facts_} /> : !item && <p className="column-note">{t('column.empty')}</p>}
      </ColumnSection>
      {tasks.length > 0 && (
        <ColumnSection title={t('column.tasks')}>
          <ol className="column-tasks">
            {tasks.map(task => (
              <li key={task.run_id} data-status={statusOf(task.run_id) ?? 'unknown'}>
                <span>{label(statusOf(task.run_id))}</span><time dateTime={task.started_at}>{date(task.started_at)}</time>
              </li>
            ))}
          </ol>
        </ColumnSection>
      )}
      {facts?.kind === 'found' && (
        <ColumnSection title={t('column.found')}>
          {facts.titles.map((title, i) => <div className="column-item" key={i}><Icon name="book" /><span>{title}</span></div>)}
          <p className="column-note">{t('knowledge.facts.note')}</p>
        </ColumnSection>
      )}
      {made.length > 0 && (
        <ColumnSection title={t('column.made')}>{made.map((d, i) => <DocumentsOutcome key={i} documents={d} />)}</ColumnSection>
      )}
      {item && (
        <ColumnSection title={t('column.actions')}>
          {editing ? (
            <input className="column-rename" aria-label={t('history.renameInput')} value={editing.title} autoFocus
              onChange={e => setDraft({ id: conversation, title: e.target.value })} onBlur={rename}
              onKeyDown={e => {
                if (e.nativeEvent.isComposing) return
                if (e.key === 'Enter') { e.preventDefault(); rename() }
                else if (e.key === 'Escape') setDraft(null)
              }} />
          ) : (
            <button type="button" className="column-action" disabled={archived} onClick={() => setDraft({ id: conversation, title: item.title })}>
              <Icon name="edit" />{t('history.menu.rename')}</button>
          )}
          {groups.groups.length > 0 && !archived && (
            <label className="column-action"><Icon name="folder" />{t('history.menu.moveTo')}
              <select value={item.group_id ?? ''} onChange={e => void moveConversation(item.id, e.target.value || null)}>
                <option value="">{t('history.recent')}</option>
                {groups.groups.map(g => <option key={g.id} value={g.id}>{g.name}</option>)}
              </select></label>
          )}
          <button type="button" className="column-action" disabled={busy || archived} onClick={() => void archiveConversation(item.id)}>
            <Icon name="box" />{t('history.menu.archive')}</button>
          <button type="button" className="column-action danger" disabled={busy} onClick={remove}>
            <Icon name="trash" />{t('history.menu.delete')}</button>
        </ColumnSection>
      )}
      {asking && <ConfirmDialog ask={asking} onDone={() => setAsking(null)} />}
      {told !== null && <TellDialog message={told} onDone={() => setTold(null)} />}
    </>
  )
}
