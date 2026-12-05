// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import ChatPage from '../Chat'
import { FRESH_QUOTE_RULE } from '../../../shared/public-web-answer'
import { setLocale } from '../../i18n'
import type { KnowledgeStatus } from '../../../shared/ipc-types'
import { aside } from './skill-list-aside'
import { askAboutDocument, resetDocContextForTests } from './doc-context'
import { resetHistoryStore, setRetrySleepForTests } from './history'

const proxy = vi.fn()
const publicWebSearch = vi.fn()
const knowledgeOff = (): KnowledgeStatus => ({
  enabled: true, active: false, endpoint: '', knowledgeBaseIds: [], source: 'remote',
  activeKnowledgeBaseIds: [], hasKey: false, reachability: { state: 'unreachable', checkedAt: null },
})
const knowledgeStatus = vi.fn(knowledgeOff)

function install(extra: Record<string, unknown> = {}) {
  proxy.mockReset()
  publicWebSearch.mockReset()
  knowledgeStatus.mockReset()
  knowledgeStatus.mockResolvedValue(knowledgeOff())
  proxy.mockImplementation(async req => ({
    ok: true, status: 200, data: { message: { content:
      req.body?.messages?.[0]?.role === 'system' ? '来源 [1] 证实巴菲特于当日逝世。' : '沃伦·爱德华·巴菲特。' } },
  }))
  publicWebSearch.mockResolvedValue({
    ok: true,
    items: [{
      title: '沃伦·巴菲特去世 终年96岁',
      url: 'https://news.cctv.cn/2026/12/02/ARTI.shtml',
      published_at: '2026-12-02T00:00:00.000Z',
      text: '伯克希尔·哈撒韦公司宣布沃伦·巴菲特当日逝世，终年96岁。',
    }],
  })
  Object.defineProperty(window, 'agent24', {
    value: {
      backendProxy: aside(proxy),
      publicWebSearch,
      knowledge: { status: knowledgeStatus },
      ...extra,
    },
    writable: true,
    configurable: true,
  })
}

async function say(text: string) {
  const textarea = screen.getByPlaceholderText(/输入消息/)
  fireEvent.change(textarea, { target: { value: text } })
  fireEvent.keyDown(textarea, { key: 'Enter', shiftKey: false })
}

