import { useEffect, useId, useRef, useState, type ButtonHTMLAttributes, type KeyboardEvent, type InputHTMLAttributes, type ReactNode, type SelectHTMLAttributes, type TextareaHTMLAttributes } from 'react'
import { Icon, type IconName } from '../components/Icon'
import './ui.css'

// 基础件。样式在 ui.css，旧类名（.btn、.tag、.tool-btn…）和这里的组件是同一套外观。

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & { variant?: 'primary' | 'secondary' | 'ghost' | 'danger'; size?: 'sm' | 'md' }
export function Button({ variant = 'secondary', size = 'md', className = '', ...props }: ButtonProps) {
  return <button {...props} className={`ui-button ui-button--${variant} ui-button--${size} ${className}`.trim()} />
}

type IconButtonProps = ButtonProps & { 'aria-label': string }
export function IconButton(props: IconButtonProps) { return <Button {...props} className={`ui-icon-button ${props.className ?? ''}`} /> }

type FieldProps = { label: string; hint?: string; error?: string; id?: string }
export function TextField({ label, hint, error, id, ...props }: FieldProps & InputHTMLAttributes<HTMLInputElement>) {
  const fieldId = id ?? `field-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`
  const helpId = `${fieldId}-help`
  return <div className="ui-field"><label htmlFor={fieldId}>{label}</label><input {...props} id={fieldId} aria-invalid={error ? true : props['aria-invalid']} aria-describedby={hint || error ? helpId : props['aria-describedby']} />{(hint || error) && <small id={helpId} className={error ? 'ui-field-error' : 'ui-field-hint'}>{error ?? hint}</small>}</div>
}
export function TextArea({ label, hint, error, id, ...props }: FieldProps & TextareaHTMLAttributes<HTMLTextAreaElement>) {
  const fieldId = id ?? `field-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`
  const helpId = `${fieldId}-help`
  return <div className="ui-field"><label htmlFor={fieldId}>{label}</label><textarea {...props} id={fieldId} aria-invalid={error ? true : props['aria-invalid']} aria-describedby={hint || error ? helpId : props['aria-describedby']} />{(hint || error) && <small id={helpId} className={error ? 'ui-field-error' : 'ui-field-hint'}>{error ?? hint}</small>}</div>
}
export function Select({ label, hint, error, id, children, ...props }: FieldProps & SelectHTMLAttributes<HTMLSelectElement>) {
  const fieldId = id ?? `field-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`
  const helpId = `${fieldId}-help`
  return <div className="ui-field"><label htmlFor={fieldId}>{label}</label><select {...props} id={fieldId} aria-invalid={error ? true : props['aria-invalid']} aria-describedby={hint || error ? helpId : props['aria-describedby']}>{children}</select>{(hint || error) && <small id={helpId} className={error ? 'ui-field-error' : 'ui-field-hint'}>{error ?? hint}</small>}</div>
}

