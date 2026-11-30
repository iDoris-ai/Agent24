// @vitest-environment jsdom
import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { Badge, Button, Card, ConfirmDialog, Dialog, EmptyState, ErrorNotice, IconButton, ListRow, MenuButton, Notice, PageHeader, SegmentedTabs, Select, Switch, Tabs, TextArea, TextField } from './index'
import { embedRect, onModalChange } from './modal'

describe('shared UI components', () => {
  it('renders and activates Button variants', () => {
    const click = vi.fn()
    render(<Button variant="primary" onClick={click}>Save</Button>)
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(click).toHaveBeenCalledOnce()
  })
  it('requires an accessible name on IconButton', () => {
    render(<IconButton aria-label="Close">×</IconButton>)
    expect(screen.getByRole('button', { name: 'Close' })).toBeTruthy()
  })
  it('associates TextField labels and errors', () => {
    render(<TextField label="Email" error="Enter an email" />)
    expect(screen.getByLabelText('Email').getAttribute('aria-invalid')).toBe('true')
    expect(screen.getByText('Enter an email')).toBeTruthy()
  })
  it('associates TextArea labels', () => { render(<TextArea label="Notes" />); expect(screen.getByLabelText('Notes')).toBeTruthy() })
  it('associates Select labels', () => { render(<Select label="Choice"><option>One</option></Select>); expect(screen.getByLabelText('Choice')).toBeTruthy() })
  it('renders Card heading and actions', () => { render(<Card title="Title" actions={<button>Manage</button>}>Body</Card>); expect(screen.getByRole('heading', { name: 'Title' })).toBeTruthy(); expect(screen.getByRole('button', { name: 'Manage' })).toBeTruthy() })
  it('exposes SegmentedTabs semantics and changes selection', () => {
    const change = vi.fn()
    render(<SegmentedTabs label="View" value="one" onChange={change} tabs={[{ value: 'one', label: 'One' }, { value: 'two', label: 'Two' }]} />)
    expect(screen.getByRole('tab', { name: 'One' }).getAttribute('aria-selected')).toBe('true')
    fireEvent.click(screen.getByRole('tab', { name: 'Two' }))
    expect(change).toHaveBeenCalledWith('two')
  })
  it('renders Badge tone text', () => { render(<Badge tone="success">Ready</Badge>); expect(screen.getByText('Ready')).toBeTruthy() })
  it('renders EmptyState action', () => { render(<EmptyState description="Nothing here" action={<button>Create</button>} />); expect(screen.getByRole('button', { name: 'Create' })).toBeTruthy() })
  it('shows concise ErrorNotice and invokes retry, with details collapsed', () => {
    const retry = vi.fn()
    render(<ErrorNotice message="Try again" actionLabel="Retry" detailsLabel="Details" onAction={retry} details="raw stack" />)
    expect(screen.getByRole('alert').textContent).toContain('Try again')
    expect(screen.getByText('raw stack').closest('details')?.open).toBe(false)
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(retry).toHaveBeenCalledOnce()
    fireEvent.click(screen.getByText('Details'))
    expect(screen.getByText('raw stack')).toBeTruthy()
  })
  it('renders PageHeader title, subtitle, and actions', () => { render(<PageHeader title="Home" subtitle="Welcome" actions={<button>New</button>} />); expect(screen.getByRole('heading', { name: 'Home' })).toBeTruthy(); expect(screen.getByText('Welcome')).toBeTruthy(); expect(screen.getByRole('button', { name: 'New' })).toBeTruthy() })
  it('Tabs marks the current tab and changes it', () => {
    const change = vi.fn()
    render(<Tabs label="Sections" value="a" onChange={change} tabs={[{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }]} />)
    expect(screen.getByRole('tab', { name: 'A' }).getAttribute('aria-selected')).toBe('true')
    fireEvent.click(screen.getByRole('tab', { name: 'B' }))
    expect(change).toHaveBeenCalledWith('b')
  })
  it('Switch toggles its checked state', () => {
    const change = vi.fn()
    render(<Switch label="Dark" checked={false} onChange={change} />)
    expect(screen.getByRole('switch', { name: 'Dark' }).getAttribute('aria-checked')).toBe('false')
    fireEvent.click(screen.getByRole('switch', { name: 'Dark' }))
    expect(change).toHaveBeenCalledWith(true)
  })
  it('ListRow shows title, description and actions', () => {
    render(<ListRow title="Model" description="Loaded" actions={<button>Open</button>} />)
    expect(screen.getByText('Model')).toBeTruthy(); expect(screen.getByText('Loaded')).toBeTruthy(); expect(screen.getByRole('button', { name: 'Open' })).toBeTruthy()
  })
  it('Dialog is labelled and closes on Escape and the close button', () => {
    const close = vi.fn()
    render(<Dialog title="Delete?" closeLabel="Close" onClose={close} actions={<button>Delete</button>}>Body</Dialog>)
    const dialog = screen.getByRole('dialog', { name: 'Delete?' })
    fireEvent.keyDown(dialog, { key: 'Escape' })
    fireEvent.click(screen.getByRole('button', { name: 'Close' }))
    expect(close).toHaveBeenCalledTimes(2)
  })
  it('opens MenuButton, moves with arrows, closes on Esc and runs a chosen item', () => {
    const pick = vi.fn()
    render(<MenuButton label="More" sections={[{ items: [{ label: 'One', onSelect: pick }, { label: 'Off', onSelect: pick, disabled: true }] }, { label: 'Group', items: [{ label: 'Two', onSelect: pick }] }]} />)
    const button = screen.getByRole('button', { name: 'More' })
    expect(button.getAttribute('aria-expanded')).toBe('false')
    fireEvent.click(button)
    expect(screen.getByRole('menuitem', { name: 'One' })).toHaveFocus()
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'One' }), { key: 'ArrowDown' })
    expect(screen.getByRole('menuitem', { name: 'Two' })).toHaveFocus()
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Two' }), { key: 'Escape' })
    expect(screen.queryByRole('menu')).toBeNull()
    expect(button).toHaveFocus()
    expect(pick).not.toHaveBeenCalled()
    fireEvent.click(button)
    fireEvent.click(screen.getByRole('menuitem', { name: 'Two' }))
    expect(pick).toHaveBeenCalledOnce()
    expect(screen.queryByRole('menu')).toBeNull()
  })
  it('Dialog gives focus back to where it was when it closes', () => {
    function Host({ open }: { open: boolean }) {
      return <><button>Opener</button>{open && <Dialog title="T" closeLabel="Close" onClose={() => {}}>Body</Dialog>}</>
    }
    const { rerender } = render(<Host open={false} />)
    screen.getByRole('button', { name: 'Opener' }).focus()
    rerender(<Host open />)
    expect(screen.getByRole('dialog')).toHaveFocus()
    rerender(<Host open={false} />)
    expect(screen.getByRole('button', { name: 'Opener' })).toHaveFocus()
  })
  it('Dialog keeps the keyboard inside: background inert, Tab wraps, Escape works wherever focus is', () => {
    const close = vi.fn()
    const page = <><button>Behind</button><Dialog title="T" closeLabel="Close" onClose={close} actions={<button>Delete</button>}>Body</Dialog></>
    const { rerender } = render(page)
    const behind = screen.getByText('Behind')
    expect(behind.inert).toBe(true)
    behind.focus()
    expect(screen.getByRole('dialog')).toHaveFocus()
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Tab', shiftKey: true })
    expect(screen.getByRole('button', { name: 'Delete' })).toHaveFocus()
    fireEvent.keyDown(screen.getByRole('button', { name: 'Delete' }), { key: 'Tab' })
    expect(screen.getByRole('button', { name: 'Close' })).toHaveFocus()
    ;(document.activeElement as HTMLElement).blur()
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(close).toHaveBeenCalledOnce()
    rerender(<><button>Behind</button></>)
    expect(behind.inert).toBeFalsy()
  })
  it('two dialogs closed in the order they opened leave nothing inert', () => {
    const one = <Dialog key="1" title="One" closeLabel="Close" onClose={() => {}}>1</Dialog>
    const two = <Dialog key="2" title="Two" closeLabel="Close" onClose={() => {}}>2</Dialog>
    const page = (first: boolean, second: boolean) => <><button>Behind</button>{first && one}{second && two}</>
    const { rerender } = render(page(true, false))
    rerender(page(true, true))
    rerender(page(false, true))
    expect(screen.getByText('Behind').inert).toBe(true)
    expect(screen.getByRole('dialog', { name: 'Two' })).toHaveFocus()
    rerender(page(false, false))
    expect(screen.getByText('Behind').inert).toBeFalsy()
  })
  it('an open Dialog moves embedded native views out of the window and back, at the same size', () => {
    const el = document.createElement('div')
    el.getBoundingClientRect = () => ({ x: 236, y: 50, width: 800, height: 600 }) as DOMRect
    const seen: number[] = []
    const off = onModalChange(() => seen.push(embedRect(el).x))
    const { unmount } = render(<Dialog title="T" closeLabel="Close" onClose={() => {}}>Body</Dialog>)
    expect(embedRect(el)).toMatchObject({ y: 50, width: 800, height: 600 })
    unmount()
    off()
    expect(seen).toEqual([20236, 236])
  })
  it('ConfirmDialog runs only on its confirm button, and cannot be closed while busy', () => {
    const cancel = vi.fn(); const confirm = vi.fn()
    const { rerender } = render(<ConfirmDialog title="Delete?" message="Gone for good." confirmLabel="Delete" cancelLabel="Cancel" closeLabel="Close" onCancel={cancel} onConfirm={confirm} />)
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(cancel).toHaveBeenCalledTimes(2)
    expect(confirm).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }))
    expect(confirm).toHaveBeenCalledOnce()
    rerender(<ConfirmDialog busy title="Delete?" message="Gone for good." confirmLabel="Delete" cancelLabel="Cancel" closeLabel="Close" onCancel={cancel} onConfirm={confirm} />)
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
    expect(cancel).toHaveBeenCalledTimes(2)
    expect(screen.getByRole('button', { name: 'Delete' })).toBeDisabled()
  })
  it('Notice shows its icon, text and action', () => {
    render(<Notice tone="warning" role="status" action={<button>Retry</button>}>Restart needed</Notice>)
    expect(screen.getByRole('status')).toHaveClass('ui-notice--warning')
    expect(screen.getByRole('status')).toHaveTextContent('Restart needed')
    expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy()
  })
})
