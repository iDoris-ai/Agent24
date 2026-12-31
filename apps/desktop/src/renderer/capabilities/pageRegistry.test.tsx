// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import type { BackendProxyRequest } from '../../shared/ipc-types'
import { setLocale } from '../i18n'
import { App } from '../App'
import { CapabilityPage } from './CapabilityPage'
import { CAPABILITY_PAGE_REGISTRY, PAGE_REGISTRY, SHELL_PAGE_IDS } from './pageRegistry'
import { CAPABILITIES } from './registry'
import type { CapabilityDef } from './types'
import { Sin90Page } from '../pages/sin90/Sin90Page'
import DocumentsPage from '../pages/documents/Documents'
import SchedulesPage from '../pages/Schedules'
import CommunicationPage from '../pages/comm/Communication'
import VoicePanel from '../pages/voice/VoicePanel'
import CreativePage from '../pages/Creative'
import KnowledgePage from '../pages/Knowledge'
import MemoryPage from '../pages/Memory'
import ArkPage from '../pages/ark/ArkPage'

const sin90 = CAPABILITIES.find((item) => item.id === 'sin90')!
const cos72 = CAPABILITIES.find((item) => item.id === 'cos72')!
const mediaBase = CAPABILITIES.find((item) => item.id === 'mediaBase')!
const create = CAPABILITIES.find((item) => item.id === 'create')!

describe('PAGE_REGISTRY (App page dispatch)', () => {
  it('maps every registered page id to its component', () => {
    expect(PAGE_REGISTRY.documents.Component).toBe(DocumentsPage)
    expect(PAGE_REGISTRY.schedules.Component).toBe(SchedulesPage)
    expect(PAGE_REGISTRY.communication.Component).toBe(CommunicationPage)
    expect(PAGE_REGISTRY.voice.Component).toBe(VoicePanel)
    expect(PAGE_REGISTRY.creative.Component).toBe(CreativePage)
    expect(PAGE_REGISTRY.memory.Component).toBe(MemoryPage)
    expect(PAGE_REGISTRY.ark.Component).toBe(ArkPage)
    expect(PAGE_REGISTRY.knowledgeBase.render).toBeTypeOf('function')
    const open = PAGE_REGISTRY.knowledgeBase.render!({ route: { kind: 'page', page: 'knowledgeBase', connectionSettings: true, key: 7 } })
    expect(open.type).toBe(KnowledgePage)
    expect(open.props.connectionSettingsRequest).toBe(7)
    const viaCapability = PAGE_REGISTRY.knowledgeBase.render!({ route: { kind: 'capability', id: 'knowledgeBase', origin: 'sidebar' } })
    expect(viaCapability.props.connectionSettingsRequest).toBe(0)
    expect(PAGE_REGISTRY.assistant.shell).toBe('chat')
    expect(PAGE_REGISTRY.models.shell).toBe('lazy')
  })

  it('derives the CapabilityPage exclusion list from the table keys', () => {
    // The historical hardcoded list this table replaces.
    expect([...SHELL_PAGE_IDS].sort()).toEqual([
      'assistant', 'documents', 'schedules', 'communication', 'voice',
      'creative', 'knowledgeBase', 'models', 'memory', 'ark',
    ].sort())
  })

  it('leaves unregistered page ids to the CapabilityPage fallback', () => {
    for (const page of ['create', 'mediaBase', 'sin90', 'cos72', 'module:hello']) {
      expect(SHELL_PAGE_IDS.has(page)).toBe(false)
      expect(PAGE_REGISTRY[page]).toBeUndefined()
    }
  })
})

describe('CAPABILITY_PAGE_REGISTRY (CapabilityPage dispatch)', () => {
  it('registers the mounted page, shell layout and placeholder keys as data', () => {
    expect(CAPABILITY_PAGE_REGISTRY.sin90.mounted).toBe(Sin90Page)
    expect(CAPABILITY_PAGE_REGISTRY.sin90.mountedLayout).toBe('bare')
    expect(CAPABILITY_PAGE_REGISTRY.mediaBase.nextKey).toBe('next.mediaBase')
    expect(CAPABILITY_PAGE_REGISTRY.create.nextKey).toBe('next.create')
    expect(CAPABILITY_PAGE_REGISTRY.cos72).toBeUndefined()
  })
})

let modules: unknown[] = []
let components: unknown[] = []

function module(name: string, version: string, state = 'mounted') {
  return {
    name, namespace: `/api/v1/${name}`, version, enabled: true, state,
    granted: [], missing_models: [], resources: 'ok', restart_required: false,
  }
}

