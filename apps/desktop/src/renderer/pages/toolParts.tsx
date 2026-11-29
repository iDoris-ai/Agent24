// P3-C: the pieces the capability and tool pages share (docs/ui/glass caps, sched,
// mem, voice, models, modules): a group title with one line under it, a notice
// line with an icon, a loading line and a progress bar. Display only; the
// pages keep their own state, text and controls. Styles in tools.css.

import type { ReactNode } from 'react'
import { Icon, type IconName } from '../components/Icon'
import './tools.css'

export function ToolGroup({ title, titleId, description, actions, children, className = '', labelled = true, role }: {
  title: ReactNode
  titleId?: string
  description?: ReactNode
  actions?: ReactNode
  children: ReactNode
  className?: string
  /** The section is named by its title. */
  labelled?: boolean
  role?: 'region'
}) {
  return (
    <section role={role} className={`tl-group ${className}`.trim()} aria-labelledby={labelled && titleId ? titleId : undefined}>
      <div className="tl-group-head">
        <div>
          <h2 className="tl-group-title" id={titleId}>{title}</h2>
          {description != null && <p className="tl-group-desc">{description}</p>}
        </div>
        {actions}
      </div>
      {children}
    </section>
  )
}

export type ToolNoticeTone = 'info' | 'success' | 'warning' | 'danger'
const NOTICE_ICON: Record<ToolNoticeTone, IconName> = { info: 'info', success: 'checkCircle', warning: 'warning', danger: 'error' }

/** One line with an icon; `danger` looks like ui/'s ErrorNotice for an error without an action of its own. */
export function ToolNotice({ tone = 'info', icon, role, action, children, className = '' }: {
  tone?: ToolNoticeTone
  icon?: IconName
  role?: 'status' | 'alert' | 'note'
  action?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <div role={role} className={`tl-notice tl-notice--${tone} ${className}`.trim()}>
      <Icon name={icon ?? NOTICE_ICON[tone]} />
      <div className="tl-notice-body">{children}</div>
      {action != null && <div className="tl-notice-action">{action}</div>}
    </div>
  )
}

export function ToolLoading({ children, role = 'status' }: { children: ReactNode; role?: 'status' }) {
  return <p role={role} className="tl-loading">{children}</p>
}

/** `ratio` between 0 and 1; null draws the moving bar for an unknown total. */
export function ToolProgress({ ratio }: { ratio: number | null }) {
  if (ratio === null) return <span className="tl-progress tl-progress--indeterminate" aria-hidden="true"><span /></span>
  const pct = Math.max(0, Math.min(1, ratio)) * 100
  // Width is computed from the live progress; it is the one inline style here.
  return <span className="tl-progress" aria-hidden="true"><span style={{ width: `${pct}%` }} /></span>
}
