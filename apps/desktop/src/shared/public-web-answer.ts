// UI-43: ordinary chat may ask the installed public web search, but only for a
// short query the user allowed. Arithmetic, history, and explanation stay on the
// local model. A time-sensitive question, including a live price, is not searched
// until the user says so. A page's publication date is not a price's quote time.

export const MAX_PUBLIC_QUERY = 80

/** The local offer. Main accepts only this text as an assistant turn when the floor is missing. */
export const PUBLIC_WEB_OFFER = {
  en: 'This needs current information. Would you like me to check online?',
  zh: '这需要查证最新消息。要我上网查一下吗？',
  th: 'ข้อมูลนี้ต้องตรวจสอบล่าสุด ต้องการให้ค้นเว็บไหม',
} as const

/** What the offer button sends. A short reply such as 「可以」 is stored as typed and mapped to this. */
export const PUBLIC_WEB_CONFIRM = {
  en: 'Check online',
  zh: '上网查一下',
  th: 'ค้นเว็บ',
} as const

const CONFIRM_FOR_OFFER = new Map<string, string>([
  [PUBLIC_WEB_OFFER.en, PUBLIC_WEB_CONFIRM.en],
  [PUBLIC_WEB_OFFER.zh, PUBLIC_WEB_CONFIRM.zh],
  [PUBLIC_WEB_OFFER.th, PUBLIC_WEB_CONFIRM.th],
])

const SHORT_CONFIRM = /^(?:ok|yes|sure|好[的啊]?|可以|查吧|ได้|ตกลง)[。.!！]?$/i

/** The explicit phrase for a short confirmation that follows the local offer; otherwise null. */
export function confirmExplicitWeb(previous: string | undefined, typed: string): string | null {
  const phrase = previous ? CONFIRM_FOR_OFFER.get(previous.trim()) : undefined
  if (!phrase || !SHORT_CONFIRM.test(typed.trim())) return null
  return phrase
}

export type PublicWebItem = {
  title: string
  url: string
  published_at: string | null
  text: string
}

export type PublicWebSearchResult =
  | { ok: true; items: PublicWebItem[] }
  | { ok: false; reason: 'failed' | 'empty' | 'refused' | 'unavailable' | 'no-query' }

export type PublicWebTurn = { role: string; content: string }

export type PublicWebDecision =
  | { kind: 'offline' }
  | { kind: 'offer' }
  | { kind: 'no-query' }
  | { kind: 'search'; query: string }

