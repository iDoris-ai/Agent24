// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render, screen } from '@testing-library/react'
import type { ArkStatus } from '../../../shared/ark-types'
import ArkPage from './ArkPage'

// 「什么都没装」的状态：卡片显示获取基础包的按钮。
const ARK_ABSENT: ArkStatus = {
  state: 'absent', runtimeInstalled: false, packs: [], progress: null, error: null, serverUrl: null, starting: false,
}

function mount() {
  window.agent24 = {
    arkStatus: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkInstallDefault: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkInstallPack: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkCancel: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkOpen: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkEnter: vi.fn(() => Promise.resolve(ARK_ABSENT)),
    arkLeave: vi.fn(() => Promise.resolve()),
    onArkProgress: vi.fn(() => () => {}),
  } as never
  render(<ArkPage />)
}

afterEach(cleanup)

describe('ArkPage', () => {
  beforeEach(() => vi.restoreAllMocks())

  it('renders the capability title and description, with the Ark card below', async () => {
    mount()
    expect(screen.getByRole('heading', { level: 1, name: 'Ark' })).toBeInTheDocument()
    expect(screen.getByText('Offline survival library that works without internet. Downloaded on demand.')).toBeInTheDocument()
    expect(screen.getByText('方舟 Ark')).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: /Get the survival base pack/ })).toBeInTheDocument()
  })
})
