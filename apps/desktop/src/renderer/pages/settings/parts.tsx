// P3-D: what every settings section is made of (docs/ui/glass, 设置): a group
// title (11/600), then one card holding several rows split by thin lines. A row
// is a title and a hint on the left, its control on the right. Notices are one
// line with an icon under a card. Display only: the controls inside are the
// section's own.

import { forwardRef, type HTMLAttributes, type ReactNode } from 'react'
import './settings.css'

export function SettingsGroup({ title, titleId, description, children, className = '', labelled = true }: {
  title: ReactNode
  titleId?: string
  description?: ReactNode
  children: ReactNode
  className?: string
  /** The section is named by its title (the old `aria-labelledby`). */
  labelled?: boolean
}) {
  return (
    <section className={`set-group ${className}`.trim()} aria-labelledby={labelled && titleId ? titleId : undefined}>
      <h3 className="set-group-title" id={titleId}>{title}</h3>
      {description != null && <div className="set-group-desc">{description}</div>}
      {children}
    </section>
  )
}

export function SettingsCard({ children, className = '' }: { children: ReactNode; className?: string }) {
  return <div className={`set-card ${className}`.trim()}>{children}</div>
}

type RowProps = Omit<HTMLAttributes<HTMLDivElement>, 'title'> & {
  title?: ReactNode
  /** The title is the label of this control. */
  htmlFor?: string
  /** The title's id, for a control named by `aria-labelledby`. */
  titleId?: string
  hint?: ReactNode
  /** More lines under the hint (status, a link). */
  detail?: ReactNode
  control?: ReactNode
  /** Textareas and long inputs go under the title instead of beside it. */
  stacked?: boolean
}

export const SettingRow = forwardRef<HTMLDivElement, RowProps>(function SettingRow(
  { title, htmlFor, titleId, hint, detail, control, stacked = false, className = '', children, ...rest }, ref) {
  const heading = title == null ? null
    : htmlFor ? <label className="set-row-title" htmlFor={htmlFor} id={titleId}>{title}</label>
      : <span className="set-row-title" id={titleId}>{title}</span>
  return (
    <div ref={ref} {...rest} className={`set-row${stacked ? ' set-row--stacked' : ''} ${className}`.trim()}>
      {(heading || hint != null || detail != null || children != null) && (
        <div className="set-row-main">
          {heading}
          {hint != null && <div className="set-row-hint">{hint}</div>}
          {detail}
          {children}
        </div>
      )}
      {control != null && <div className="set-row-control">{control}</div>}
    </div>
  )
})

// 提示条合进了 ui/ 的 Notice（P4），这里保留原名。
export { Notice as SettingsNotice, type NoticeTone } from '../../ui'
