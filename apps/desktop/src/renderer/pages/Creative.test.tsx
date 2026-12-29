// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import CreativePage, { failureKey } from './Creative'
import { creativeMessages } from './Creative.i18n'
import { setLocale } from '../i18n'
import type { DesignStatus } from '../../shared/design-types'

const creativeShow = vi.fn()
const creativeBounds = vi.fn()
const creativeHide = vi.fn()
const designEnter = vi.fn()
const designLeave = vi.fn()
const designInstall = vi.fn()
let resizeCallback: ResizeObserverCallback | null = null
let push: ((status: DesignStatus) => void) | null = null

const base: DesignStatus = { state: 'checking', progress: null, failure: null, url: null, error: null }
const at = (patch: Partial<DesignStatus>): DesignStatus => ({ ...base, ...patch })

beforeEach(() => {
  vi.clearAllMocks()
  setLocale('zh')
  resizeCallback = null
  push = null
  creativeShow.mockResolvedValue({ ok: true })
  creativeBounds.mockResolvedValue(undefined)
  creativeHide.mockResolvedValue(undefined)
  designLeave.mockResolvedValue(undefined)
  designEnter.mockResolvedValue(at({ state: 'absent' }))
  designInstall.mockResolvedValue(at({ state: 'installing' }))
  Object.defineProperty(window, 'agent24', {
    value: {
      creativeShow, creativeBounds, creativeHide, designEnter, designLeave, designInstall,
      onDesignStatus: (cb: (status: DesignStatus) => void) => {
        push = cb
        return () => { push = null }
      },
    },
    configurable: true,
  })
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: ResizeObserverCallback) { resizeCallback = callback }
    observe(): void {}
    disconnect(): void {}
    unobserve(): void {}
  })
})

describe('CreativePage (kernel-hosted Open Design)', () => {
  it('not installed: shows the install entry and installs only when clicked', async () => {
    render(<CreativePage />)
    const button = await screen.findByRole('button', { name: '下载' })
    expect(screen.getByText(/Design 需要额外下载 iDoris Design 组件/)).not.toBeNull()
    expect(designInstall).not.toHaveBeenCalled()
    fireEvent.click(button)
    expect(designInstall).toHaveBeenCalledTimes(1)
    expect(creativeShow).not.toHaveBeenCalled()
  })

  it('installing: the card follows each pushed progress (phase and bytes)', async () => {
    designEnter.mockResolvedValue(at({ state: 'installing' }))
    render(<CreativePage />)
    await screen.findByText('正在准备下载 iDoris Design 组件…')
    const MiB = 1024 * 1024
    act(() => push?.(at({ state: 'installing', progress: { phase: 'downloading', receivedBytes: 70 * MiB, totalBytes: 280 * MiB } })))
    expect(screen.getByText('70 / 280 MiB（25%）')).not.toBeNull()
    act(() => push?.(at({ state: 'installing', progress: { phase: 'downloading', receivedBytes: 140 * MiB, totalBytes: 280 * MiB } })))
    expect(screen.getByText('140 / 280 MiB（50%）')).not.toBeNull()
    act(() => push?.(at({ state: 'installing', progress: { phase: 'unpacking', receivedBytes: null, totalBytes: null } })))
    expect(screen.getByText('正在解包 iDoris Design 组件…')).not.toBeNull()
    act(() => push?.(at({ state: 'installing', progress: { phase: 'verifying', receivedBytes: null, totalBytes: null } })))
    expect(screen.getByText('正在校验 iDoris Design 组件…')).not.toBeNull()
    expect(screen.queryByRole('button', { name: '下载' })).toBeNull()
  })

  it('failed with a fixed code shows that code\'s text; retry installs again', async () => {
    designEnter.mockResolvedValue(at({ state: 'failed', failure: 'insufficient_space' }))
    render(<CreativePage />)
    await screen.findByText('磁盘空间不足，无法安装 iDoris Design 组件，请清理后重试。')
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(designInstall).toHaveBeenCalledTimes(1)
  })

  it('failed without a reason (service-mode redacted row) shows the generic text', async () => {
    designEnter.mockResolvedValue(at({ state: 'failed', failure: null }))
    render(<CreativePage />)
    await screen.findByText('iDoris Design 组件安装失败，请重试。')
    expect(failureKey('something_new')).toBe('failed.generic')
    expect(failureKey('toString')).toBe('failed.generic')
  })

  it('installed: opens the address the kernel gave once ready, syncs bounds, hides on unmount and releases', async () => {
    designEnter.mockResolvedValue(at({ state: 'starting' }))
    const { container, unmount } = render(<CreativePage />)
    const host = container.querySelector('.creative-host') as HTMLDivElement
    vi.spyOn(host, 'getBoundingClientRect').mockReturnValue({
      x: 220, y: 50, width: 900, height: 650, top: 50, right: 1120, bottom: 700, left: 220, toJSON: () => ({}),
    })
    await screen.findByText('正在启动 iDoris Design…')
    expect(creativeShow).not.toHaveBeenCalled()
    act(() => push?.(at({ state: 'ready', url: 'http://127.0.0.1:52811/' })))
    await waitFor(() => expect(creativeShow).toHaveBeenCalledWith({ x: 220, y: 50, width: 900, height: 650 }))
    expect(screen.queryByText('正在启动 iDoris Design…')).toBeNull()
    await act(async () => { resizeCallback?.([], {} as ResizeObserver) })
    expect(creativeBounds).toHaveBeenLastCalledWith({ x: 220, y: 50, width: 900, height: 650 })
    expect(designLeave).not.toHaveBeenCalled()
    unmount()
    expect(creativeHide).toHaveBeenCalledTimes(1)
    expect(designLeave).toHaveBeenCalledTimes(1)
  })

  it('a stalled install says it may still be running in the background, and offers retry', async () => {
    designEnter.mockResolvedValue(at({ state: 'failed', failure: 'stalled' }))
    render(<CreativePage />)
    await screen.findByText(/已 10 分钟没有进展，可能仍在后台进行/)
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(designInstall).toHaveBeenCalledTimes(1)
  })

  it('platform_unsupported: says so and offers no install button', async () => {
    designEnter.mockResolvedValue(at({ state: 'unsupported' }))
    render(<CreativePage />)
    await screen.findByText('本平台暂不支持 iDoris Design。')
    expect(screen.queryByRole('button')).toBeNull()
  })

  it('an error (e.g. start failed) offers retry, which asks the kernel again', async () => {
    designEnter.mockResolvedValueOnce(at({ state: 'error', error: 'Open Design failed to start' }))
    render(<CreativePage />)
    await screen.findByText(/Open Design failed to start/)
    designEnter.mockResolvedValueOnce(at({ state: 'starting' }))
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    await screen.findByText('正在启动 iDoris Design…')
    expect(designEnter).toHaveBeenCalledTimes(2)
  })

  it('carries the same keys in en, zh and th, and has text for every fixed install failure code', () => {
    const en = Object.keys(creativeMessages.en).sort()
    expect(Object.keys(creativeMessages.zh).sort()).toEqual(en)
    expect(Object.keys(creativeMessages.th).sort()).toEqual(en)
    for (const code of ['download_failed', 'hash_mismatch', 'signature_rejected', 'insufficient_space', 'install_failed', 'install_cancelled']) {
      expect(failureKey(code)).toBe(`failed.${code}`)
      expect(en).toContain(`failed.${code}`)
    }
  })
})
