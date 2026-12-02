// UI-24：前进 / 后退的状态，给顶栏和侧栏的按钮用。
import { useCallback, useContext, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { CapabilitiesContext, NavPrefsContext } from '../capabilities/types'
import { useCapabilityRoute, type Route } from '../capabilities/providers'
import { capabilitiesMessages } from '../capabilities/capabilities.i18n'
import { useT } from '../i18n'
import { appMessages } from '../App.i18n'
import { chatMessages } from '../pages/Chat.i18n'
import { getHistoryState, openConversation, showAssistantPanel, subscribeHistory } from '../pages/chat/history'
import { closeOpenDocument, documentTitle, getInside, isDocumentGone, showingDocument, subscribeInside } from './places'
import { openDocument } from '../pages/documents/doc-focus'
import { modalOpen } from '../ui/modal'
import { EMPTY_TRAIL, step, target, visit, type Place, type Trail } from './trail'

export type NavTarget = { place: Place | null; label: string; blocked: boolean; go: () => void }

function stripSettings(route: Route): Route {
  if (route.kind === 'page' && route.page === 'settings') return { kind: 'page', page: 'settings' }
  return route
}

export function useNavigation({ page, mac }: { page: string | undefined; mac: boolean }): { back: NavTarget; forward: NavTarget } {
  const { route, go } = useCapabilityRoute()
  const { defs } = useContext(CapabilitiesContext)
  const { prefs } = useContext(NavPrefsContext)
  const inside = useSyncExternalStore(subscribeInside, getInside)
  const { items, busy } = useSyncExternalStore(subscribeHistory, getHistoryState)
  const appT = useT(appMessages)
  const capT = useT(capabilitiesMessages)
  const chatT = useT(chatMessages)
  const [trail, setTrail] = useState<Trail>(EMPTY_TRAIL)
  const trailRef = useRef(trail)

  // 存下来过的对话。不在列表里的对话 id 分两种：存过又不见了的是删掉了，
  // 后退跳过；从没存过的是助理面板（没发过消息的新对话），后退回面板。
  const saved = useRef(new Set<string>())
  for (const i of items) saved.current.add(i.id)
  const itemsRef = useRef(items)
  itemsRef.current = items
  const isPanel = useCallback((p: Place): boolean =>
    p.page === 'assistant' && p.conversation !== null
    && !itemsRef.current.some(i => i.id === p.conversation) && !saved.current.has(p.conversation), [])

  const valid = useCallback((p: Place): boolean => {
    if (p.page === 'home' && !prefs.showOverview) return false
    const r = p.route
    if (r.kind === 'capability' && !defs.some(d => d.id === r.id)) return false
    if (p.conversation !== null && p.conversation !== getInside().conversation
      && !items.some(i => i.id === p.conversation) && !isPanel(p)) return false
    if (p.document !== null && isDocumentGone(p.document)) return false
    return true
  }, [prefs.showOverview, defs, items, isPanel])

  useEffect(() => {
    if (page === 'home' && !prefs.showOverview) return
    const now = getInside()
    const place: Place = {
      route: stripSettings(route),
      page: page ?? (route.kind === 'page' ? route.page : route.id),
      conversation: page === 'assistant' ? now.conversation : null,
      document: page === 'documents' ? now.document : null,
    }
    const next = visit(trailRef.current, place, isPanel)
    trailRef.current = next
    setTrail(next)
  }, [route, page, inside, prefs.showOverview])

  const labelOf = (p: Place): string => {
    if (p.page === 'assistant') {
      const title = p.conversation ? items.find(i => i.id === p.conversation)?.title : undefined
      return title ? title : chatT('newChat')
    }
    const documentsName = () => {
      const def = defs.find(d => d.id === 'documents' || d.page === 'documents')
      return def ? capT(def.nameKey) : appT('nav.documents')
    }
    if (p.page === 'documents' && p.document) return documentTitle(p.document) ?? documentsName()
    const r = p.route
    const def = r.kind === 'capability' ? defs.find(d => d.id === r.id) : defs.find(d => d.page === p.page)
    if (def) return capT(def.nameKey)
    if (p.page === 'home') return appT('nav.home')
    if (p.page === 'capabilities') return appT('nav.capabilities')
    if (p.page === 'settings') return appT('nav.settings')
    return p.page
  }

  const move = (way: 'back' | 'forward') => {
    const current = trailRef.current
    const place = target(current, way, valid)
    if (!place) return
    const now = getInside()
    if (getHistoryState().busy && place.conversation !== null && place.conversation !== now.conversation) return
    if (!go(place.route)) return
    const next = step(current, way, valid)
    trailRef.current = next
    setTrail(next)
    if (place.page === 'assistant' && place.conversation !== null && place.conversation !== getInside().conversation) {
      if (isPanel(place)) showAssistantPanel()
      else openConversation(place.conversation)
    }
    if (place.page === 'documents') {
      if (place.document !== null && place.document !== getInside().document) {
        openDocument(place.document)
        showingDocument(place.document)
      } else if (place.document === null && getInside().document !== null) {
        closeOpenDocument()
        showingDocument(null)
      }
    }
  }

  const moveRef = useRef(move)
  moveRef.current = move
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || modalOpen()) return
      let way: 'back' | 'forward' | null = null
      if (mac) {
        if (!event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
        if (event.key === '[') way = 'back'
        else if (event.key === ']') way = 'forward'
      } else {
        if (!event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
        if (event.key === 'ArrowLeft') way = 'back'
        else if (event.key === 'ArrowRight') way = 'forward'
      }
      if (!way) return
      event.preventDefault()
      moveRef.current(way)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [mac])

  const blocked = (p: Place | null) => !!p && busy && p.conversation !== null && p.conversation !== inside.conversation
  const backPlace = target(trail, 'back', valid)
  const forwardPlace = target(trail, 'forward', valid)
  return {
    back: { place: backPlace, label: backPlace ? labelOf(backPlace) : '', blocked: blocked(backPlace), go: () => move('back') },
    forward: { place: forwardPlace, label: forwardPlace ? labelOf(forwardPlace) : '', blocked: blocked(forwardPlace), go: () => move('forward') },
  }
}
