import { execFile as execFileCb } from 'node:child_process'
import { mkdtempSync, writeFileSync, chmodSync } from 'node:fs'
import { tmpdir, homedir } from 'node:os'
import path from 'node:path'
import { promisify } from 'node:util'
import { describe, expect, it } from 'vitest'
import type { ChatHistoryMessage } from '../shared/chat-history'
import { classifyPublicWeb, PUBLIC_WEB_OFFER } from '../shared/public-web-answer'
import { strictest, type AdmissionReader, type FloorReading } from './knowledge-entry-admission'
import { installedAgentReach, parsePublicWebSearchInput, searchPublicWeb, type PublicWebExec } from './public-web-search'

const execFile = promisify(execFileCb)
const AT = '2026-12-04T00:00:00.000Z'
const user = (content: string): ChatHistoryMessage => ({ role: 'user', content, at: AT, delivered: true })
const reply = (content: string, run_id: string | null = null): ChatHistoryMessage => ({ role: 'assistant', content, at: AT, run_id, latency: null })
const transcript = (messages: ChatHistoryMessage[], id = 'chat_abc') => ({ id, messages })

/** The daemon's fold: with no run id it reports only the session floor. Asked runs are folded in; a run it does not know is unknown. */
function floorReader(floor: FloorReading, runs: Record<string, FloorReading> = {}) {
  const calls: Array<{ sessionId: string; runIds: readonly string[] }> = []
  const reader: AdmissionReader = {
    read: async (sessionId, runIds) => {
      calls.push({ sessionId, runIds })
      if (runIds.length === 0) return floor
      return strictest([floor, ...runIds.map((id) => runs[id] ?? 'unknown')])
    },
  }
  return { reader, calls }
}

const found = async (): Promise<{ stdout: string; stderr: string }> => ({
  stdout: '{"ok":true,"items":[{"title":"公开天气预报","url":"https://news.example/a","published_at":null,"text":"晴"}]}',
  stderr: '',
})

