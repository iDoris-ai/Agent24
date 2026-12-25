// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import {
  CapabilitiesContext,
  NavPrefsContext,
  type CapabilityDef,
  type NavPrefs,
} from '../capabilities/types'
import { setLocale } from '../i18n'
import CapabilitiesPage from './Capabilities'
import { capabilitiesMessages } from './Capabilities.i18n'
import { CAPABILITIES } from '../capabilities/registry'
import { registerDynamicMessages } from '../capabilities/capabilities.i18n'
import type { DomainOsList, DomainOsView } from './agent/api'

// Shuffled on purpose: group order must follow CAPABILITY_GROUPS, and order
// inside a group must follow the defs array, not a sort by name.
const translateKeys = registerDynamicMessages('translate', 'Translate', 'Translate text')
const DEFS: CapabilityDef[] = ['schedules', 'design', 'assistant', 'translate', 'knowledgeBase', 'sin90', 'documents'].map(id => {
  if (id === 'translate') return { id, group: 'domainOs', ...translateKeys, builtin: false, page: 'translate' }
  const def = CAPABILITIES.find(def => def.id === id)
  if (!def) throw new Error(`Missing capability ${id}`)
  return def
})


const GROUP_TITLES = ['Office', 'Knowledge', 'Creative', 'Domain OS', 'Services']
const GROUP_BLURBS = [
  'Built into Agent24',
  'Separate services: on this Mac or your team server',
  'Large, downloaded on demand',
  'Sin90 ships with Agent24',
  'Background parts of Agent24',
]

const ROOMY: NavPrefs = { pinned: ['documents'], slotCount: 3, showOverview: true }

function renderPage(opts: {
  defs?: readonly CapabilityDef[]
  prefs?: NavPrefs
  statusFor?: (id: string) => string | undefined
  grantsFor?: (id: string) => readonly string[] | undefined
  isolationFor?: (id: string) => { state: 'isolated'; mechanism: 'seatbelt' } | { state: 'not_isolated'; reason: 'platform_unsupported' | 'form_not_covered' } | undefined
  consentFor?: (id: string) => 'exempt' | 'missing' | 'granted' | undefined
  onRevoke?: (id: string) => void
  onOpenSettings?: () => void
} = {}) {
  cleanup()
  const open = vi.fn()
  const setPrefs = vi.fn((_next: NavPrefs) => Promise.resolve([] as string[]))
  const onOpenSettings = opts.onOpenSettings ?? vi.fn()
  const prefs = opts.prefs ?? ROOMY
  render(
    <CapabilitiesContext.Provider value={{ defs: opts.defs ?? DEFS, open }}>
      <NavPrefsContext.Provider value={{ prefs, setPrefs: next => setPrefs(typeof next === 'function' ? next(prefs) : next) }}>
        <CapabilitiesPage statusFor={opts.statusFor} grantsFor={opts.grantsFor} isolationFor={opts.isolationFor} consentFor={opts.consentFor} onRevoke={opts.onRevoke} onOpenSettings={onOpenSettings} />
      </NavPrefsContext.Provider>
    </CapabilitiesContext.Provider>,
  )
  return { open, setPrefs, onOpenSettings }
}

function row(name: string) {
  return screen.getByRole('listitem', { name })
}

function pinButton(name: string, label: string) {
  return within(row(name)).getByRole('button', { name: `${label} ${name}` })
}

