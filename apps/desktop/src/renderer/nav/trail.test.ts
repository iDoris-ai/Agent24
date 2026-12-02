import { describe, expect, it } from 'vitest'
import { EMPTY_TRAIL, TRAIL_MAX, samePlace, step, target, visit, type Place, type Trail } from './trail'

const page = (p: string): Place => ({ route: { kind: 'page', page: p }, page: p, conversation: null, document: null })
const chat = (id: string | null): Place => ({ route: { kind: 'capability', id: 'assistant', origin: 'sidebar' }, page: 'assistant', conversation: id, document: null })
const doc = (id: string | null): Place => ({ route: { kind: 'capability', id: 'documents', origin: 'sidebar' }, page: 'documents', conversation: null, document: id })
const go = (...places: Place[]): Trail => places.reduce((t, p) => visit(t, p), EMPTY_TRAIL)
const name = (p: Place | null) => p && [p.page, p.conversation ?? p.document].filter(Boolean).join('/')
const names = (t: Trail) => ({ back: t.back.map(name), current: name(t.current), forward: t.forward.map(name) })
const all = () => true

describe('trail', () => {
  it('同一站只看页面、对话和文档，不看从哪打开的', () => {
    expect(samePlace(chat('a'), chat('a'))).toBe(true)
    expect(samePlace(chat('a'), chat('b'))).toBe(false)
    expect(samePlace(doc(null), doc('d'))).toBe(false)
    const fromCapabilities: Place = { ...doc('d'), route: { kind: 'capability', id: 'documents', origin: 'capabilities' } }
    expect(samePlace(doc('d'), fromCapabilities)).toBe(true)
    // 同一站换了来路：历史不变，但记住最新的来路（面包屑要用）
    expect(visit(go(page('home'), doc('d')), fromCapabilities).current?.route).toEqual(fromCapabilities.route)
    expect(visit(go(page('home'), doc('d')), fromCapabilities).back).toHaveLength(1)
  })

  it('后退再前进回到原处，去新地方清掉前进', () => {
    const t = go(page('home'), chat('a'), doc('d'))
    const back = step(t, 'back', all)
    expect(names(back)).toEqual({ back: ['home'], current: 'assistant/a', forward: ['documents/d'] })
    expect(names(step(back, 'forward', all))).toEqual(names(t))
    expect(names(visit(back, page('settings')))).toEqual({ back: ['home', 'assistant/a'], current: 'settings', forward: [] })
  })

  it('同一站只留最近一次，来回切不堆', () => {
    expect(names(go(chat('a'), chat('b'), chat('a'), chat('b')))).toEqual({ back: ['assistant/a'], current: 'assistant/b', forward: [] })
  })

  it('去不了的站跳过并丢掉，没有可去的就原样', () => {
    const t = go(page('home'), chat('gone'), doc('d'))
    const valid = (p: Place) => p.conversation !== 'gone'
    expect(name(target(t, 'back', valid))).toBe('home')
    expect(names(step(t, 'back', valid))).toEqual({ back: [], current: 'home', forward: ['documents/d'] })
    expect(target(t, 'forward', all)).toBeNull()
    expect(step(t, 'forward', all)).toBe(t)
    expect(step(t, 'back', () => false)).toBe(t)
  })

  it('助理页挂载前的占位被真实对话原地换掉', () => {
    expect(names(go(page('home'), chat(null), chat('a')))).toEqual({ back: ['home'], current: 'assistant/a', forward: [] })
  })

  it('助理面板换了新 id 还是同一站，前进不丢', () => {
    const panel = (p: Place) => p.conversation?.startsWith('new') ?? false
    const t = step(go(chat('new1'), chat('c_a')), 'back', all)
    expect(names(visit(t, chat('new2'), panel))).toEqual({ back: [], current: 'assistant/new2', forward: ['assistant/c_a'] })
    // 存过的对话之间照常是两站
    expect(names(visit(t, chat('c_b'), panel))).toEqual({ back: ['assistant/new1'], current: 'assistant/c_b', forward: [] })
  })

  it('最多留 TRAIL_MAX 站', () => {
    const t = go(...Array.from({ length: TRAIL_MAX + 20 }, (_, i) => chat(`c${i}`)))
    expect(t.back).toHaveLength(TRAIL_MAX)
    expect(name(t.back[0])).toBe('assistant/c19')
  })
})
