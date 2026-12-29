// 文档列表的整理：按格式筛、按时间或名称分组、搜标题和正文。

import type { DocumentsComponents as components } from '@agent24/api-client'
import { searchFold, searchSnippet, searchWords } from '../../../shared/chat-search'
import { convertedStem } from './compose'

export type Doc = components['schemas']['Document']
type Api = Window['agent24']['documents']

export type DocKind = 'pdf' | 'word' | 'excel' | 'ppt' | 'image' | 'other'
export const DOC_KINDS: readonly DocKind[] = ['pdf', 'word', 'excel', 'ppt', 'image', 'other']

export function kindOf(media: string): DocKind {
  if (media === 'application/pdf') return 'pdf'
  if (media.startsWith('image/')) return 'image'
  if (media.endsWith('wordprocessingml.document')) return 'word'
  if (media.endsWith('spreadsheetml.sheet')) return 'excel'
  if (media.endsWith('presentationml.presentation')) return 'ppt'
  return 'other'
}

/** 标题里要有全部的词。 */
export function titleMatches(title: string, query: string): boolean {
  const hay = searchFold(title)
  return searchWords(query).every((w) => hay.includes(w))
}

export type DateKey = 'today' | 'yesterday' | 'week' | `${number}-${number}`
export interface DocGroup { key: string; docs: Doc[] }

const dayStart = (d: Date): number => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()

/** 今天、昨天、最近 7 天，再往前按月；同组里新的在前。 */
export function dateKey(iso: string, now: Date): DateKey {
  const d = new Date(iso)
  const days = Math.round((dayStart(now) - dayStart(d)) / 86_400_000)
  if (days <= 0) return 'today'
  if (days === 1) return 'yesterday'
  if (days < 7) return 'week'
  return `${d.getFullYear()}-${d.getMonth() + 1}`
}

const grouped = (docs: readonly Doc[], keyOf: (d: Doc) => string): DocGroup[] => {
  const groups = new Map<string, Doc[]>()
  for (const d of [...docs].sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at))) {
    const key = keyOf(d)
    const list = groups.get(key)
    if (list) list.push(d)
    else groups.set(key, [d])
  }
  return [...groups].map(([key, list]) => ({ key, docs: list }))
}

export const byDate = (docs: readonly Doc[], now: Date): DocGroup[] => grouped(docs, (d) => dateKey(d.created_at, now))

/** 去掉扩展名，「合同.pdf」和「合同.docx」归在一起。 */
export const stemOf = (title: string): string => title.replace(/\.[A-Za-z0-9]{1,5}$/, '').trim() || title

/** 按名称排；同名的归成一组。 */
export const byName = (docs: readonly Doc[], locale: string): DocGroup[] =>
  grouped(docs, (d) => stemOf(d.title)).sort((a, b) => a.key.localeCompare(b.key, locale, { numeric: true }))

/** 打开 Office 文档时自动转出来的 PDF → 它的原文档。原文档不在了的不算，照常列出来，才删得掉；
 *  还有没取的页时，原文档可能在后面，先当作在（null）。 */
export function convertedFrom(docs: readonly Doc[], more: boolean): Map<string, Doc | null> {
  const originals = new Map<string, Doc>()
  for (const d of docs) {
    if (['word', 'excel', 'ppt'].includes(kindOf(d.media_type))) originals.set(d.title.replace(/\.(docx?|xlsx?|pptx?)$/i, ''), d)
  }
  const found = new Map<string, Doc | null>()
  for (const d of docs) {
    const stem = d.media_type === 'application/pdf' ? convertedStem(d.title) : null
    if (stem === null) continue
    const original = originals.get(stem)
    if (original || more) found.set(d.document_id, original ?? null)
  }
  return found
}

/** 正文里的一处命中。 */
export interface BodyHit { snippet: string; page?: number; blockId?: string }

/** 没有正文可搜的格式（只搜标题）。 */
export const bodySearchable = (d: Doc): boolean => ['pdf', 'image', 'word'].includes(kindOf(d.media_type))

const CONCURRENCY = 3
// Word 的正文一次取全，同一版本不重复取。
const wordText = new Map<string, string[]>()

async function searchBody(api: Api, d: Doc, query: string): Promise<BodyHit | null> {
  if (kindOf(d.media_type) === 'word') {
    const key = `${d.document_id}@${d.head_revision}`
    let paragraphs = wordText.get(key)
    if (!paragraphs) {
      const res = await api.request({ op: 'paragraphs', documentId: d.document_id })
      if (!res.ok) throw new Error('unreadable')
      paragraphs = res.data.paragraphs.map((p) => p.text)
      wordText.set(key, paragraphs)
    }
    const needle = searchFold(query)
    const hit = paragraphs.find((p) => searchFold(p).includes(needle))
    return hit === undefined ? null : { snippet: searchSnippet(hit, [needle]) }
  }
  const res = await api.request({ op: 'find', documentId: d.document_id, revision: d.head_revision, query, limit: 1 })
  if (!res.ok) throw new Error('unreadable')
  const at = res.data.matches[0]
  return at ? { snippet: at.quote, page: at.page, blockId: at.block_id } : null
}

/** 逐份搜正文，搜到一份报一份。`live` 变 false 就停。 */
export async function searchBodies(
  api: Api, docs: readonly Doc[], query: string, live: () => boolean,
  report: (id: string, hit: BodyHit | null, failed: boolean) => void,
): Promise<void> {
  const queue = docs.filter(bodySearchable)
  let next = 0
  await Promise.all(Array.from({ length: CONCURRENCY }, async () => {
    while (next < queue.length && live()) {
      const d = queue[next++]!
      let hit: BodyHit | null = null
      let failed = false
      try { hit = await searchBody(api, d, query) } catch { failed = true }
      if (live()) report(d.document_id, hit, failed)
    }
  }))
}
