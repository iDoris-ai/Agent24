// D2 (David 2026-12-01): 「存成 Word / Markdown」 under an assistant's reply.
// Saved only when pressed, the reply as shown, as a file of the Downloads
// folder; which reply is the user's choice, made by where they press.

import { useState } from 'react'
import { Icon } from '../../components/Icon'
import { useT } from '../../i18n'
import { Button } from '../../ui'
import { chatMessages } from '../Chat.i18n'
import { Note } from './Note'

export function SaveReply({ title, text }: { title: string; text: string }): JSX.Element | null {
  const t = useT(chatMessages)
  const [busy, setBusy] = useState(false)
  const [saved, setSaved] = useState<{ name: string } | 'failed' | null>(null)
  const api = window.agent24.saveReply
  if (!api) return null
  const save = (format: 'docx' | 'md'): void => {
    if (busy) return
    setBusy(true)
    setSaved(null)
    void api({ title, text, format })
      .then((res) => setSaved(res.ok && res.name ? { name: res.name } : 'failed'), () => setSaved('failed'))
      .finally(() => setBusy(false))
  }
  return (
    <div className="save-reply">
      <div className="save-reply-actions">
        <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => save('docx')}><Icon name="download" size={14} />{t('save.word')}</Button>
        <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => save('md')}>{t('save.markdown')}</Button>
      </div>
      {saved === 'failed' && <Note tone="danger" role="alert">{t('save.failed')}</Note>}
      {saved !== null && saved !== 'failed' && (
        <div className="save-reply-actions">
          <Note tone="info" role="status">{t('save.done', { name: saved.name })}</Note>
          <Button type="button" variant="ghost" size="sm" onClick={() => { void window.agent24.documents?.revealDownload?.(saved.name) }}>{t('save.reveal')}</Button>
        </div>
      )}
    </div>
  )
}
