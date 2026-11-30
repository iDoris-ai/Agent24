// @vitest-environment jsdom
import { fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { setLocale } from '../../i18n'
import { ConfirmDialog } from './ConfirmDialog'
import { warnedText } from './Note'

// P3-A: the delete questions moved from window.confirm to ui/'s Dialog; the
// outcome is the same: only 「删除」 runs the action.
describe('ConfirmDialog', () => {
  beforeEach(() => setLocale('zh'))
  const show = () => {
    const onConfirm = vi.fn()
    const onDone = vi.fn()
    render(<ConfirmDialog ask={{ title: '删除对话', message: '删除对话「周报」？删除后不能恢复。', confirmLabel: '删除', onConfirm }} onDone={onDone} />)
    return { onConfirm, onDone }
  }

  it('runs the action only on its red 「删除」', () => {
    const { onConfirm, onDone } = show()
    expect(screen.getByRole('dialog', { name: '删除对话' })).toHaveTextContent('删除对话「周报」？删除后不能恢复。')
    const del = screen.getByRole('button', { name: '删除' })
    expect(del).toHaveClass('ui-button--danger')
    fireEvent.click(del)
    expect(onConfirm).toHaveBeenCalledTimes(1)
    expect(onDone).toHaveBeenCalledTimes(1)
  })

  it.each([
    ['取消', () => fireEvent.click(screen.getByRole('button', { name: '取消' }))],
    ['关闭', () => fireEvent.click(screen.getByRole('button', { name: '关闭' }))],
    ['Esc', () => fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })],
  ])('%s closes it and runs nothing', (_name, close) => {
    const { onConfirm, onDone } = show()
    close()
    expect(onDone).toHaveBeenCalledTimes(1)
    expect(onConfirm).not.toHaveBeenCalled()
  })

  it('opens with the focus on the dialog, not on 「删除」', () => {
    show()
    expect(document.activeElement).toBe(screen.getByRole('dialog'))
    expect(document.activeElement).not.toBe(screen.getByRole('button', { name: '删除' }))
  })
})

describe('warnedText', () => {
  it('reads a reply saved with the old 「⚠️ 」 as a warning without it', () => {
    expect(warnedText('⚠️ 回答失败：x')).toBe('回答失败：x')
    expect(warnedText('好的。')).toBeNull()
  })
})
