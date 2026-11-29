// P3-A: a line the App says under a reply or on a card (not the model's words):
// a line icon and the text. `warning` replaced the warning emoji the texts used to
// start with; `danger` is a warning whose text is the error colour too.

import type { ReactNode } from 'react'
import { Icon, type IconName } from '../../components/Icon'

export type NoteTone = 'plain' | 'info' | 'warning' | 'danger'
const ICONS: Record<NoteTone, IconName | null> = { plain: null, info: 'info', warning: 'warning', danger: 'warning' }

export function Note({ tone = 'plain', role, className = '', children }: {
  tone?: NoteTone
  role?: 'note' | 'alert' | 'status'
  className?: string
  children: ReactNode
}) {
  const icon = ICONS[tone]
  return (
    <div role={role} className={`chat-note chat-note--${tone} ${className}`.trim()}>
      {icon && <Icon name={icon} size={14} />}
      <span>{children}</span>
    </div>
  )
}

/** A reply saved before P3-A keeps its leading warning emoji in the history: shown as the
 *  warning line it is, without the emoji. Display only. */
const OLD_WARNING = /^\u26a0\ufe0f?\s*/
export function warnedText(content: string): string | null {
  return OLD_WARNING.test(content) ? content.replace(OLD_WARNING, '') : null
}
