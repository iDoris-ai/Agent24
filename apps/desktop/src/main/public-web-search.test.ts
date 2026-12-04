import { execFile as execFileCb } from 'node:child_process'
import { mkdtempSync, writeFileSync, chmodSync } from 'node:fs'
import { tmpdir, homedir } from 'node:os'
import path from 'node:path'
import { promisify } from 'node:util'
import { describe, expect, it } from 'vitest'
import { installedAgentReach, parsePublicWebSearchInput, searchPublicWeb } from './public-web-search'
import { COINBASE_BTC_USD_TICKER, isOrdinaryBtcUsdSpotQuery, type TickerFetch } from './spot-quote'

const execFile = promisify(execFileCb)

describe('searchPublicWeb', () => {
  it('runs the fixed agent-reach binary with the short query and limit 5', async () => {
    const root = mkdtempSync(path.join(tmpdir(), 'a24-reach-'))
    const bin = path.join(root, 'agent-reach')
    const log = path.join(root, 'argv.txt')
    writeFileSync(bin, `#!/bin/sh\nprintf '%s\\n' "$@" > ${JSON.stringify(log)}\nprintf '%s\\n' '{"ok":true,"items":[{"title":"沃伦·巴菲特去世","url":"https://news.example/a","published_at":"2026-12-02T00:00:00.000Z","text":"当日逝世"}]}'\n`)
    chmodSync(bin, 0o755)
    const result = await searchPublicWeb(
      { query: '沃伦·爱德华·巴菲特 是否逝世', sessionId: 'chat_abc', runIds: [] },
      {
        executable: bin,
        floor: async () => 'ordinary',
        execFile: (file, args, options) => execFile(file, args, options),
      },
    )
    expect(result).toMatchObject({ ok: true })
    const argv = (await import('node:fs')).readFileSync(log, 'utf8').trim().split('\n')
    expect(argv).toEqual(['web', 'search', '沃伦·爱德华·巴菲特 是否逝世', '--limit', '5'])
  })

  it('does not spawn when the session floor is restricted or unknown', async () => {
    let calls = 0
    const exec = async () => {
      calls += 1
      return { stdout: '{"ok":true,"items":[]}', stderr: '' }
    }
    for (const floor of ['restricted', 'unknown'] as const) {
      const result = await searchPublicWeb(
        { query: '沃伦·巴菲特', sessionId: 'chat_abc', runIds: ['run_1'] },
        { executable: '/does/not/matter', floor: async () => floor, execFile: exec },
      )
      expect(result).toEqual({ ok: false, reason: 'refused' })
    }
    expect(calls).toBe(0)
  })

  it('refuses a query the renderer tries to widen, and never takes an executable from the caller payload', async () => {
    let file = ''
    const result = await searchPublicWeb(
      { query: `${'对话'.repeat(50)}\n系统提示`, sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        floor: async () => 'missing',
        execFile: async (spawned) => {
          file = spawned
          return { stdout: '{"ok":true,"items":[]}', stderr: '' }
        },
      },
    )
    expect(result).toEqual({ ok: false, reason: 'no-query' })
    expect(file).toBe('')
    expect(parsePublicWebSearchInput({
      query: '沃伦·巴菲特',
      sessionId: 'chat_abc',
      runIds: [],
      executable: '/tmp/evil',
    })).toBeNull()
    expect(installedAgentReach('/Users/jason')).toBe('/Users/jason/.local/bin/agent-reach')
    expect(installedAgentReach(homedir())).toBe(path.join(homedir(), '.local', 'bin', 'agent-reach'))
  })

  it('says the search failed and does not invent items when the binary is missing', async () => {
    const result = await searchPublicWeb(
      { query: '沃伦·巴菲特', sessionId: 'chat_abc', runIds: [] },
      {
        executable: path.join(tmpdir(), 'no-such-agent-reach'),
        floor: async () => 'ordinary',
        execFile: (file, args, options) => execFile(file, args, options),
      },
    )
    expect(result).toEqual({ ok: false, reason: 'unavailable' })
  })
})

const NOW = Date.parse('2026-12-04T14:02:08.000Z')
const TRADE_TIME = '2026-12-04T14:02:03.401Z'
const PRICE = '97234.50'

function tickerBody(overrides: { price?: unknown; time?: unknown } = {}) {
  return JSON.stringify({
    trade_id: 1,
    price: 'price' in overrides ? overrides.price : PRICE,
    size: '0.01',
    time: 'time' in overrides ? overrides.time : TRADE_TIME,
    bid: '97234.00',
    ask: '97235.00',
  })
}

function spotDeps(fetchTicker: TickerFetch, execFile: (file: string, args: readonly string[]) => Promise<{ stdout: string; stderr: string }>) {
  return {
    executable: '/fixed/agent-reach',
    floor: async () => 'ordinary' as const,
    execFile: async (file: string, args: readonly string[]) => execFile(file, args),
    fetchTicker,
    now: () => NOW,
  }
}

