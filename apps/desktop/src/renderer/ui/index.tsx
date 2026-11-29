import { useEffect, useId, useRef, type ButtonHTMLAttributes, type InputHTMLAttributes, type ReactNode, type SelectHTMLAttributes, type TextareaHTMLAttributes } from 'react'
import { Icon } from '../components/Icon'
import './ui.css'

// 基础件。样式在 ui.css，旧类名（.btn、.tag、.settings-switch…）和这里的组件是同一套外观。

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
export function Dialog({ title, children, actions, onClose, closeLabel }: { title: ReactNode; children: ReactNode; actions?: ReactNode; onClose: () => void; closeLabel: string }) {
  const titleId = useId()
  const panel = useRef<HTMLDivElement>(null)
  useEffect(() => { panel.current?.focus() }, [])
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
