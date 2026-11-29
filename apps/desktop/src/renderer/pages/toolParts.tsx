// P3-C: the pieces the capability and tool pages share (docs/ui/glass caps, sched,
// mem, voice, models, modules): a group title with one line under it, a notice
// line with an icon, a loading line and a progress bar. Display only; the
// pages keep their own state, text and controls. Styles in tools.css.

import type { ReactNode } from 'react'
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

// 提示条合进了 ui/ 的 Notice（P4），这里保留原名。
export { Notice as ToolNotice, type NoticeTone as ToolNoticeTone } from '../ui'

export function ToolLoading({ children, role = 'status' }: { children: ReactNode; role?: 'status' }) {
  return <p role={role} className="tl-loading">{children}</p>
}

/** `ratio` between 0 and 1; null draws the moving bar for an unknown total. */
export function ToolProgress({ ratio }: { ratio: number | null }) {
  if (ratio === null) return <progress className="tl-progress" aria-hidden="true" />
  return <progress className="tl-progress" aria-hidden="true" max={1} value={Math.max(0, Math.min(1, ratio))} />
}
