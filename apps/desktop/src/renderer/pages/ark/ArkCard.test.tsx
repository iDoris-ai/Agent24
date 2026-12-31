// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ArkPackView, ArkStatus } from '../../../shared/ark-types'
import { setLocale } from '../../i18n'
import { ArkCard, formatSize } from './ArkCard'

function pack(partial: Partial<ArkPackView> & { id: string }): ArkPackView {
  return {
    title: { en: `Pack ${partial.id}`, zh: `资料包 ${partial.id}`, th: `ชุด ${partial.id}` },
    summary: { en: `About ${partial.id}`, zh: `关于 ${partial.id}`, th: `เกี่ยวกับ ${partial.id}` },
    lang: 'en',
    bytes: 100 * 1024 * 1024,
    default: false,
    installed: false,
    ...partial,
  }
}

function status(partial: Partial<ArkStatus> = {}): ArkStatus {
  return {
    state: 'absent', runtimeInstalled: false, packs: [], progress: null, error: null, serverUrl: null, starting: false,
    ...partial,
  }
}

function mount(initial: ArkStatus) {
  let listener: ((s: ArkStatus) => void) | null = null
  const api = {
    arkStatus: vi.fn((): Promise<ArkStatus> => Promise.resolve(initial)),
    arkInstallDefault: vi.fn((): Promise<ArkStatus> => Promise.resolve(initial)),
    arkRemovePack: vi.fn((_id: string): Promise<ArkStatus> => Promise.resolve(initial)),
    arkInstallPack: vi.fn((_id: string): Promise<ArkStatus> => Promise.resolve(initial)),
    arkCancel: vi.fn((): Promise<ArkStatus> => Promise.resolve(initial)),
    arkOpen: vi.fn((): Promise<ArkStatus> => Promise.resolve(initial)),
    arkEnter: vi.fn((): Promise<ArkStatus> => Promise.resolve(initial)),
    arkLeave: vi.fn((): Promise<void> => Promise.resolve()),
    onArkProgress: vi.fn((cb: (s: ArkStatus) => void): (() => void) => {
      listener = cb
      return () => { listener = null }
    }),
  }
  window.agent24 = api as never
  const view = render(<ArkCard />)
  return { ...api, view, emit: (s: ArkStatus) => listener?.(s) }
}

afterEach(cleanup)