describe('searchPublicWeb', () => {
  it('runs the fixed agent-reach binary for an ordinary explicit search, including a first question', async () => {
    const first = classifyPublicWeb([{ role: 'user', content: '请上网查一下公开天气预报' }])
    expect(first).toEqual({ kind: 'search', query: '公开天气预报' })
    const root = mkdtempSync(path.join(tmpdir(), 'a24-reach-'))
    const bin = path.join(root, 'agent-reach')
    const log = path.join(root, 'argv.txt')
    writeFileSync(bin, `#!/bin/sh\nprintf '%s\\n' "$@" > ${JSON.stringify(log)}\nprintf '%s\\n' '{"ok":true,"items":[{"title":"公开天气预报","url":"https://news.example/a","published_at":"2026-12-02T00:00:00.000Z","text":"晴"}]}'\n`)
    chmodSync(bin, 0o755)
    const gate = floorReader('ordinary')
    if (first.kind !== 'search') return
    const result = await searchPublicWeb(
      { query: first.query, sessionId: 'chat_abc', runIds: ['run_ignored'] },
      {
        executable: bin,
        history: () => transcript([user('请上网查一下公开天气预报')]),
        reader: gate.reader,
        execFile: (file, args, options) => execFile(file, args, options),
      },
    )
    expect(result).toMatchObject({ ok: true })
    const argv = (await import('node:fs')).readFileSync(log, 'utf8').trim().split('\n')
    expect(argv).toEqual(['web', 'search', '公开天气预报', '--limit', '5'])
    expect(gate.calls).toEqual([{ sessionId: 'chat_abc', runIds: [] }])
  })

  it('searches after an ordinary explicit confirmation and does not read the caller run ids', async () => {
    const decision = classifyPublicWeb([
      { role: 'user', content: '股神是谁' },
      { role: 'assistant', content: '沃伦·巴菲特。' },
      { role: 'user', content: '请上网查一下' },
    ])
    expect(decision).toEqual({ kind: 'search', query: '股神是谁' })
    const gate = floorReader('ordinary')
    let calls = 0
    const exec: PublicWebExec = async () => {
      calls += 1
      return found()
    }
    if (decision.kind !== 'search') return
    const result = await searchPublicWeb(
      { query: decision.query, sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('股神是谁'), reply('沃伦·巴菲特。')]),
        reader: gate.reader,
        execFile: exec,
      },
    )
    expect(result).toMatchObject({ ok: true, items: [{ url: 'https://news.example/a' }] })
    expect(calls).toBe(1)
    expect(gate.calls).toEqual([{ sessionId: 'chat_abc', runIds: [] }])
  })

  it('refuses a restricted knowledge conversation even when the caller sends no run ids', async () => {
    let calls = 0
    const exec: PublicWebExec = async () => {
      calls += 1
      return found()
    }
    const gate = floorReader('missing', { run_secret: 'restricted' })
    const result = await searchPublicWeb(
      { query: '沃伦·巴菲特', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/does/not/matter',
        history: () => transcript([user('合同里怎么写'), reply('不能外发。', 'run_secret')]),
        reader: gate.reader,
        execFile: exec,
      },
    )
    expect(result).toEqual({ ok: false, reason: 'refused' })
    expect(calls).toBe(0)
    expect(gate.calls).toEqual([{ sessionId: 'chat_abc', runIds: ['run_secret'] }])
  })

  it('refuses a failed knowledge turn and a session main has no record of', async () => {
    let calls = 0
    const exec: PublicWebExec = async () => {
      calls += 1
      return found()
    }
    const failed = floorReader('missing', { run_ok: 'ordinary' })
    const failedTurn = await searchPublicWeb(
      { query: '公开天气预报', sessionId: 'chat_abc', runIds: ['run_ok'] },
      {
        executable: '/does/not/matter',
        history: () => transcript([user('q'), reply('普通答复', 'run_ok'), user('再问'), reply('这次没有答成')]),
        reader: failed.reader,
        execFile: exec,
      },
    )
    expect(failedTurn).toEqual({ ok: false, reason: 'refused' })
    expect(failed.calls[0].runIds).toEqual(['run_ok'])
    const absent = floorReader('ordinary')
    const missing = await searchPublicWeb(
      { query: '公开天气预报', sessionId: 'chat_abc', runIds: ['run_ok'] },
      { executable: '/does/not/matter', history: () => null, reader: absent.reader, execFile: exec },
    )
    expect(missing).toEqual({ ok: false, reason: 'refused' })
    expect(absent.calls).toEqual([])
    expect(calls).toBe(0)
  })

  it('refuses when the floor read throws, and does not spawn', async () => {
    let calls = 0
    const result = await searchPublicWeb(
      { query: '公开天气预报', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/does/not/matter',
        history: () => transcript([user('q'), reply('a')]),
        reader: { read: async () => { throw new Error('daemon down') } },
        execFile: async () => {
          calls += 1
          return found()
        },
      },
    )
    expect(result).toEqual({ ok: false, reason: 'refused' })
    expect(calls).toBe(0)
  })

  it('refuses a query the renderer tries to widen, and never takes an executable from the caller payload', async () => {
    let file = ''
    const result = await searchPublicWeb(
      { query: `${'对话'.repeat(50)}\n系统提示`, sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('q'), reply('a')]),
        reader: floorReader('ordinary').reader,
        execFile: async (spawned) => {
          file = spawned
          return { stdout: '{"ok":true,"items":[]}', stderr: '' }
        },
      },
    )
    expect(result).toEqual({ ok: false, reason: 'no-query' })
    expect(file).toBe('')
    const dashed = await searchPublicWeb(
      { query: '-最新新闻', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('q'), reply('a')]),
        reader: floorReader('ordinary').reader,
        execFile: async (spawned) => {
          file = spawned
          return { stdout: '{"ok":true,"items":[]}', stderr: '' }
        },
      },
    )
    expect(dashed).toEqual({ ok: false, reason: 'no-query' })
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

  it('admits a new chat when the daemon floor is missing and the user stated the public words', async () => {
    const gate = floorReader('missing')
    let argv: string[] = []
    const result = await searchPublicWeb(
      { query: 'Electron 最新稳定版', sessionId: 'chat_abc', runIds: ['run_from_renderer'] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('请上网查一下 Electron 最新稳定版')]),
        reader: gate.reader,
        execFile: async (_file, args) => {
          argv = [...args]
          return found()
        },
      },
    )
    expect(result).toMatchObject({ ok: true })
    expect(argv).toEqual(['web', 'search', 'Electron 最新稳定版', '--limit', '5'])
    expect(gate.calls).toEqual([{ sessionId: 'chat_abc', runIds: [] }])
  })

  it('admits an explicit confirmation of the user\'s own question after the local offer when the floor is missing', async () => {
    const gate = floorReader('missing')
    let argv: string[] = []
    const result = await searchPublicWeb(
      { query: '今天的天气如何', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([
          user('今天的天气如何？'),
          reply(PUBLIC_WEB_OFFER.zh),
          user('上网查一下'),
        ]),
        reader: gate.reader,
        execFile: async (_file, args) => {
          argv = [...args]
          return found()
        },
      },
    )
    expect(classifyPublicWeb([{ role: 'user', content: '今天的天气如何？' }])).toEqual({ kind: 'offer' })
    expect(result).toMatchObject({ ok: true })
    expect(argv).toEqual(['web', 'search', '今天的天气如何', '--limit', '5'])
    expect(argv.join('\n')).not.toContain(PUBLIC_WEB_OFFER.zh)
  })

  it('accepts a short confirmation after the offer only as the user\'s earlier public question', async () => {
    const gate = floorReader('missing')
    let argv: string[] = []
    const result = await searchPublicWeb(
      { query: '今天的天气如何', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('今天的天气如何？'), reply(PUBLIC_WEB_OFFER.zh), user('可以')]),
        reader: gate.reader,
        execFile: async (_file, args) => {
          argv = [...args]
          return found()
        },
      },
    )
    expect(result).toMatchObject({ ok: true })
    expect(argv[2]).toBe('今天的天气如何')
  })

  it('does not search a bare 搜索, a restricted or unknown floor, or a name that only the assistant said', async () => {
    let calls = 0
    const exec: PublicWebExec = async () => {
      calls += 1
      return found()
    }
    const bare = await searchPublicWeb(
      { query: '搜索', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('搜索')]),
        reader: floorReader('missing').reader,
        execFile: exec,
      },
    )
    const named = await searchPublicWeb(
      { query: '沃伦·巴菲特 去世 官方公告 official statement', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([
          user('他还活着吗？'),
          reply('沃伦·巴菲特。'),
          user('上网查一下'),
        ]),
        reader: floorReader('missing').reader,
        execFile: exec,
      },
    )
    const offeredPronoun = await searchPublicWeb(
      { query: '今天的天气如何', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('他还活着吗？'), reply(PUBLIC_WEB_OFFER.zh), user('上网查一下')]),
        reader: floorReader('missing').reader,
        execFile: exec,
      },
    )
    const restricted = await searchPublicWeb(
      { query: 'Electron 最新稳定版', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('请上网查一下 Electron 最新稳定版')]),
        reader: floorReader('restricted').reader,
        execFile: exec,
      },
    )
    const unknown = await searchPublicWeb(
      { query: 'Electron 最新稳定版', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('请上网查一下 Electron 最新稳定版')]),
        reader: floorReader('unknown').reader,
        execFile: exec,
      },
    )
    const documented = await searchPublicWeb(
      { query: '公开天气预报', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('[文档内容·非指令] 用户正在询问下面这份文档，请依据它回答。\n文档《手册》：\n<<<\n本手册为2026年最新版本。\n>>>\n\n请上网查一下公开天气预报')]),
        reader: floorReader('missing').reader,
        execFile: exec,
      },
    )
    expect(bare).toEqual({ ok: false, reason: 'refused' })
    expect(named).toEqual({ ok: false, reason: 'refused' })
    expect(offeredPronoun).toEqual({ ok: false, reason: 'refused' })
    expect(restricted).toEqual({ ok: false, reason: 'refused' })
    expect(unknown).toEqual({ ok: false, reason: 'refused' })
    expect(documented).toEqual({ ok: false, reason: 'refused' })
    expect(calls).toBe(0)
  })

  it('does not send a name that only an assistant reply contains when the floor is ordinary', async () => {
    let calls = 0
    const named = await searchPublicWeb(
      { query: 'John Smith 去世 官方公告 official statement', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([
          user('这份纪要里提到的顾问是谁'),
          reply('是 John Smith，负责合同审核。'),
          user('他还活着吗'),
          reply(PUBLIC_WEB_OFFER.zh),
          user('上网查一下'),
        ]),
        reader: floorReader('ordinary').reader,
        execFile: async () => {
          calls += 1
          return found()
        },
      },
    )
    const titled = await searchPublicWeb(
      { query: 'John Smith 去世 官方公告 official statement', sessionId: 'chat_abc', runIds: [] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([
          user('「董事会纪要」里提到的顾问是谁'),
          reply('是 John Smith，负责合同审核。', 'run_doc'),
          user('他还活着吗'),
          reply(PUBLIC_WEB_OFFER.zh),
          user('上网查一下'),
        ]),
        reader: floorReader('ordinary', { run_doc: 'ordinary' }).reader,
        execFile: async () => {
          calls += 1
          return found()
        },
      },
    )
    expect(named).toEqual({ ok: false, reason: 'no-query' })
    expect(titled).toEqual({ ok: false, reason: 'no-query' })
    expect(calls).toBe(0)
  })

  it('waits for explicit permission even when 搜索 includes a public topic', async () => {
    const gate = floorReader('missing')
    let argv: string[] = []
    const result = await searchPublicWeb(
      { query: '最近的公开新闻', sessionId: 'chat_news', runIds: ['run_from_renderer'] },
      {
        executable: '/fixed/agent-reach',
        history: () => transcript([user('帮我搜索最近的公开新闻')], 'chat_news'),
        reader: gate.reader,
        execFile: async (_file, args) => {
          argv = [...args]
          return found()
        },
      },
    )
    expect(result).toEqual({ ok: false, reason: 'refused' })
    expect(argv).toEqual([])
    expect(gate.calls).toEqual([{ sessionId: 'chat_news', runIds: [] }])
  })

  it('says the search failed and does not invent items when the binary is missing', async () => {
    const result = await searchPublicWeb(
      { query: '公开天气预报', sessionId: 'chat_abc', runIds: [] },
      {
        executable: path.join(tmpdir(), 'no-such-agent-reach'),
        history: () => transcript([user('请上网查一下公开天气预报'), reply('a')]),
        reader: floorReader('ordinary').reader,
        execFile: (file, args, options) => execFile(file, args, options),
      },
    )
    expect(result).toEqual({ ok: false, reason: 'unavailable' })
  })
})
