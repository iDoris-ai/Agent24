// UI-24：前进 / 后退的历史，纯函数。规则照 Pilothouse（Fleet.recordVisit / step）：
// 同一站只留最近一次；去新地方清掉前进；去不了的站跳过；最多 100 站。
import type { Route } from '../capabilities/providers'

export interface Place {
  route: Route
  /** 实际显示的页面（能力的 page；未知能力用它的 id）。 */
  page: string
  /** 只在助理页有；助理页还没挂载时为 null。 */
  conversation: string | null
  /** 只在文档页有；列表为 null。 */
  document: string | null
}

export interface Trail {
  back: readonly Place[]
  current: Place | null
  forward: readonly Place[]
}

export const TRAIL_MAX = 100
export const EMPTY_TRAIL: Trail = { back: [], current: null, forward: [] }

export function samePlace(a: Place, b: Place): boolean {
  return a.page === b.page && a.conversation === b.conversation && a.document === b.document
}

/** 看到了 `place`。`panel`：这一站是不是助理面板（还没存下来的新对话）。 */
export function visit(trail: Trail, place: Place, panel: (p: Place) => boolean = () => false): Trail {
  const { current, back, forward } = trail
  if (current === null) return { back, current: place, forward }
  if (samePlace(current, place)) return { back, current: place, forward }
  // 助理页挂载前的占位：还没有对话 id，真实对话来了就原地换掉，不当成两站。
  // 面板换了个新 id（后退回面板、在面板上点新对话）也还是同一站。
  if (current.page === 'assistant' && place.page === 'assistant'
    && (current.conversation === null || (panel(current) && panel(place)))) {
    return { back: back.filter(p => !samePlace(p, place)), current: place, forward }
  }
  let nextBack = back.filter(p => !samePlace(p, current) && !samePlace(p, place))
  nextBack = [...nextBack, current]
  if (nextBack.length > TRAIL_MAX) nextBack = nextBack.slice(nextBack.length - TRAIL_MAX)
  return { back: nextBack, current: place, forward: [] }
}

/** 后退 / 前进会去哪一站；没有就是 null。 */
export function target(trail: Trail, way: 'back' | 'forward', valid: (p: Place) => boolean): Place | null {
  const arr = way === 'back' ? trail.back : trail.forward
  for (let i = arr.length - 1; i >= 0; i--) {
    if (valid(arr[i]!)) return arr[i]!
  }
  return null
}

/** 走一步之后的历史；没有可去的站时原样返回。 */
export function step(trail: Trail, way: 'back' | 'forward', valid: (p: Place) => boolean): Trail {
  const from = way === 'back' ? trail.back : trail.forward
  const other = way === 'back' ? trail.forward : trail.back
  let i = from.length - 1
  while (i >= 0 && !valid(from[i]!)) i -= 1
  if (i < 0) return trail
  const chosen = from[i]!
  const rest = from.slice(0, i)
  const current = trail.current
  let dest = current === null ? [...other] : other.filter(p => !samePlace(p, current))
  if (current !== null) dest = [...dest, current]
  return way === 'back'
    ? { back: rest, current: chosen, forward: dest }
    : { back: dest, current: chosen, forward: rest }
}