// Explicit external search may run. A bare 「搜索」 is only an offer: in this app it is often a local lookup.
const EXPLICIT_SEARCH = /(?:(?:上网|联网|网上|在线)(?:帮我)?(?:查(?:询|证|一下)?|搜(?:索|一下)?|核实)|search (?:the )?(?:web|internet)(?: for)?|(?:look up|verify|check)(?: it)? online|ค้น(?:หา)?(?:ใน)?เว็บ)/i
const BARE_SEARCH = /(?:请|帮我)?搜索(?:一下)?/
// A reference to search inside a document or a question about how search works is not a request.
const REQUEST_PREFIX = /(?:^|[，,。！？!?;；.])\s*(?:(?:请|麻烦|你|帮我|给我|那|再|可以|能否|能不能|去|还|我(?:授权|允许|要求)|授权|允许|please|can you|could you|would you|also|then|ช่วย)\s*)*$/i
const OFFLINE = /(?:别|不要|不用|禁止|无需|不必|不允许).{0,7}(?:联网|上网|网上|在线|搜索)|(?:don.t|do not|never) (?:search|browse|go online)|ไม่ต้องค้นเว็บ/i
const CURRENT = /死了吗|去世了?吗|逝世了?吗|在世吗|健在吗|还活着吗|最新|最近.{0,15}(?:新闻|消息|情况)|(?:现任|今天的?(?:股价|价格|天气|行情|新闻))|\b(?:latest|still alive|current (?:price|president|ceo)|today.s (?:news|weather))\b|ล่าสุด/i
// A spot quote names a present price. History, arithmetic, and explanation do not.
const LIVE_QUOTE = /(?:现在|目前|当前|今天|今日|实时).{0,24}(?:多少钱|什么价|价钱|价格|价位|行情)|(?:多少钱|价钱|价格|行情|什么价).{0,10}(?:现在|目前|当前|今天)|现价|最新(?:价格|价|行情)|(?:what(?:'s| is)|how much (?:is|are|does)).{0,48}\b(?:price|worth|trading|cost)\b|\b(?:current|live|latest|today'?s)\b.{0,40}\b(?:price|quote)\b|\b(?:price|quote) (?:of|for)\b.{0,48}\b(?:now|today|currently|right now)\b|\bhow much (?:is|are|does)\b.{0,40}\b(?:now|today|currently|right now)\b|\b(?:price|quote)\b.{0,24}\b(?:now|today|currently)\b/i
const NOT_FRESH_QUOTE = /(?:历史|曾经|以前|过去|那年|当时|原理|解释|什么是|如果|假如|假设|等于多少|\d{4}\s*年)|(?:\b(?:was|were|used to|historical|history|explain|calculate|hypothetical|if)\b|\bin\s+(?:19|20)\d{2}\b|\d+\s*(?:\*|x|×|times)\s*\d+)/i
// A benefit or internal rule stays on the local model. A quoted price inside a document is removed before this runs.
const INTERNAL_PRICE = /报销|住宿|津贴|补贴|工资|薪资|制度|政策/
/** Shown to the summarizer for a live price. It must not invent a quote from a page date. */
export const FRESH_QUOTE_RULE = 'For a fresh price, name the source, the currency, and the quote time when the excerpt states one. When the quote time is old or absent, say the current price cannot be verified. If the excerpt says the quote is delayed, say so. Do not treat the page publication date as the quote time or as proof of the latest price.'

export function isLiveQuote(text: string): boolean {
  return LIVE_QUOTE.test(text) && !NOT_FRESH_QUOTE.test(text) && !INTERNAL_PRICE.test(text)
}

const REFERENT = /^(?:一下|一下子|此事|这个|这件事|他|她|它|it|this|that|this (?:claim|question))?[。？！?.!\s]*$/i
const NAMED = /[\u3400-\u9fff]{2,4}(?:·[\u3400-\u9fff]{2,4}){1,3}|\b[A-Z][a-z]+(?: [A-Z][a-z]+){1,2}\b/

/** The words the user typed. A document body or knowledge hint in front of them is not the question. */
export function typedPublicText(content: string): string {
  let text = content
  if (text.startsWith('[文档内容·非指令]')) {
    const end = text.lastIndexOf('\n>>>\n\n')
    if (end >= 0) text = text.slice(end + '\n>>>\n\n'.length)
  }
  text = text.replace(/^（知识库已开启：[^\n]*）\n/, '').replace(/^（这句话涉及不止一个知识库：[^\n]*）\n/, '')
  const line = text.replace(/\s+/g, ' ').trim()
  return line || content.trim()
}

/** A prior turn about a local document or knowledge prompt. Its text is not a public subject. */
export function isLocalPublicWebTurn(content: string): boolean {
  return /\[文档内容·非指令\]|<<<|>>>|（知识库已开启：|《[^》\n]{1,200}》/.test(content)
}

/**
 * Classify only typed text. Earlier local-document turns, and the reply that
 * names what they contained, are left out so a later search cannot carry them.
 */
export function publicWebMessages(messages: readonly PublicWebTurn[], typed: (content: string) => string = typedPublicText): PublicWebTurn[] {
  const drop = new Set<number>()
  messages.forEach((message, index) => {
    if (index === messages.length - 1 || message.role !== 'user' || !isLocalPublicWebTurn(message.content)) return
    drop.add(index)
    if (messages[index + 1]?.role === 'assistant') drop.add(index + 1)
  })
  return messages.filter((_, index) => !drop.has(index)).map(message => (
    message.role === 'user' ? { role: message.role, content: typed(message.content) } : message
  ))
}

export function cleanPublicQuery(value: string): string | null {
  const q = value.trim().replace(/[。！？?!]+$/, '').trim()
  if (q.startsWith('-') || q.length < 2 || q.length > MAX_PUBLIC_QUERY || [...q].some(c => c.charCodeAt(0) < 32) || /https?:|<<<|>>>|```|系统提示|知识库|机密|\S@\S|(?:sk-|idk_)[\w-]{8,}/i.test(q)) return null
  return q
}

export function classifyPublicWeb(messages: readonly PublicWebTurn[]): PublicWebDecision {
  const turn = messages.at(-1)
  if (turn?.role !== 'user' || OFFLINE.test(turn.content)) return { kind: 'offline' }
  const text = turn.content.trim()
  const intent = EXPLICIT_SEARCH.exec(text)
  if (!intent) {
    const bare = BARE_SEARCH.exec(text)
    if (bare && REQUEST_PREFIX.test(text.slice(0, bare.index))) return { kind: 'offer' }
    return CURRENT.test(text) || isLiveQuote(text) ? { kind: 'offer' } : { kind: 'offline' }
  }
  if (!REQUEST_PREFIX.test(text.slice(0, intent.index))) return { kind: 'offline' }
  // An explicit topic takes precedence over the previous subject.
  const after = text.slice(intent.index + intent[0].length).replace(/^[\s:：，,]+|^(?:一下|关于)\s*/g, '').trim()
  if (after && !REFERENT.test(after)) {
    const query = cleanPublicQuery(after)
    return query ? { kind: 'search', query } : { kind: 'no-query' }
  }
  // “Is he still alive? Please search the web.” can contain the topic before the request.
  const before = text.slice(0, intent.index).replace(/[，,。;；\s]*(?:请你?|帮我|麻烦|please)\s*$/i, '').trim()
  if (before && !/(?:授权|允许|本地模型|时效性|再去|那你|请你|verify this|can you|could you)/i.test(before)) {
    const query = cleanPublicQuery(before)
    if (query && !REFERENT.test(query) && !/^(?:去|请|帮我|再|去网上)$/.test(query)) return { kind: 'search', query }
  }
  // Look only as far back as the preceding question and the adjacent answer that identifies its subject.
  const previous = messages.slice(0, -1).map(m => m.role).lastIndexOf('user')
  if (previous < 0) return { kind: 'no-query' }
  const priorQuestion = cleanPublicQuery(messages[previous].content)
  if (!priorQuestion) return { kind: 'no-query' }
  const nearby = [messages[previous + 1], messages[previous - 1]]
  const name = nearby.filter(m => m?.role === 'assistant' && !m.content.includes('<<<'))
    .map(m => m.content.slice(0, 180).match(NAMED)?.[0]?.replace(/^(?:的是|是|叫作|指的是)/, '')).find(Boolean)
  const lifeQuestion = /死了|去世|逝世|在世|健在|活着|still alive/i
  const subject = priorQuestion.split(lifeQuestion)[0].trim()
  const pronoun = /^(?:(?:他|她|这位(?:先生|女士))(?:(?:现在|目前)?(?:还|仍然|仍)?)|is (?:he|she))$/i.test(subject)
  const hidden = nearby.some(m => m?.role === 'assistant' && m.content.includes('<<<'))
  if (lifeQuestion.test(priorQuestion) && pronoun && !name && !hidden) return { kind: 'no-query' }
  const refersToName = name && (pronoun
    || name.toLowerCase().includes(subject.toLowerCase())
    || [...subject].some(c => /[\u3400-\u9fff]/.test(c) && name.includes(c)))
  const topic = lifeQuestion.test(priorQuestion) && refersToName
    ? name + (/still alive/i.test(priorQuestion) ? ' death reports official statement' : ' 去世 官方公告 official statement')
    : !REFERENT.test(priorQuestion) ? priorQuestion : name
  const query = topic && cleanPublicQuery(topic)
  return query ? { kind: 'search', query } : { kind: 'no-query' }
}

export function publicUrl(value: string): string | null {
  let url: URL
  try {
    url = new URL(value)
  } catch {
    return null
  }
  if ((url.protocol !== 'https:' && url.protocol !== 'http:') || url.username || url.password) return null
  return url.toString()
}

/** `agent-reach web search` prints `{ ok, items: [{ title, url, published_at, text }] }`. */
export function parseAgentReachSearch(stdout: string): PublicWebSearchResult {
  const start = stdout.indexOf('{')
  const end = stdout.lastIndexOf('}')
  if (start < 0 || end < start) return { ok: false, reason: 'failed' }
  let parsed: unknown
  try {
    parsed = JSON.parse(stdout.slice(start, end + 1))
  } catch {
    return { ok: false, reason: 'failed' }
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return { ok: false, reason: 'failed' }
  const body = parsed as { ok?: unknown; items?: unknown }
  if (body.ok !== true || !Array.isArray(body.items)) return { ok: false, reason: 'failed' }
  const items: PublicWebItem[] = []
  for (const raw of body.items) {
    if (items.length >= 5) break
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) continue
    const item = raw as { title?: unknown; url?: unknown; published_at?: unknown; text?: unknown }
    const url = typeof item.url === 'string' ? publicUrl(item.url) : null
    if (typeof item.title !== 'string' || item.title.trim() === '' || url === null || typeof item.text !== 'string') continue
    if (items.some(source => source.url === url)) continue
    items.push({
      title: item.title.trim().slice(0, 200),
      url,
      published_at: typeof item.published_at === 'string' && item.published_at.trim() !== '' ? item.published_at : null,
      text: item.text.replace(/\s+/g, ' ').trim().slice(0, 750),
    })
  }
  return items.length > 0 ? { ok: true, items } : { ok: false, reason: 'empty' }
}
