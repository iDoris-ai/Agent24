// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import ChatPage from '../Chat'
import { FRESH_QUOTE_RULE } from '../../../shared/public-web-answer'
import { setLocale } from '../../i18n'
import { aside } from './skill-list-aside'

const proxy = vi.fn()
const publicWebSearch = vi.fn()
const knowledgeStatus = vi.fn(async () => ({ enabled: true, active: false, reachability: { state: 'unreachable' } }))

function install() {
  proxy.mockReset()
  publicWebSearch.mockReset()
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
    expect(sent.query).toMatch(/巴菲特/)
    expect(sent.query).not.toMatch(/授权|本地模型|股神是谁/)
    expect(sent.executable).toBeUndefined()
    expect(JSON.stringify(sent)).not.toMatch(/知识库|系统提示/)
    const summary = proxy.mock.calls.map(([r]) => r.body).find(b => b?.messages?.[1]?.content.includes('伯克希尔·哈撒韦公司宣布'))
    expect(summary.messages[1].content).toContain('伯克希尔·哈撒韦公司宣布')
    expect(summary.session_id).toBeUndefined()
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
    expect(screen.queryByText(/^\$?7,?200$/)).toBeNull()
  })
})
