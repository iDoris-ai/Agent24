// P3-A: the delete questions of the history list and the right column, in
// ui/'s Dialog instead of window.confirm. Same outcome: the action runs only
// on 「删除」; 「取消」, Esc, the close button or a click outside run nothing.
// Focus starts on the dialog itself, never on the red button, and goes back
// to where it was when the dialog closes.

import { useEffect, useState } from 'react'
import { Button, Dialog } from '../../ui'
import { useT } from '../../i18n'
import { chatMessages } from '../Chat.i18n'

export interface ConfirmAsk {
  title: string
  message: string
  confirmLabel: string
  onConfirm: () => void
}

export function ConfirmDialog({ ask, onDone }: { ask: ConfirmAsk; onDone: () => void }) {
  const t = useT(chatMessages)
  const [back] = useState(() => document.activeElement)
  useEffect(() => () => {
    if (back instanceof HTMLElement && back.isConnected) back.focus()
  }, [back])
  return (
    <Dialog title={ask.title} closeLabel={t('dialog.close')} onClose={onDone}
      actions={<>
        <Button type="button" variant="ghost" onClick={onDone}>{t('dialog.cancel')}</Button>
        <Button type="button" variant="danger" onClick={() => { onDone(); ask.onConfirm() }}>{ask.confirmLabel}</Button>
      </>}>
      <p className="chat-confirm-text">{ask.message}</p>
    </Dialog>
  )
}
