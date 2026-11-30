// The shell's side columns. A page puts its own content in one through a
// portal, so the content keeps the page's state: the right column holds what
// the page says about itself; on Settings the left one holds its sections;
// `top` is the topbar title, where a page can show its own path instead.
// With no shell around it (a page rendered by itself) the content stays in
// the page, so nothing is lost.
import { createContext, useContext, type ReactNode } from 'react'
import { createPortal } from 'react-dom'

export const ColumnsContext = createContext<{ left: HTMLElement | null; right: HTMLElement | null; top?: HTMLElement | null } | null>(null)

export function InColumn({ side, children }: { side: 'left' | 'right' | 'top'; children: ReactNode }) {
  const columns = useContext(ColumnsContext)
  if (!columns) return <>{children}</>
  const host = columns[side] ?? null
  return host ? createPortal(children, host) : null
}

export function ColumnSection({ title, children }: { title: string; children: ReactNode }) {
  return <section className="column-section"><h3>{title}</h3>{children}</section>
}

export function ColumnFacts({ rows }: { rows: ReadonlyArray<readonly [string, ReactNode]> }) {
  return <dl className="column-facts">{rows.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>
}