export function Card({ title, actions, children, className = '' }: { title?: ReactNode; actions?: ReactNode; children: ReactNode; className?: string }) {
  return <section className={`ui-card ${className}`.trim()}>{(title || actions) && <header className="ui-card-header">{title && <h2>{title}</h2>}{actions && <div className="ui-card-actions">{actions}</div>}</header>}{children}</section>
}
export function SegmentedTabs({ tabs, value, onChange, label }: { tabs: Array<{ value: string; label: string }>; value: string; onChange: (value: string) => void; label: string }) {
  return <div className="ui-segmented" role="tablist" aria-label={label}>{tabs.map((tab) => <button key={tab.value} type="button" role="tab" aria-selected={value === tab.value} onClick={() => onChange(tab.value)}>{tab.label}</button>)}</div>
}
export function Badge({ tone = 'neutral', children }: { tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger'; children: ReactNode }) { return <span className={`ui-badge ui-badge--${tone}`}>{children}</span> }
export function EmptyState({ description, action }: { description: string; action?: ReactNode }) { return <div className="ui-empty"><p>{description}</p>{action}</div> }
export function ErrorNotice({ message, actionLabel, detailsLabel = 'Details', onAction, details, className = '' }: { message: string; actionLabel: string; detailsLabel?: string; onAction: () => void; details?: ReactNode; className?: string }) {
  return <div className={`ui-error-notice ${className}`.trim()} role="alert"><Icon name="warning" /><p>{message}</p><Button type="button" variant="secondary" size="sm" onClick={onAction}>{actionLabel}</Button>{details != null && <details><summary>{detailsLabel}</summary><pre>{details}</pre></details>}</div>
}
// 提示条：图标加一句话，右边可放动作；danger 和 ErrorNotice 同一个外观，用于没有自己动作的错误。
// 设置页的 SettingsNotice、工具页的 ToolNotice 都是它。
export type NoticeTone = 'info' | 'success' | 'warning' | 'danger'
const NOTICE_ICON: Record<NoticeTone, IconName> = { info: 'info', success: 'checkCircle', warning: 'warning', danger: 'error' }
export function Notice({ tone = 'info', icon, role, action, children, className = '' }: {
  tone?: NoticeTone
  icon?: IconName
  role?: 'status' | 'alert' | 'note'
  action?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <div role={role} className={`ui-notice ui-notice--${tone} ${className}`.trim()}>
      <Icon name={icon ?? NOTICE_ICON[tone]} />
      <div className="ui-notice-body">{children}</div>
      {action != null && <div className="ui-notice-action">{action}</div>}
    </div>
  )
}
export function PageHeader({ title, subtitle, actions }: { title: string; subtitle?: string; actions?: ReactNode }) {
  return <header className="ui-page-header"><div><h1>{title}</h1>{subtitle && <p>{subtitle}</p>}</div>{actions && <div className="ui-page-header-actions">{actions}</div>}</header>
}

// 分区标签：当前项正文色加 2px 下划线。两三个视图之间切换用 SegmentedTabs。
export function Tabs({ tabs, value, onChange, label }: { tabs: Array<{ value: string; label: string }>; value: string; onChange: (value: string) => void; label: string }) {
  return <div className="ui-tabs" role="tablist" aria-label={label}>{tabs.map((tab) => <button key={tab.value} type="button" role="tab" aria-selected={value === tab.value} onClick={() => onChange(tab.value)}>{tab.label}</button>)}</div>
}

// 开关：开启态正文色，不用金色。
export function Switch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (checked: boolean) => void; label: string; disabled?: boolean }) {
  return <button type="button" role="switch" className="ui-switch" aria-checked={checked} aria-label={label} disabled={disabled} onClick={() => onChange(!checked)}><span className="ui-switch-knob" /></button>
}

// 列表行：标题、说明，右边放动作。
export function ListRow({ title, description, actions, className = '' }: { title: ReactNode; description?: ReactNode; actions?: ReactNode; className?: string }) {
  return <div className={`ui-list-row ${className}`.trim()}><div className="ui-list-row-main"><span className="ui-list-row-title">{title}</span>{description != null && <span className="ui-list-row-desc">{description}</span>}</div>{actions != null && <div className="ui-list-row-actions">{actions}</div>}</div>
}

// 对话框：遮罩加卡片，Esc 或点遮罩关闭。按钮组里最多一个主要按钮。
// 打开时焦点在面板上，关上后回到打开前的位置（那个元素还在的话）。
export function Dialog({ title, children, actions, onClose, closeLabel }: { title: ReactNode; children: ReactNode; actions?: ReactNode; onClose: () => void; closeLabel: string }) {
  const titleId = useId()
  const panel = useRef<HTMLDivElement>(null)
  const [back] = useState(() => document.activeElement)
  useEffect(() => { panel.current?.focus() }, [])
  useEffect(() => () => {
    if (back instanceof HTMLElement && back.isConnected) back.focus()
  }, [back])
  return (
    <div className="ui-dialog-backdrop" onMouseDown={(event) => { if (event.target === event.currentTarget) onClose() }}>
      <div ref={panel} className="ui-dialog" role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1}
        onKeyDown={(event) => { if (event.key === 'Escape') { event.stopPropagation(); onClose() } }}>
        <header className="ui-dialog-header"><h2 id={titleId}>{title}</h2><IconButton aria-label={closeLabel} variant="ghost" size="sm" onClick={onClose}><Icon name="close" /></IconButton></header>
        <div className="ui-dialog-body">{children}</div>
        {actions != null && <footer className="ui-dialog-actions">{actions}</footer>}
      </div>
    </div>
  )
}

