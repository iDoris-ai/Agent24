// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import ChatPage from '../Chat'
import { setLocale } from '../../i18n'
import { aside } from './skill-list-aside'
import { askAboutDocument, resetDocContextForTests } from './doc-context'

const proxy = vi.fn()
const publicWebSearch = vi.fn()
const knowledgeStatus = vi.fn(async () => ({ enabled: true, active: false, reachability: { state: 'unreachable' } }))

function install() {
  proxy.mockReset()
  publicWebSearch.mockReset()
  knowledgeStatus.mockReset()
  knowledgeStatus.mockResolvedValue({ enabled: true, active: false, reachability: { state: 'unreachable' } })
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

  it('answers a document question locally when the document says 最新', async () => {
    setLocale('zh')
    resetDocContextForTests()
    install()
    const request = vi.fn(async () => ({ ok: true, data: { blocks: [{ text: '本手册为2026年最新版本。报销按此执行。' }], next_cursor: null } }))
    window.agent24.documents = { request } as typeof window.agent24.documents
    proxy.mockImplementation(async req => ({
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
    knowledgeStatus.mockResolvedValue({ enabled: true, active: true, reachability: { state: 'reachable' }, endpoint: 'http://127.0.0.1:9', knowledgeBaseIds: ['kb'] })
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

  it('saves an ordinary public first question before the search is admitted', async () => {
    setLocale('zh')
    install()
    const save = vi.fn(async () => null)
    window.agent24.chatHistory = { save, list: async () => [], get: async () => null } as typeof window.agent24.chatHistory
    publicWebSearch.mockImplementation(async () => {
      expect(save).toHaveBeenCalled()
      const record = save.mock.calls.at(-1)?.[0] as { messages: Array<{ role: string; content: string }> }
      expect(record.messages.some(message => message.role === 'user' && message.content.includes('公开天气预报'))).toBe(true)
      expect(JSON.stringify(record.messages)).not.toMatch(/<<<|文档内容/)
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