beforeEach(() => {
  setLocale('en')
  modules = []
  components = []
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    value: {
      backendProxy: async (req: BackendProxyRequest) => {
        if (req.path === '/api/v1/os') return { ok: true, status: 200, data: { modules } }
        if (req.path === '/api/v1/components') return { ok: true, status: 200, data: { components } }
        if (req.path === '/api/v1/sin90/today') {
          return { ok: true, status: 200, data: { must_do: [], deep_block: null, inbox: [], carry_over_candidates: [] } }
        }
        if (req.path === '/api/v1/sin90/directions') return { ok: true, status: 200, data: { directions: [] } }
        if (req.path === '/api/v1/sin90/areas') return { ok: true, status: 200, data: { areas: [] } }
        if (req.path.startsWith('/api/v1/sin90/tasks')) return { ok: true, status: 200, data: { tasks: [] } }
        return { ok: true, status: 200, data: { status: 'ok', ts: Date.now(), schedules: [], runs: [] } }
      },
      osPackageInstall: vi.fn(async () => ({ ok: true, status: 200, data: { version: '0.5.3' } })),
      osPackageLatest: vi.fn(async () => ({ ok: true, status: 200, data: { version: '0.5.3' } })),
      onOsPackageProgress: () => () => {},
      getAppVersion: vi.fn(async () => '1.0.0'),
      backendEndpoint: vi.fn(async () => ({ port: 60128 })),
      retryBackend: vi.fn(async () => null),
      getNavPrefs: vi.fn(async () => ({ pinned: ['documents', 'design', 'create'], slotCount: 3, showOverview: true })),
      setNavPrefs: vi.fn(async () => undefined),
      agentearSnapshot: vi.fn(async () => []),
      modelCallSnapshot: vi.fn(async () => []),
      onAgentEarEvent: vi.fn(() => () => {}),
      onModelCallEvent: vi.fn(() => () => {}),
      documents: {
        request: vi.fn(({ op }: { op: string }) => Promise.resolve({ ok: true, status: 200, data:
          op === 'list' ? { documents: [], next_cursor: null } : { storage: { state: 'ready' } },
        })),
        onImportProgress: () => () => {},
        onEvent: () => () => {},
      },
    },
  })
})

afterEach(() => cleanup())

describe('CapabilityPage renders from the registry', () => {
  it('renders a registered id (sin90) to its mounted page inside the bare shell', async () => {
    modules = [module('sin90', '0.5.2')]
    const { container } = render(<CapabilityPage capability={sin90} />)
    expect(await screen.findByRole('heading', { name: 'Sin90 · Life system' })).toBeInTheDocument()
    expect(container.querySelector('main.cap-mounted')).not.toBeNull()
  })

  it('keeps an unregistered domainOs id (cos72) on the default shell, even when mounted', async () => {
    modules = [module('cos72', '0.5.2')]
    const { container } = render(<CapabilityPage capability={cos72} />)
    expect(await screen.findByRole('status')).toHaveTextContent('Installed v0.5.2')
    expect(container.querySelector('main.cap-mounted')).toBeNull()
    expect(screen.queryByRole('heading', { name: 'Sin90 · Life system' })).not.toBeInTheDocument()
  })

  it('uses the registered placeholder keys for mediaBase and create', () => {
    render(<CapabilityPage capability={mediaBase} />)
    expect(screen.getByText('Set up your Immich service, then connect your media library.')).toBeInTheDocument()
    cleanup()
    render(<CapabilityPage capability={create} />)
    expect(screen.getByText('Install and connect a video creation service to start creating.')).toBeInTheDocument()
  })

  it('falls back to the default placeholder branch for an unregistered id', () => {
    const unknown: CapabilityDef = {
      id: 'unknownService', group: 'services', page: 'unknownService', builtin: false,
      nameKey: 'memory.name', descKey: 'memory.description',
    }
    render(<CapabilityPage capability={unknown} />)
    expect(screen.getByRole('status')).toHaveTextContent('Not set up')
    expect(screen.getByText('Set up this service, then connect it to Agent24.')).toBeInTheDocument()
  })
})

describe('App renders pages from PAGE_REGISTRY', () => {
  it('renders a registered page (documents) and falls back to CapabilityPage for an unregistered one (mediaBase)', async () => {
    await act(async () => { render(<App />) })
    const nav = within(screen.getByRole('navigation', { name: 'Main navigation' }))
    fireEvent.click(nav.getByRole('button', { name: 'Documents' }))
    expect(await screen.findByText('No documents yet.')).toBeInTheDocument()
    fireEvent.click(nav.getByRole('button', { name: 'Capabilities' }))
    fireEvent.click(within(screen.getByRole('main')).getByRole('button', { name: 'Media Base' }))
    expect(await screen.findByText('Set up your Immich service, then connect your media library.')).toBeInTheDocument()
    expect(screen.getByRole('navigation', { name: 'Breadcrumb' })).toHaveTextContent('Capabilities›Media Base')
  })
})
