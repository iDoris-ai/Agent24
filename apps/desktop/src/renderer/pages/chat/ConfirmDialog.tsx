// P3-A: the delete questions of the history list and the right column, in
// ui/'s ConfirmDialog instead of window.confirm. Same outcome: the action runs only
// on 「删除」; 「取消」, Esc, the close button or a click outside run nothing.
// Focus starts on the dialog itself, never on the red button, and goes back
// to where it was when the dialog closes (ui/'s Dialog does that).

import { Button, ConfirmDialog as UiConfirmDialog, Dialog } from '../../ui'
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
  return (
    <UiConfirmDialog title={ask.title} message={ask.message} confirmLabel={ask.confirmLabel}
      cancelLabel={t('dialog.cancel')} closeLabel={t('dialog.close')} messageClassName="chat-confirm-text"
      onCancel={onDone} onConfirm={() => { onDone(); ask.onConfirm() }} />
  )
}

/** P4: what used to be a window.alert after a delete: one sentence and 「关闭」. */
export function TellDialog({ message, onDone }: { message: string; onDone: () => void }) {
  const t = useT(chatMessages)
  return (
    <Dialog title={t('dialog.notDeletedTitle')} closeLabel={t('dialog.close')} onClose={onDone}
      actions={<Button type="button" onClick={onDone}>{t('dialog.close')}</Button>}>
      <p className="chat-confirm-text">{message}</p>
    </Dialog>
  )
}
