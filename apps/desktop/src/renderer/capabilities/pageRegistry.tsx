// Page dispatch tables for the desktop shell (desktop page dispatch).
//
// The shell renders pages from these tables instead of per-id `if` branches:
// a page or capability id is looked up here, and ids with no entry fall
// through to the default rendering. Registering a module page means adding a
// row here, not a branch in App.tsx or CapabilityPage.tsx. Rendering must
// stay pixel-identical to the branches these tables replace: same component,
// same props, same lazy/Suspense boundaries.
//
// - PAGE_REGISTRY: page id (CapabilityDef.page) -> how App.tsx renders it.
//   Ids with no entry are capability pages rendered by CapabilityPage;
//   SHELL_PAGE_IDS is the exclusion list derived from the table's keys.
// - CAPABILITY_PAGE_REGISTRY: capability id -> the page component and shell
//   CapabilityPage uses for it. Ids with no entry keep the default branches
//   (domain-OS shell for the domainOs group, placeholder otherwise).

import type { ComponentType, ReactElement } from 'react'
import type { Route } from './providers'
import DocumentsPage from '../pages/documents/Documents'
import SchedulesPage from '../pages/Schedules'
import CommunicationPage from '../pages/comm/Communication'
import VoicePanel from '../pages/voice/VoicePanel'
import CreativePage from '../pages/Creative'
import KnowledgePage from '../pages/Knowledge'
import MemoryPage from '../pages/Memory'
import ArkPage from '../pages/ark/ArkPage'
import { Sin90Page } from '../pages/sin90/Sin90Page'

/** What App.tsx knows about a page id. */
export interface PageEntry {
  /** Rendered as <Component /> with no props. */
  Component?: ComponentType
  /** Rendered through this function when the page's props come from the route. */
  render?: (ctx: { route: Route }) => ReactElement
  /** Rendered by a dedicated block in App.tsx: the always-mounted chat (M1-T14)
   *  or a lazy page whose import must stay in App.tsx (UI-38). */
  shell?: 'chat' | 'lazy'
}

export const PAGE_REGISTRY: Record<string, PageEntry> = {
  assistant: { shell: 'chat' },
  documents: { Component: DocumentsPage },
  schedules: { Component: SchedulesPage },
  communication: { Component: CommunicationPage },
  voice: { Component: VoicePanel },
  creative: { Component: CreativePage },
  knowledgeBase: {
    render: ({ route }) => (
      <KnowledgePage connectionSettingsRequest={route.kind === 'page' && route.page === 'knowledgeBase' && route.connectionSettings ? (route.key ?? 1) : 0} />
    ),
  },
  models: { shell: 'lazy' },
  memory: { Component: MemoryPage },
  ark: { Component: ArkPage },
}

/** Page ids with a dedicated renderer; every other capability page goes to CapabilityPage. */
export const SHELL_PAGE_IDS: ReadonlySet<string> = new Set(Object.keys(PAGE_REGISTRY))

/** What CapabilityPage.tsx knows about a capability id. */
export interface CapabilityPageEntry {
  /** Page shown inside the domain-OS shell once the module is mounted. */
  mounted?: ComponentType
  /** Mounted shell layout: 'bare' renders the page without the PageHeader/status
   *  head (Sin90); the default 'page' layout keeps them. */
  mountedLayout?: 'page' | 'bare'
  /** i18n key of the placeholder's "next" line; defaults to 'next.service'. */
  nextKey?: string
}

export const CAPABILITY_PAGE_REGISTRY: Record<string, CapabilityPageEntry> = {
  sin90: { mounted: Sin90Page, mountedLayout: 'bare' },
  mediaBase: { nextKey: 'next.mediaBase' },
  create: { nextKey: 'next.create' },
}