describe('CapabilitiesPage', () => {
  it('groups defs in CAPABILITY_GROUPS order, with a title and blurb, skipping empty groups', () => {
    renderPage({
      defs: DEFS.filter((d) => d.group !== 'services'),
    })
    expect(screen.getAllByRole('heading', { level: 2 }).map((h) => h.textContent)).toEqual([
      ...GROUP_TITLES.filter((title) => title !== 'Services'),
      'Skills',
    ])
    for (const blurb of GROUP_BLURBS.filter((text) => text !== GROUP_BLURBS[4])) {
      expect(screen.getByText(blurb)).toBeInTheDocument()
    }
    expect(screen.queryByRole('heading', { level: 2, name: 'Services' })).not.toBeInTheDocument()
    expect(screen.queryByText(GROUP_BLURBS[4])).not.toBeInTheDocument()
    const office = screen.getByRole('region', { name: 'Office' })
    expect(within(office).getAllByRole('listitem').map((li) => li.getAttribute('aria-label'))).toEqual([
      'Assistant',
      'Documents',
    ])
    expect(within(row('Assistant')).getByText('Talk with your built-in AI assistant.')).toBeInTheDocument()
  })

  it('opens a capability from its name and from the Open button', () => {
    const { open } = renderPage()
    fireEvent.click(within(row('Design')).getByRole('button', { name: /^Design$/ }))
    fireEvent.click(within(row('Documents')).getByRole('button', { name: /^Open$/ }))
    expect(open).toHaveBeenNthCalledWith(1, 'design', 'capabilities')
    expect(open).toHaveBeenNthCalledWith(2, 'documents', 'capabilities')
  })

  it('pins, unpins, and disables the control when the row is fixed or the slots are full', () => {
    const roomy = renderPage()
    fireEvent.click(pinButton('Design', 'Pin'))
    expect(roomy.setPrefs).toHaveBeenCalledWith({
      pinned: ['documents', 'design'],
      slotCount: 3,
      showOverview: true,
    })
    expect(pinButton('Design', 'Pin')).toHaveAttribute('aria-pressed', 'false')

    const pinned = renderPage()
    const documentsPin = pinButton('Documents', 'Pinned')
    expect(documentsPin).toBeEnabled()
    expect(documentsPin).toHaveAttribute('aria-pressed', 'true')
    fireEvent.click(documentsPin)
    expect(pinned.setPrefs).toHaveBeenCalledWith({ pinned: [], slotCount: 3, showOverview: true })

    const full = renderPage({ prefs: { pinned: ['documents'], slotCount: 1, showOverview: true } })
    const blocked = pinButton('Design', 'Slots full')
    expect(blocked).toBeDisabled()
    expect(blocked).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(blocked)
    expect(full.setPrefs).not.toHaveBeenCalled()
    expect(pinButton('Documents', 'Pinned')).toBeEnabled()

    const fixed = renderPage()
    const always = pinButton('Assistant', 'Always shown')
    expect(always).toBeDisabled()
    expect(always).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(always)
    expect(fixed.setPrefs).not.toHaveBeenCalled()
  })

  it('toggles Show Overview without touching the pinned list', () => {
    const shown = renderPage()
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show Overview in sidebar' }))
    expect(shown.setPrefs).toHaveBeenCalledWith({ pinned: ['documents'], slotCount: 3, showOverview: false })

    const hidden = renderPage({ prefs: { pinned: ['documents', 'design'], slotCount: 4, showOverview: false } })
    const box = screen.getByRole('checkbox', { name: 'Show Overview in sidebar' })
    expect(box).not.toBeChecked()
    fireEvent.click(box)
    expect(hidden.setPrefs).toHaveBeenCalledWith({
      pinned: ['documents', 'design'],
      slotCount: 4,
      showOverview: true,
    })
  })

  it('shows the slots-full note and opens Settings from its link', () => {
    const { open, onOpenSettings } = renderPage({
      prefs: { pinned: ['documents', 'design', 'kb'], slotCount: 3, showOverview: true },
    })
    expect(screen.getByText(/All sidebar slots are in use/)).toHaveTextContent(
      'All sidebar slots are in use. Unpin one to pin another, or add slots in Settings › General.',
    )
    fireEvent.click(screen.getByRole('link', { name: 'Settings › General' }))
    expect(onOpenSettings).toHaveBeenCalledTimes(1)
    expect(open).not.toHaveBeenCalled()

    renderPage()
    expect(screen.queryByText(/All sidebar slots are in use/)).not.toBeInTheDocument()
  })

  it('has no approvals row or count: approvals are decided in the assistant (M4 A6)', () => {
    renderPage()
    expect(screen.queryByRole('status', { name: /waiting/ })).not.toBeInTheDocument()
    expect(screen.queryByText('Approvals')).not.toBeInTheDocument()
  })

  it('shows the kernel capabilities a component was actually granted, read-only', () => {
    renderPage({
      grantsFor: (id) => id === 'documents' ? ['events'] : id === 'sin90' ? [] : undefined,
    })
    expect(within(row('Documents')).getByText('Kernel capabilities: Send events under this module\'s name')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('Kernel capabilities: none')).toBeInTheDocument()
    expect(within(row('Assistant')).queryByText(/Kernel capabilities/)).not.toBeInTheDocument()
    expect(within(row('Documents')).queryByRole('textbox')).not.toBeInTheDocument()

    act(() => setLocale('zh'))
    expect(within(row('文档')).getByText('内核能力：以这个模块的名字发出事件')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('内核能力：无')).toBeInTheDocument()
    act(() => setLocale('th'))
    expect(within(row('เอกสาร')).getByText('ความสามารถเคอร์เนล: ส่งเหตุการณ์ในชื่อของโมดูลนี้')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('ความสามารถเคอร์เนล: ไม่มี')).toBeInTheDocument()
    act(() => setLocale('en'))
  })

  it('offers stop authorization only on a module that needs a card', () => {
    const onRevoke = vi.fn()
    renderPage({
      grantsFor: (id) => id === 'documents' || id === 'sin90' ? ['events'] : undefined,
      consentFor: (id) => id === 'documents' ? 'exempt' : id === 'sin90' ? 'granted' : undefined,
      onRevoke,
    })
    expect(within(row('Documents')).queryByRole('button', { name: 'Stop authorization' })).not.toBeInTheDocument()
    fireEvent.click(within(row('Sin90')).getByRole('button', { name: 'Stop authorization' }))
    expect(onRevoke).toHaveBeenCalledWith('sin90')
    act(() => setLocale('zh'))
    expect(within(row('文档')).queryByRole('button', { name: '停止授权' })).not.toBeInTheDocument()
    expect(within(row('Sin90')).getByRole('button', { name: '停止授权' })).toBeInTheDocument()
    act(() => setLocale('th'))
    expect(within(row('Sin90')).getByRole('button', { name: 'หยุดการอนุญาต' })).toBeInTheDocument()
    act(() => setLocale('en'))
  })

  it('shows an isolation tag on the component row and hides it when the card has none', () => {
    renderPage({
      isolationFor: (id) => {
        if (id === 'documents') return { state: 'isolated', mechanism: 'seatbelt' }
        if (id === 'sin90') return { state: 'not_isolated', reason: 'form_not_covered' }
        if (id === 'knowledgeBase') return { state: 'not_isolated', reason: 'platform_unsupported' }
        return undefined
      },
    })
    expect(within(row('Documents')).getByText('Isolated')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('Not isolated · This kind of component is not isolated')).toBeInTheDocument()
    expect(within(row('Knowledge Base')).getByText('Not isolated · Isolation is not available on this platform')).toBeInTheDocument()
    expect(within(row('Assistant')).queryByText(/Isolated|Not isolated/)).not.toBeInTheDocument()

    act(() => setLocale('zh'))
    expect(within(row('文档')).getByText('已隔离')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('未隔离 · 此类组件暂不隔离')).toBeInTheDocument()
    expect(within(row('知识库')).getByText('未隔离 · 此平台暂不支持隔离')).toBeInTheDocument()
    act(() => setLocale('th'))
    expect(within(row('เอกสาร')).getByText('แยกส่วนแล้ว')).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('ยังไม่แยกส่วน · ส่วนประกอบประเภทนี้ยังไม่ถูกแยกส่วน')).toBeInTheDocument()
    expect(within(row('คลังความรู้')).getByText('ยังไม่แยกส่วน · แพลตฟอร์มนี้ยังไม่รองรับการแยกส่วน')).toBeInTheDocument()
    act(() => setLocale('en'))
  })

  it('labels builtin rows Built-in, hides the default Open label (same word as the Open button), and lets statusFor replace either', () => {
    renderPage({ statusFor: (id) => (id === 'design' ? 'Downloaded' : undefined) })
    expect(within(row('Documents')).getByText('Built-in', { selector: '.cap-status' })).toBeInTheDocument()
    expect(within(row('Translate')).queryByText('Open', { selector: '.cap-status' })).not.toBeInTheDocument()
    expect(within(row('Design')).getByText('Downloaded', { selector: '.cap-status' })).toBeInTheDocument()
  })

  it('uses the same keys in en, zh and th, and relabels when the locale changes', () => {
    const en = Object.keys(capabilitiesMessages.en).sort()
    expect(en.length).toBeGreaterThan(0)
    expect(Object.keys(capabilitiesMessages.zh).sort()).toEqual(en)
    expect(Object.keys(capabilitiesMessages.th).sort()).toEqual(en)
    for (const key of en) {
      expect(capabilitiesMessages.en[key as keyof typeof capabilitiesMessages.en].trim()).not.toBe('')
      expect(capabilitiesMessages.zh[key as keyof typeof capabilitiesMessages.zh].trim()).not.toBe('')
      expect(capabilitiesMessages.th[key as keyof typeof capabilitiesMessages.th].trim()).not.toBe('')
    }

    renderPage()
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Capabilities')
    act(() => setLocale('zh'))
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('能力中心')
    expect(screen.getByText('内置在 Agent24 里')).toBeInTheDocument()
    expect(within(row('文档')).getByText('导入、阅读和处理文档。')).toBeInTheDocument()
    expect(screen.getByRole('checkbox', { name: '在侧边栏显示总览' })).toBeInTheDocument()
    act(() => setLocale('th'))
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('ความสามารถ')
    expect(screen.getByText('มากับ Agent24')).toBeInTheDocument()
    expect(within(row('เอกสาร')).getByText('นำเข้า อ่าน และทำงานกับเอกสารของคุณ')).toBeInTheDocument()
    act(() => setLocale('en'))
  })
})

