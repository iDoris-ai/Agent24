// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render as rtlRender, screen, waitFor, within } from '@testing-library/react'
import { setLocale } from '../../i18n'
import CommunicationPage from './Communication'
import {
  getCommStatus, listCommContacts, listCommGroups, listCommIdentities, listCommRelays,
  startCommDaemon, stopCommDaemon, unlockComm, installComm,
  addCommContact, renameCommContact, removeCommContact, sendCommMessage, listCommHistory, getCommConversationHistory, exportCommIdentity, pickCommBackup, restoreCommIdentity,
  revealCommExport, setCommRelay, probeCommRelay,
  CommApiError, type CommDaemonStatus, type CommHistoryItem,
} from './api'
import { listComponents, type ComponentView } from '../../components/componentApi'

const hyphaeBox = vi.hoisted(() => ({
  mode: 'ready' as 'ready' | 'error' | 'missing',
  component: {
    id: 'hyphae', version: 'v0.28.1', state: 'ready', form: 'resident', provides: [] as { id: string }[],
  } as ComponentView,
}))

vi.mock('../../components/componentApi', () => ({
  listComponents: vi.fn(async () => {
    if (hyphaeBox.mode === 'error') throw new Error('components down')
    if (hyphaeBox.mode === 'missing') return []
    return [hyphaeBox.component]
  }),
}))

vi.mock('./api', async (importActual) => {
  const actual = await importActual<typeof import('./api')>()
  return {
    CommApiError: actual.CommApiError,
    listCommGroups: vi.fn().mockResolvedValue([]),
    getCommStatus: vi.fn(), listCommContacts: vi.fn(), listCommIdentities: vi.fn(), listCommRelays: vi.fn(),
    startCommDaemon: vi.fn(), stopCommDaemon: vi.fn(), unlockComm: vi.fn(), installComm: vi.fn(),
    addCommContact: vi.fn(), renameCommContact: vi.fn(), removeCommContact: vi.fn(), sendCommMessage: vi.fn(), listCommHistory: vi.fn(), getCommConversationHistory: vi.fn(), exportCommIdentity: vi.fn(), pickCommBackup: vi.fn(), restoreCommIdentity: vi.fn(),
    revealCommExport: vi.fn().mockResolvedValue(undefined),
    setCommRelay: vi.fn(), probeCommRelay: vi.fn(),
  }
})

function renderSettingsPage() {
  const result = rtlRender(<CommunicationPage />)
  const settings = screen.queryByRole('button', { name: /设置|Settings|ตั้งค่า/ })
  if (settings) fireEvent.click(settings)
  return result
}

const identity = { nickname: 'alice', npub: 'npub1alice', default: true, encrypted: true }
const contact = { nickname: 'bob', npub: 'npub1bob', role: 'friend' }
const relayConfig = { relays: ['wss://relay.example'], source: 'config', configured: true }
const status: CommDaemonStatus = {
  process: { state: 'running', generation: 2, consecutive_failures: 0, reason: null },
  relay_probe: { url: 'wss://relay.example', connected: true, at_ms: 100, error: null },
  catch_up: { state: 'unknown' as const, last_incomplete_at_ms: null },
}

const readyHyphae: ComponentView = { id: 'hyphae', version: 'v0.28.1', state: 'ready', form: 'resident', provides: [] }

function mirrorHyphae(state: CommDaemonStatus['process']['state']) {
  hyphaeBox.mode = 'ready'
  if (state === 'running') hyphaeBox.component = { ...readyHyphae, state: 'ready' }
  else if (state === 'stopped' || state === 'not_configured' || state === 'locked') {
    hyphaeBox.component = state === 'not_configured'
      ? { ...readyHyphae, state: 'stopped', reason: 'not_configured' }
      : { ...readyHyphae, state: 'stopped', reason: state === 'locked' ? 'locked' : undefined }
  } else hyphaeBox.component = { ...readyHyphae, state: 'failed', reason: state }
}

function success() {
  hyphaeBox.mode = 'ready'
  hyphaeBox.component = { ...readyHyphae }
  vi.mocked(listCommIdentities).mockResolvedValue([identity])
  vi.mocked(listCommContacts).mockResolvedValue([contact])
  vi.mocked(listCommRelays).mockResolvedValue(relayConfig)
  vi.mocked(getCommStatus).mockResolvedValue(status)
  vi.mocked(startCommDaemon).mockResolvedValue(status)
  vi.mocked(stopCommDaemon).mockResolvedValue({ ...status, process: { ...status.process, state: 'stopped' } })
  vi.mocked(unlockComm).mockResolvedValue({ unlocked: true, remembered: false })
  vi.mocked(listCommHistory).mockResolvedValue([])
  vi.mocked(getCommConversationHistory).mockResolvedValue([])
  vi.mocked(setCommRelay).mockResolvedValue(relayConfig)
  vi.mocked(probeCommRelay).mockResolvedValue({ url: 'wss://relay.example', connected: true, error: null })
}
const lockedStatus: CommDaemonStatus = { ...status, process: { ...status.process, state: 'locked', reason: 'password_rejected' } }

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  hyphaeBox.mode = 'ready'
  hyphaeBox.component = { ...readyHyphae }
})

describe('contact editing', () => {
  beforeEach(() => { setLocale('zh'); success() })

  it('saves an inline rename with Enter, refreshes names, and cancels with Escape', async () => {
    renderSettingsPage()
    fireEvent.click(await screen.findByLabelText('联系人操作 bob'))
    fireEvent.click(screen.getByRole('button', { name: '改名' }))
    const input = screen.getByRole('textbox', { name: '新昵称' })
    fireEvent.change(input, { target: { value: 'Robert' } })
    fireEvent.keyDown(input, { key: 'Escape' })
    expect(screen.queryByRole('textbox', { name: '新昵称' })).toBeNull()
    expect(renameCommContact).not.toHaveBeenCalled()
    fireEvent.click(screen.getByLabelText('联系人操作 bob'))
    fireEvent.click(screen.getByRole('button', { name: '改名' }))
    const second = screen.getByRole('textbox', { name: '新昵称' })
    fireEvent.change(second, { target: { value: 'Robert' } })
    vi.mocked(renameCommContact).mockResolvedValue({ old_nickname: 'bob', nickname: 'Robert', npub: contact.npub, role: 'friend' })
    vi.mocked(listCommContacts).mockResolvedValue([{ ...contact, nickname: 'Robert' }])
    fireEvent.keyDown(second, { key: 'Enter' })
    await waitFor(() => expect(renameCommContact).toHaveBeenCalledWith('bob', 'Robert'))
    expect(await screen.findByLabelText('联系人操作 Robert')).toBeTruthy()
  })

  it('keeps the selected chat and history after deletion and displays its address', async () => {
    const peer = 'npub140q9dxxcn4kan7s75j87vhrwn7mn7s7ncy5q2zutrcg6q2rqylmqxvda2x'
    vi.mocked(listCommContacts).mockResolvedValue([{ ...contact, npub: peer }])
    const item: CommHistoryItem = { id: 'm1', from: peer, to: identity.npub, direction: 'in', content: 'saved history', at: '2026-11-20T10:00:00Z' }
    vi.mocked(listCommHistory).mockResolvedValue([item])
    vi.mocked(getCommConversationHistory).mockResolvedValue([item])
    rtlRender(<CommunicationPage />)
    fireEvent.click(await screen.findByRole('button', { name: /bob.*saved history/i }))
    fireEvent.click(screen.getByLabelText('联系人操作 bob'))
    vi.mocked(removeCommContact).mockResolvedValue({ removed: ['bob'], npub: peer })
    vi.mocked(listCommContacts).mockResolvedValue([])
    fireEvent.click(screen.getByRole('button', { name: '删除联系人' }))
    await waitFor(() => expect(removeCommContact).toHaveBeenCalledWith('bob'))
    await waitFor(() => expect(screen.queryByLabelText('联系人操作 bob')).toBeNull())
    expect(screen.getByRole('button', { name: /npub140q9dxx…xvda2x.*saved history/i })).toBeTruthy()
    expect(document.querySelector('.comm-message-bubble')?.textContent).toContain('saved history')
    expect(screen.getByRole('textbox', { name: '输入消息' })).not.toBeDisabled()
    expect(document.querySelector('.comm-chat-header strong')?.textContent).toBe('npub140q9dxx…xvda2x')
  })
})

