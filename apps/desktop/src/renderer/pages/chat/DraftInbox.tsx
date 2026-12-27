import { createContext, useContext, useEffect, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { useT } from '../../i18n'
import { Button, Dialog } from '../../ui'
import { chatMessages } from '../Chat.i18n'
import { decideApproval, listDormantDrafts, type Approval } from '../agent/api'

const DraftContext = createContext<{ drafts: Approval[]; remove(id: string): void }>({ drafts: [], remove: () => {} })

export function DraftProvider({ ready, children }: { ready: boolean; children: ReactNode }) {
  const [drafts, setDrafts] = useState<Approval[]>([])
  useEffect(() => {
    if (!ready || !window.agent24?.approvalDecide) return
    const refresh = () => {
      void listDormantDrafts().then(setDrafts).catch(() => {})
    }
    refresh()
    const off = window.agent24.onRunEvent(event => {
      if (event.type === 'approval.required' || event.type === 'approval.resolved') refresh()
    })
    window.addEventListener('focus', refresh)
    return () => { off(); window.removeEventListener('focus', refresh) }
  }, [ready])
  const remove = (id: string) => setDrafts(list => list.filter(d => d.id !== id))
  return <DraftContext.Provider value={{ drafts, remove }}>{children}</DraftContext.Provider>
}

export function useDraftCount() {
  return useContext(DraftContext).drafts.length
}

export function DraftInbox() {
  const { drafts, remove } = useContext(DraftContext)
  const t = useT(chatMessages)
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const decide = async (id: string, type: 'approve' | 'deny') => {
    setBusy(true)
    setError('')
    try {
      const decision = type === 'deny' ? { type, reason: t('task.denyDefault') } : { type }
      if (await decideApproval(id, decision)) remove(id)
    } catch (err) {
      setError(String(err))
    } finally {
      setBusy(false)
    }
  }
  return <>
    <Button size="sm" onClick={() => setOpen(true)}>{t('draft.title')} ({drafts.length})</Button>
    {open && createPortal(
      <Dialog title={t('draft.title')} closeLabel={t('dialog.close')} onClose={() => setOpen(false)}>
        <div className="task-cards">
          {drafts.map(({ id, summary, payload, available_decisions }) => {
            const skill = payload.skill_name ?? payload.skill_id ?? payload.skill
            const target = payload.target ?? payload.to ?? payload.recipient
            const body = payload.body ?? payload.text ?? payload.message ?? payload.content
            const display = (value: unknown) => typeof value === 'string' ? value : JSON.stringify(value)
            return <article key={id} className="task-card waiting">
              <div className="task-card-ask">
                <strong>{skill ? display(skill) : t('draft.tool', { name: summary.split(': ')[0] })}</strong>
                <span>{t('draft.target', { name: display(target ?? '—') })}</span>
              </div>
              <div className="task-card-output">{display(body ?? payload)}</div>
              <div className="task-card-actions">
                {available_decisions.includes('approve') && <Button variant="primary" disabled={busy} onClick={() => void decide(id, 'approve')}>{t('draft.approve')}</Button>}
                {available_decisions.includes('deny') && <Button disabled={busy} onClick={() => void decide(id, 'deny')}>{t('draft.return')}</Button>}
              </div>
            </article>
          })}
          {error && <div role="alert" className="task-card-error">{error}</div>}
        </div>
      </Dialog>, document.body)}
  </>
}