// 确认对话框：一句话加「取消」和红色描边的确认。只有点确认才执行；取消、关闭、Esc、点遮罩都不执行。
// 焦点先在对话框上，不在危险按钮上。busy 时两个按钮都禁用，也不能关。
export function ConfirmDialog({ title, message, confirmLabel, cancelLabel, closeLabel, busy = false, onCancel, onConfirm, messageClassName }: {
  title: ReactNode
  message: ReactNode
  confirmLabel: string
  cancelLabel: string
  closeLabel: string
  busy?: boolean
  onCancel: () => void
  onConfirm: () => void
  messageClassName?: string
}) {
  return (
    <Dialog title={title} closeLabel={closeLabel} onClose={() => { if (!busy) onCancel() }}
      actions={<>
        <Button type="button" variant="ghost" disabled={busy} onClick={onCancel}>{cancelLabel}</Button>
        <Button type="button" variant="danger" disabled={busy} onClick={onConfirm}>{confirmLabel}</Button>
      </>}>
      <p className={messageClassName}>{message}</p>
    </Dialog>
  )
}

// 菜单：一个按钮加一张弹出的项目表。Esc 关闭并把焦点还给按钮，上下方向键、Home、End 在项目间移动，
// Tab 或点到别处时关闭。选中一项先关菜单再执行。项目可按 sections 分组（组间一条细线，组名只给读屏）。
export type MenuItem = { label: string; onSelect: () => void; disabled?: boolean }
export type MenuSection = { label?: string; items: MenuItem[] }
export function MenuButton({ label, sections, children, variant = 'secondary', size = 'md', className = '' }: {
  label: string
  sections: MenuSection[]
  /** 按钮上显示的内容，默认是 label 加向下箭头。 */
  children?: ReactNode
  variant?: ButtonProps['variant']
  size?: ButtonProps['size']
  className?: string
}) {
  const [open, setOpen] = useState(false)
  const menuId = useId()
  const wrap = useRef<HTMLDivElement>(null)
  const button = useRef<HTMLButtonElement>(null)
  const menu = useRef<HTMLDivElement>(null)
  const items = () => Array.from(menu.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)') ?? [])
  useEffect(() => {
    if (!open) return
    items()[0]?.focus()
    const away = (event: MouseEvent) => { if (!wrap.current?.contains(event.target as Node)) setOpen(false) }
    document.addEventListener('mousedown', away)
    return () => document.removeEventListener('mousedown', away)
  }, [open])
  const close = (refocus: boolean) => { setOpen(false); if (refocus) button.current?.focus() }
  const onKeyDown = (event: KeyboardEvent) => {
    const list = items()
    const at = list.indexOf(document.activeElement as HTMLButtonElement)
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); close(true) }
    else if (event.key === 'Tab') setOpen(false)
    else if (event.key === 'ArrowDown') { event.preventDefault(); list[(at + 1) % list.length]?.focus() }
    else if (event.key === 'ArrowUp') { event.preventDefault(); list[(at - 1 + list.length) % list.length]?.focus() }
    else if (event.key === 'Home') { event.preventDefault(); list[0]?.focus() }
    else if (event.key === 'End') { event.preventDefault(); list[list.length - 1]?.focus() }
  }
  return (
    <div ref={wrap} className={`ui-menu-wrap ${className}`.trim()} onKeyDown={open ? onKeyDown : undefined}>
      <button ref={button} type="button" className={`ui-button ui-button--${variant} ui-button--${size}`} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? menuId : undefined}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={(event) => { if (!open && event.key === 'ArrowDown') { event.preventDefault(); setOpen(true) } }}>
        {children ?? <>{label}<Icon name="chevronDown" size={14} /></>}
      </button>
      {open && (
        <div ref={menu} id={menuId} className="ui-menu" role="menu" aria-label={label}>
          {sections.filter((s) => s.items.length > 0).map((section, i) => (
            <div key={i} className="ui-menu-section" role="group" aria-label={section.label}>
              {section.items.map((item) => (
                <button key={item.label} type="button" role="menuitem" className="ui-menu-item" disabled={item.disabled}
                  onClick={() => { close(true); item.onSelect() }}>{item.label}</button>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