describe('ordinary chat public web search', () => {
  it('follows the screenshot: local identity, offer, then Buffett citations without a healthy knowledge base', async () => {
    setLocale('zh')
    install()
    render(<ChatPage />)
    await say('股神是谁')
    await screen.findByText('沃伦·爱德华·巴菲特。')
    expect(publicWebSearch).not.toHaveBeenCalled()

    await say('1+1等于多少')
    await waitFor(() => expect(proxy.mock.calls.filter(([req]) => req.path === '/api/v1/chat')).toHaveLength(1))
    expect(publicWebSearch).not.toHaveBeenCalled()

    await say('阿啡特死了吗')
    expect(await screen.findByText(/最新消息/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(screen.queryByText(/健在/)).toBeNull()

    await say('这种时效性的问题，我要求你不仅仅使用你本地模型，还授权你去网上查询。')
    const link = await screen.findByRole('link', { name: '沃伦·巴菲特去世 终年96岁' })
    expect(link).toHaveAttribute('href', 'https://news.cctv.cn/2026/12/02/ARTI.shtml')
    expect(screen.getByText(/2026-12-02/)).toBeTruthy()
    expect(screen.getAllByText(/当日逝世/).length).toBeGreaterThan(0)
    expect(publicWebSearch).toHaveBeenCalledTimes(1)
    const sent = publicWebSearch.mock.calls[0][0]
    expect(sent.query).toBe('阿啡特死了吗')
    expect(sent.query).not.toMatch(/巴菲特|授权|本地模型|股神是谁/)
    expect(sent.executable).toBeUndefined()
    expect(JSON.stringify(sent)).not.toMatch(/知识库|系统提示/)
    const summary = proxy.mock.calls.map(([r]) => r.body).find(b => b?.messages?.[1]?.content.includes('伯克希尔·哈撒韦公司宣布'))
    expect(summary.messages[1].content).toContain('伯克希尔·哈撒韦公司宣布')
    expect(summary.session_id).toBeUndefined()
  })

  it('offers a public lookup for a bare 搜索 and searches an explicit public phrase in a new chat', async () => {
    setLocale('zh')
    install()
    render(<ChatPage />)
    await say('搜索')
    expect(await screen.findByText(/要我上网查一下吗/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(proxy).not.toHaveBeenCalled()

    await say('请上网查一下 Electron 最新稳定版')
    expect(await screen.findByRole('link', { name: '沃伦·巴菲特去世 终年96岁' })).toBeTruthy()
    expect(publicWebSearch).toHaveBeenCalledTimes(1)
    expect(publicWebSearch.mock.calls[0][0].query).toBe('Electron 最新稳定版')
    expect(proxy.mock.calls.some(([req]) => req.path === '/api/v1/chat' && req.body?.session_id)).toBe(false)
  })

  it('shows an explicit failure and does not guess when search returns nothing', async () => {
    setLocale('zh')
    install()
    publicWebSearch.mockResolvedValue({ ok: false, reason: 'empty' })
    render(<ChatPage />)
    await say('授权你去网上查询巴菲特是否逝世')
    expect(await screen.findByText(/没有找到公开结果/)).toBeTruthy()
    expect(screen.queryByText(/健在/)).toBeNull()
    expect(proxy.mock.calls.some(([r]) => r.path === '/api/v1/chat' && r.body?.session_id)).toBe(false)
  })

  it('asks before a live price and labels a page date as not a quote', async () => {
    setLocale('zh')
    install()
    const answer = '摘录没有给出可核对的报价时间。'
    proxy.mockImplementation(async () => ({ ok: true, status: 200, data: { message: { content: answer } } }))
    publicWebSearch.mockResolvedValue({
      ok: true,
      items: [{
        title: '一篇旧文',
        url: 'https://news.example/btc',
        published_at: '2020-01-01T00:00:00.000Z',
        text: 'Published 2020-01-01. Bitcoin was $7,200 in this article.',
      }],
    })
    render(<ChatPage />)
    await say('比特币现在是多少价钱？')
    expect(await screen.findByText(/最新消息/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(proxy).not.toHaveBeenCalled()
    expect(screen.queryByText(/7,200|7200/)).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '上网查一下' }))
    expect(await screen.findByText(answer)).toBeTruthy()
    expect(publicWebSearch).toHaveBeenCalledTimes(1)
    expect(publicWebSearch.mock.calls[0][0].query).toBe('比特币现在是多少价钱')
    const summary = proxy.mock.calls.map(([r]) => r.body).find(b => b?.messages?.[1]?.content.includes('7,200'))
    expect(summary.messages[0].content).toContain(FRESH_QUOTE_RULE)
    const asked = JSON.parse(summary.messages[1].content)
    expect(asked.question).toBe('比特币现在是多少价钱')
    expect(asked.evidence[0].published_at).toBe('2020-01-01T00:00:00.000Z')
    expect(asked.evidence[0].excerpt).toContain('7,200')
    expect(screen.queryByText(/^\$?7,?200$/)).toBeNull()
  })

  it('keeps the trade timestamp and the ticker excerpt after the user agrees', async () => {
    setLocale('zh')
    install()
    const stamp = '2026-12-04T14:02:03.401Z'
    const excerpt = `Coinbase BTC-USD last trade: 97234.50 USD. Trade timestamp (UTC): ${stamp}.`
    proxy.mockImplementation(async () => ({
      ok: true, status: 200, data: { message: { content: `最新成交 97234.50 美元，成交时间 ${stamp}。` } },
    }))
    publicWebSearch.mockResolvedValue({
      ok: true,
      items: [{
        title: 'Coinbase Exchange BTC-USD',
        url: 'https://api.exchange.coinbase.com/products/BTC-USD/ticker',
        published_at: stamp,
        text: excerpt,
      }],
    })
    render(<ChatPage />)
    await say('比特币现在是多少价钱？')
    expect(publicWebSearch).not.toHaveBeenCalled()
    fireEvent.click(await screen.findByRole('button', { name: '上网查一下' }))
    expect((await screen.findAllByText(new RegExp(stamp))).length).toBeGreaterThan(1)
    const summary = proxy.mock.calls.map(([r]) => r.body).find(b => b?.messages?.[1]?.content.includes(stamp))
    expect(summary.messages[0].content).toContain(FRESH_QUOTE_RULE)
    const asked = JSON.parse(summary.messages[1].content)
    expect(asked.evidence).toEqual([{
      source: 1,
      title: 'Coinbase Exchange BTC-USD',
      url: 'https://api.exchange.coinbase.com/products/BTC-USD/ticker',
      published_at: stamp,
      excerpt,
    }])
  })

  it('answers from the document when its body quotes a price', async () => {
    setLocale('zh')
    resetDocContextForTests()
    install()
    const body = '附录：当前价格表，A 套餐 99 元。\nQ: What is the price of plan A? A: 99.'
    const request = vi.fn(async () => ({ ok: true, data: { blocks: [{ text: body }], next_cursor: null } }))
    install({ documents: { request } })
    proxy.mockImplementation(async () => ({
      ok: true, status: 200, data: { message: { content: '第三章列了 A 套餐 99 元。' } },
    }))
    askAboutDocument({ id: 'doc_1', title: '手册.pdf', revision: 1 })
    render(<ChatPage />)
    await say('第三章讲了什么？')
    expect(await screen.findByText('第三章列了 A 套餐 99 元。')).toBeTruthy()
    expect(screen.queryByText(/受限资料|要我上网查一下吗/)).toBeNull()
    expect(publicWebSearch).not.toHaveBeenCalled()
    const sent = proxy.mock.calls.map(([req]) => req).find(req => req.path === '/api/v1/chat')
    expect(sent.body.messages.at(-1).content).toContain('第三章讲了什么？')
    expect(sent.body.messages.at(-1).content).toContain('What is the price of plan A')
    expect(sent.body.messages.at(-1).content).toContain('当前价格')
    resetDocContextForTests()
  })

  it('answers an internal policy price on the local model', async () => {
    setLocale('zh')
    install()
    proxy.mockImplementation(async () => ({
      ok: true, status: 200, data: { message: { content: '住宿报销每晚不超过 400 元。' } },
    }))
    render(<ChatPage />)
    await say('现在报销的住宿价格标准是多少')
    expect(await screen.findByText('住宿报销每晚不超过 400 元。')).toBeTruthy()
    expect(screen.queryByText(/要我上网查一下吗|受限资料/)).toBeNull()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(proxy.mock.calls.some(([req]) => req.path === '/api/v1/chat')).toBe(true)
  })

  it('answers a document question locally when the document says 最新', async () => {
    setLocale('zh')
    resetDocContextForTests()
    install()
    const request = vi.fn(async () => ({ ok: true, data: { blocks: [{ text: '本手册为2026年最新版本。报销按此执行。' }], next_cursor: null } }))
    install({ documents: { request } })
    proxy.mockImplementation(async () => ({
      ok: true, status: 200, data: { message: { content: '第三章讲的是报销。' } },
    }))
    askAboutDocument({ id: 'doc_1', title: '手册.pdf', revision: 1 })
    render(<ChatPage />)
    await say('第三章讲了什么？')
    expect(await screen.findByText('第三章讲的是报销。')).toBeTruthy()
    expect(screen.queryByText(/受限资料/)).toBeNull()
    expect(publicWebSearch).not.toHaveBeenCalled()
    const sent = proxy.mock.calls.map(([req]) => req).find(req => req.path === '/api/v1/chat')
    expect(sent.body.messages.at(-1).content).toContain('第三章讲了什么？')
    expect(sent.body.messages.at(-1).content).toContain('最新版本')
    resetDocContextForTests()
  })

  it('keeps a healthy knowledge question on the local path', async () => {
    setLocale('zh')
    install()
    knowledgeStatus.mockResolvedValue({
      ...knowledgeOff(), active: true, endpoint: 'http://127.0.0.1:9', knowledgeBaseIds: ['kb'],
      activeKnowledgeBaseIds: ['kb'], reachability: { state: 'ok', checkedAt: null },
    })
    proxy.mockImplementation(async req => {
      if (req.path === '/api/v1/sessions') return { ok: true, status: 200, data: { id: 'sess_1' } }
      if (req.method === 'POST' && req.path === '/api/v1/runs') return { ok: true, status: 200, data: { id: 'run_1' } }
      if (req.path === '/api/v1/runs/run_1') return { ok: true, status: 200, data: { status: 'completed', output: { text: '按制度报销。' } } }
      return { ok: true, status: 200, data: { message: { content: '不应该走公开搜索。' } } }
    })
    render(<ChatPage />)
    await say('最新的报销政策是什么')
    expect(await screen.findByText('按制度报销。', {}, { timeout: 4000 })).toBeTruthy()
    expect(screen.queryByText(/要我上网查一下吗/)).toBeNull()
    expect(publicWebSearch).not.toHaveBeenCalled()
  })

  it.each(['「董事会纪要」', '“董事会纪要”', '"董事会纪要"'])(
    'does not search a name taken from a document answer titled %s',
    async (title) => {
      setLocale('zh')
      install()
      proxy.mockImplementation(async (req: { body?: { messages?: Array<{ content?: string }> } }) => {
        const content = req.body?.messages?.at?.(-1)?.content
        const text = typeof content === 'string' ? content : ''
        return {
          ok: true, status: 200,
          data: { message: { content: text.includes('董事会纪要') ? '是 John Smith，负责合同审核。' : '本地回答。' } },
        }
      })
      render(<ChatPage />)
      await say(`${title}里提到的顾问是谁`)
      expect(await screen.findByText(/John Smith/)).toBeTruthy()
      await say('他还活着吗')
      expect(await screen.findByText(/要我上网查一下吗/)).toBeTruthy()
      await say('上网查一下')
      expect(await screen.findByText(/想查哪个主题/)).toBeTruthy()
      expect(publicWebSearch).not.toHaveBeenCalled()
      expect(JSON.stringify(publicWebSearch.mock.calls)).not.toMatch(/John Smith/)
    },
  )

  it('does not search a document answer after the document is unbound', async () => {
    setLocale('zh')
    resetDocContextForTests()
    install()
    const secret = '仅本地的顾问条款甲乙'
    const request = vi.fn(async () => ({ ok: true, data: { blocks: [{ text: secret }], next_cursor: null } }))
    install({ documents: { request } })
    proxy.mockImplementation(async () => ({
      ok: true, status: 200, data: { message: { content: '是 John Smith，负责合同审核。' } },
    }))
    askAboutDocument({ id: 'doc_minutes', title: '董事会纪要.pdf', revision: 1 })
    render(<ChatPage />)
    await say('这份纪要里提到的顾问是谁')
    expect(await screen.findByText(/John Smith/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '不再附带这份文档' }))
    expect(screen.queryByText(/本对话以它为上下文/)).toBeNull()
    await say('他还活着吗')
    expect(await screen.findByText(/要我上网查一下吗/)).toBeTruthy()
    await say('上网查一下')
    expect(await screen.findByText(/想查哪个主题/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    await say('请上网查一下公开天气预报')
    expect(await screen.findByRole('link', { name: '沃伦·巴菲特去世 终年96岁' })).toBeTruthy()
    expect(publicWebSearch).toHaveBeenCalledTimes(1)
    expect(publicWebSearch.mock.calls[0][0].query).toBe('公开天气预报')
    expect(JSON.stringify(publicWebSearch.mock.calls)).not.toMatch(/John Smith/)
    expect(JSON.stringify(publicWebSearch.mock.calls)).not.toContain(secret)
    resetDocContextForTests()
  })

  it('does not search a name taken from an earlier local document answer', async () => {
    setLocale('zh')
    install()
    proxy.mockImplementation(async req => {
      const content = req.body?.messages?.at?.(-1)?.content
      const text = typeof content === 'string' ? content : ''
      return {
        ok: true, status: 200,
        data: { message: { content: text.includes('董事会纪要') ? '是 John Smith，外部顾问。' : '本地回答。' } },
      }
    })
    render(<ChatPage />)
    await say('《董事会纪要》里提到的顾问是谁')
    expect(await screen.findByText(/John Smith/)).toBeTruthy()
    await say('他还活着吗')
    expect(await screen.findByText(/要我上网查一下吗/)).toBeTruthy()
    await say('上网查一下')
    expect(await screen.findByText(/想查哪个主题/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(JSON.stringify(publicWebSearch.mock.calls)).not.toMatch(/John Smith/)
  })

  it('refuses an explicit lookup from the current document turn and does not send its text', async () => {
    setLocale('zh')
    resetDocContextForTests()
    install()
    const secret = '仅本地的报销条款甲乙'
    const request = vi.fn(async () => ({ ok: true, data: { blocks: [{ text: secret }], next_cursor: null } }))
    install({ documents: { request } })
    askAboutDocument({ id: 'doc_1', title: '手册.pdf', revision: 1 })
    render(<ChatPage />)
    await say('请上网查一下公开天气预报')
    expect(await screen.findByText(/受限资料/)).toBeTruthy()
    expect(publicWebSearch).not.toHaveBeenCalled()
    expect(proxy.mock.calls.some(([req]) => req.path === '/api/v1/chat')).toBe(false)
    expect(JSON.stringify(publicWebSearch.mock.calls)).not.toContain(secret)
    resetDocContextForTests()
  })

  it('keeps an earlier unsent user turn in the transcript saved before search', async () => {
    setLocale('zh')
    install()
    proxy.mockResolvedValue({ ok: false, status: 503, data: { error: { code: 'backend_not_ready', message: 'down' } } })
    render(<ChatPage />)
    await say('上一句没发出去')
    expect(await screen.findByText('未发送')).toBeTruthy()
    const save = vi.fn(async (record: { messages: Array<{ role: string; content: string }> }) => record)
    Object.defineProperty(window, 'agent24', {
      value: { ...window.agent24, chatHistory: { save, list: async () => [], get: async () => null } },
      writable: true,
      configurable: true,
    })
    publicWebSearch.mockImplementation(async () => {
      const kept = save.mock.calls.some(([record]) => {
        const users = record.messages.filter(message => message.role === 'user').map(message => message.content)
        return users.includes('上一句没发出去') && users.some(content => content.includes('公开天气预报'))
      })
      expect(kept).toBe(true)
      return {
        ok: true,
        items: [{ title: '公开天气预报', url: 'https://news.example/a', published_at: null, text: '晴。' }],
      }
    })
    await say('请上网查一下公开天气预报')
    expect(await screen.findByRole('link', { name: '公开天气预报' })).toBeTruthy()
  })

  it('does not search when saving the transcript fails', async () => {
    resetHistoryStore()
    setRetrySleepForTests(async () => {})
    try {
      setLocale('zh')
      install()
      const save = vi.fn(async (_record: { messages: unknown[] }) => {
        throw new Error('disk')
      })
      install({ chatHistory: { save, list: async () => [], get: async () => null } })
      render(<ChatPage />)
      await say('请上网查一下公开天气预报')
      expect(await screen.findByText('未发送')).toBeTruthy()
      expect(publicWebSearch).not.toHaveBeenCalled()
      expect(save).toHaveBeenCalled()
    } finally {
      resetHistoryStore()
    }
  })

  it('saves an ordinary public first question before the search is admitted', async () => {
    setLocale('zh')
    install()
    const save = vi.fn(async (record: { messages: Array<{ role: string; content: string }> }) => record)
    install({ chatHistory: { save, list: async () => [], get: async () => null } })
    publicWebSearch.mockImplementation(async () => {
      expect(save).toHaveBeenCalled()
      const record = save.mock.calls.at(-1)?.[0]
      expect(record?.messages.some(message => message.role === 'user' && message.content.includes('公开天气预报'))).toBe(true)
      expect(JSON.stringify(record?.messages)).not.toMatch(/<<<|文档内容/)
      return {
        ok: true,
        items: [{ title: '公开天气预报', url: 'https://news.example/a', published_at: null, text: '晴。' }],
      }
    })
    render(<ChatPage />)
    await say('请上网查一下公开天气预报')
    expect(await screen.findByRole('link', { name: '公开天气预报' })).toBeTruthy()
    expect(publicWebSearch.mock.calls[0][0].query).toBe('公开天气预报')
  })
})
