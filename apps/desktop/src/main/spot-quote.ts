// One ordinary live BTC-USD question reads a fixed public ticker. The request
// carries no key, query string, or chat text. Anything else stays on web search.

import type { PublicWebItem, PublicWebSearchResult } from '../shared/public-web-answer'

export const COINBASE_BTC_USD_TICKER = 'https://api.exchange.coinbase.com/products/BTC-USD/ticker'

/** A last trade older than this is not a current spot quote. */
export const SPOT_QUOTE_MAX_AGE_MS = 120_000
const SPOT_QUOTE_MAX_FUTURE_MS = 15_000
const MAX_TICKER_CHARS = 4_096

// Whole query only. History, other assets, and other currencies do not match.
const SPOT_BTC_USD = /^(?:(?:现在|当前|目前)比特币(?:是)?多少(?:钱|价钱|价格|美元)|比特币(?:现在|当前|目前)(?:是)?多少(?:钱|价钱|价格|美元)|比特币(?:现在|当前|目前)的?(?:现货)?(?:价格|价钱)(?:是多少)?(?:美元)?|比特币现货(?:价格|价钱)(?:是多少)?(?:美元)?)$|^(?:what(?:'s| is)(?: the)? )?(?:current (?:bitcoin|btc) price|(?:bitcoin|btc)(?:[ -]usd)? spot price|spot (?:bitcoin|btc) price|(?:bitcoin|btc) price right now|how much is (?:bitcoin|btc) right now|current price of (?:bitcoin|btc))(?: in (?:usd|us dollars?|dollars?))?$/i

export function isOrdinaryBtcUsdSpotQuery(query: string): boolean {
  return SPOT_BTC_USD.test(query)
}

export type TickerResponse = { ok: boolean; text: () => Promise<string> }

export type TickerFetch = (
  url: string,
  init: { method: 'GET'; redirect: 'error'; headers: { accept: 'application/json' }; signal: AbortSignal },
) => Promise<TickerResponse>

export function defaultTickerFetch(): TickerFetch {
  return (url, init) => fetch(url, { ...init, credentials: 'omit', cache: 'no-store' })
}

/** Last-trade price and timestamp, or null when the body is not a fresh quote. */
export function btcUsdSpotItem(raw: string, nowMs: number): PublicWebItem | null {
  if (raw.length === 0 || raw.length > MAX_TICKER_CHARS) return null
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch {
    return null
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return null
  const { price, time } = parsed as { price?: unknown; time?: unknown }
  if (typeof price !== 'string' || typeof time !== 'string') return null
  if (!/^(?:[1-9]\d{0,8}|0)(?:\.\d{1,12})?$/.test(price) || Number(price) <= 0) return null
  const ms = Date.parse(time)
  if (!time.endsWith('Z') || !Number.isFinite(ms)) return null
  const age = nowMs - ms
  if (age > SPOT_QUOTE_MAX_AGE_MS || age < -SPOT_QUOTE_MAX_FUTURE_MS) return null
  return {
    title: 'Coinbase Exchange BTC-USD',
    url: COINBASE_BTC_USD_TICKER,
    published_at: time,
    text: `Coinbase BTC-USD last trade: ${price} USD. Trade timestamp (UTC): ${time}.`,
  }
}

export async function fetchBtcUsdSpotQuote(fetchTicker: TickerFetch, now: () => number): Promise<PublicWebSearchResult> {
  let raw = ''
  try {
    const response = await fetchTicker(COINBASE_BTC_USD_TICKER, {
      method: 'GET',
      redirect: 'error',
      headers: { accept: 'application/json' },
      signal: AbortSignal.timeout(10_000),
    })
    if (!response.ok) return { ok: false, reason: 'failed' }
    raw = await response.text()
  } catch {
    return { ok: false, reason: 'failed' }
  }
  const item = btcUsdSpotItem(raw, now())
  return item ? { ok: true, items: [item] } : { ok: false, reason: 'failed' }
}