const EMPTY_OS_LIST: DomainOsList = { modules: [] }
type DocStatus = { bundled: boolean; installed: boolean; externalDaemon: boolean }
type Res = { ok: boolean; status: number; data: unknown }

function mountOs(opts: {
  osList?: DomainOsList
  onOsPatch?: (name: string, enabled: boolean) => DomainOsList
  docStatus?: () => DocStatus
  uninstall?: () => Promise<Res>
  install?: () => Promise<Res>
  kernelConsent?: () => unknown
} = {}) {
  const backendProxy = vi.fn((req: { method: string; path: string; body?: unknown }) => {
    if (req.method === 'GET' && req.path === '/api/v1/os') {
      return Promise.resolve({ ok: true, status: 200, data: opts.osList ?? EMPTY_OS_LIST })
    }
    if (req.method === 'GET' && req.path.endsWith('/kernel-consent') && opts.kernelConsent) {
      return Promise.resolve({ ok: true, status: 200, data: opts.kernelConsent() })
    }
    if (req.method === 'POST' && req.path.endsWith('/kernel-consent')) {
      return Promise.resolve({ ok: false, status: 403, data: { error: { code: 'presence_denied', message: 'no' } } })
    }
    return Promise.resolve({ ok: true, status: 200, data: {} })
  })
  const osModuleSetEnabled = vi.fn((name: string, enabled: boolean) => {
    const data = opts.onOsPatch ? opts.onOsPatch(name, enabled) : EMPTY_OS_LIST
    return Promise.resolve({ ok: true, status: 200, data })
  })
  const ok = (): Promise<Res> => Promise.resolve({ ok: true, status: 200, data: { ok: true } })
  const osModuleUninstall = vi.fn(opts.uninstall ?? ok)
  const osModuleInstallBundled = vi.fn(opts.install ?? ok)
  const moduleStatus = vi.fn(() => Promise.resolve(opts.docStatus?.() ?? { bundled: false, installed: false, externalDaemon: false }))
  window.agent24 = {
    backendProxy,
    osModuleSetEnabled,
    osModuleUninstall,
    osModuleInstallBundled,
    documents: { moduleStatus },
  } as never
  renderPage()
  return { backendProxy, osModuleSetEnabled, osModuleUninstall, osModuleInstallBundled, moduleStatus }
}