describe('CommunicationPage', () => {
  beforeEach(() => { setLocale('zh') })

  it('groups history by peer, sorts conversations by latest message, and renders selected messages on opposite sides', async () => {
    success()
    const stranger = 'npub1strangeraddresslongenoughtoshorten0000000000000000000000000000000000000000000'
    vi.mocked(listCommHistory).mockResolvedValue([
      { id: 'old', from: stranger, to: 'npub1alice', direction: 'in', content: '陌生人旧消息', at: '2026-02-01T09:00:00Z' },
      { id: 'out', from: 'npub1alice', to: 'npub1bob', direction: 'out', content: '我发给 Bob', at: '2026-02-02T11:00:00Z' },
    ])
    vi.mocked(getCommConversationHistory).mockResolvedValue([
      { id: 'out', from: 'npub1alice', to: 'npub1bob', direction: 'out', content: '我发给 Bob', at: '2026-02-02T11:00:00Z' },
      { id: 'new', from: 'npub1bob', to: 'npub1alice', direction: 'in', content: 'Bob 回复', at: '2026-02-03T12:00:00Z' },
    ])
    rtlRender(<CommunicationPage />)
    const bob = await within(screen.getByRole('complementary', { name: '会话列表' })).findByRole('button', { name: /bob/i })
    const strangerRow = await screen.findByRole('button', { name: /npub1strange…000000/i })
    expect(bob.compareDocumentPosition(strangerRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    await waitFor(() => expect(getCommConversationHistory).toHaveBeenCalledWith('bob'))
    expect(await screen.findByText('我发给 Bob')).toBeInTheDocument()
    const stream = document.querySelector('.comm-message-stream')!
    const rows = [...stream.querySelectorAll('.comm-message-row')]
    expect(rows.findIndex((node) => node.textContent?.includes('我发给 Bob'))).toBeLessThan(rows.findIndex((node) => node.textContent?.includes('Bob 回复')))
    expect(screen.getByText('我发给 Bob').closest('.comm-message-row')).toHaveClass('mine')
    expect(screen.getAllByText('Bob 回复').find((node) => node.classList.contains('comm-message-bubble'))?.closest('.comm-message-row')).not.toHaveClass('mine')
  })

  it('keeps a failed outgoing bubble and retries the same content', async () => {
    success()
    vi.mocked(listCommHistory).mockResolvedValue([{ id: 'in', from: 'npub1bob', content: 'hi', at: '2026-02-03T12:00:00Z' }])
    vi.mocked(sendCommMessage).mockRejectedValueOnce(new Error('offline'))
    rtlRender(<CommunicationPage />)
    fireEvent.click(await within(screen.getByRole('complementary', { name: '会话列表' })).findByRole('button', { name: /bob/i }))
    const input = screen.getByRole('textbox', { name: '输入消息' })
    fireEvent.change(input, { target: { value: 'hello' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(sendCommMessage).toHaveBeenCalledWith('npub1bob', 'hello'))
    expect(await screen.findByText('offline')).toBeInTheDocument()
    expect(screen.getByText('hello')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
    vi.mocked(sendCommMessage).mockResolvedValueOnce({ published_to: 1 })
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    await waitFor(() => expect(sendCommMessage).toHaveBeenCalledTimes(2))
    expect(sendCommMessage).toHaveBeenLastCalledWith('npub1bob', 'hello')
  })

  it('does not send while an input method is composing', async () => {
    success()
    vi.mocked(listCommHistory).mockResolvedValue([{ id: 'in', from: 'npub1bob', content: 'hi', at: '2026-02-03T12:00:00Z' }])
    vi.mocked(sendCommMessage).mockResolvedValue({ published_to: 1 })
    rtlRender(<CommunicationPage />)
    fireEvent.click(await within(screen.getByRole('complementary', { name: '会话列表' })).findByRole('button', { name: /bob/i }))
    const input = screen.getByRole('textbox', { name: '输入消息' })
    fireEvent.change(input, { target: { value: 'nihao' } })
    // Enter that confirms a pinyin candidate must not send the half-typed text.
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true })
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 })
    expect(sendCommMessage).not.toHaveBeenCalled()
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(sendCommMessage).toHaveBeenCalledWith('npub1bob', 'nihao'))
  })

  it('opens settings from the chat header and keeps existing management controls there', async () => {
    success()
    rtlRender(<CommunicationPage />)
    await waitFor(() => expect(listCommIdentities).toHaveBeenCalled())
    expect(screen.queryByTestId('comm-setup')).toBeNull()
    fireEvent.click(await screen.findByRole('button', { name: '设置' }))
    expect(await screen.findByTestId('comm-setup')).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: '身份' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Hyphae 服务' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Relay' })).toBeInTheDocument()
  })
  it('offers one-click download when the binary is missing', async () => {
    success()
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError('no Hyphae binary is configured', 409, 'not_configured'))
    }
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, installable: true, installed_version: null })
    renderSettingsPage()
    vi.mocked(installComm).mockImplementation(async () => {
      success()
      return { installed_version: 'v0.28.1', path: '/state/components/hyphae/v0.28.1/hyphae', restart_required: false, reason: null }
    })
    fireEvent.click(await screen.findByRole('button', { name: '下载并设置' }))
    expect(await screen.findByText('npub1alice')).toBeInTheDocument()
    expect(installComm).toHaveBeenCalledTimes(1)
    expect(screen.getByText('Hyphae 已就绪，通信状态已刷新。')).toBeInTheDocument()
  })

  it('offers the download from the structured status when nothing is installed (current kernel wording)', async () => {
    success()
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError('no messaging service is installed', 503, 'not_configured'))
    }
    vi.mocked(getCommStatus).mockResolvedValue({
      ...status, installable: true, installed_version: null,
      process: { ...status.process, state: 'not_configured', reason: null },
    })
    renderSettingsPage()
    expect(await screen.findByRole('button', { name: '下载并设置' })).toBeInTheDocument()
  })

  it('explains a rejected signature (often offline notarization) instead of a raw message', async () => {
    setLocale('zh')
    success()
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError('no Hyphae binary is configured', 409, 'not_configured'))
    }
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, installable: true, installed_version: null })
    vi.mocked(installComm).mockRejectedValue(new CommApiError('raw daemon text', 422, 'hyphae_signature_rejected'))
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: '下载并设置' }))
    expect(await screen.findByText(/验证公证需要联网/)).toBeInTheDocument()
    expect(screen.queryByText(/raw daemon text/)).not.toBeInTheDocument()
  })

  it.each([
    ['signature_rejected', '已拒绝：Hyphae 的代码签名未通过校验，未启动'],
    ['hash_mismatch', '已拒绝：Hyphae 文件与锁定版本不符，未启动'],
  ])('names a binary the daemon refused at start (%s) instead of a bare "failed"', async (reason, text) => {
    success()
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError('Hyphae signature verification failed', 503, 'binary_rejected'))
    }
    vi.mocked(getCommStatus).mockResolvedValue({
      ...status, installable: true, installed_version: null, rejection: reason,
      process: { ...status.process, state: 'not_configured', reason: 'binary_rejected' },
    })
    hyphaeBox.component = { ...readyHyphae, version: null, state: 'failed', reason }
    renderSettingsPage()
    expect(await screen.findByText(text)).toBeInTheDocument()
    expect(screen.queryByText('故障')).not.toBeInTheDocument()
  })

  it('renders identities, contacts, relay source, and independent status dimensions', async () => {
    success()
    renderSettingsPage()
    expect(await screen.findByText('npub1alice')).toBeInTheDocument()
    expect(screen.getAllByText('默认身份')).toHaveLength(2)
    expect(screen.getByText('npub1bob')).toBeInTheDocument()
    expect(screen.getByRole('option', { name: 'wss://relay.example' })).toBeInTheDocument()
    expect(screen.getByRole('combobox', { name: 'Relay 服务器' })).toHaveValue('wss://relay.example')
    expect(screen.getByText('来源：config · 已配置')).toBeInTheDocument()
    expect(screen.getByText('运行中')).toBeInTheDocument()
    expect(screen.getByText('最近一次握手成功')).toBeInTheDocument()
    expect(screen.getByText('状态未知')).toBeInTheDocument()
    expect(screen.queryByText(/补收完成|已送达/)).not.toBeInTheDocument()
    expect(startCommDaemon).not.toHaveBeenCalled()
    expect(stopCommDaemon).not.toHaveBeenCalled()
  })

  it('links the relay section to the self-host guide in the system browser', async () => {
    success()
    renderSettingsPage()
    const link = await screen.findByRole('link', { name: '自建 relay（部署指南）' })
    expect(link).toHaveAttribute('href', 'https://github.com/iDoris-ai/agent-speaker-relay/blob/agent-speaker/RELAY-DEPLOY.md')
    expect(link).toHaveAttribute('target', '_blank')
  })
  it('not_configured on every read: shows the guide as a neutral status, not a Refresh-failed alert', async () => {
    const nc = () => new CommApiError('Not configured', 409, 'not_configured')
    vi.mocked(listCommIdentities).mockRejectedValue(nc())
    vi.mocked(listCommContacts).mockRejectedValue(nc())
    vi.mocked(listCommRelays).mockRejectedValue(nc())
    vi.mocked(getCommStatus).mockRejectedValue(nc())
    renderSettingsPage()
    expect(await screen.findByText('通信尚未配置')).toBeInTheDocument()
    expect(screen.getByText('agent24 comm identity create <昵称> --default')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.queryByText(/刷新失败|Refresh failed|not_configured/)).toBeNull()
  })

  it('not_configured because no Hyphae binary: binary guidance (not the identity command) plus the daemon detail', async () => {
    const nc = () => new CommApiError('no Hyphae binary is configured; set A24_HYPHAE_BIN (COMM-HYPHAE.md §3)', 409, 'not_configured')
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays, getCommStatus]) vi.mocked(fn).mockRejectedValue(nc())
    renderSettingsPage()
    expect(await screen.findByText('下载并设置 Hyphae，即可在这台电脑上使用通信功能。')).toBeInTheDocument()
    expect(screen.getByText('当前平台或 Agent24 版本暂不支持下载 Hyphae。')).toBeInTheDocument()
    expect(screen.getByText(/详情：no Hyphae binary is configured/)).toBeInTheDocument()
    expect(screen.queryByText('agent24 comm identity create <昵称> --default')).toBeNull()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it.each([
    'A24_COMM_PASSWORD_STORE="x" is not a recognized password store backend',
    'not a recognized relay configuration',
    'invalid configuration: relay URL must use wss',
    'misconfigured password store',
  ])('配置错误展示原文且不引导创建身份：%s', async (message) => {
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays, getCommStatus]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError(message, 409, 'not_configured'))
    }
    renderSettingsPage()
    expect(await screen.findByRole('heading', { name: '通信配置有误' })).toBeInTheDocument()
    expect(screen.getByText(`详情：${message}`)).toBeInTheDocument()
    expect(screen.queryByText('agent24 comm identity create <昵称> --default')).toBeNull()
    expect(screen.queryByText('A24_HYPHAE_BIN=/path/to/hyphae')).toBeNull()
  })

  it('a real error still shows as an alert, listing only the real failure, next to the not_configured guide', async () => {
    const nc = () => new CommApiError('Not configured', 409, 'not_configured')
    vi.mocked(listCommIdentities).mockRejectedValue(nc())
    vi.mocked(listCommContacts).mockRejectedValue(nc())
    vi.mocked(listCommRelays).mockRejectedValue(new CommApiError('relay exploded', 500, 'internal'))
    vi.mocked(getCommStatus).mockRejectedValue(nc())
    renderSettingsPage()
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('relay exploded')
    expect(alert).not.toHaveTextContent('身份：')
    expect(screen.getByText('通信尚未配置')).toBeInTheDocument()
  })

  it('all reads failing with a real error is shown as an error, with no setup guide', async () => {
    for (const fn of [listCommIdentities, listCommContacts, listCommRelays, getCommStatus]) {
      vi.mocked(fn).mockRejectedValue(new CommApiError('daemon down', 503, 'unavailable'))
    }
    renderSettingsPage()
    expect(await screen.findByRole('alert')).toHaveTextContent('daemon down')
    expect(screen.queryByText('通信尚未配置')).toBeNull()
  })

  it('does not paint locked, gave_up, or missing relay as healthy', async () => {
    success()
    vi.mocked(listCommRelays).mockResolvedValue({ relays: [], source: 'default', configured: false })
    mirrorHyphae('locked')
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'locked', reason: 'binary_rejected' } })
    const { rerender } = renderSettingsPage()
    expect(await screen.findByText('已锁定')).toBeInTheDocument()
    expect(screen.getByText('原因 binary_rejected：Hyphae 二进制校验失败')).toBeInTheDocument()
    expect(screen.getByText('来源：default · 未配置')).toBeInTheDocument()
    expect(screen.getByText('已锁定').className).not.toContain('comm-state-running')
    mirrorHyphae('gave_up')
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'gave_up', reason: 'misconfigured' } })
    fireEvent.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(screen.getByText('已停止重试')).toBeInTheDocument())
    rerender(<CommunicationPage />)
  })

  it('preserves loaded data and marks it potentially stale when refresh fails', async () => {
    success()
    renderSettingsPage()
    expect(await screen.findByText('npub1alice')).toBeInTheDocument()
    vi.mocked(listCommContacts).mockRejectedValueOnce(new Error('locked'))
    fireEvent.click(screen.getByRole('button', { name: '刷新' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('后台还没连上，部分信息可能是旧的。')
    expect(screen.getByText('联系人：locked').closest('details')?.open).toBe(false)
    fireEvent.click(screen.getByText('详情'))
    expect(screen.getByText('联系人：locked')).toBeInTheDocument()
    expect(screen.getByText('npub1alice')).toBeInTheDocument()
    expect(screen.getByText('数据可能已过期')).toBeInTheDocument()
  })

  it('ignores late results from an earlier refresh', async () => {
    success()
    let resolveOld!: (value: typeof status) => void
    vi.mocked(getCommStatus).mockReturnValueOnce(new Promise((resolve) => { resolveOld = resolve }))
    renderSettingsPage()
    fireEvent.click(screen.getByRole('button', { name: '启动服务' }))
    await waitFor(() => expect(getCommStatus).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(screen.getByText('运行中')).toBeInTheDocument())
    resolveOld({ ...status, process: { ...status.process, state: 'gave_up' } })
    await Promise.resolve()
    expect(screen.queryByText('已停止重试')).not.toBeInTheDocument()
  })

  it('does not apply refresh results after unmount', async () => {
    success()
    let resolvePending!: (value: typeof status) => void
    vi.mocked(getCommStatus).mockReturnValueOnce(new Promise((resolve) => { resolvePending = resolve }))
    const view = renderSettingsPage()
    view.unmount()
    resolvePending({ ...status, process: { ...status.process, state: 'gave_up' } })
    await Promise.resolve()
    expect(screen.queryByText('已停止重试')).not.toBeInTheDocument()
  })

  it('unlock asks main (which owns the password window) and defaults remember to false', async () => {
    success()
    vi.mocked(getCommStatus).mockResolvedValue(lockedStatus)
    renderSettingsPage()
    expect(screen.queryByLabelText('Keystore 口令')).toBeNull()
    fireEvent.click(await screen.findByRole('button', { name: '解锁' }))
    await waitFor(() => expect(unlockComm).toHaveBeenCalledWith(false))
    vi.mocked(unlockComm).mockRejectedValueOnce(new CommApiError('window closed', 499, 'cancelled'))
    fireEvent.click(screen.getByRole('button', { name: '解锁' }))
    await waitFor(() => expect(unlockComm).toHaveBeenCalledTimes(2))
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('prevents duplicate daemon actions while the write is pending', async () => {
    success()
    let finish!: (value: typeof status) => void
    vi.mocked(startCommDaemon).mockReturnValue(new Promise((resolve) => { finish = resolve }))
    renderSettingsPage()
    await screen.findByText('npub1alice')
    const button = screen.getByRole('button', { name: '启动服务' })
    fireEvent.click(button)
    fireEvent.click(button)
    expect(startCommDaemon).toHaveBeenCalledTimes(1)
    expect(button).toBeDisabled()
    finish(status)
    await waitFor(() => expect(button).toBeEnabled())
  })

  it('uses only IPC proxy wrappers and never invokes fetch or storage for secrets', async () => {
    success()
    vi.mocked(getCommStatus).mockResolvedValue(lockedStatus)
    const fetchSpy = vi.spyOn(window, 'fetch')
    const storageSet = vi.spyOn(Storage.prototype, 'setItem')
    renderSettingsPage()
    await screen.findByText('npub1alice')
    fireEvent.click(await screen.findByRole('button', { name: '解锁' }))
    await waitFor(() => expect(unlockComm).toHaveBeenCalled())
    expect(fetchSpy).not.toHaveBeenCalled()
    expect(storageSet).not.toHaveBeenCalled()
  })
})

describe('CommunicationPage English default', () => {
  it('shows the English chat heading', async () => {
    success()
    renderSettingsPage()
    expect(screen.getByRole('heading', { name: 'Settings' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Back to chats' })).toBeInTheDocument()
  })
})


describe('CommunicationPage usability', () => {
  beforeEach(() => { setLocale('en') })
  afterEach(() => { vi.useRealTimers() })

  it('hides the unlock form in the normal state', async () => {
    success()
    renderSettingsPage()
    await screen.findByText('npub1alice')
    expect(screen.queryByLabelText('Keystore password')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Unlock' })).toBeNull()
  })

  it.each([
    ['locked state', { state: 'locked' as const, reason: null }],
    ['password_rejected', { state: 'stopped' as const, reason: 'password_rejected' }],
    ['keychain_unavailable', { state: 'gave_up' as const, reason: 'keychain_unavailable' }],
  ])('shows the unlock form with an explanation when %s', async (_name, process) => {
    success()
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, ...process } })
    renderSettingsPage()
    expect(await screen.findByRole('button', { name: 'Unlock' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Keystore password')).toBeNull()
    expect(screen.getByText(/generated and kept in the system keychain automatically/)).toBeInTheDocument()
  })

  it('shows a keychain failure from unlock instead of staying silent', async () => {
    success()
    vi.mocked(getCommStatus).mockResolvedValue(lockedStatus)
    vi.mocked(unlockComm).mockRejectedValueOnce(new CommApiError('keychain_unavailable: denied', 423, 'locked'))
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Unlock' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('keychain_unavailable')
  })

  it('shows a spinner while starting, polls until running, and shows no spinner once running', async () => {
    success()
    vi.useFakeTimers()
    const starting: CommDaemonStatus = { ...status, process: { ...status.process, state: 'starting' } }
    mirrorHyphae('starting')
    vi.mocked(getCommStatus).mockResolvedValue(starting)
    renderSettingsPage()
    await act(async () => { await vi.advanceTimersByTimeAsync(10) })
    expect(screen.getByTestId('comm-spinner')).toBeInTheDocument()
    expect(screen.getByText('Starting…')).toBeInTheDocument()
    mirrorHyphae('running')
    vi.mocked(getCommStatus).mockResolvedValue(status)
    await act(async () => { await vi.advanceTimersByTimeAsync(1100) })
    expect(screen.getByText('Running')).toBeInTheDocument()
    expect(screen.queryByTestId('comm-spinner')).toBeNull()
    const calls = vi.mocked(getCommStatus).mock.calls.length
    await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
    expect(vi.mocked(getCommStatus).mock.calls.length).toBe(calls)
  })

  it('drops a component poll that resolves after a newer refresh', async () => {
    success()
    vi.useFakeTimers()
    const startingComponent: ComponentView = { ...readyHyphae, state: 'starting' }
    const readyComponent: ComponentView = { ...readyHyphae, state: 'ready' }
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'starting' } })
    const release: { poll?: (list: ComponentView[]) => void } = {}
    vi.mocked(listComponents)
      .mockImplementationOnce(async () => [startingComponent])
      .mockImplementationOnce(() => new Promise((resolve) => { release.poll = resolve }))
      .mockImplementationOnce(async () => [readyComponent])
    try {
      renderSettingsPage()
      await act(async () => { await vi.advanceTimersByTimeAsync(10) })
      expect(screen.getByText('Starting…')).toBeInTheDocument()

      await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
      expect(release.poll).toEqual(expect.any(Function))

      await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Refresh' })) })
      expect(screen.getByText('Running')).toBeInTheDocument()
      expect(screen.getByText('Running')).toHaveAttribute('data-state', 'ready')

      await act(async () => { release.poll?.([startingComponent]) })
      expect(screen.getByText('Running')).toHaveAttribute('data-state', 'ready')
      expect(screen.queryByText('Starting…')).not.toBeInTheDocument()
    } finally {
      vi.mocked(listComponents).mockReset()
      vi.mocked(listComponents).mockImplementation(async () => {
        if (hyphaeBox.mode === 'error') throw new Error('components down')
        if (hyphaeBox.mode === 'missing') return []
        return [hyphaeBox.component]
      })
    }
  })

  it('drops an earlier follow-poll tick that resolves after a later one', async () => {
    success()
    vi.useFakeTimers()
    const startingComponent: ComponentView = { ...readyHyphae, state: 'starting' }
    const readyComponent: ComponentView = { ...readyHyphae, state: 'ready' }
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'starting' } })
    const release: { slow?: (list: ComponentView[]) => void } = {}
    vi.mocked(listComponents)
      .mockImplementationOnce(async () => [startingComponent])
      .mockImplementationOnce(() => new Promise((resolve) => { release.slow = resolve }))
      .mockImplementationOnce(async () => [readyComponent])
    try {
      renderSettingsPage()
      await act(async () => { await vi.advanceTimersByTimeAsync(10) })
      expect(screen.getByText('Starting…')).toBeInTheDocument()

      // Tick 1 hangs, tick 2 answers `ready` first.
      await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
      expect(release.slow).toEqual(expect.any(Function))
      await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
      expect(screen.getByText('Running')).toHaveAttribute('data-state', 'ready')

      // Tick 1 finally lands with the older `starting`: it must not win.
      await act(async () => { release.slow?.([startingComponent]) })
      expect(screen.getByText('Running')).toHaveAttribute('data-state', 'ready')
      expect(screen.queryByText('Starting…')).not.toBeInTheDocument()
    } finally {
      vi.mocked(listComponents).mockReset()
      vi.mocked(listComponents).mockImplementation(async () => {
        if (hyphaeBox.mode === 'error') throw new Error('components down')
        if (hyphaeBox.mode === 'missing') return []
        return [hyphaeBox.component]
      })
    }
  })

  it('stops polling after about 30 seconds and when unmounted', async () => {
    success()
    vi.useFakeTimers()
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'backoff' } })
    const view = renderSettingsPage()
    await act(async () => { await vi.advanceTimersByTimeAsync(10) })
    await act(async () => { await vi.advanceTimersByTimeAsync(40_000) })
    const calls = vi.mocked(getCommStatus).mock.calls.length
    expect(calls).toBeGreaterThanOrEqual(25)
    expect(calls).toBeLessThanOrEqual(32)
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
    expect(vi.mocked(getCommStatus).mock.calls.length).toBe(calls)
    view.unmount()
  })

  it('shows each npub with a Copy button and the hint for the default identity', async () => {
    success()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Copy alice' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('npub1alice'))
    // In Settings the button itself says it worked.
    expect(await screen.findByRole('button', { name: 'Copy alice' })).toHaveTextContent('Copied')
    expect(screen.getByText('Send this address to a colleague so they can add you.')).toBeInTheDocument()
  })

  it('copies My address through the main process and says so beside it', async () => {
    success()
    const copyText = vi.fn().mockResolvedValue(true)
    const w = window as unknown as { agent24?: Record<string, unknown> }
    const had = w.agent24
    w.agent24 = { ...(had ?? {}), copyText }
    try {
      rtlRender(<CommunicationPage />)
      const footer = await screen.findByText('My address')
      fireEvent.click(within(footer.closest('.comm-my-address') as HTMLElement).getByRole('button', { name: 'Copy' }))
      await waitFor(() => expect(copyText).toHaveBeenCalledWith('npub1alice'))
      expect(within(footer.closest('.comm-my-address') as HTMLElement).getByRole('status')).toHaveTextContent('Copied')
    } finally {
      w.agent24 = had
    }
  })

  it('adds a contact after validating the npub prefix', async () => {
    success()
    vi.mocked(addCommContact).mockResolvedValue({})
    renderSettingsPage()
    await screen.findByText('npub1alice')
    expect(screen.getByText(/1\. Exchange npub addresses/)).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Nickname'), { target: { value: 'carol' } })
    fireEvent.change(screen.getByLabelText('npub address'), { target: { value: 'nsec1nope' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add contact' }))
    expect(await screen.findByText('The address must start with npub1')).toBeInTheDocument()
    expect(addCommContact).not.toHaveBeenCalled()
    fireEvent.change(screen.getByLabelText('npub address'), { target: { value: 'npub1carol' } })
    fireEvent.change(screen.getByLabelText('Role (optional)'), { target: { value: 'colleague' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add contact' }))
    await waitFor(() => expect(addCommContact).toHaveBeenCalledWith('carol', 'npub1carol', 'colleague'))
    await waitFor(() => expect(listCommContacts).toHaveBeenCalledTimes(2))
  })

  it('returns from settings to chats and removes the duplicate message form', async () => {
    success()
    renderSettingsPage()
    expect(await screen.findByRole('button', { name: 'Back to chats' })).toBeInTheDocument()
    expect(screen.queryByLabelText('To')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Back to chats' }))
    expect(await screen.findByRole('region', { name: 'Messages' })).toBeInTheDocument()
  })

  it('shows contact failures inline and selects the new chat after success', async () => {
    success()
    vi.mocked(addCommContact).mockRejectedValueOnce(new Error('contact write failed')).mockResolvedValueOnce({})
    renderSettingsPage()
    fireEvent.change(await screen.findByLabelText('Nickname'), { target: { value: 'carol' } })
    fireEvent.change(screen.getByLabelText('npub address'), { target: { value: 'npub1carol' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add contact' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('contact write failed')
    expect(screen.getByRole('form')).toContainElement(screen.getByRole('alert'))
    vi.mocked(listCommContacts).mockResolvedValue([contact, { nickname: 'carol', npub: 'npub1carol', role: '' }])
    fireEvent.click(screen.getByRole('button', { name: 'Add contact' }))
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Back to chats' })).toBeNull())
    expect(screen.getByLabelText('Write a message')).toBeEnabled()
    expect(screen.getAllByText('carol').length).toBeGreaterThan(0)
  })

  it('exports with the nickname only; the page has no password fields and a cancelled step is silent', async () => {
    success()
    vi.mocked(exportCommIdentity)
      .mockRejectedValueOnce(new CommApiError('cancelled', 499, 'cancelled'))
      .mockResolvedValueOnce({ nickname: 'alice', npub: 'npub1alice', path: '/safe/alice.ncryptsec', warnings: [] })
    renderSettingsPage()
    const button = await screen.findByRole('button', { name: 'Export private key backup alice' })
    fireEvent.click(button)
    await waitFor(() => expect(exportCommIdentity).toHaveBeenCalledTimes(1))
    expect(exportCommIdentity).toHaveBeenCalledWith('alice')
    await waitFor(() => expect(button).toBeEnabled())
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.queryByLabelText(/backup password/i)).toBeNull()
    expect(document.querySelector('input[type="password"]')).toBeNull()
    fireEvent.click(button)
    expect(await screen.findByText(/saved to \/safe\/alice\.ncryptsec/)).toBeInTheDocument()
    expect(document.body.textContent).not.toMatch(/nsec1/)
  })

  it('shows an existing-file refusal as an error', async () => {
    success()
    vi.mocked(exportCommIdentity).mockRejectedValueOnce(new CommApiError('A file with that name already exists', 409, 'target_exists'))
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('already exists')
  })

  const stranger = 'npub1strangerstrangerstrangerstrangerstrangerstrangerxyz'

  it('shows messages from an unknown sender in the selected chat without the removed settings actions', async () => {
    success()
    vi.mocked(listCommHistory).mockResolvedValue([
      { id: 'a', from: stranger, content: 'who dis', at: '' },
      { id: 'b', from: 'npub1bob', content: 'from a contact', at: '' },
    ])
    rtlRender(<CommunicationPage />)
    fireEvent.click(await screen.findByRole('button', { name: /who dis/ }))
    expect(await screen.findByText('who dis')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Add as contact' }))
    expect(screen.getByLabelText('npub address')).toHaveValue(stranger)
  })

  it('selects a sender conversation to reply in the chat composer', async () => {
    success()
    vi.mocked(listCommHistory).mockResolvedValue([
      { id: 'a', from: stranger, content: 'who dis', at: '' },
      { id: 'b', from: 'npub1bob', content: 'from a contact', at: '' },
    ])
    rtlRender(<CommunicationPage />)
    fireEvent.click(await screen.findByRole('button', { name: /from a contact/ }))
    expect(await screen.findByText('from a contact')).toBeInTheDocument()
    expect(screen.getByLabelText('Write a message')).toBeEnabled()
    expect(screen.queryByLabelText('To')).toBeNull()
    // A stranger has no nickname: the reply goes to the raw npub.
    vi.mocked(sendCommMessage).mockResolvedValue({ published_to: 1 })
    fireEvent.click(screen.getByRole('button', { name: /who dis/ }))
    const input = screen.getByLabelText('Write a message')
    fireEvent.change(input, { target: { value: 'hello' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(sendCommMessage).toHaveBeenCalledWith(stranger, 'hello'))
  })


  it('restores from a backup: the file is picked natively, the nickname is suggested from its name, and the page never asks for a password', async () => {
    success()
    vi.mocked(pickCommBackup).mockResolvedValueOnce({ ticket: 'tk1', fileName: 'work-laptop.ncryptsec' })
    vi.mocked(restoreCommIdentity).mockResolvedValueOnce({ status: 'imported', nickname: 'work-laptop', npub: 'npub1w' })
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Restore from backup' }))
    const nickname = await screen.findByLabelText('Nickname for the restored identity')
    expect(nickname).toHaveValue('work-laptop')
    expect(document.querySelector('input[type="password"]')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Restore' }))
    await waitFor(() => expect(restoreCommIdentity).toHaveBeenCalledWith('tk1', 'work-laptop', false))
    expect(await screen.findByText('Identity "work-laptop" was restored from the backup.')).toBeInTheDocument()
    await waitFor(() => expect(vi.mocked(listCommIdentities).mock.calls.length).toBeGreaterThan(1))
  })

  it('a cancelled file dialog shows no form; a cancelled password window keeps the form for a retry', async () => {
    success()
    vi.mocked(pickCommBackup).mockResolvedValueOnce(null)
    renderSettingsPage()
    const button = await screen.findByRole('button', { name: 'Restore from backup' })
    fireEvent.click(button)
    await waitFor(() => expect(pickCommBackup).toHaveBeenCalledTimes(1))
    expect(screen.queryByLabelText('Nickname for the restored identity')).toBeNull()

    vi.mocked(pickCommBackup).mockResolvedValueOnce({ ticket: 'tk2', fileName: 'b.ncryptsec' })
    vi.mocked(restoreCommIdentity).mockRejectedValueOnce(new CommApiError('cancelled', 499, 'cancelled'))
    fireEvent.click(button)
    fireEvent.click(await screen.findByRole('button', { name: 'Restore' }))
    await waitFor(() => expect(restoreCommIdentity).toHaveBeenCalledTimes(1))
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByLabelText('Nickname for the restored identity')).toBeInTheDocument()
  })

  it('says when the identity is already on this device, and maps daemon codes to plain wording', async () => {
    success()
    vi.mocked(pickCommBackup).mockResolvedValue({ ticket: 'tk3', fileName: 'c.ncryptsec' })
    vi.mocked(restoreCommIdentity)
      .mockResolvedValueOnce({ status: 'already_present', nickname: 'alice', npub: 'npub1alice' })
      .mockRejectedValueOnce(new CommApiError('exists', 409, 'nickname_exists'))
      .mockRejectedValueOnce(new CommApiError('too old', 409, 'hyphae_too_old'))
    renderSettingsPage()
    const open = async () => {
      const opener = await screen.findByRole('button', { name: 'Restore from backup' })
      await waitFor(() => expect(opener).toBeEnabled())
      fireEvent.click(opener)
      fireEvent.click(await screen.findByRole('button', { name: 'Restore' }))
    }
    await open()
    expect(await screen.findByText('This identity is already on this device (as "alice").')).toBeInTheDocument()
    await open()
    expect(await screen.findByText(/An identity with that nickname already exists\. Choose another nickname\./)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Restore' }))
    expect(await screen.findByText(/Requires Hyphae v0\.28\.0 or newer/)).toBeInTheDocument()
  })

  it('shows "Requires Hyphae v0.28.0 or newer" when the key backup is not supported', async () => {
    success()
    vi.mocked(exportCommIdentity).mockRejectedValueOnce(new CommApiError('too old', 409, 'hyphae_too_old'))
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Requires Hyphae v0.28.0 or newer')
  })

  it('offers Restore from backup in the setup wizard when there is no identity yet, defaulting it', async () => {
    success()
    vi.mocked(listCommIdentities).mockResolvedValue([])
    vi.mocked(pickCommBackup).mockResolvedValueOnce({ ticket: 'tk4', fileName: 'first.ncryptsec' })
    vi.mocked(restoreCommIdentity).mockResolvedValueOnce({ status: 'imported', nickname: 'first', npub: 'npub1f' })
    renderSettingsPage()
    const wizard = await screen.findByTestId('comm-setup')
    expect(wizard).toHaveAttribute('data-state', 'no_identity')
    fireEvent.click(screen.getByRole('button', { name: 'Restore from backup' }))
    expect(wizard.querySelectorAll('.comm-step-mark')).toHaveLength(1)
    expect(await screen.findByLabelText('Make it the default identity')).toBeChecked()
    fireEvent.click(screen.getByRole('button', { name: 'Restore' }))
    await waitFor(() => expect(restoreCommIdentity).toHaveBeenCalledWith('tk4', 'first', true))
  })

  it('shows a warning next to the success message when the saved backup has unconfirmed follow-ups', async () => {
    success()
    vi.mocked(exportCommIdentity).mockResolvedValueOnce({
      nickname: 'alice', npub: 'npub1alice', path: '/safe/alice.ncryptsec',
      warnings: [{ code: 'cleanup_failed', path: '/safe/.agent24-backup-ab12.tmp' }, { code: 'durability_unconfirmed' }],
    })
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByText(/saved to \/safe\/alice\.ncryptsec/)).toBeInTheDocument()
    expect(screen.getByText(/could not be removed: \/safe\/\.agent24-backup-ab12\.tmp/)).toBeInTheDocument()
    expect(screen.getByText(/could not yet confirm it is safely on disk/)).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('shows no warning when the export is clean', async () => {
    success()
    vi.mocked(exportCommIdentity).mockResolvedValueOnce({ nickname: 'alice', npub: 'npub1alice', path: '/safe/a.ncryptsec', warnings: [] })
    renderSettingsPage()
    fireEvent.click(await screen.findByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByText(/saved to \/safe\/a\.ncryptsec/)).toBeInTheDocument()
    expect(document.querySelector('.comm-warning')).toBeNull()
  })

  it('marks completed setup steps in green and leaves the current step unmarked', async () => {
    success()
    renderSettingsPage()
    const card = await screen.findByTestId('comm-setup')
    expect(card.querySelectorAll('.comm-step-mark')).toHaveLength(3)
    expect(card.textContent).toContain('Download Hyphaedone')
    expect(card.textContent).toContain('Create identitydone')
    expect(card.textContent).toContain('Connect relaydone')
  })

  const restoreAndStop = () => ({
    restore: screen.getByRole('button', { name: 'Restore from backup' }),
    stop: screen.getByRole('button', { name: 'Stop service' }),
  })

  it.each([
    {
      name: 'success',
      arm: () => vi.mocked(exportCommIdentity).mockResolvedValueOnce({
        nickname: 'alice', npub: 'npub1alice', path: '/Users/x/Downloads/alice.ncryptsec', warnings: [],
      }),
      pathText: '/Users/x/Downloads/alice.ncryptsec',
    },
    {
      name: 'cancel',
      arm: () => vi.mocked(exportCommIdentity).mockRejectedValueOnce(new CommApiError('cancelled', 499, 'cancelled')),
      pathText: null,
    },
    {
      name: 'ipc error',
      arm: () => vi.mocked(exportCommIdentity).mockRejectedValueOnce(new CommApiError('daemon exploded', 500, 'daemon_error')),
      pathText: null,
    },
  ])('clears pending after export $name so Restore and Stop are usable', async ({ arm, pathText }) => {
    success()
    arm()
    renderSettingsPage()
    await screen.findByText('npub1alice')
    fireEvent.click(screen.getByRole('button', { name: 'Export private key backup alice' }))
    if (pathText) {
      expect(await screen.findByText(/\/Users\/x\/Downloads\/alice\.ncryptsec/)).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: /^Show in / }))
      await waitFor(() => expect(revealCommExport).toHaveBeenCalledWith(pathText))
    } else {
      await waitFor(() => expect(exportCommIdentity).toHaveBeenCalled())
    }
    await waitFor(() => {
      const { restore, stop } = restoreAndStop()
      expect(restore).toBeEnabled()
      expect(stop).toBeEnabled()
    })
  })

  it('an export that takes longer than 90 s (a person choosing a password and a folder) is not timed out, and shows the path', async () => {
    success()
    let finish: (value: Awaited<ReturnType<typeof exportCommIdentity>>) => void = () => {}
    vi.mocked(exportCommIdentity).mockImplementation(() => new Promise((resolve) => { finish = resolve }))
    renderSettingsPage()
    await screen.findByText('npub1alice')
    vi.useFakeTimers()
    fireEvent.click(screen.getByRole('button', { name: 'Export private key backup alice' }))
    const { restore, stop } = restoreAndStop()
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000) })
    expect(restore).toBeDisabled()
    expect(stop).toBeDisabled()
    expect(screen.queryByRole('alert')).toBeNull()
    await act(async () => { finish({ nickname: 'alice', npub: 'npub1alice', path: '/Users/x/Downloads/late.ncryptsec', warnings: [] }) })
    expect(restore).toBeEnabled()
    expect(stop).toBeEnabled()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByRole('status')).toHaveTextContent('/Users/x/Downloads/late.ncryptsec')
    vi.useRealTimers()
  })

  it.each([
    ['MacIntel', 'Show in Finder'],
    ['Win32', 'Show in File Explorer'],
    ['Linux x86_64', 'Show in file manager'],
    ['', 'Show in folder'],
  ])('labels the reveal button for platform %j as %s', async (platform, label) => {
    success()
    vi.spyOn(window.navigator, 'platform', 'get').mockReturnValue(platform)
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue('')
    vi.mocked(exportCommIdentity).mockResolvedValueOnce({ nickname: 'alice', npub: 'npub1alice', path: '/p/a.ncryptsec', warnings: [] })
    renderSettingsPage()
    await screen.findByText('npub1alice')
    fireEvent.click(screen.getByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByRole('button', { name: label })).toBeInTheDocument()
    vi.restoreAllMocks()
  })

  it('a 409 export_in_progress from the daemon reads as "still finishing"', async () => {
    success()
    vi.mocked(exportCommIdentity).mockRejectedValueOnce(new CommApiError('export_in_progress: another key backup is already running', 409, 'conflict'))
    renderSettingsPage()
    await screen.findByText('npub1alice')
    fireEvent.click(screen.getByRole('button', { name: 'Export private key backup alice' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('still finishing')
  })

  it('explains why Stop is unavailable: locked, no status, or just not running; and allows it after the supervisor gave up', async () => {
    const stopFor = async (state: CommDaemonStatus['process']['state'] | null) => {
      cleanup()
      success()
      if (state === null) {
        hyphaeBox.mode = 'error'
        vi.mocked(getCommStatus).mockRejectedValue(new CommApiError('down', 503, 'unavailable'))
      } else {
        mirrorHyphae(state)
        vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state } })
      }
      renderSettingsPage()
      return screen.findByRole('button', { name: 'Stop service' })
    }
    expect(await stopFor('gave_up')).toBeEnabled()
    const locked = await stopFor('locked')
    expect(locked).toBeDisabled()
    expect(locked).toHaveAttribute('title', expect.stringContaining('Locked'))
    const unknown = await stopFor(null)
    expect(unknown).toBeDisabled()
    expect(unknown).toHaveAttribute('title', expect.stringContaining('unavailable'))
  })

  it('replaces the whole relay list once, then shows the saved relays', async () => {
    success()
    const updated = { relays: ['wss://one.example', 'ws://127.0.0.1:7777'], source: 'config', configured: true }
    vi.mocked(listCommRelays).mockResolvedValueOnce(relayConfig).mockResolvedValue(updated)
    vi.mocked(setCommRelay).mockResolvedValue(updated)
    renderSettingsPage()
    const input = await screen.findByLabelText('Relay addresses (one per line)')
    fireEvent.change(input, { target: { value: updated.relays.join('\n') } })
    fireEvent.click(screen.getByRole('button', { name: 'Save relays' }))
    await waitFor(() => expect(setCommRelay).toHaveBeenCalledTimes(1))
    expect(setCommRelay).toHaveBeenCalledWith(updated.relays)
    await waitFor(() => expect(screen.getAllByText('wss://one.example').some((element) => element.tagName === 'LI')).toBe(true))
    expect(screen.getAllByText('ws://127.0.0.1:7777').some((element) => element.tagName === 'LI')).toBe(true)
  })

  it('does not send a relay list the main-process gate would reject', async () => {
    success()
    renderSettingsPage()
    const input = await screen.findByLabelText('Relay addresses (one per line)')
    const submit = screen.getByRole('button', { name: 'Save relays' })
    for (const value of [
      '', Array.from({ length: 9 }, (_, i) => `wss://r${i}.example`).join('\n'), 'https://relay.example',
      'ws://remote.example', 'wss://dup.example\nwss://dup.example', 'wss://relay.example?x=1', 'wss://',
    ]) {
      fireEvent.change(input, { target: { value } })
      expect(submit).toBeDisabled()
      fireEvent.submit(input.closest('form')!)
    }
    expect(setCommRelay).not.toHaveBeenCalled()
  })

  it('allows one pending relay save and keeps the draft when the save fails', async () => {
    success()
    let rejectSave!: (error: Error) => void
    vi.mocked(setCommRelay).mockReturnValueOnce(new Promise((_resolve, reject) => { rejectSave = reject }))
    renderSettingsPage()
    const input = await screen.findByLabelText('Relay addresses (one per line)')
    fireEvent.change(input, { target: { value: 'wss://new.example' } })
    const submit = screen.getByRole('button', { name: 'Save relays' })
    fireEvent.click(submit)
    fireEvent.click(submit)
    expect(setCommRelay).toHaveBeenCalledTimes(1)
    expect(submit).toBeDisabled()
    rejectSave(new Error('relay write rejected'))
    expect(await screen.findByRole('alert')).toHaveTextContent('relay write rejected')
    expect((input as HTMLTextAreaElement).value).toBe('wss://new.example')
    expect(screen.getAllByText('wss://relay.example').some((element) => element.tagName === 'LI')).toBe(true)
    expect(screen.queryByText('Relay configuration saved.')).not.toBeInTheDocument()
  })

  it('keeps edits typed while a relay save is in flight', async () => {
    success()
    let resolveSave!: (value: typeof relayConfig) => void
    vi.mocked(setCommRelay).mockReturnValueOnce(new Promise((resolve) => { resolveSave = resolve }))
    renderSettingsPage()
    const input = await screen.findByLabelText('Relay addresses (one per line)')
    fireEvent.change(input, { target: { value: 'wss://a.example' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save relays' }))
    fireEvent.change(input, { target: { value: 'wss://b.example' } })
    resolveSave({ relays: ['wss://a.example'], source: 'config', configured: true })
    expect(await screen.findByText('Relay configuration saved.')).toBeInTheDocument()
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
    expect((input as HTMLTextAreaElement).value).toBe('wss://b.example')
  })

  it('drops a relay refresh that resolves after a newer save', async () => {
    success()
    let resolveOld!: (value: typeof relayConfig) => void
    const updated = { relays: ['wss://new.example'], source: 'config', configured: true }
    vi.mocked(listCommRelays)
      .mockReturnValueOnce(new Promise((resolve) => { resolveOld = resolve }))
      .mockResolvedValue(updated)
    vi.mocked(setCommRelay).mockResolvedValue(updated)
    renderSettingsPage()
    const input = await screen.findByLabelText('Relay addresses (one per line)')
    fireEvent.change(input, { target: { value: updated.relays.join('\n') } })
    fireEvent.click(screen.getByRole('button', { name: 'Save relays' }))
    await waitFor(() => expect(screen.getAllByText('wss://new.example').some((element) => element.tagName === 'LI')).toBe(true))
    resolveOld(relayConfig)
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
    expect(screen.getAllByText('wss://new.example').some((element) => element.tagName === 'LI')).toBe(true)
    expect(screen.queryAllByText('wss://relay.example').some((element) => element.tagName === 'LI')).toBe(false)
  })

  it('probes only after an explicit click and leaves catch-up wording alone', async () => {
    success()
    vi.mocked(getCommStatus).mockResolvedValueOnce(status).mockResolvedValue({
      ...status,
      relay_probe: { url: 'wss://relay.example', connected: false, at_ms: 200, error: 'offline' },
      catch_up: { state: 'incomplete', last_incomplete_at_ms: 150 },
    })
    vi.mocked(probeCommRelay).mockResolvedValue({ url: 'wss://relay.example', connected: false, error: 'offline' })
    renderSettingsPage()
    await screen.findByLabelText('Relay addresses (one per line)')
    expect(probeCommRelay).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Probe relay' }))
    await waitFor(() => expect(probeCommRelay).toHaveBeenCalledTimes(1))
    expect(probeCommRelay).toHaveBeenCalledWith()
    expect(await screen.findByText('Last handshake failed')).toBeInTheDocument()
    expect(screen.getByText('Incomplete catch-up detected')).toBeInTheDocument()
    expect(screen.queryByText(/补收完成|已送达/)).not.toBeInTheDocument()
  })

  it('enables Stop while the service is running, starting, or backing off, and disables it once stopped', async () => {
    for (const state of ['running', 'starting', 'backoff'] as const) {
      cleanup()
      success()
      mirrorHyphae(state)
      vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state } })
      renderSettingsPage()
      const stop = await screen.findByRole('button', { name: 'Stop service' })
      expect(stop).toBeEnabled()
      expect(stop).not.toHaveAttribute('title')
      expect(screen.getByRole('button', { name: 'Start service' })).toBeEnabled()
    }
    cleanup()
    success()
    mirrorHyphae('stopped')
    vi.mocked(getCommStatus).mockResolvedValue({ ...status, process: { ...status.process, state: 'stopped' } })
    renderSettingsPage()
    const stop = await screen.findByRole('button', { name: 'Stop service' })
    expect(stop).toBeDisabled()
    expect(stop).toHaveAttribute('title', 'Service is not running')
    expect(screen.getByRole('button', { name: 'Start service' })).toBeEnabled()
  })
})

describe('group refresh when the keychain is unavailable', () => {
  beforeEach(() => { setLocale('en'); success() })

  const opsGroup = {
    group_id: 'ab'.repeat(16), name: 'Ops', state: 'active', creator_npub: identity.npub,
    updated_at: 1_700_000_000, members: [identity.npub],
  }

  it('does not list groups before communication is ready, then loads them once it is', async () => {
    let releaseStatus!: (value: CommDaemonStatus) => void
    vi.mocked(getCommStatus).mockReturnValue(new Promise((resolve) => { releaseStatus = resolve }))
    vi.mocked(listCommGroups).mockClear()
    rtlRender(<CommunicationPage />)
    await screen.findByRole('complementary', { name: 'Conversations' })
    expect(listCommGroups).not.toHaveBeenCalled()
    releaseStatus(status)
    await waitFor(() => expect(listCommGroups).toHaveBeenCalledTimes(1))
  })

  it('does not list groups during setup, before an identity and relay exist', async () => {
    vi.mocked(listCommIdentities).mockResolvedValue([])
    vi.mocked(listCommGroups).mockClear()
    rtlRender(<CommunicationPage />)
    expect(await screen.findByRole('heading', { name: 'Communication setup' })).toBeInTheDocument()
    await waitFor(() => expect(listCommIdentities).toHaveBeenCalled())
    expect(listCommGroups).not.toHaveBeenCalled()
  })

  it('explains a keychain_unavailable group refresh via Settings and Unlock, then recovers on retry', async () => {
    vi.mocked(listCommGroups)
      .mockRejectedValueOnce(new CommApiError('keychain_unavailable: The user name or passphrase you entered is not correct.', 423, 'locked'))
      .mockResolvedValue([opsGroup])
    rtlRender(<CommunicationPage />)
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('System keychain unavailable')
    expect(alert).toHaveTextContent('Settings')
    expect(alert).toHaveTextContent('Unlock')
    expect(alert).toHaveTextContent(/signed build/i)
    expect(alert.textContent).not.toMatch(/keychain_unavailable|passphrase|password is incorrect|reset/i)
    expect(unlockComm).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }))
    expect(await screen.findByRole('button', { name: 'Unlock' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Keystore password')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Back to chats' }))
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByRole('button', { name: /Ops/ })).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(listCommGroups).toHaveBeenCalledTimes(2)
  })

  it('skips group queries while status already reports keychain_unavailable, then loads groups after retry', async () => {
    const blocked: CommDaemonStatus = {
      ...status,
      process: { ...status.process, state: 'gave_up', reason: 'keychain_unavailable' },
    }
    vi.mocked(getCommStatus).mockResolvedValueOnce(blocked).mockResolvedValue(status)
    vi.mocked(listCommGroups).mockResolvedValue([opsGroup])
    rtlRender(<CommunicationPage />)
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('System keychain unavailable')
    expect(alert).toHaveTextContent(/signed build/i)
    expect(alert.textContent).not.toMatch(/password is incorrect|reset/i)
    expect(listCommGroups).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }))
    expect(await screen.findByRole('button', { name: 'Unlock' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Back to chats' }))
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByRole('button', { name: /Ops/ })).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(listCommGroups).toHaveBeenCalledTimes(1)
  })
})
