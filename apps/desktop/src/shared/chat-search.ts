// 会话搜索的匹配口径，main 和页面共用：全半角、大小写不分；空白分开的词要全部出现。

/** 小写后的词尾 σ 也归一（只转小写会漏）。 */
export const searchFold = (text: string): string => text.normalize('NFKC').toLowerCase().replace(/ς/g, 'σ')

export const searchWords = (query: string): string[] => searchFold(query).split(/\s+/).filter(Boolean)

/** 正文里命中的一个会话。 */
export interface ChatHistoryHit {
  id: string
  /** 最近一条命中的消息是谁说的。 */
  role: 'user' | 'assistant'
  /** 这条消息里命中处附近的一行字。 */
  snippet: string
  /** 命中的消息条数。 */
  hits: number
}

export const SNIPPET_CHARS = 120

/** 第一个词前留一点上文，压成一行。 */
export function searchSnippet(text: string, words: readonly string[]): string {
  // 命中处从原文里找；全角等归一后才对得上的找不到，就从头截
  const lower = text.toLowerCase()
  const found = words.map(w => lower.indexOf(w)).filter(i => i >= 0)
  const at = found.length > 0 ? Math.min(...found) : 0
  const from = Math.max(0, at - 24)
  const cut = text.slice(from, from + SNIPPET_CHARS * 2).replace(/\s+/g, ' ').trim()
  const line = [...cut].slice(0, SNIPPET_CHARS).join('')
  return `${from > 0 ? '…' : ''}${line}${from + SNIPPET_CHARS < text.length ? '…' : ''}`
}
