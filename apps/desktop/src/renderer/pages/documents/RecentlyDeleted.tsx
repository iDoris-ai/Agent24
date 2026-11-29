// L6-F2: the documents deleted less than 7 days ago, at the bottom of the
// Documents page, each with 「恢复」. Read again whenever `version` changes
// (a delete on this page) and after each restore.

import { useEffect, useState } from 'react'
import { useT } from '../../i18n'
import { documentsMessages } from './Documents.i18n'
import { describeError } from './importStore'
import type { DeletedDocument } from '../../../shared/ipc-types'
import { Badge, Button } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolNotice } from '../toolParts'
import './documents.css'

export default function RecentlyDeleted({ version, onRestored }: { version: number; onRestored: () => void }) {
  const t = useT(documentsMessages)
  const api = window.agent24.documents
  const [docs, setDocs] = useState<DeletedDocument[]>([])
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reread, setReread] = useState(0)
  // Folded until opened; a delete on this page opens it, to show where the document went.
  const [shown, setShown] = useState(false)
  useEffect(() => { if (version > 0) setShown(true) }, [version])
  useEffect(() => {
    let live = true
    void api.request({ op: 'recentlyDeleted' }).then((res) => {
      // An older module has no such route: nothing to show, not an error.
      if (live && res.ok && Array.isArray(res.data?.documents)) setDocs(res.data.documents)
    }).catch(() => {})
    return () => { live = false }
  }, [api, version, reread])
  const restore = async (d: DeletedDocument) => {
    setBusy(d.document_id)
    setError(null)
    const res = await api.request({ op: 'restore', documentId: d.document_id }).catch(() => null)
    setBusy(null)
    // Past its 7 days (the module answers not found): it cannot be restored,
    // and is never said to be erased; its bytes stay until a blob GC (FU-177).
    if (res && !res.ok && res.error.code === 'not_found') setError(t('trash.expired', { title: d.title }))
    else if (!res || !res.ok) setError(t('trash.restoreFailed', { title: d.title, error: res ? describeError(res) : '' }))
    else onRestored()
    setReread((n) => n + 1)
  }
  if (docs.length === 0 && !error) return null
  return (
    <section aria-label={t('trash.title')} className="tl-card docs-trash">
      <button type="button" className="docs-trash-toggle" aria-expanded={shown} onClick={() => setShown((v) => !v)}>
        <Icon name={shown ? 'chevronDown' : 'chevronRight'} size={14} />
        <span className="docs-trash-title">{t('trash.title')}</span>
        {docs.length > 0 && <Badge>{docs.length}</Badge>}
      </button>
      {error && <ToolNotice tone="danger" role="alert" className="docs-trash-error">{error}</ToolNotice>}
      {shown && docs.length > 0 && (
        <ul className="tl-list docs-trash-list">
          {docs.map((d) => (
            <li key={d.document_id} className="tl-row">
              <div className="tl-row-main">
                <div className="tl-row-title">{d.title}</div>
                <div className="tl-row-desc">{t('trash.item', { at: new Date(d.deleted_at).toLocaleString(), until: new Date(d.restorable_until).toLocaleString() })}</div>
              </div>
              <Button type="button" size="sm" disabled={busy !== null} onClick={() => void restore(d)}>{t('trash.restore')}</Button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