describe('ArkCard', () => {
  beforeEach(() => vi.restoreAllMocks())

  it('formats sizes as MB below 1 GB and GB above, one decimal', () => {
    expect(formatSize(20 * 1024 * 1024)).toBe('20.0 MB')
    expect(formatSize(1_289_435_912)).toBe('1.2 GB')
  })

  it('absent: the primary button shows the default pack size and calls arkInstallDefault', async () => {
    const base = pack({ id: 'zh-medicine', default: true, lang: 'zh', bytes: 458_712_933 })
    const { arkInstallDefault, arkStatus } = mount(status({ packs: [base] }))
    const button = await screen.findByRole('button', { name: /Get the survival base pack/ })
    expect(button).toHaveTextContent('0.4 GB')
    expect(arkStatus).toHaveBeenCalledOnce()
    fireEvent.click(button)
    await waitFor(() => expect(arkInstallDefault).toHaveBeenCalledOnce())
  })

  it('downloading: shows the progress line and bar, and Cancel calls arkCancel', async () => {
    const water = pack({ id: 'water', default: true })
    const { arkCancel } = mount(status({
      state: 'downloading',
      packs: [water],
      progress: { item: 'water', receivedBytes: 5 * 1024 * 1024, totalBytes: 20 * 1024 * 1024, index: 2, count: 6 },
    }))
    expect(await screen.findByText('Downloading Pack water 2/6 · 5.0 MB / 20.0 MB')).toBeInTheDocument()
    const bar = document.querySelector('progress')
    expect(bar).not.toBeNull()
    expect(bar?.getAttribute('value')).toBe('0.25')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(arkCancel).toHaveBeenCalledOnce())
  })

  it('shows indeterminate progress when the kernel installs the reader', async () => {
    mount(status({
      state: 'downloading',
      progress: { item: 'runtime', receivedBytes: 0, totalBytes: 0, index: 1, count: 6 },
    }))
    expect(await screen.findByText('Installing the reader…')).toBeInTheDocument()
    expect(document.querySelector('progress')).not.toHaveAttribute('value')
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
  })

  it('ready: the primary button calls arkOpen', async () => {
    const { arkOpen } = mount(status({
      state: 'ready', runtimeInstalled: true,
      packs: [pack({ id: 'water', default: true, installed: true })],
    }))
    fireEvent.click(await screen.findByRole('button', { name: 'Open Ark' }))
    await waitFor(() => expect(arkOpen).toHaveBeenCalledOnce())
  })

  it('ready with a default pack still missing: offers to finish the base pack', async () => {
    const { arkInstallDefault } = mount(status({
      state: 'ready', runtimeInstalled: true,
      packs: [pack({ id: 'water', default: true, installed: true }), pack({ id: 'medicine', default: true, installed: false })],
    }))
    fireEvent.click(await screen.findByRole('button', { name: 'Finish the base pack' }))
    await waitFor(() => expect(arkInstallDefault).toHaveBeenCalledOnce())
    expect(screen.getByRole('button', { name: 'Open Ark' })).toBeTruthy()
  })

  it('ready with every default pack installed: no finish button', async () => {
    mount(status({ state: 'ready', runtimeInstalled: true, packs: [pack({ id: 'water', default: true, installed: true })] }))
    await screen.findByRole('button', { name: 'Open Ark' })
    expect(screen.queryByRole('button', { name: 'Finish the base pack' })).toBeNull()
  })

  it('unsupported platform: says so and offers no download', async () => {
    mount(status({ state: 'unsupported' }))
    await screen.findByText('Ark currently runs on macOS only.')
    expect(screen.queryAllByRole('button')).toHaveLength(0)
  })

  it('ready: an error status returned by arkOpen is shown with a retry', async () => {
    const { arkOpen, arkInstallDefault } = mount(status({
      state: 'ready', runtimeInstalled: true,
      packs: [pack({ id: 'water', default: true, installed: true })],
    }))
    arkOpen.mockResolvedValue(status({ state: 'error', error: 'port busy' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Open Ark' }))
    expect(await screen.findByText('port busy')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(arkInstallDefault).toHaveBeenCalledOnce())
  })

  it('error: shows status.error with a Retry button that calls arkInstallDefault', async () => {
    const { arkInstallDefault } = mount(status({ state: 'error', error: 'sha256 mismatch' }))
    expect(await screen.findByText('sha256 mismatch')).toBeInTheDocument()
    expect(screen.getByText('Chinese Medical Encyclopedia')).toBeInTheDocument()
    expect(screen.getByText(formatSize(458_712_933))).toBeInTheDocument()
    expect(screen.getAllByText('Status unknown')).toHaveLength(8)
    expect(screen.queryByRole('button', { name: 'Download' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(arkInstallDefault).toHaveBeenCalledOnce())
  })

  it('pack list: default packs are labelled, installed packs badged, only non-default packs get a Download button', async () => {
    const base = pack({ id: 'water', default: true, installed: true })
    const ready = pack({ id: 'ready-gov', bytes: 2_063_895_408 })
    const { arkInstallPack } = mount(status({ state: 'ready', runtimeInstalled: true, packs: [base, ready] }))

    const baseRow = (await screen.findByText('Pack water')).closest('.tl-row') as HTMLElement
    expect(within(baseRow).getByText('Base pack')).toBeInTheDocument()
    expect(within(baseRow).getByText('Downloaded')).toBeInTheDocument()
    expect(within(baseRow).getByText('100.0 MB')).toBeInTheDocument()
    expect(within(baseRow).getByText('en')).toBeInTheDocument()
    expect(within(baseRow).queryByRole('button', { name: 'Download' })).toBeNull()
    expect(baseRow).toHaveAttribute('title', 'About water')

    const readyRow = screen.getByText('Pack ready-gov').closest('.tl-row') as HTMLElement
    expect(within(readyRow).getByText('1.9 GB')).toBeInTheDocument()
    const button = within(readyRow).getByRole('button', { name: 'Download' })
    fireEvent.click(button)
    await waitFor(() => expect(arkInstallPack).toHaveBeenCalledWith('ready-gov'))
  })

  it('confirms the named installed pack before asking the daemon to remove it', async () => {
    const water = pack({ id: 'water', installed: true })
    const { arkRemovePack } = mount(status({ state: 'ready', packs: [water] }))
    arkRemovePack.mockResolvedValue(status({ packs: [{ ...water, installed: false }] }))
    fireEvent.click(await screen.findByRole('button', { name: 'Remove' }))
    expect(arkRemovePack).not.toHaveBeenCalled()
    const dialog = screen.getByRole('dialog')
    expect(dialog).toHaveTextContent('Pack water')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(arkRemovePack).toHaveBeenCalledWith('water'))
    expect(await screen.findByRole('button', { name: 'Download' })).toBeInTheDocument()
  })

  it('pack Download buttons are disabled while a download is running', async () => {
    const ready = pack({ id: 'ready-gov' })
    mount(status({
      state: 'downloading',
      packs: [ready],
      progress: { item: 'runtime', receivedBytes: 1024 * 1024, totalBytes: 10 * 1024 * 1024, index: 1, count: 6 },
    }))
    const row = (await screen.findByText('Pack ready-gov')).closest('.tl-row') as HTMLElement
    expect(within(row).getByRole('button', { name: 'Download' })).toBeDisabled()
  })

  it('progress events from onArkProgress update the view', async () => {
    const water = pack({ id: 'water', default: true })
    const { emit, onArkProgress } = mount(status({ packs: [water] }))
    await screen.findByRole('button', { name: /Get the survival base pack/ })
    expect(onArkProgress).toHaveBeenCalledOnce()
    act(() => emit(status({
      state: 'downloading',
      packs: [water],
      progress: { item: 'runtime', receivedBytes: 1024 * 1024, totalBytes: 10 * 1024 * 1024, index: 1, count: 6 },
    })))
    expect(await screen.findByText('Downloading the reader 1/6 · 1.0 MB / 10.0 MB')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeInTheDocument()
  })

  it('unsubscribes from progress on unmount', async () => {
    const unsubscribe = vi.fn()
    const onArkProgress = vi.fn((_cb: (s: ArkStatus) => void): (() => void) => unsubscribe)
    window.agent24 = {
      arkStatus: vi.fn(() => Promise.resolve(status())),
      arkInstallDefault: vi.fn(() => Promise.resolve(status())),
      arkInstallPack: vi.fn(() => Promise.resolve(status())),
      arkCancel: vi.fn(() => Promise.resolve(status())),
      arkOpen: vi.fn(() => Promise.resolve(status())),
      arkEnter: vi.fn(() => Promise.resolve(status())),
      arkLeave: vi.fn(() => Promise.resolve()),
      onArkProgress,
    } as never
    const view = render(<ArkCard />)
    await screen.findByRole('button', { name: /Get the survival base pack/ })
    view.unmount()
    expect(unsubscribe).toHaveBeenCalledOnce()
  })

  it('holds the reader while the page is open and lets go when it closes', async () => {
    const { arkEnter, arkLeave, view } = mount(status())
    await waitFor(() => expect(arkEnter).toHaveBeenCalledOnce())
    expect(arkLeave).not.toHaveBeenCalled()
    view.unmount()
    expect(arkLeave).toHaveBeenCalledOnce()
  })

  it('shows the reader as starting and does not offer to open it yet', async () => {
    const ready = status({ state: 'ready', runtimeInstalled: true, packs: [pack({ id: 'water', installed: true })] })
    const { emit } = mount(ready)
    expect(await screen.findByRole('button', { name: 'Open Ark' })).toBeEnabled()
    emit({ ...ready, starting: true })
    expect(await screen.findByRole('button', { name: 'Starting the reader…' })).toBeDisabled()
    emit({ ...ready, serverUrl: 'http://127.0.0.1:52811/' })
    expect(await screen.findByRole('button', { name: 'Open Ark' })).toBeEnabled()
  })

  it('localizes copy and pack titles in zh', async () => {
    setLocale('zh')
    const base = pack({
      id: 'zh-medicine', default: true, lang: 'zh', bytes: 458_712_933,
      title: { en: 'Chinese Medical Encyclopedia', zh: '中文医学百科', th: 'สารานุกรมการแพทย์ภาษาจีน' },
    })
    mount(status({ packs: [base] }))
    expect(await screen.findByText('中文医学百科')).toBeInTheDocument()
    expect(screen.getByText('基础包')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '获取求生基础包（约 0.4 GB）' })).toBeInTheDocument()
    expect(screen.getByText('断网也能查的求生知识库：急救、净水、食物、防灾。资料从 Kiwix 官方在线下载，不占安装包。')).toBeInTheDocument()
  })
})