const SIN90: DomainOsView = {
  name: 'sin90', namespace: '/api/v1/sin90', version: '0.5.0', enabled: true,
  state: 'mounted', granted: ['events', 'scheduler'], missing_models: [],
  resources: 'ok', restart_required: false,
}

describe('CapabilitiesPage — mount controls', () => {
  beforeEach(() => { vi.restoreAllMocks(); setLocale('zh') })

  it('shows version and mount state on the Sin90 card, without the route or granted tags', async () => {
    const { backendProxy } = mountOs({ osList: { modules: [SIN90] } })
    await waitFor(() => expect(within(row('Sin90')).getByText('v0.5.0')).toBeInTheDocument())
    expect(within(row('Sin90')).getByText('已挂载')).toBeInTheDocument()
    expect(within(row('Sin90')).queryByText('/api/v1/sin90')).not.toBeInTheDocument()
    expect(within(row('Sin90')).queryByText('events')).not.toBeInTheDocument()
    expect(within(row('Sin90')).queryByText('scheduler')).not.toBeInTheDocument()
    expect(backendProxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/os' })
  })

  it('shows missing models and a restart-required badge when reported', async () => {
    mountOs({
      osList: {
        modules: [{ ...SIN90, resources: 'missing', missing_models: ['Qwen3-8B-4bit'], restart_required: true }],
      },
    })
    await waitFor(() => expect(within(row('Sin90')).getByText(/缺少模型：Qwen3-8B-4bit/)).toBeInTheDocument())
    expect(within(row('Sin90')).getByText('需重启')).toBeInTheDocument()
  })

  it('a registry_error from the daemon is surfaced', async () => {
    mountOs({ osList: { modules: [], registry_error: 'os.json disables ["ghost"]' } })
    await waitFor(() => expect(screen.getByText('os.json disables ["ghost"]')).toBeInTheDocument())
  })

  it('enabling Sin90 when it still needs consent shows the card, and a denial leaves it mounted', async () => {
    const off: DomainOsView = { ...SIN90, enabled: false, state: 'disabled', granted: [] }
    const { osModuleSetEnabled } = mountOs({
      osList: { modules: [off] },
      onOsPatch: () => ({ modules: [{ ...off, enabled: true, state: 'mounted' }] }),
      kernelConsent: () => ({
        module: 'sin90', class: 'missing', fingerprint: 'k=events;o=', version: '0.5.0',
        team: null, origin: 'local', isolated: true, capabilities: ['events'], consented: null,
      }),
    })
    fireEvent.click(await screen.findByRole('button', { name: '启用' }))
    expect(await screen.findByRole('checkbox', { name: '以这个模块的名字发出事件' })).toBeChecked()
    fireEvent.click(screen.getByRole('button', { name: '继续' }))
    expect(await screen.findByText(/模块还在，只是没有内核能力/)).toBeInTheDocument()
    expect(within(row('Sin90')).getByText('已挂载')).toBeInTheDocument()
    expect(screen.queryByText('失败')).not.toBeInTheDocument()
    expect(osModuleSetEnabled).toHaveBeenCalledWith('sin90', true)
  })

  it('clicking 停用 turns that card off and refreshes from the response', async () => {
    const { osModuleSetEnabled } = mountOs({
      osList: { modules: [SIN90] },
      onOsPatch: (name, enabled) => ({ modules: [{ ...SIN90, name, enabled, state: enabled ? 'mounted' : 'disabled' }] }),
    })
    fireEvent.click(await screen.findByRole('button', { name: '停用' }))
    await waitFor(() => expect(within(row('Sin90')).getByText('已停用')).toBeInTheDocument())
    expect(osModuleSetEnabled).toHaveBeenCalledWith('sin90', false)
    expect(within(row('Sin90')).getByRole('button', { name: '启用' })).toBeInTheDocument()
  })
})

describe('CapabilitiesPage — documents uninstall / install', () => {
  beforeEach(() => { vi.restoreAllMocks(); setLocale('zh') })
  const DOCS: DomainOsView = {
    name: 'documents', namespace: '/api/v1/documents', version: '0.2.0', enabled: true,
    state: 'mounted', granted: ['events', 'models'], missing_models: [], resources: 'ok', restart_required: false,
  }

  it('installed and listed: an Uninstall button on the documents card only', async () => {
    const { osModuleUninstall, backendProxy } = mountOs({
      osList: { modules: [SIN90, DOCS] },
      docStatus: () => ({ bundled: true, installed: true, externalDaemon: false }),
    })
    const button = await within(row('文档')).findByRole('button', { name: '卸载' })
    expect(screen.getAllByRole('button', { name: '卸载' })).toHaveLength(1)
    expect(within(row('文档')).getByText('v0.2.0')).toBeInTheDocument()
    expect(within(row('文档')).queryByText('events')).not.toBeInTheDocument()
    fireEvent.click(button)
    await waitFor(() => expect(osModuleUninstall).toHaveBeenCalledOnce())
    await waitFor(() => expect(backendProxy.mock.calls.filter(([r]) => r.path === '/api/v1/os').length).toBe(2))
  })

  it('uninstalled but the daemon still lists it: says to restart, no buttons for it', async () => {
    mountOs({ osList: { modules: [DOCS] }, docStatus: () => ({ bundled: true, installed: false, externalDaemon: true }) })
    expect(await within(row('文档')).findByText('已卸载，重启 daemon 后生效')).toBeInTheDocument()
    expect(within(row('文档')).getByText(/agent24 daemon stop && agent24 daemon start/)).toBeInTheDocument()
    expect(within(row('文档')).queryByRole('button', { name: '卸载' })).toBeNull()
    expect(within(row('文档')).queryByRole('button', { name: '安装' })).toBeNull()
    expect(within(row('文档')).queryByRole('button', { name: '停用' })).toBeNull()
  })

  it('a failed install keeps the Install button, with the error beside it', async () => {
    const fail = (): Promise<Res> => Promise.resolve({ ok: false, status: 500, data: { error: { code: 'signature_invalid', message: '失败：a sealed resource is missing or invalid' } } })
    mountOs({ osList: { modules: [SIN90] }, docStatus: () => ({ bundled: true, installed: false, externalDaemon: false }), install: fail })
    fireEvent.click(await within(row('文档')).findByRole('button', { name: '安装' }))
    expect(await screen.findByText(/安装文档失败：.*sealed resource/)).toBeInTheDocument()
    await waitFor(() => expect(within(row('文档')).getByRole('button', { name: '安装' })).toBeEnabled())
    expect(screen.getByText('Sin90')).toBeInTheDocument()
  })

  it('not installed and the app carries it: an Install button on the documents card', async () => {
    let status: DocStatus = { bundled: true, installed: false, externalDaemon: false }
    const { osModuleInstallBundled } = mountOs({
      osList: { modules: [SIN90] },
      docStatus: () => status,
      install: () => { status = { ...status, installed: true }; return Promise.resolve({ ok: true, status: 200, data: { ok: true } }) },
    })
    expect(await within(row('文档')).findByText('未安装。Agent24 自带，可在这里安装。')).toBeInTheDocument()
    fireEvent.click(within(row('文档')).getByRole('button', { name: '安装' }))
    await waitFor(() => expect(osModuleInstallBundled).toHaveBeenCalledOnce())
    expect(await within(row('文档')).findByText('已安装，daemon 重启后挂载。')).toBeInTheDocument()
    expect(within(row('文档')).queryByRole('button', { name: '安装' })).toBeNull()
  })

  it('installed but not listed, daemon started outside the app: the CLI restart command', async () => {
    mountOs({ osList: { modules: [] }, docStatus: () => ({ bundled: true, installed: true, externalDaemon: true }) })
    expect(await within(row('文档')).findByText(/agent24 daemon stop && agent24 daemon start/)).toBeInTheDocument()
  })

  it('no bundle and not installed: the documents card has no install control', async () => {
    mountOs({ osList: { modules: [SIN90] }, docStatus: () => ({ bundled: false, installed: false, externalDaemon: false }) })
    await screen.findByText('Sin90')
    expect(within(row('文档')).queryByRole('button', { name: '安装' })).toBeNull()
    expect(within(row('文档')).queryByText(/未安装/)).toBeNull()
  })

  it('a failure is shown with its message, after the list is read again', async () => {
    const fail = (): Promise<Res> => Promise.resolve({ ok: false, status: 500, data: { error: { code: 'cli_failed', message: '失败：agent24 os uninstall documents (rc=2): store locked' } } })
    mountOs({ osList: { modules: [DOCS] }, docStatus: () => ({ bundled: true, installed: true, externalDaemon: false }), uninstall: fail })
    fireEvent.click(await within(row('文档')).findByRole('button', { name: '卸载' }))
    expect(await screen.findByText(/卸载文档失败：.*store locked/)).toBeInTheDocument()
  })

  it('cancelled in the dialog: no error', async () => {
    const cancel = (): Promise<Res> => Promise.resolve({ ok: false, status: 499, data: { error: { code: 'cancelled', message: 'cancelled' } } })
    const { osModuleUninstall } = mountOs({ osList: { modules: [DOCS] }, docStatus: () => ({ bundled: true, installed: true, externalDaemon: false }), uninstall: cancel })
    fireEvent.click(await within(row('文档')).findByRole('button', { name: '卸载' }))
    await waitFor(() => expect(osModuleUninstall).toHaveBeenCalledOnce())
    expect(screen.queryByText(/失败/)).toBeNull()
  })
})
