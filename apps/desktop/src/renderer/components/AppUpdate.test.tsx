// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { AppUpdateState } from '../../shared/ipc-types'
import { setLocale } from '../i18n'
import { AppUpdateBadge, AppUpdateRow } from './AppUpdate'

const idle: AppUpdateState = { supported: true, phase: 'idle', version: null, notes: '', error: null, updatedTo: null }
const ready: AppUpdateState = { ...idle, phase: 'ready', version: '0.8.0', notes: '修了几处' }
let emit: (state: AppUpdateState) => void
const restart = vi.fn()
const check = vi.fn()
const dismissUpdated = vi.fn()
let runs: { status: string }[]
function install(state: AppUpdateState) {
  Object.assign(window, { agent24: {
    appUpdate: { status: async () => state, check, restart, dismissUpdated, onChange: (cb: typeof emit) => { emit = cb; return () => {} } },
    backendProxy: async () => ({ ok: true, status: 200, data: { runs } }),
  } })
}
beforeEach(() => { setLocale('zh'); runs = []; restart.mockReset().mockResolvedValue(true); check.mockReset(); dismissUpdated.mockReset().mockResolvedValue(undefined) })

describe('an update that is ready', () => {
  it('is offered, and restarts only on 「重启并更新」', async () => {
    install(idle)
    render(<AppUpdateBadge />)
    await act(async () => {})
    expect(screen.queryByRole('button')).toBeNull()
    act(() => emit(ready))
    fireEvent.click(screen.getByRole('button', { name: '更新到 0.8.0' }))
    expect(screen.getByText('修了几处')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '稍后' }))
    expect(restart).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '更新到 0.8.0' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '重启并更新' })) })
    expect(restart).toHaveBeenCalledOnce()
    expect(screen.getByRole('button', { name: '正在重启…' })).toBeDisabled()
  })
  it('says when tasks are running', async () => {
    runs = [{ status: 'running' }, { status: 'completed' }]
    install(ready)
    render(<AppUpdateBadge />)
    fireEvent.click(await screen.findByRole('button', { name: '更新到 0.8.0' }))
    expect(await screen.findByText('有 1 个任务在跑，重启可能会中断它们。')).toBeInTheDocument()
  })
  it('after it, says what it was updated to until dismissed', async () => {
    install({ ...idle, updatedTo: '0.8.0' })
    render(<AppUpdateBadge />)
    expect(await screen.findByText('已更新到 0.8.0')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '知道了' }))
    expect(dismissUpdated).toHaveBeenCalledOnce()
  })
})

describe('the row in About', () => {
  it('checks on request and says why an update was not installed', async () => {
    install({ ...idle, phase: 'failed', error: 'signature_mismatch' })
    render(<AppUpdateRow />)
    expect(await screen.findByText('新版本的签名和现在的不一致，没有安装。')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '检查更新' }))
    expect(check).toHaveBeenCalledOnce()
  })
  it('is not there where the app cannot update itself', async () => {
    install({ ...idle, supported: false })
    const { container } = render(<AppUpdateRow />)
    await waitFor(() => {})
    expect(container).toBeEmptyDOMElement()
  })
})