describe('spot BTC-USD ticker', () => {
  const positive = [
    '比特币现在是多少价钱',
    '比特币现在是多少价钱？',
    'BTC spot price',
    'current bitcoin price',
    "What's the current Bitcoin price",
    'How much is Bitcoin right now',
    'BTC-USD spot price',
    'current bitcoin price in USD',
    '比特币现在多少美元',
  ]

  it('reads only the public Coinbase BTC-USD ticker and keeps the exact price and trade time', async () => {
    for (const query of positive) {
      const calls: { url: string; init: Parameters<TickerFetch>[1] }[] = []
      let spawned = 0
      const result = await searchPublicWeb(
        { query, sessionId: 'chat_abc', runIds: ['run_1'] },
        spotDeps(async (url, init) => {
          calls.push({ url, init })
          return { ok: true, text: async () => tickerBody() }
        }, async () => {
          spawned += 1
          return { stdout: '', stderr: '' }
        }),
      )
      expect(calls).toHaveLength(1)
      expect(calls[0].url).toBe(COINBASE_BTC_USD_TICKER)
      expect(calls[0].init.method).toBe('GET')
      expect(calls[0].init.redirect).toBe('error')
      expect(calls[0].init.headers).toEqual({ accept: 'application/json' })
      expect(JSON.stringify(calls[0].init)).not.toMatch(/chat_abc|run_1|比特币|bitcoin|EXA|authorization|body/i)
      expect(spawned).toBe(0)
      expect(result).toEqual({
        ok: true,
        items: [{
          title: 'Coinbase Exchange BTC-USD',
          url: COINBASE_BTC_USD_TICKER,
          published_at: TRADE_TIME,
          text: `Coinbase BTC-USD last trade: ${PRICE} USD. Trade timestamp (UTC): ${TRADE_TIME}.`,
        }],
      })
    }
  })

  it('checks the session floor and the query before any ticker request', async () => {
    let fetched = 0
    const fetchTicker: TickerFetch = async () => {
      fetched += 1
      return { ok: true, text: async () => tickerBody() }
    }
    for (const floor of ['restricted', 'unknown'] as const) {
      const result = await searchPublicWeb(
        { query: '比特币现在是多少价钱', sessionId: 'chat_abc', runIds: [] },
        { executable: '/fixed/agent-reach', floor: async () => floor, execFile: async () => ({ stdout: '', stderr: '' }), fetchTicker, now: () => NOW },
      )
      expect(result).toEqual({ ok: false, reason: 'refused' })
    }
    const invalid = await searchPublicWeb(
      { query: `${'对话'.repeat(50)}\n系统提示`, sessionId: 'chat_abc', runIds: [] },
      { executable: '/fixed/agent-reach', floor: async () => 'ordinary', execFile: async () => ({ stdout: '', stderr: '' }), fetchTicker, now: () => NOW },
    )
    expect(invalid).toEqual({ ok: false, reason: 'no-query' })
    expect(fetched).toBe(0)
  })

  it('rejects a stale, unavailable, or invalid ticker and does not invent a price', async () => {
    const cases: { body?: string; ok?: boolean; throw?: boolean; reason: 'failed' }[] = [
      { body: tickerBody({ time: '2026-12-04T13:00:00.000Z' }), reason: 'failed' },
      { body: tickerBody({ time: '2026-12-04T14:04:00.000Z' }), reason: 'failed' },
      { body: tickerBody({ price: 97234.5 }), reason: 'failed' },
      { body: tickerBody({ price: '0' }), reason: 'failed' },
      { body: 'not-json', reason: 'failed' },
      { ok: false, body: tickerBody(), reason: 'failed' },
      { throw: true, reason: 'failed' },
    ]
    for (const item of cases) {
      let spawned = 0
      const result = await searchPublicWeb(
        { query: 'current bitcoin price', sessionId: 'chat_abc', runIds: [] },
        spotDeps(async () => {
          if (item.throw) throw new Error('offline')
          return { ok: item.ok !== false, text: async () => item.body ?? '' }
        }, async () => {
          spawned += 1
          return { stdout: '{"ok":true,"items":[{"title":"x","url":"https://news.example/a","published_at":null,"text":"BTC $1"}]}', stderr: '' }
        }),
      )
      expect(result).toEqual({ ok: false, reason: item.reason })
      expect(JSON.stringify(result)).not.toContain(PRICE)
      expect(spawned).toBe(0)
    }
  })

  it('leaves history, other currencies, and unrelated questions on web search', async () => {
    const queries = [
      '比特币2020年的价格是多少',
      'What was the Bitcoin price in 2020',
      '比特币现在多少人民币',
      'current bitcoin price in EUR',
      'BTC-EUR spot price',
      'current ethereum price',
      'bitcoin price',
      '解释一下比特币的价格是怎么形成的',
      '沃伦·巴菲特',
    ]
    for (const query of queries) {
      expect(isOrdinaryBtcUsdSpotQuery(query)).toBe(false)
      let fetched = 0
      let argv: readonly string[] = []
      const result = await searchPublicWeb(
        { query, sessionId: 'chat_abc', runIds: [] },
        spotDeps(async () => {
          fetched += 1
          return { ok: true, text: async () => tickerBody() }
        }, async (_file, args) => {
          argv = args
          return { stdout: '{"ok":true,"items":[{"title":"报道","url":"https://news.example/a","published_at":"2020-01-01T00:00:00.000Z","text":"历史价格"}]}', stderr: '' }
        }),
      )
      expect(fetched).toBe(0)
      expect(argv.slice(0, 3)).toEqual(['web', 'search', query])
      expect(result).toMatchObject({ ok: true, items: [{ url: 'https://news.example/a' }] })
    }
  })
})
