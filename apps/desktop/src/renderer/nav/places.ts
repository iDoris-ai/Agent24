// UI-24：页面内部「正在看哪一个」——助理页的哪个对话、文档页的哪份文档。
// 前进 / 后退要把它们和页面一起记，所以由页面报到这里；路由仍在 capabilities/providers.tsx。
// 换对话、开文档都是先点后读盘，页面要在**点下去的那一刻**就报目标，
// 否则读盘期间的旧对话会被当成看过的一站记进历史。

export interface Inside {
  /** 助理页正在显示（或正在打开）的对话；助理页还没挂载时为 null。没发过消息的新对话也有 id。 */
  conversation: string | null
  /** 文档页打开着的文档；在列表上为 null。 */
  document: string | null
}

let inside: Inside = { conversation: null, document: null }
const listeners = new Set<() => void>()
const titles = new Map<string, string>()
const gone = new Set<string>()
let closer: (() => void) | null = null

function set(patch: Partial<Inside>): void {
  const next = { ...inside, ...patch }
  if (next.conversation === inside.conversation && next.document === inside.document) return
  inside = next
  for (const l of listeners) l()
}

export const getInside = (): Inside => inside
export function subscribeInside(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export function showingConversation(id: string | null): void {
  set({ conversation: id })
}

export function showingDocument(id: string | null): void {
  if (id !== null) gone.delete(id)
  set({ document: id })
}

/** 文档详情读到标题后报一次，悬停提示用。 */
export function noteDocumentTitle(id: string, title: string): void {
  if (title) titles.set(id, title)
}
export const documentTitle = (id: string): string | undefined => titles.get(id)

/** 文档删掉了：后退不再去它那里（恢复后重新打开又算）。 */
export function documentGone(id: string): void {
  gone.add(id)
  inside = { ...inside } // 按钮要重新算目标
  for (const l of listeners) l()
}
export const isDocumentGone = (id: string): boolean => gone.has(id)

/** 文档页登记怎么从详情回到列表。 */
export function registerDocumentsPage(close: () => void): () => void {
  closer = close
  return () => { if (closer === close) closer = null }
}
export function closeOpenDocument(): void {
  closer?.()
}

/** 测试用。 */
export function resetPlaces(): void {
  inside = { conversation: null, document: null }
  titles.clear()
  gone.clear()
  closer = null
}
