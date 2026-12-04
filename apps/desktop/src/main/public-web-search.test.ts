import { execFile as execFileCb } from 'node:child_process'
import { mkdtempSync, writeFileSync, chmodSync } from 'node:fs'
import { tmpdir, homedir } from 'node:os'
import path from 'node:path'
import { promisify } from 'node:util'
import { describe, expect, it } from 'vitest'
import { installedAgentReach, parsePublicWebSearchInput, searchPublicWeb } from './public-web-search'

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
