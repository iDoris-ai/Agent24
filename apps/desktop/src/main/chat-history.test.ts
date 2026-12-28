import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { searchPublicWeb } from './public-web-search'
import { PUBLIC_WEB_OFFER } from '../shared/public-web-answer'
import { createDesktopHistory } from './chat-history-sessions'
import { uploadChatHistory } from './chat-history-upload'
import { createChatHistoryStore, onChatHistoryChange, parseChatHistoryRecord } from './chat-history'
import { CHAT_HISTORY_FORMAT, CHAT_HISTORY_VERSION, unseenCount, type ChatHistoryRecord } from '../shared/chat-history'

let dir: string
beforeEach(() => { dir = fs.mkdtempSync(path.join(os.tmpdir(), 'chat-history-')) })
afterEach(() => { vi.restoreAllMocks(); fs.rmSync(dir, { recursive: true, force: true }) })

function record(id: string, updated: string, title = id): ChatHistoryRecord {
  return {
    format: CHAT_HISTORY_FORMAT,
    version: CHAT_HISTORY_VERSION,
    id,
    title,
    title_source: 'prompt', group_id: null, archived_at: null, runs: [], pending: [], initiator: 'user', unseen: [],
    created_at: '2026-11-08T00:00:00.000Z',
    updated_at: updated,
    messages: [
      { role: 'user', content: '你好', at: '2026-11-08T00:00:00.000Z', delivered: true },
      { role: 'assistant', content: 'hi', at: '2026-11-08T00:00:01.000Z', run_id: null,
        latency: { modelName: 'm', tier: 'local', firstTokenMs: null, totalMs: 12 } },
      { role: 'user', content: 'lost', at: '2026-11-08T00:00:02.000Z', delivered: false },
    ],
  }
}

describe('chat history on disk', () => {
  it('saves, reads back, lists newest first and survives a new store instance', () => {
    const store = createChatHistoryStore(dir)
    expect(store.list()).toEqual([])
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    store.save(record('chat_b', '2026-11-08T02:00:00.000Z'))
    const again = createChatHistoryStore(dir)
    expect(again.list().map(s => s.id)).toEqual(['chat_b', 'chat_a'])
    expect(again.get('chat_a')).toEqual(record('chat_a', '2026-11-08T01:00:00.000Z'))
    expect(fs.readdirSync(path.join(dir, 'chat-history')).sort()).toEqual(['chat_a.json', 'chat_b.json'])
  })

  it('writes a self-describing file: format, version and a time on every message', () => {
    createChatHistoryStore(dir).save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    const raw = JSON.parse(fs.readFileSync(path.join(dir, 'chat-history', 'chat_a.json'), 'utf8'))
    expect(raw.format).toBe('agent24.desktop.chat-history')
    expect(raw.version).toBe(3)
    expect(raw.messages.every((m: { at?: string }) => typeof m.at === 'string')).toBe(true)
  })

  it('overwrites a conversation in place, deletes one, and clears only its own files', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    store.save(record('chat_a', '2026-11-08T03:00:00.000Z', 'renamed'))
    store.save(record('chat_b', '2026-11-08T02:00:00.000Z'))
    expect(store.list()).toEqual([
      { id: 'chat_a', title: 'renamed', title_source: 'prompt', group_id: null, archived_at: null, created_at: '2026-11-08T00:00:00.000Z', updated_at: '2026-11-08T03:00:00.000Z', first_prompt: '你好', tasks: [], pending: [], initiator: 'user', unseen: [] },
      { id: 'chat_b', title: 'chat_b', title_source: 'prompt', group_id: null, archived_at: null, created_at: '2026-11-08T00:00:00.000Z', updated_at: '2026-11-08T02:00:00.000Z', first_prompt: '你好', tasks: [], pending: [], initiator: 'user', unseen: [] },
    ])
    store.delete('chat_a')
    expect(store.get('chat_a')).toBeNull()
    store.delete('chat_a')
    fs.writeFileSync(path.join(dir, 'chat-history', 'notes.txt'), 'keep')
    store.clear()
    expect(store.list()).toEqual([])
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual(['notes.txt'])
  })

  it('searches message content: every word in one message, case and width alike, the latest match quoted', () => {
    const store = createChatHistoryStore(dir)
    const say = (id: string, ...texts: string[]) => store.save({
      ...record(id, '2026-11-08T01:00:00.000Z'),
      messages: texts.map(content => ({ role: 'user', content, at: '2026-11-08T00:00:00.000Z', delivered: true })),
    })
    say('chat_a', '帮我看 Weekly Report 的格式', '再看看 weekly report 的第二段')
    say('chat_b', '只有 weekly', '另一条才有 report')
    say('chat_c', `${'长'.repeat(200)}Budget ${'尾'.repeat(400)}`)
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_d.json'), '{bad')
    expect(store.search('ｗｅｅｋｌｙ　REPORT')).toEqual([{ id: 'chat_a', role: 'user', snippet: '再看看 weekly report 的第二段', hits: 2 }])
    const [hit] = store.search('budget')
    expect(hit.snippet).toMatch(/^…长+Budget 尾+…$/)
    for (const q of ['', '  ', 3, null, 'x'.repeat(1001)]) expect(store.search(q)).toEqual([])
  })

  it('reopens verified public source links and ignores unsafe links from an imported history', () => {
    const store = createChatHistoryStore(dir)
    const chat = record('chat_web', '2026-12-04T00:00:00Z')
    const source = { title: 'Statement', url: 'https://example.org/news', published_at: null }
    chat.messages.push({ role: 'assistant', content: 'Verified [1]', at: chat.updated_at, latency: null, run_id: null,
      web_sources: [source, { ...source, url: 'file:///tmp/private' }] })
    store.save(chat)
    expect(createChatHistoryStore(dir).get(chat.id)?.messages.at(-1)).toMatchObject({
      content: 'Verified [1]', web_sources: [source],
    })
  })

  it.each(['../evil', 'chat_A', 'chat_', 'x', 'chat_a/../b', 3, null])('refuses id %s', id => {
    const store = createChatHistoryStore(dir)
    expect(() => store.get(id)).toThrow('Invalid chat history id')
    expect(() => store.delete(id)).toThrow('Invalid chat history id')
  })

  it.each([
    ['another version', { version: 4 }],
    ['version 1', { version: 1 }],
    ['version 2 (M6 C1)', { version: 2 }],
    ['no initiator (M6 C1)', { initiator: undefined }],
    ['no unseen (M6 C1)', { unseen: undefined }],
    ['no title source', { title_source: undefined }],
    ['no group', { group_id: undefined }],
    ['no archive mark', { archived_at: undefined }],
    ['no runs', { runs: undefined }],
    ['no pending', { pending: undefined }],
    ['another format', { format: 'x' }],
    ['a bad id', { id: '../x' }],
    ['a bad time', { updated_at: 'yesterday' }],
    ['a local time without zone', { updated_at: '2026-11-08T09:00:00' }],
    ['a time with an offset', { updated_at: '2026-11-08T09:00:00+08:00' }],
    ['a bad message', { messages: [{ role: 'system', content: 'x', at: '2026-11-08T00:00:00.000Z' }] }],
    ['an unknown title source', { title_source: 'robot' }],
    ['a null title source', { title_source: null }],
    ['a user message without delivery', { messages: [{ role: 'user', content: 'x', at: '2026-11-08T00:00:00.000Z' }] }],
  ])('refuses a record with %s and keeps the previous file', (_name, patch) => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    expect(() => store.save({ ...record('chat_a', '2026-11-08T05:00:00.000Z'), ...patch })).toThrow()
    expect(store.get('chat_a')?.updated_at).toBe('2026-11-08T01:00:00.000Z')
  })

  it('M4 A2: does not read a version 1 file, nor migrate it (there is nothing of it to keep)', () => {
    const v1 = { ...record('chat_a', '2026-11-08T01:00:00.000Z', '旧标题'), version: 1 } as Partial<ChatHistoryRecord>
    delete v1.runs
    delete v1.pending
    fs.mkdirSync(path.join(dir, 'chat-history'))
    const file = path.join(dir, 'chat-history', 'chat_a.json')
    fs.writeFileSync(file, JSON.stringify(v1))
    const store = createChatHistoryStore(dir)
    expect(store.get('chat_a')).toBeNull()
    expect(store.list()).toEqual([])
    expect(JSON.parse(fs.readFileSync(file, 'utf8')).version).toBe(1)
  })

  it('drops unknown fields instead of storing them', () => {
    const parsed = parseChatHistoryRecord({ ...record('chat_a', '2026-11-08T01:00:00.000Z'), extra: 'x' })
    expect(parsed).not.toHaveProperty('extra')
  })

  it('refuses a sparse message list and keeps the previous conversation', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    const sparse = record('chat_a', '2026-11-08T02:00:00.000Z')
    sparse.messages = new Array(3)
    sparse.messages[0] = { role: 'user', content: 'x', at: '2026-11-08T00:00:00.000Z', delivered: true }
    expect(() => store.save(sparse)).toThrow('Invalid chat history record')
    expect(store.get('chat_a')?.updated_at).toBe('2026-11-08T01:00:00.000Z')
    expect(store.list().map(s => s.id)).toEqual(['chat_a'])
  })

  it('refuses too many messages before parsing them, but keeps a large record that fits', () => {
    const store = createChatHistoryStore(dir)
    const big = record('chat_a', '2026-11-08T01:00:00.000Z')
    big.messages = Array.from({ length: 160_000 }, () => ({ role: 'user' as const, content: '', at: '2026-11-08T00:00:00.000Z', delivered: true }))
    const stringify = vi.spyOn(JSON, 'stringify')
    expect(() => store.save(big)).toThrow('too large')
    expect(stringify).not.toHaveBeenCalled()
    stringify.mockRestore()
    // 100,001 empty messages write to about 7.8 MB: under the limit, so saved.
    const fits = record('chat_b', '2026-11-08T01:00:00.000Z')
    fits.messages = Array.from({ length: 100_001 }, () => ({ role: 'user' as const, content: '', at: '2026-11-08T00:00:00.000Z', delivered: true }))
    store.save(fits)
    expect(store.get('chat_b')?.messages).toHaveLength(100_001)
  })

  it('counts the title and other strings before parsing', () => {
    const big = record('chat_a', '2026-11-08T01:00:00.000Z')
    big.title = 'x'.repeat(9 * 1024 * 1024)
    big.messages = []
    const parse = vi.spyOn(JSON, 'stringify')
    expect(() => createChatHistoryStore(dir).save(big)).toThrow('too large')
    expect(parse).not.toHaveBeenCalled()
  })

  it('refuses an oversized record', () => {
    const big = record('chat_a', '2026-11-08T01:00:00.000Z')
    big.messages = [{ role: 'user', content: 'x'.repeat(9 * 1024 * 1024), at: '2026-11-08T00:00:00.000Z', delivered: true }]
    expect(() => createChatHistoryStore(dir).save(big)).toThrow('too large')
    expect(fs.existsSync(path.join(dir, 'chat-history', 'chat_a.json'))).toBe(false)
  })

  it('writes through a fresh temporary file, never through one already there', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    const outside = path.join(dir, 'outside.txt')
    fs.writeFileSync(outside, 'keep me')
    // A planted link at the old fixed temporary name is neither followed nor removed.
    fs.symlinkSync(outside, path.join(dir, 'chat-history', 'chat_a.json.tmp'))
    store.save(record('chat_a', '2026-11-08T02:00:00.000Z'))
    expect(fs.readFileSync(outside, 'utf8')).toBe('keep me')
    expect(store.get('chat_a')?.updated_at).toBe('2026-11-08T02:00:00.000Z')
    const mode = fs.statSync(path.join(dir, 'chat-history', 'chat_a.json')).mode & 0o777
    expect(mode).toBe(0o600)
    expect(fs.readdirSync(path.join(dir, 'chat-history')).sort()).toEqual(['chat_a.json', 'chat_a.json.tmp'])
  })

  it('leaves no partial temporary file when the write fails, and keeps the previous conversation', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    const write = fs.writeFileSync
    vi.spyOn(fs, 'writeFileSync').mockImplementation((target, data, options) => {
      if (typeof target === 'number') {
        write(target, String(data).slice(0, 10))
        throw new Error('ENOSPC: no space left on device')
      }
      return write(target, data, options)
    })
    expect(() => store.save(record('chat_a', '2026-11-08T02:00:00.000Z'))).toThrow('ENOSPC')
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual(['chat_a.json'])
    expect(store.get('chat_a')?.updated_at).toBe('2026-11-08T01:00:00.000Z')
  })

  it('removes the temporary files of interrupted saves on delete and clear', () => {
    const store = createChatHistoryStore(dir)
    const root = path.join(dir, 'chat-history')
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    store.save(record('chat_b', '2026-11-08T01:00:00.000Z'))
    fs.writeFileSync(path.join(root, 'chat_a.json.0123456789ab.tmp'), 'transcript a')
    fs.writeFileSync(path.join(root, 'chat_b.json.ba9876543210.tmp'), 'transcript b')
    fs.writeFileSync(path.join(root, 'chat_c.json.aaaaaaaaaaaa.tmp'), 'transcript c')
    store.delete('chat_a')
    expect(fs.readdirSync(root).sort()).toEqual(['chat_b.json', 'chat_b.json.ba9876543210.tmp', 'chat_c.json.aaaaaaaaaaaa.tmp'])
    fs.writeFileSync(path.join(root, 'notes.tmp'), 'keep')
    store.clear()
    expect(fs.readdirSync(root)).toEqual(['notes.tmp'])
  })

  it('skips damaged or mismatched files when listing and reading', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', '2026-11-08T01:00:00.000Z'))
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_b.json'), 'broken')
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_c.json'), JSON.stringify(record('chat_a', '2026-11-08T09:00:00.000Z')))
    expect(store.list().map(s => s.id)).toEqual(['chat_a'])
    expect(store.get('chat_b')).toBeNull()
    expect(store.get('chat_c')).toBeNull()
  })
})

describe('chat history titles (UI-04)', () => {
  const at = '2026-11-08T01:00:00.000Z'
  const later = '2026-11-08T02:00:00.000Z'
  const onDisk = (id: string) => JSON.parse(fs.readFileSync(path.join(dir, 'chat-history', `${id}.json`), 'utf8'))

  it('a save returns the summary as written', () => {
    expect(createChatHistoryStore(dir).save(record('chat_a', at, '问'))).toEqual(
      { id: 'chat_a', title: '问', title_source: 'prompt', group_id: null, archived_at: null, created_at: '2026-11-08T00:00:00.000Z', updated_at: at, first_prompt: '你好', tasks: [], pending: [], initiator: 'user', unseen: [] })
  })

  it('a rename is kept over every later save of the first prompt\'s title', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    expect(store.setTitle('chat_a', ' 周报\n草稿 ', 'user')).toMatchObject({ title: '周报 草稿', title_source: 'user', updated_at: at })
    // A later save, or a late retry of an older one, carries the first prompt.
    const summary = store.save(record('chat_a', later, '首问'))
    expect(summary).toMatchObject({ title: '周报 草稿', title_source: 'user', updated_at: later })
    expect(onDisk('chat_a')).toMatchObject({ title: '周报 草稿', title_source: 'user', updated_at: later })
    expect(store.get('chat_a')?.messages).toHaveLength(3)
    // Renaming again replaces the rename.
    expect(store.setTitle('chat_a', '又改', 'user')).toMatchObject({ title: '又改', title_source: 'user' })
  })

  it('the model\'s title replaces the first prompt\'s, and is kept over it, but never over a rename', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    expect(store.setTitle('chat_a', '模型标题', 'model')).toMatchObject({ title: '模型标题', title_source: 'model' })
    expect(store.save(record('chat_a', later, '首问'))).toMatchObject({ title: '模型标题', title_source: 'model' })
    store.setTitle('chat_a', '我的', 'user')
    // A model title arriving after the rename is refused; the rename stands.
    expect(store.setTitle('chat_a', '迟到的模型标题', 'model')).toMatchObject({ title: '我的', title_source: 'user' })
    expect(onDisk('chat_a')).toMatchObject({ title: '我的', title_source: 'user' })
  })

  it('a save at the same rank as the title on file keeps it, unless that is the prompt\'s (PR-Daemon #1640 L3)', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    store.setTitle('chat_a', '新的模型标题', 'model')
    expect(store.save({ ...record('chat_a', later, '旧的模型标题'), title_source: 'model' })).toMatchObject({ title: '新的模型标题' })
    store.setTitle('chat_a', '新名', 'user')
    expect(store.save({ ...record('chat_a', later, '旧名'), title_source: 'user' })).toMatchObject({ title: '新名', title_source: 'user' })
    const other = createChatHistoryStore(dir)
    other.save(record('chat_b', at, '首问'))
    expect(other.save(record('chat_b', later, '首问改了'))).toMatchObject({ title: '首问改了', title_source: 'prompt' })
  })

  it('a save with a stronger title replaces a weaker one on file', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    expect(store.save({ ...record('chat_a', later, '自带'), title_source: 'user' })).toMatchObject({ title: '自带', title_source: 'user' })
  })

  it('retitles only a conversation on file: never creates one', () => {
    const store = createChatHistoryStore(dir)
    expect(store.setTitle('chat_remote', '名', 'user')).toBeNull()
    expect(fs.existsSync(path.join(dir, 'chat-history', 'chat_remote.json'))).toBe(false)
    store.save(record('chat_a', at))
    store.delete('chat_a')
    expect(store.setTitle('chat_a', '名', 'model')).toBeNull()
    expect(store.list()).toEqual([])
  })

  it.each([
    ['a bad id', '../x', '名', 'user', 'Invalid chat history id'],
    ['an unknown source', 'chat_a', '名', 'robot', 'Invalid chat history title source'],
    ['the prompt as source', 'chat_a', '名', 'prompt', 'Invalid chat history title source'],
    ['an empty title', 'chat_a', ' \n ', 'user', 'Invalid chat history title'],
    ['a title that is not text', 'chat_a', 3, 'user', 'Invalid chat history title'],
    ['an overlong title', 'chat_a', 'x'.repeat(4001), 'user', 'Invalid chat history title'],
  ])('refuses a retitle with %s and keeps the title', (_name, id, title, source, error) => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    expect(() => store.setTitle(id, title, source)).toThrow(error)
    expect(store.get('chat_a')).toMatchObject({ title: '首问', title_source: 'prompt' })
  })

  it('takes a rename of 80 long emoji sequences', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    const flags = '🏴󠁧󠁢󠁳󠁣󠁴󠁿'.repeat(80) // 14 UTF-16 units each
    expect(store.setTitle('chat_a', flags, 'user')).toMatchObject({ title: flags })
  })

  it('a summary carries the first prompt on one line, cut to 200 characters (UI-04 T3)', () => {
    const store = createChatHistoryStore(dir)
    const long = record('chat_a', at)
    long.messages = [
      { role: 'assistant', content: '先说话的是助手', at, run_id: null, latency: null },
      { role: 'user', content: `  第一行\n\n${'字'.repeat(300)}`, at, delivered: true },
    ]
    const first = `第一行 ${'字'.repeat(196)}`
    expect(store.save(long).first_prompt).toBe(first)
    expect(store.list()[0].first_prompt).toBe(first)
    expect(store.setTitle('chat_a', '名', 'user')?.first_prompt).toBe(first)
    // A pasted prompt of megabytes still gives its first 200 characters.
    const huge = record('chat_c', at)
    huge.messages = [{ role: 'user', content: `开头${'字'.repeat(2_000_000)}`, at, delivered: true }]
    expect(store.save(huge).first_prompt).toBe(`开头${'字'.repeat(198)}`)
    // White space taking the start of a long prompt is not all there is.
    const spaced = record('chat_d', at)
    spaced.messages = [{ role: 'user', content: `${' '.repeat(10_000)}budget\n\n\tupdate${' '.repeat(10_000)}`, at, delivered: true }]
    expect(store.save(spaced).first_prompt).toBe('budget update')
    const none = record('chat_b', at)
    none.messages = []
    expect(store.save(none).first_prompt).toBe('')
  })

  it('a retitle writes through a fresh temporary file like a save', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at, '首问'))
    const open = vi.spyOn(fs, 'openSync')
    store.setTitle('chat_a', '名', 'user')
    expect(open).toHaveBeenCalledWith(expect.stringMatching(/chat_a\.json\.[0-9a-f]{12}\.tmp$/), 'wx', 0o600)
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual(['chat_a.json'])
  })
})

describe('chat history groups and archive (UI-06)', () => {
  const at = '2026-11-08T01:00:00.000Z'
  const later = '2026-11-08T02:00:00.000Z'
  const onDisk = (id: string) => JSON.parse(fs.readFileSync(path.join(dir, 'chat-history', `${id}.json`), 'utf8'))

  it('lists a file without group_id or archived_at as no conversation: this version has them all', () => {
    const old: Partial<ChatHistoryRecord> = record('chat_a', at)
    delete old.group_id
    delete old.archived_at
    fs.mkdirSync(path.join(dir, 'chat-history'))
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_a.json'), JSON.stringify(old))
    expect(createChatHistoryStore(dir).get('chat_a')).toBeNull()
  })

  it.each([
    ['a bad group id', { group_id: '../x' }],
    ['a conversation id as group', { group_id: 'chat_a' }],
    ['a bad archive time', { archived_at: 'yesterday' }],
  ])('refuses a record with %s', (_name, patch) => {
    expect(() => parseChatHistoryRecord({ ...record('chat_a', at), ...patch })).toThrow('Invalid chat history record')
  })

  it('moves and archives through organize; saves never change either, however late', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    const { groups: [work] } = store.createGroup(' 工作\n项目 ')
    expect(work).toMatchObject({ name: '工作 项目', collapsed: false, id: expect.stringMatching(/^grp_[a-z0-9_]+$/) })
    expect(store.organize('chat_a', { group_id: work.id })).toMatchObject({ group_id: work.id, archived_at: null, updated_at: at })
    const archived = store.organize('chat_a', { archived: true })!
    expect(archived.archived_at).toMatch(/Z$/)
    expect(archived).toMatchObject({ group_id: work.id, updated_at: at })
    // Archiving again keeps the first time.
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(new Date('2027-01-01T00:00:00.000Z'))
    try { expect(store.organize('chat_a', { archived: true })?.archived_at).toBe(archived.archived_at) }
    finally { vi.useRealTimers() }
    // The page's save carries neither; a page that sent them is ignored too.
    const summary = store.save({ ...record('chat_a', later), group_id: null, archived_at: null })
    expect(summary).toMatchObject({ group_id: work.id, archived_at: archived.archived_at, updated_at: later })
    expect(onDisk('chat_a')).toMatchObject({ group_id: work.id, archived_at: archived.archived_at })
    const fresh = store.save({ ...record('chat_b', at), group_id: work.id, archived_at: at })
    expect(fresh).toMatchObject({ group_id: null, archived_at: null })
    // Restoring keeps the group, so it goes back where it was; null takes it out.
    expect(store.organize('chat_a', { archived: false })).toMatchObject({ group_id: work.id, archived_at: null })
    expect(store.organize('chat_a', { group_id: null })).toMatchObject({ group_id: null })
    expect(store.list().map(s => [s.id, s.group_id, s.archived_at])).toEqual([['chat_a', null, null], ['chat_b', null, null]])
  })

  it('organizes only a conversation on file, into a group that exists', () => {
    const store = createChatHistoryStore(dir)
    const { groups: [work] } = store.createGroup('工作')
    expect(store.organize('chat_remote', { archived: true })).toBeNull()
    expect(fs.existsSync(path.join(dir, 'chat-history', 'chat_remote.json'))).toBe(false)
    store.save(record('chat_a', at))
    expect(() => store.organize('chat_a', { group_id: 'grp_never' })).toThrow('Unknown chat group')
    store.deleteGroup(work.id)
    expect(() => store.organize('chat_a', { group_id: work.id })).toThrow('Unknown chat group')
    expect(store.get('chat_a')).toMatchObject({ group_id: null })
  })

  it.each([
    ['no change', {}],
    ['an unknown field', { title: 'x' }],
    ['an unknown field beside a known one', { archived: true, title: 'x' }],
    ['a non-boolean archive', { archived: 'yes' }],
    ['a bad group id', { group_id: '../x' }],
    ['not an object', 'archive'],
  ])('refuses organize with %s', (_name, patch) => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    expect(() => store.organize('chat_a', patch)).toThrow()
    expect(store.get('chat_a')).toMatchObject({ group_id: null, archived_at: null })
  })

  it('renames, folds and deletes groups; deleting leaves its conversations alone', () => {
    const store = createChatHistoryStore(dir)
    expect(store.groups()).toEqual({ groups: [], assistant_collapsed: false, archive_collapsed: true })
    store.createGroup('甲')
    const { groups: [a, b] } = store.createGroup('乙')
    expect([a.name, b.name]).toEqual(['甲', '乙'])
    expect(store.renameGroup(b.id, '丙').groups.map(g => g.name)).toEqual(['甲', '丙'])
    expect(store.setCollapsed(a.id, true).groups[0].collapsed).toBe(true)
    expect(store.setCollapsed('assistant', true).assistant_collapsed).toBe(true)
    expect(store.setCollapsed('archive', false).archive_collapsed).toBe(false)
    store.save(record('chat_a', at))
    store.organize('chat_a', { group_id: a.id })
    expect(store.deleteGroup(a.id).groups.map(g => g.name)).toEqual(['丙'])
    // The conversation is not rewritten: its group just no longer exists.
    expect(store.get('chat_a')?.group_id).toBe(a.id)
    // Unknown groups change nothing.
    expect(store.renameGroup('grp_none', 'x').groups).toHaveLength(1)
    expect(store.deleteGroup('grp_none').groups).toHaveLength(1)
    // Survives a new store; clearing the history keeps the groups.
    store.clear()
    expect(createChatHistoryStore(dir).groups()).toMatchObject({ groups: [{ name: '丙' }], assistant_collapsed: true, archive_collapsed: false })
    expect(store.list()).toEqual([])
  })

  it.each([
    ['an empty name', () => createChatHistoryStore(dir).createGroup(' \n ')],
    ['a name that is not text', () => createChatHistoryStore(dir).createGroup(3)],
    ['an overlong name', () => createChatHistoryStore(dir).createGroup('x'.repeat(1001))],
    ['a bad group id', () => createChatHistoryStore(dir).renameGroup('../x', 'a')],
    ['a bad fold target', () => createChatHistoryStore(dir).setCollapsed('../x', true)],
    ['a non-boolean fold', () => createChatHistoryStore(dir).setCollapsed('assistant', 'yes')],
  ])('refuses a group change with %s', (_name, change) => {
    expect(change).toThrow()
  })

  it('stops at 200 groups', () => {
    const store = createChatHistoryStore(dir)
    for (let i = 0; i < 200; i++) store.createGroup(`组${i}`)
    expect(() => store.createGroup('多一个')).toThrow('Too many chat groups')
  })

  it('reads a damaged or foreign groups file as no groups; a change sets it aside, not over it', () => {
    fs.mkdirSync(path.join(dir, 'chat-history'))
    const file = path.join(dir, 'chat-history', '_groups.json')
    for (const body of ['{', JSON.stringify({ format: 'x', version: 1, groups: [], assistant_collapsed: false, archive_collapsed: true }),
      JSON.stringify({ format: 'agent24.desktop.chat-groups', version: 1, groups: [{ id: 'grp_a', name: '', created_at: at, collapsed: false }], assistant_collapsed: false, archive_collapsed: true }),
      JSON.stringify({ format: 'agent24.desktop.chat-groups', version: 1, groups: [{ id: 'grp_a', name: '甲', created_at: at, collapsed: false }, { id: 'grp_a', name: '乙', created_at: at, collapsed: false }], assistant_collapsed: false, archive_collapsed: true })]) {
      fs.writeFileSync(file, body)
      expect(createChatHistoryStore(dir).groups().groups).toEqual([])
    }
    const damaged = fs.readFileSync(file, 'utf8')
    const open = vi.spyOn(fs, 'openSync')
    createChatHistoryStore(dir).createGroup('新')
    expect(open).toHaveBeenCalledWith(expect.stringMatching(/_groups\.json\.[0-9a-f]{12}\.tmp$/), 'wx', 0o600)
    expect(JSON.parse(fs.readFileSync(file, 'utf8'))).toMatchObject({ format: 'agent24.desktop.chat-groups', version: 1 })
    // Damaged again: that one is set aside as well, beside the first.
    fs.writeFileSync(file, '[')
    createChatHistoryStore(dir).createGroup('又')
    const root = path.join(dir, 'chat-history')
    const aside = fs.readdirSync(root).filter(n => /^_groups\.damaged\.\d+\.[0-9a-f]{8}\.json$/.test(n))
    expect(aside.map(n => fs.readFileSync(path.join(root, n), 'utf8')).sort()).toEqual([damaged, '['].sort())
    expect(fs.readdirSync(root)).toHaveLength(3)
  })

  it('a fold with a bad target is refused before the groups file is read for a change (PR-Daemon #1647 L1)', () => {
    fs.mkdirSync(path.join(dir, 'chat-history'))
    const file = path.join(dir, 'chat-history', '_groups.json')
    fs.writeFileSync(file, '{')
    expect(() => createChatHistoryStore(dir).setCollapsed('../x', true)).toThrow('Invalid chat group id')
    // Left as it was: not set aside for a change that never happened.
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual(['_groups.json'])
    expect(fs.readFileSync(file, 'utf8')).toBe('{')
  })

  it('refuses a group change when the groups file is there but cannot be read', () => {
    const store = createChatHistoryStore(dir)
    store.createGroup('甲')
    const file = path.join(dir, 'chat-history', '_groups.json')
    const before = fs.readFileSync(file, 'utf8')
    const real = fs.readFileSync
    vi.spyOn(fs, 'readFileSync').mockImplementation(((f: fs.PathOrFileDescriptor, o?: unknown) => {
      if (f === file) throw Object.assign(new Error('EACCES'), { code: 'EACCES' })
      return real(f, o as never)
    }) as typeof fs.readFileSync)
    expect(store.groups().groups).toEqual([])
    for (const change of [() => store.createGroup('乙'), () => store.setCollapsed('assistant', true)]) {
      expect(change).toThrow('Chat groups unreadable')
    }
    vi.restoreAllMocks()
    expect(fs.readFileSync(file, 'utf8')).toBe(before)
  })

  it('deleting a group and clearing remove temporary files of interrupted group writes', () => {
    const store = createChatHistoryStore(dir)
    const { groups: [a] } = store.createGroup('甲')
    const root = path.join(dir, 'chat-history')
    const stray = () => fs.writeFileSync(path.join(root, '_groups.json.0123456789ab.tmp'), '{"groups":[{"name":"甲"}]}')
    stray()
    fs.writeFileSync(path.join(root, '_groups.json.keep'), 'x')
    store.deleteGroup(a.id)
    expect(fs.readdirSync(root).sort()).toEqual(['_groups.json', '_groups.json.keep'])
    // A deletion asked again after one that stopped before its sweep.
    stray()
    store.deleteGroup(a.id)
    expect(fs.readdirSync(root).sort()).toEqual(['_groups.json', '_groups.json.keep'])
    stray()
    store.clear()
    expect(fs.readdirSync(root).sort()).toEqual(['_groups.json', '_groups.json.keep'])
  })
})

describe('runs and waiting items (M4 A2)', () => {
  const at = '2026-11-08T01:00:00.000Z'
  const onDisk = (id: string) => JSON.parse(fs.readFileSync(path.join(dir, 'chat-history', `${id}.json`), 'utf8'))
  const reply = (runId: string | null, when: string) =>
    ({ role: 'assistant' as const, content: 'a', at: when, run_id: runId, latency: null })
  const withReplies = (...runIds: (string | null)[]): ChatHistoryRecord => ({
    ...record('chat_a', at),
    messages: [{ role: 'user', content: '你好', at, delivered: true }, ...runIds.map((r, i) => reply(r, `2026-11-08T01:00:0${i + 1}.000Z`))],
  })
  const ask = (runId?: string) => ({ id: 'ask_1', kind: 'confirm', label: '加进对话？', at, ...(runId ? { run_id: runId } : {}) })
  afterEach(() => { onChatHistoryChange(null) })

  it('a save records each reply\'s run as an answer, once, at the reply\'s time; answers are no tasks', () => {
    const store = createChatHistoryStore(dir)
    store.save(withReplies('run_1', null))
    const summary = store.save(withReplies('run_1', null, 'run_2'))
    expect(onDisk('chat_a').runs).toEqual([
      { run_id: 'run_1', kind: 'answer', started_at: '2026-11-08T01:00:01.000Z' },
      { run_id: 'run_2', kind: 'answer', started_at: '2026-11-08T01:00:03.000Z' },
    ])
    expect(summary.tasks).toEqual([])
  })

  it('a save never sets runs or waiting items: what the page sends is ignored, what is on file kept', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    store.promoteRun('chat_a', 'run_9')
    store.setPending('chat_a', ask('run_9'))
    store.save({
      ...record('chat_a', '2026-11-08T02:00:00.000Z'),
      runs: [{ run_id: 'run_x', kind: 'task', started_at: at }],
      pending: [{ id: 'fake', kind: 'approval', label: 'x', at }],
    })
    expect(onDisk('chat_a').runs).toEqual([expect.objectContaining({ run_id: 'run_9', kind: 'task' })])
    expect(onDisk('chat_a').pending).toEqual([ask('run_9')])
  })

  it('promoteRun makes an answer a task, records an unknown run as a task, and leaves a schedule\'s run alone', () => {
    const store = createChatHistoryStore(dir)
    store.save(withReplies('run_1'))
    expect(store.promoteRun('chat_a', 'run_1')?.tasks).toEqual([{ run_id: 'run_1', kind: 'task', started_at: '2026-11-08T01:00:01.000Z' }])
    expect(store.promoteRun('chat_a', 'run_2')?.tasks.map(r => r.run_id)).toEqual(['run_1', 'run_2'])
    store.appendRun('chat_a', 'run_3', 'schedule')
    store.promoteRun('chat_a', 'run_3')
    expect(onDisk('chat_a').runs.map((r: { kind: string }) => r.kind)).toEqual(['task', 'task', 'schedule'])
    // A task is not made an answer again.
    store.appendRun('chat_a', 'run_1', 'answer')
    expect(onDisk('chat_a').runs[0].kind).toBe('task')
  })

  it('changes only a conversation on file, never its messages or updated_at', () => {
    const store = createChatHistoryStore(dir)
    expect(store.promoteRun('chat_none', 'run_1')).toBeNull()
    expect(store.setPending('chat_none', ask())).toBeNull()
    expect(fs.existsSync(path.join(dir, 'chat-history', 'chat_none.json'))).toBe(false)
    store.save(record('chat_a', at))
    const before = onDisk('chat_a')
    store.promoteRun('chat_a', 'run_1')
    store.setPending('chat_a', ask())
    expect(onDisk('chat_a')).toMatchObject({ messages: before.messages, updated_at: before.updated_at })
  })

  it('setPending adds or replaces by id; clearPending takes it off, and nothing when it is not there', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    store.setPending('chat_a', ask())
    expect(store.setPending('chat_a', { ...ask('run_1'), label: '改过' })?.pending).toEqual([{ ...ask('run_1'), label: '改过' }])
    expect(store.clearPending('chat_a', 'other')?.pending).toHaveLength(1)
    expect(store.clearPending('chat_a', 'ask_1')?.pending).toEqual([])
  })

  it.each([
    ['a bad id', { ...{ id: '../x', kind: 'confirm', label: 'x', at } }],
    ['an unknown kind', { id: 'a', kind: 'maybe', label: 'x', at }],
    ['an empty label', { id: 'a', kind: 'confirm', label: '  ', at }],
    ['a bad time', { id: 'a', kind: 'confirm', label: 'x', at: 'now' }],
    ['a bad run', { id: 'a', kind: 'approval', label: 'x', at, run_id: 'a/b' }],
  ])('refuses a waiting item with %s', (_name, item) => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    expect(() => store.setPending('chat_a', item)).toThrow('Invalid chat history pending item')
  })

  it('refuses a bad run id or kind, and a run past the cap', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    expect(() => store.promoteRun('chat_a', '../x')).toThrow('Invalid chat history run')
    expect(() => store.appendRun('chat_a', 'run_1', 'job')).toThrow('Invalid chat history run kind')
    const full = { ...onDisk('chat_a'), runs: Array.from({ length: 1000 }, (_, i) => ({ run_id: `run_${i}`, kind: 'task', started_at: at })) }
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_a.json'), JSON.stringify(full))
    expect(() => store.promoteRun('chat_a', 'run_new')).toThrow('Too many chat history runs')
  })

  it('makes room for a task past the cap by dropping the oldest answer; refuses an answer (PR-Daemon #1696 L1)', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    const runs = Array.from({ length: 1000 }, (_, i) => ({ run_id: `run_${i}`, kind: i === 0 ? 'task' : 'answer', started_at: at }))
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_a.json'), JSON.stringify({ ...onDisk('chat_a'), runs }))
    expect(() => store.appendRun('chat_a', 'run_new_answer', 'answer')).toThrow('Too many chat history runs')
    store.promoteRun('chat_a', 'run_new')
    const after = onDisk('chat_a').runs.map((r: { run_id: string }) => r.run_id)
    expect(after).toHaveLength(1000)
    expect(after[0]).toBe('run_0')
    expect(after).not.toContain('run_1')
    expect(after[999]).toBe('run_new')
  })

  it('refuses a waiting item past the cap, and a bad id to clear', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    const full = { ...onDisk('chat_a'), pending: Array.from({ length: 100 }, (_, i) => ({ id: `p${i}`, kind: 'confirm', label: 'x', at })) }
    fs.writeFileSync(path.join(dir, 'chat-history', 'chat_a.json'), JSON.stringify(full))
    expect(() => store.setPending('chat_a', ask())).toThrow('Too many chat history pending items')
    // Replacing one already there is no new item.
    expect(store.setPending('chat_a', { id: 'p0', kind: 'confirm', label: 'y', at })?.pending).toHaveLength(100)
    expect(() => store.clearPending('chat_a', '../x')).toThrow('Invalid chat history pending item')
  })

  it.each([
    ['a duplicate run', { runs: [{ run_id: 'run_1', kind: 'task', started_at: at }, { run_id: 'run_1', kind: 'answer', started_at: at }] }],
    ['an unknown run kind', { runs: [{ run_id: 'run_1', kind: 'job', started_at: at }] }],
    ['runs past the cap', { runs: Array.from({ length: 1001 }, (_, i) => ({ run_id: `r${i}`, kind: 'task', started_at: at })) }],
    ['waiting items past the cap', { pending: Array.from({ length: 101 }, (_, i) => ({ id: `p${i}`, kind: 'confirm', label: 'x', at })) }],
    ['a duplicate waiting item', { pending: [{ id: 'a', kind: 'confirm', label: 'x', at }, { id: 'a', kind: 'confirm', label: 'y', at }] }],
  ])('refuses a file with %s', (_name, patch) => {
    expect(() => parseChatHistoryRecord({ ...record('chat_a', at), ...patch })).toThrow('Invalid chat history record')
  })

  it('tells the change listener each written change, with the summary as it now stands, and nothing else', () => {
    const store = createChatHistoryStore(dir)
    const told: unknown[] = []
    onChatHistoryChange(summary => { told.push(summary) })
    store.save(record('chat_a', at))
    store.promoteRun('chat_a', 'run_1')
    store.promoteRun('chat_a', 'run_1')
    store.clearPending('chat_a', 'none')
    store.promoteRun('chat_none', 'run_1')
    expect(told).toEqual([expect.objectContaining({ id: 'chat_a', tasks: [expect.objectContaining({ run_id: 'run_1' })] })])
  })

  it('refuses a save or a change, rather than lose its runs, when the file is there but cannot be read (Codex A2 C1)', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    store.promoteRun('chat_a', 'run_1')
    const file = path.join(dir, 'chat-history', 'chat_a.json')
    fs.chmodSync(file, 0o000)
    try {
      expect(() => store.save(record('chat_a', '2026-11-08T02:00:00.000Z'))).toThrow('Chat history unreadable')
      expect(() => store.setPending('chat_a', ask())).toThrow('Chat history unreadable')
      // Only showing it reads it as missing.
      expect(store.get('chat_a')).toBeNull()
    } finally { fs.chmodSync(file, 0o600) }
    expect(onDisk('chat_a').runs).toEqual([expect.objectContaining({ run_id: 'run_1', kind: 'task' })])
  })

  it('does not count the page\'s runs toward the size a save may write: it never writes them (Codex A2 C3)', () => {
    const store = createChatHistoryStore(dir)
    const big = { ...record('chat_a', at), messages: [{ role: 'user' as const, content: 'x'.repeat(8 * 1024 * 1024 - 40_000), at, delivered: true }] }
    const runs = Array.from({ length: 1000 }, (_, i) => ({ run_id: `r${i}`, kind: 'task' as const, started_at: at }))
    expect(() => store.save({ ...big, runs })).not.toThrow()
    expect(onDisk('chat_a').runs).toEqual([])
  })

  it('writes the file 0600 by atomic replacement, leaving no temporary file', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    store.promoteRun('chat_a', 'run_1')
    store.setPending('chat_a', ask())
    expect(fs.statSync(path.join(dir, 'chat-history', 'chat_a.json')).mode & 0o777).toBe(0o600)
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual(['chat_a.json'])
  })
})

// M4 A5: conversations main starts itself, named after a schedule.
describe('conversations main starts (M4 A5)', () => {
  it('starts an empty conversation with its title, and tells the window', () => {
    const store = createChatHistoryStore(dir)
    const told = vi.fn()
    onChatHistoryChange(told)
    try {
      const summary = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
      expect(summary).toMatchObject({ title: '日程：周报', title_source: 'schedule', group_id: null, archived_at: null, tasks: [], pending: [] })
      expect(summary.id).toMatch(/^chat_[a-z0-9_]+$/)
      expect(store.get(summary.id)).toMatchObject({ messages: [], runs: [] })
      expect(told).toHaveBeenCalledWith(summary)
      expect(store.create({ title: 'x', title_source: 'schedule', initiator: 'schedule' }).id).not.toBe(summary.id)
    } finally {
      onChatHistoryChange(null)
    }
  })

  it.each([
    [{ title: 3, title_source: 'schedule', initiator: 'schedule' }],
    [{ title: 'x', title_source: 'other', initiator: 'schedule' }],
    [{ title: 'x'.repeat(4001), title_source: 'schedule', initiator: 'schedule' }],
    // M6 C1: main's conversations are never the user's; the page's start with a save.
    [{ title: 'x', title_source: 'schedule' }],
    [{ title: 'x', title_source: 'schedule', initiator: 'robot' }],
    [{ title: 'x', title_source: 'schedule', initiator: 'user' }],
  ])('refuses %j', input => {
    const store = createChatHistoryStore(dir)
    expect(() => store.create(input as never)).toThrow('Invalid chat history conversation')
    expect(store.list()).toEqual([])
  })

  it('keeps the schedule\'s name over the first prompt and the model\'s title, not over the user\'s rename', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    // The user asks in it: the page saves with the first prompt's title.
    const page = { ...record(id, '2026-11-09T00:00:00.000Z', '这周的呢'), id }
    expect(store.save(page)).toMatchObject({ title: '日程：周报', title_source: 'schedule' })
    expect(store.setTitle(id, '模型标题', 'model')).toMatchObject({ title: '日程：周报', title_source: 'schedule' })
    expect(store.setTitle(id, '我的周报', 'user')).toMatchObject({ title: '我的周报', title_source: 'user' })
  })

  it('keeps the assistant\'s conversation\'s name (A6) the same way', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '助理发起', title_source: 'assistant', initiator: 'assistant' })
    expect(store.save({ ...record(id, '2026-11-09T00:00:00.000Z', '问一句'), id })).toMatchObject({ title: '助理发起', title_source: 'assistant' })
    expect(store.setTitle(id, '模型标题', 'model')).toMatchObject({ title: '助理发起', title_source: 'assistant' })
    expect(store.setTitle(id, '我的', 'user')).toMatchObject({ title: '我的', title_source: 'user' })
  })
})

// M6 C1: who started a conversation, and what of it the user has not seen
// yet (docs/ui/ASSISTANT-C.md).
describe('who started a conversation and what of it is unseen (M6 C1)', () => {
  const at = '2026-11-08T01:00:00.000Z'
  const later = '2026-11-08T02:00:00.000Z'
  const onDisk = (id: string) => JSON.parse(fs.readFileSync(path.join(dir, 'chat-history', `${id}.json`), 'utf8'))
  const run = (run_id: string, kind: 'answer' | 'task' | 'schedule' = 'schedule') => ({ run_id, kind, started_at: at })
  /** The page's save of a conversation, with one reply that ran as `runId`. */
  const withReply = (id: string, runId: string): ChatHistoryRecord => {
    const r = record(id, later, '问一句')
    return { ...r, messages: [r.messages[0], { role: 'assistant', content: '好', at, run_id: runId, latency: null }] }
  }

  it.each(['schedule', 'assistant'] as const)('a conversation main starts says who started it (%s), with nothing unseen yet', initiator => {
    const store = createChatHistoryStore(dir)
    const summary = store.create({ title: '日程：周报', title_source: initiator, initiator })
    expect(summary).toMatchObject({ initiator, unseen: [] })
    expect(onDisk(summary.id)).toMatchObject({ version: 3, initiator, unseen: [] })
  })

  it('a page save of a conversation not on file yet makes it the user\'s, whatever the page sent', () => {
    const store = createChatHistoryStore(dir)
    expect(store.save({ ...record('chat_a', at), initiator: 'assistant' })).toMatchObject({ initiator: 'user', unseen: [] })
    expect(onDisk('chat_a')).toMatchObject({ initiator: 'user', unseen: [] })
  })

  it('a save keeps who started it and what is unseen from the file (the page sends the user and nothing)', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    store.appendRun(id, 'run_1', 'schedule')
    expect(store.save({ ...record(id, later, '这周的呢'), id })).toMatchObject({ initiator: 'schedule', unseen: ['run_1'] })
    expect(onDisk(id)).toMatchObject({ initiator: 'schedule', unseen: ['run_1'] })
    // Nor does a rename make it the user's.
    expect(store.setTitle(id, '我的周报', 'user')).toMatchObject({ title_source: 'user', initiator: 'schedule', unseen: ['run_1'] })
  })

  it('a run new to a conversation main started is unseen, in the same write, and the window hears of it', () => {
    const store = createChatHistoryStore(dir)
    const told = vi.fn()
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    onChatHistoryChange(told)
    try {
      const first = store.appendRun(id, 'run_1', 'schedule')
      expect(first).toMatchObject({ unseen: ['run_1'] })
      expect(told).toHaveBeenLastCalledWith(first)
      expect(store.appendRun(id, 'run_2', 'schedule')).toMatchObject({ unseen: ['run_1', 'run_2'] })
      expect(onDisk(id).unseen).toEqual(['run_1', 'run_2'])
    } finally {
      onChatHistoryChange(null)
    }
    const assistant = store.create({ title: '助理发起', title_source: 'assistant', initiator: 'assistant' }).id
    expect(store.appendRun(assistant, 'run_cli', 'task')).toMatchObject({ unseen: ['run_cli'] })
  })

  it('nothing of a conversation the user started is unseen: not a task, not an answer handed over', () => {
    const store = createChatHistoryStore(dir)
    store.save(withReply('chat_a', 'run_a'))
    expect(store.promoteRun('chat_a', 'run_a')).toMatchObject({ tasks: [{ run_id: 'run_a', kind: 'task' }], unseen: [] })
    expect(store.appendRun('chat_a', 'run_b', 'task')).toMatchObject({ unseen: [] })
    expect(store.promoteRun('chat_a', 'run_c')).toMatchObject({ unseen: [] })
    expect(onDisk('chat_a').unseen).toEqual([])
  })

  it('an answer in a conversation main started is not unseen, nor once it becomes a task: the user asked it there', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    store.save(withReply(id, 'run_x'))
    expect(store.appendRun(id, 'run_x', 'task')).toMatchObject({ tasks: [{ run_id: 'run_x', kind: 'task' }], unseen: [] })
    expect(store.appendRun(id, 'run_y', 'answer')).toMatchObject({ unseen: [] })
  })

  it('a run the page hands over in a conversation main started is never unseen, also one not recorded yet (Codex C1 R1)', () => {
    // The user asked it there: it waits on an approval, or goes on after the
    // page stopped waiting, before its reply was saved (Chat.tsx).
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    expect(store.promoteRun(id, 'run_q')).toMatchObject({ tasks: [{ run_id: 'run_q', kind: 'task' }], unseen: [] })
    store.appendRun(id, 'run_s', 'schedule')
    expect(store.promoteRun(id, 'run_r')).toMatchObject({ unseen: ['run_s'] })
    expect(onDisk(id).unseen).toEqual(['run_s'])
  })

  it('a run recorded again (a catch-up) is not unseen twice, nor again once seen', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    store.appendRun(id, 'run_1', 'schedule')
    const told = vi.fn()
    onChatHistoryChange(told)
    try {
      expect(store.appendRun(id, 'run_1', 'schedule')).toMatchObject({ unseen: ['run_1'] })
      expect(told).not.toHaveBeenCalled()
      store.markSeen(id)
      told.mockClear()
      expect(store.appendRun(id, 'run_1', 'schedule')).toMatchObject({ tasks: [{ run_id: 'run_1' }], unseen: [] })
      expect(told).not.toHaveBeenCalled()
    } finally {
      onChatHistoryChange(null)
    }
    expect(onDisk(id).unseen).toEqual([])
  })

  it('markSeen empties what is unseen and keeps the rest: runs, messages, updated_at; 0o600, no temporary file, the window hears', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    store.save({ ...record(id, later, '这周的呢'), id })
    store.appendRun(id, 'run_1', 'schedule')
    store.appendRun(id, 'run_2', 'schedule')
    const before = store.get(id)!
    const told = vi.fn()
    onChatHistoryChange(told)
    try {
      const summary = store.markSeen(id)
      expect(summary).toMatchObject({ id, unseen: [], tasks: [{ run_id: 'run_1' }, { run_id: 'run_2' }], updated_at: later })
      expect(told).toHaveBeenCalledWith(summary)
    } finally {
      onChatHistoryChange(null)
    }
    expect(store.get(id)).toEqual({ ...before, unseen: [] })
    expect(fs.statSync(path.join(dir, 'chat-history', `${id}.json`)).mode & 0o777).toBe(0o600)
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual([`${id}.json`])
  })

  it('markSeen with nothing unseen writes nothing and tells nothing', () => {
    const store = createChatHistoryStore(dir)
    store.save(record('chat_a', at))
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    const rename = vi.spyOn(fs, 'renameSync')
    const told = vi.fn()
    onChatHistoryChange(told)
    try {
      expect(store.markSeen('chat_a')).toMatchObject({ id: 'chat_a', unseen: [] })
      expect(store.markSeen(id)).toMatchObject({ id, unseen: [] })
    } finally {
      onChatHistoryChange(null)
    }
    expect(rename).not.toHaveBeenCalled()
    expect(told).not.toHaveBeenCalled()
  })

  it('markSeen: null for a conversation not on file (never creates one); refuses an id that is not one', () => {
    const store = createChatHistoryStore(dir)
    expect(store.markSeen('chat_none')).toBeNull()
    expect(store.list()).toEqual([])
    expect(() => store.markSeen('../x')).toThrow('Invalid chat history id')
  })

  it('a full conversation main started keeps what is unseen within its runs when the oldest answer makes room', () => {
    const store = createChatHistoryStore(dir)
    const { id } = store.create({ title: '日程：周报', title_source: 'schedule', initiator: 'schedule' })
    // One valid full file. Appending 999 runs rewrites the record each time and times out.
    const scheduleRuns = Array.from({ length: 999 }, (_, i) => run(`run_${i}`))
    const seeded = {
      ...store.get(id)!,
      messages: withReply(id, 'run_ans').messages,
      runs: [run('run_ans', 'answer'), ...scheduleRuns],
      unseen: scheduleRuns.map(r => r.run_id),
    }
    fs.writeFileSync(path.join(dir, 'chat-history', `${id}.json`), JSON.stringify(seeded))
    expect(store.get(id)!.runs).toHaveLength(1000)
    const summary = store.appendRun(id, 'run_new', 'schedule')!
    expect(summary.unseen).toHaveLength(1000)
    expect(summary.unseen.at(-1)).toBe('run_new')
    const after = store.get(id)!
    expect(after.runs.some(r => r.run_id === 'run_ans')).toBe(false)
    expect(after.unseen.every(u => after.runs.some(r => r.run_id === u))).toBe(true)
    // Full of the schedule's runs: refused, and nothing unseen changes.
    expect(() => store.appendRun(id, 'run_more', 'schedule')).toThrow('Too many chat history runs')
    expect(store.get(id)!.unseen).toEqual(after.unseen)
  })

  it.each([
    ['an unknown initiator', { initiator: 'robot' }],
    ['a null initiator', { initiator: null }],
    ['unseen that is not an array', { unseen: 'run_1' }],
    ['an unseen run the conversation does not have', { initiator: 'schedule', unseen: ['run_9'] }],
    ['an unseen run twice', { initiator: 'schedule', unseen: ['run_1', 'run_1'] }],
    ['an unseen id that is not one', { initiator: 'schedule', unseen: ['../x'] }],
    ['a hole in unseen', { initiator: 'schedule', unseen: new Array(1) }],
    ['something unseen in a conversation the user started', { initiator: 'user', unseen: ['run_1'] }],
  ])('refuses a record with %s', (_name, patch) => {
    expect(() => parseChatHistoryRecord({ ...record('chat_a', at), runs: [run('run_1')], ...patch })).toThrow('Invalid chat history record')
  })

  it('reads a conversation main started with its unseen runs, oldest first', () => {
    const parsed = parseChatHistoryRecord({ ...record('chat_a', at), runs: [run('run_1'), run('run_2')], initiator: 'schedule', unseen: ['run_2', 'run_1'] })
    expect(parsed).toMatchObject({ initiator: 'schedule', unseen: ['run_2', 'run_1'] })
  })

  it('does not read a version 2 file, nor migrate it (there is nothing of it to keep)', () => {
    const v2 = { ...record('chat_a', at), version: 2 } as Partial<ChatHistoryRecord>
    delete v2.initiator
    delete v2.unseen
    fs.mkdirSync(path.join(dir, 'chat-history'))
    const file = path.join(dir, 'chat-history', 'chat_a.json')
    fs.writeFileSync(file, JSON.stringify(v2))
    const store = createChatHistoryStore(dir)
    expect(store.get('chat_a')).toBeNull()
    expect(store.list()).toEqual([])
    expect(store.markSeen('chat_a')).toBeNull()
    expect(JSON.parse(fs.readFileSync(file, 'utf8')).version).toBe(2)
  })

  it('unseenCount: the unseen runs of the conversations the user did not start', () => {
    expect(unseenCount([])).toBe(0)
    expect(unseenCount([
      { initiator: 'schedule', unseen: ['a', 'b'] },
      { initiator: 'assistant', unseen: ['c'] },
      { initiator: 'user', unseen: ['d'] },
      { initiator: 'schedule', unseen: [] },
    ])).toBe(3)
  })
})

it('U-1 uploads only v3, retries failed records and keeps the original files unchanged', async () => {
  const root = path.join(dir, 'chat-history')
  fs.mkdirSync(root)
  fs.writeFileSync(path.join(root, '_groups.json'), '{}')
  const originals = new Map<string, string>()
  for (const [id, version] of [['chat_a', 3], ['chat_b', 3], ['chat_c', 1], ['chat_d', 2]] as const) {
    const body = JSON.stringify({ ...record(id, '2026-11-08T01:00:00.000Z'), version }, null, 2)
    const file = path.join(root, id + '.json')
    fs.writeFileSync(file, body)
    originals.set(file, body)
  }
  const send = vi.fn(async ({ id }: ChatHistoryRecord) => id === 'chat_a'
    ? { ok: true, data: { id, status: 'imported' } }
    : { ok: false, data: null })
  expect(await uploadChatHistory(dir, send)).toEqual({ imported: 1, existing: 0, failed: 1 })
  expect(send.mock.calls.map(([r]) => r.id).sort()).toEqual(['chat_a', 'chat_b'])
  send.mockClear().mockImplementation(async ({ id }) => ({ ok: true, data: { id, status: 'already_exists' } }))
  expect(await uploadChatHistory(dir, send)).toEqual({ imported: 0, existing: 1, failed: 0 })
  expect(send.mock.calls.map(([r]) => r.id)).toEqual(['chat_b'])
  send.mockClear()
  await uploadChatHistory(dir, send)
  expect(send).not.toHaveBeenCalled()
  for (const [file, body] of originals) expect(fs.readFileSync(file, 'utf8')).toBe(body)
})

it('leaves the record pending until the daemon confirms the same conversation', async () => {
  const id = 'chat_pending'
  createChatHistoryStore(dir).save(record(id, '2026-11-08T01:00:00.000Z'))
  for (const response of [
    { ok: false, data: { id, status: 'imported' } },
    { ok: true, data: { id: 'chat_other', status: 'imported' } },
    { ok: true, data: { id, status: 'failed' } },
  ]) {
    expect((await uploadChatHistory(dir, async () => response)).failed).toBe(1)
    expect(fs.readdirSync(path.join(dir, 'chat-history'))).toEqual([id + '.json'])
  }
})

describe('R-31b', () => {
  const root = () => path.join(dir, 'chat-history')
  const seed = (id: string, time = '2026-11-08T01:00:00.000Z') => {
    const old = record(id, time)
    old.messages = old.messages.slice(0, 2)
    createChatHistoryStore(dir).save(old)
    return old
  }

  function daemon() {
    const records = new Map<string, ChatHistoryRecord>()
    const uploads: string[] = []
    const fail = new Set<string>()
    const dropWrites = new Set<string>()
    const request = vi.fn(async ({ path, method, body }: { path: string; method: string; body?: unknown }): Promise<{ ok: boolean; data: unknown; status?: number }> => {
      if (path === '/api/v1/sessions/import') {
        const r = body as ChatHistoryRecord
        uploads.push(r.id)
        if (fail.has(r.id)) return { ok: false, data: null }
        const exists = records.has(r.id)
        if (!exists) records.set(r.id, structuredClone(r))
        return { ok: true, data: { id: r.id, status: exists ? 'already_exists' : 'imported' } }
      }
      const session = ({ id, title, created_at, updated_at, archived_at }: ChatHistoryRecord) =>
        ({ id, title, created_at, updated_at, archived_at, channel: id === 'chat_cli' ? 'cli' : 'desktop', workspace_id: null })
      if (path === '/api/v1/sessions') return { ok: true, data: { sessions: [...records.values()].map(session) } }
      const row = records.get(path.split('/')[4])
      if (!row) return { ok: false, data: null, status: 404 }
      if (method === 'DELETE') {
        if (fail.has(row.id)) return { ok: false, data: null, status: 409 }
        records.delete(row.id)
        return { ok: true, data: null, status: 204 }
      }
      if (method === 'POST' && path.endsWith('/messages')) {
        if (fail.has(row.id)) return { ok: false, data: null }
        const m = body as ChatHistoryRecord['messages'][number] & { position?: number }
        if (!dropWrites.has(row.id)) row.messages.splice(m.position ?? row.messages.length, 0, m)
        return { ok: true, data: null, status: 204 }
      }
      if (path.endsWith('/messages')) return { ok: true, data: { messages: row.messages.map(m =>
        ({ role: m.role, created_at: m.at, content: m.content, run_id: m.role === 'assistant' ? m.run_id ?? null : null })) } }
      if (method === 'PATCH') {
        const patch = body as { title?: string; archived?: boolean; archived_at?: string }
        if (patch.title) row.title = patch.title
        if (patch.archived !== undefined) row.archived_at = patch.archived ? patch.archived_at ?? row.updated_at : null
      }
      return { ok: true, data: session(row) }
    })
    return { records, uploads, fail, dropWrites, request, launch: () => createDesktopHistory(dir, request) }
  }

  it.each([true, false])('checks kernel words and restores the web reply with sources (offer %s)', async offer => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    const chat = record('chat_web', '2026-12-27T00:00:00Z', '天气')
    const user = (content: string) => ({ role: 'user' as const, content, at: chat.updated_at, delivered: true })
    const reply = (content: string) => ({ role: 'assistant' as const, content, at: chat.updated_at, run_id: null, latency: null })
    if (offer) await history.append({ ...chat, messages: [user('今天的天气如何？'), reply(PUBLIC_WEB_OFFER.zh)] })
    const question = offer ? '上网查一下' : '请上网查一下 Electron 最新稳定版'
    const query = offer ? '今天的天气如何' : 'Electron 最新稳定版'
    await history.append({ ...chat, messages: [user(question)] })
    const execFile = vi.fn(async () => ({ stdout: '{"ok":true,"items":[{"title":"公告","url":"https://example.org/news","text":"晴"}]}', stderr: '' }))
    const search = (query: string) => searchPublicWeb({ query, sessionId: chat.id, runIds: [] },
      { executable: 'mock', history: history.get, reader: { read: async () => 'missing' }, execFile })
    expect(await search('未经输入的词')).toEqual({ ok: false, reason: 'refused' })
    expect(execFile).not.toHaveBeenCalled()
    expect(await search(query)).toMatchObject({ ok: true })
    const source = { title: '公告', url: 'https://example.org/news', published_at: null }
    await history.append({ ...chat, messages: [{ ...reply('公开答复'), web_sources: [source] }] })
    const next = backend.launch()
    await next.start()
    expect((await next.get(chat.id))?.messages.slice(-2)).toMatchObject([user(question), { ...reply('公开答复'), web_sources: [source] }])
  })

  it.each([null, 'run_task', 'run_schedule'])('uses v3 reply ownership after restart (%s)', async run_id => {
    const old = seed('chat_a')
    const backend = daemon()
    const reply = { ...old.messages[1], run_id }
    createChatHistoryStore(dir).save({ ...old, messages: [old.messages[0], reply] })
    backend.records.set(old.id, { ...old, messages: [old.messages[0], { ...reply, run_id: run_id ?? 'run_old' }] })
    await backend.launch().start()
    const again = backend.launch()
    await again.start()
    const read = vi.fn(async (_: string, ids: readonly string[]) => ids.length ? 'unknown' as const : 'ordinary' as const)
    const execFile = vi.fn(async () => ({ stdout: '{"ok":true,"items":[{"title":"公告","url":"https://example.org/news","text":"你好"}]}', stderr: '' }))
    const result = await searchPublicWeb({ query: '你好', sessionId: old.id, runIds: [] },
      { executable: 'mock', history: again.get, reader: { read }, execFile })
    expect(read).toHaveBeenCalledWith(old.id, run_id ? [run_id] : [])
    expect(result.ok).toBe(run_id === null)
    expect(execFile).toHaveBeenCalledTimes(run_id ? 0 : 1)
    backend.records.get(old.id)!.messages.push({ ...reply, run_id: 'run_new' })
    expect((await again.get(old.id))?.messages.at(-1)).toMatchObject({ run_id: 'run_new' })
  })

  it('keeps failed model notices on the desktop across import, gap filling and restart', async () => {
    const backend = daemon()
    for (const delivered of [true, false]) {
      const old = seed(delivered ? 'chat_sent' : 'chat_failed')
      const question = { ...old.messages[0], delivered }
      const notice = { ...old.messages[1], content: 'The local model is not available right now. Please try again in a moment.', latency: null }
      createChatHistoryStore(dir).save({ ...old, messages: [question, notice, ...old.messages] })
      if (!delivered) backend.records.set(old.id, { ...old, messages: [question, ...old.messages] })
    }
    await backend.launch().start()
    const again = backend.launch()
    await again.start()
    for (const [id, row] of backend.records) {
      expect(row.messages.map(m => m.content)).toEqual(['你好', '你好', 'hi'])
      const messages = (await again.get(id))!.messages
      expect(messages[1].content).toContain('The local model')
      expect(messages[3]).toMatchObject({ content: 'hi', latency: { totalMs: 12 } })
    }
  })

  it('repairs a chat-created session with a blank title, a middle gap and archive state', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    const later = old.messages.map(m => ({ ...m, content: m.content + '2' }))
    backend.records.set(old.id, { ...old, title: '', messages: [...old.messages, ...later] })
    const legacy = createChatHistoryStore(dir)
    const transcript = [...old.messages, ...old.messages.map(m => ({ ...m, content: '联网' })), ...later]
    legacy.save({ ...old, messages: transcript })
    legacy.setTitle(old.id, '手动改名', 'user')
    const archived_at = legacy.organize(old.id, { archived: true })!.archived_at
    seed('chat_new', '2026-11-09T00:00:00Z')
    const order = legacy.list().map(r => r.id)
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect(backend.records.get(old.id)).toMatchObject({ title: '手动改名', archived_at })
    expect((await history.list()).map(r => r.id)).toEqual(order)
    const again = backend.launch()
    await again.start()
    expect(await again.setTitle(old.id, '覆盖', 'prompt')).toMatchObject({ title: '手动改名', title_source: 'user' })
    expect((await again.get(old.id))?.messages.map(m => m.content)).toEqual(transcript.map(m => m.content))
  })

  it('keeps the source check for an old knowledge run copied into a gap', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    backend.records.set(old.id, { ...old, title: '' })
    const query = 'Electron 最新稳定版'
    const prompt = { ...old.messages[0], content: '请上网查一下 ' + query }
    const reply = { ...old.messages[1], run_id: 'run_restricted' }
    createChatHistoryStore(dir).save({ ...old, messages: [...old.messages, prompt, reply] })
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    const execFile = vi.fn()
    const result = await searchPublicWeb({ query, sessionId: old.id, runIds: [] }, {
      executable: 'mock', history: history.get,
      reader: { read: async (_, ids) => ids.includes('run_restricted') ? 'restricted' : 'ordinary' }, execFile,
    })
    expect(result).toEqual({ ok: false, reason: 'refused' })
    expect(execFile).not.toHaveBeenCalled()
  })

  it('refuses to search assistant-only words even with an ordinary session floor', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    const chat = record('chat_web', '2026-12-27T00:00:00Z')
    await history.append({ ...chat, messages: chat.messages.slice(0, 2) })
    const execFile = vi.fn()
    const result = await searchPublicWeb({ query: 'hi', sessionId: chat.id, runIds: [] }, {
      executable: 'mock', history: history.get, reader: { read: async () => 'ordinary' }, execFile,
    })
    expect(result).toEqual({ ok: false, reason: 'no-query' })
    expect(execFile).not.toHaveBeenCalled()
  })

  it('rejects appends before the kernel switch', async () => {
    const backend = daemon()
    await expect(backend.launch().append(record('chat_a', '2026-12-27T00:00:00Z'))).rejects.toThrow('Kernel unavailable')
    expect(backend.request).not.toHaveBeenCalled()
  })

  it('rejects a mismatched import id', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    const chat = { ...record('chat_a', '2026-12-27T00:00:00Z'), messages: [] }
    backend.request.mockResolvedValueOnce({ ok: true, data: { id: 'chat_b', status: 'imported' } })
    await expect(history.append(chat)).rejects.toThrow('Could not open chat session')
  })

  it('rejects an existing session outside the chat list', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    const chat = { ...record('chat_a', '2026-12-27T00:00:00Z'), messages: [] }
    backend.request.mockResolvedValueOnce({ ok: true, data: { id: chat.id, status: 'already_exists' } })
    await expect(history.append(chat)).rejects.toThrow('Unknown chat session')
  })

  it('keeps the kernel transcript when the first display write fails', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    vi.spyOn(fs, 'renameSync').mockImplementationOnce(() => { throw new Error('display failed') })
    const chat = record('chat_a', '2026-12-27T00:00:00Z')
    await history.append(chat)
    expect(backend.records.get(chat.id)?.messages.map(m => m.content)).toEqual(chat.messages.map(m => m.content))
  })

  it('keeps a newly created background session when its display write fails', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    vi.spyOn(fs, 'renameSync').mockImplementationOnce(() => { throw new Error('display failed') })
    const { id } = await history.routing.create({ title: '日报', title_source: 'schedule', initiator: 'schedule' })
    expect(backend.records.get(id)?.title).toBe('日报')
  })

  it('R-32 lists kernel-only desktop and CLI chats alongside migrated chats across restarts', async () => {
    const backend = daemon()
    const old = seed('chat_keep')
    for (const id of ['chat_remote', 'chat_cli', 'chat_marked']) backend.records.set(id, { ...old, id })
    fs.writeFileSync(path.join(root(), 'chat_marked.json.imported'), '')
    const history = backend.launch()
    await history.start()
    expect((await history.list()).map(r => r.id).sort()).toEqual(['chat_cli', 'chat_keep', 'chat_remote'])
    expect(fs.existsSync(path.join(root(), 'chat_marked.json.imported'))).toBe(false)
    expect(fs.existsSync(path.join(root(), 'chat_marked.json'))).toBe(false)
    expect((await history.get('chat_cli'))?.messages.map(m => m.content)).toEqual(['你好', 'hi'])
    await history.append({ ...old, id: 'chat_cli', messages: [old.messages[0]] })
    expect(backend.records.get('chat_cli')?.messages).toHaveLength(3)
    expect(backend.uploads).toEqual(['chat_keep'])
    await history.append({ ...old, id: 'chat_new', messages: [] })
    const next = backend.launch()
    await next.start()
    expect((await next.list()).map(r => r.id).sort()).toEqual(['chat_cli', 'chat_keep', 'chat_new', 'chat_remote'])
    await next.clear()
    expect(backend.records.size).toBe(0)
  })

  async function uploadedV3() {
    const backend = daemon()
    const ids = ['chat_keep', 'chat_deleted', 'chat_cleared']
    for (const id of ids) seed(id)
    await uploadChatHistory(dir, body => backend.request({ method: 'POST', path: '/api/v1/sessions/import', body }))
    for (const id of ids) expect(fs.statSync(path.join(root(), id + '.json.imported')).size).toBe(0)
    return { backend, ids }
  }

  it('B1 finishes deleting every uploaded session after 0.7.15 clear', async () => {
    const { backend, ids } = await uploadedV3()
    createChatHistoryStore(dir).clear()
    const history = backend.launch()
    await history.start()
    expect(await history.list()).toEqual([])
    for (const id of ids) expect(backend.request).toHaveBeenCalledWith({ method: 'DELETE', path: '/api/v1/sessions/' + id })
    expect(backend.records.size).toBe(0)
    expect(fs.readdirSync(root())).toEqual(['.v3-migrated'])
  })

  it('B1 migrates only the two uploaded chats still on disk after a 0.7.15 delete', async () => {
    const { backend } = await uploadedV3()
    // 0.7.15 removed the JSON file but left the upload marker.
    fs.unlinkSync(path.join(root(), 'chat_deleted.json'))
    const history = backend.launch()
    await history.start()
    expect((await history.list()).map(r => r.id).sort()).toEqual(['chat_cleared', 'chat_keep'])
    expect([...backend.records.keys()].sort()).toEqual(['chat_cleared', 'chat_keep'])
    expect(backend.uploads).toHaveLength(3)
    for (const id of ['chat_cleared', 'chat_keep']) {
      expect(JSON.parse(fs.readFileSync(path.join(root(), id + '.json'), 'utf8'))).toMatchObject({ version: 4, session: { id } })
    }
  })

  it('B1 leaves migration incomplete on failed deletes and retries on restart', async () => {
    const { backend } = await uploadedV3()
    createChatHistoryStore(dir).clear()
    backend.records.delete('chat_cleared')
    backend.fail.add('chat_deleted')
    const request = backend.request.getMockImplementation()!
    backend.request.mockImplementation(async req => {
      if (req.method === 'DELETE' && req.path.endsWith('/chat_keep')) throw new Error('offline')
      return request(req)
    })
    const history = backend.launch()
    await expect(history.start()).rejects.toThrow()
    expect(await history.kernel()).toBe(false)
    expect(await history.list()).toEqual([])
    expect(await history.get('chat_deleted')).toBeNull()
    expect(fs.readdirSync(root()).sort()).toEqual(['chat_deleted.json.imported', 'chat_keep.json.imported'])
    backend.fail.clear()
    backend.request.mockImplementation(request)
    const next = backend.launch()
    await next.start()
    expect(await next.list()).toEqual([])
    expect(backend.records.size).toBe(0)
    expect(fs.readdirSync(root())).toEqual(['.v3-migrated'])
  })

  it('B1 preserves nonempty migration backups and v4 snapshots alongside empty upload markers', async () => {
    const { backend } = await uploadedV3()
    const first = backend.launch()
    await first.start()
    const file = (id: string) => path.join(root(), id + '.json')
    fs.unlinkSync(file('chat_keep'))
    fs.unlinkSync(file('chat_deleted'))
    fs.renameSync(file('chat_deleted') + '.imported', file('chat_deleted') + '.123.imported')
    for (const id of ['chat_deleted', 'chat_cleared']) fs.writeFileSync(file(id) + '.imported', '')
    const next = backend.launch()
    await next.start()
    expect(await next.list()).toHaveLength(3)
    expect(backend.request.mock.calls.some(([r]) => r.method === 'DELETE')).toBe(false)
  })

  it('does not use orphan markers to delete CLI chats or replay deletions after migration', async () => {
    const backend = daemon()
    const old = seed('chat_old')
    backend.records.set('chat_cli', { ...old, id: 'chat_cli' })
    fs.writeFileSync(path.join(root(), 'chat_cli.json.imported'), '')
    await backend.launch().start()
    seed('chat_stale')
    backend.records.set('chat_later', { ...old, id: 'chat_later' })
    fs.writeFileSync(path.join(root(), 'chat_later.json.imported'), '')
    const next = backend.launch()
    await next.start()
    expect((await next.list()).map(r => r.id).sort()).toEqual(['chat_cli', 'chat_later', 'chat_old'])
    expect(backend.uploads).toEqual(['chat_old'])
    expect(backend.request.mock.calls.some(([r]) => r.method === 'DELETE')).toBe(false)
  })

  it('N5 lists migrated summaries without the daemon, never presenting an empty transcript', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    const first = backend.launch()
    await first.start()
    await first.setTitle(old.id, '改名后', 'user')
    await first.organize(old.id, { archived: true })
    const next = backend.launch()
    backend.request.mockClear()
    const expected = [{ id: old.id, title: '改名后', archived_at: old.updated_at, legacy_readonly: true }]
    expect(await next.list()).toMatchObject(expected)
    await expect(next.get(old.id)).rejects.toThrow()
    expect(backend.request).not.toHaveBeenCalled()
    backend.request.mockRejectedValueOnce(new Error('offline'))
    await expect(next.start()).rejects.toThrow()
    expect(await next.list()).toMatchObject(expected)
    await next.start()
    backend.request.mockRejectedValueOnce(new Error('offline'))
    expect(await next.list()).toMatchObject(expected)
    expect((await next.get(old.id))?.messages).toHaveLength(2)
    backend.records.get(old.id)!.title = '内核改名'
    expect(await next.list()).toMatchObject([{ title: '内核改名' }])
    expect((await next.list())[0].legacy_readonly).toBeFalsy()
    backend.records.delete(old.id)
    expect(await next.list()).toEqual([])
    expect(await next.get(old.id)).toBeNull()
  })

  it('keeps v3 read-only before readiness and after failed startup, then recovers', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    const history = backend.launch()
    const offline = async () => {
      expect(await history.list()).toMatchObject([{ id: old.id, legacy_readonly: true }])
      expect(() => history.local().save(old)).toThrow()
      await expect(history.setTitle(old.id, '离线', 'user')).rejects.toThrow()
      await expect(history.organize(old.id, { archived: true })).rejects.toThrow()
      await expect(history.routing.create({ title: '日报', title_source: 'schedule', initiator: 'schedule' })).rejects.toThrow()
      await expect(history.delete(old.id)).rejects.toThrow()
      await expect(history.clear()).rejects.toThrow()
      expect(createChatHistoryStore(dir).get(old.id)).toEqual(old)
    }
    await offline()
    const online = backend.request.getMockImplementation()!
    backend.request.mockRejectedValue(new Error('offline'))
    await expect(history.start()).rejects.toThrow()
    await offline()
    backend.request.mockImplementation(online)
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect(await history.setTitle(old.id, '恢复', 'user')).toMatchObject({ title: '恢复' })
  })

  it('never clears using a cached list after a failed refresh', async () => {
    const backend = daemon()
    const old = seed('chat_a')
    const history = backend.launch()
    await history.start()
    backend.request.mockClear().mockRejectedValueOnce(new Error('offline'))
    await expect(history.clear()).rejects.toThrow('offline')
    expect(backend.request).toHaveBeenCalledTimes(1)
    expect((await history.list()).map(row => row.id)).toEqual([old.id])
  })

  it('N1 keeps only the mismatched conversation on read-only v3', async () => {
    const good = seed('chat_good')
    const old = seed('chat_a')
    const backend = daemon()
    backend.records.set(old.id, { ...old, messages: [...old.messages, ...old.messages] })
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect((await history.list()).find(r => r.id === old.id)).toMatchObject({ legacy_readonly: true })
    expect(await history.get(old.id)).toMatchObject({ messages: old.messages })
    await expect(history.append(old)).rejects.toThrow()
    expect(await history.setTitle(old.id, '不能修改', 'user')).toBeNull()
    backend.records.get(good.id)!.messages[0].content = '内核更新'
    expect((await history.get(good.id))?.messages[0].content).toBe('内核更新')
    expect(await history.search('你好')).toMatchObject([{ id: old.id }])
    await history.clear()
    expect(await history.list()).toEqual([])
  })

  it('reads v3 before daemon readiness and retries rejected startup', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    const history = backend.launch()
    expect(await history.list()).toHaveLength(1)
    expect(await history.get(old.id)).toMatchObject({ messages: old.messages })
    expect(await history.search('你好')).toHaveLength(1)
    fs.writeFileSync(path.join(root(), 'chat_a.json.imported'), '')
    backend.records.set(old.id, old)
    backend.request.mockRejectedValueOnce(new Error('offline'))
    await expect(history.start()).rejects.toThrow()
    await history.start()
    expect(await history.kernel()).toBe(true)
  })

  it('restores both originals when the second display write fails', async () => {
    seed('chat_a')
    seed('chat_b', '2026-11-08T02:00:00.000Z')
    const history = daemon().launch()
    const rename = fs.renameSync
    let writes = 0
    vi.spyOn(fs, 'renameSync').mockImplementation((from, to) => {
      if (String(to).endsWith('.json') && ++writes === 2) throw new Error('write failed')
      rename(from, to)
    })
    await history.start().catch(() => {})
    expect(await history.kernel()).toBe(false)
    expect(await history.list()).toHaveLength(2)
  })

  it('hides old untitled standalone run sessions', async () => {
    const backend = daemon()
    const row = record('sess_01KQ00X1K609V3PDBC6D8W67CC', '2026-12-27T00:00:00Z', '')
    backend.records.set(row.id, { ...row, messages: [] })
    const original = backend.request.getMockImplementation()!
    backend.request.mockImplementation(async req => req.path.endsWith(row.id + '/messages')
      ? { ok: true, data: { messages: [{ role: 'user', content: '独立运行', run_id: 'run_old' }] } }
      : original(req))
    const history = backend.launch()
    await history.start()
    expect(await history.list()).toEqual([])
    const id = 'sess_01KQ00X1K609V3PDBC6D8W67CD'
    backend.records.set(id, { ...row, id, messages: row.messages.slice(0, 1) })
    expect((await history.list()).map(r => r.id)).toEqual([id])
  })

  it('clears each session but keeps local copies on conflict until successful deletion', async () => {
    seed('chat_a')
    seed('chat_b')
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    fs.writeFileSync(path.join(root(), 'chat_a.json.123.imported'), 'old')
    backend.fail.add('chat_a')
    await expect(history.clear()).rejects.toThrow('session_conflict')
    expect([...backend.records.keys()]).toEqual(['chat_a'])
    expect(fs.readdirSync(root()).sort()).toEqual(['.v3-migrated', 'chat_a.json', 'chat_a.json.123.imported', 'chat_a.json.imported'])
    backend.fail.clear()
    await history.delete('chat_a')
    expect(fs.readdirSync(root())).toEqual(['.v3-migrated'])
    expect(await history.list()).toEqual([])
  })

  it('U-1 and U-2 keep kernel titles, archive and messages after moving chat-history away', async () => {
    const old = seed('chat_a')
    const file = path.join(root(), 'chat_a.json')
    const before = fs.readFileSync(file, 'utf8')
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect((await history.list()).map(s => [s.id, s.title])).toEqual([[old.id, old.title]])
    expect((await history.get(old.id))?.messages.map(m => m.content)).toEqual(['你好', 'hi'])
    expect(fs.readFileSync(file + '.imported', 'utf8')).toBe(before)
    expect(() => history.local().save(old)).toThrow()
    await history.setTitle(old.id, '新标题', 'user')
    await history.organize(old.id, { archived: true })
    const display = JSON.parse(fs.readFileSync(file, 'utf8'))
    expect(display).toMatchObject({ version: 4, title_source: 'user' })
    for (const key of ['messages', 'runs']) expect(display).not.toHaveProperty(key)
    const again = backend.launch()
    await again.start()
    expect(await again.list()).toMatchObject([{ id: old.id, title: '新标题', archived_at: old.updated_at }])
    expect((await again.get(old.id))?.messages.map(m => m.content)).toEqual(['你好', 'hi'])
    expect(await again.search('你好')).toMatchObject([{ id: old.id, hits: 1 }])
    fs.renameSync(root(), root() + '-aside')
    backend.records.set('chat_cli', record('chat_cli', '2026-12-27T00:00:00Z', ''))
    const restored = backend.launch()
    await restored.start()
    expect(await restored.list()).toMatchObject([
      { id: 'chat_cli', title: '' },
      { id: old.id, title: '新标题', archived_at: old.updated_at },
    ])
    expect((await restored.get(old.id))?.messages.map(m => m.content)).toEqual(['你好', 'hi'])
    expect(backend.uploads).toEqual([old.id])
  })

  it.each(['delete', 'clear'] as const)('rejects legacy %s in kernel mode', async action => {
    seed('chat_a')
    const history = daemon().launch()
    await history.start()
    expect(() => history.local()[action]('chat_a')).toThrow()
  })

  it('isolates partial failure and retries just the missing marker', async () => {
    seed('chat_a')
    seed('chat_b', '2026-11-08T02:00:00.000Z')
    const backend = daemon()
    backend.fail.add('chat_b')
    const first = backend.launch()
    await first.start()
    expect(await first.kernel()).toBe(true)
    expect((await first.list()).map(r => r.id)).toEqual(['chat_a'])
    expect(await first.get('chat_b')).toBeNull()
    await expect(first.delete('chat_b')).rejects.toThrow()
    expect(createChatHistoryStore(dir).get('chat_b')?.messages).toHaveLength(2)
    backend.fail.clear()
    const second = backend.launch()
    await second.start()
    expect(await second.kernel()).toBe(true)
    expect(backend.uploads.sort()).toEqual(['chat_a', 'chat_b', 'chat_b'])
    expect((await second.list()).map(r => r.id)).toEqual(['chat_b', 'chat_a'])
    expect((await second.get('chat_b'))?.messages).toHaveLength(2)
    const third = backend.launch()
    await third.start()
    expect(backend.uploads).toHaveLength(3)
    expect(await third.list()).toHaveLength(2)
  })

  it('does not trust a marker for an absent conversation', async () => {
    seed('chat_a')
    fs.writeFileSync(path.join(root(), 'chat_a.json.imported'), '')
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect(backend.request.mock.calls.map(([r]) => r.path)).toEqual(['/api/v1/sessions'])
    expect(await history.list()).toEqual([])
  })

  it('keeps v3 when the imported session lacks a message', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    backend.records.set(old.id, { ...old, messages: [] })
    backend.dropWrites.add(old.id)
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect((await history.get(old.id))?.messages).toEqual(old.messages)
  })

  it('requires the marker even if the kernel has the conversation', async () => {
    const old = seed('chat_a')
    const backend = daemon()
    backend.records.set(old.id, old)
    backend.fail.add(old.id)
    const history = backend.launch()
    await history.start()
    expect(await history.kernel()).toBe(true)
    expect(await history.list()).toMatchObject([{ id: old.id, legacy_readonly: true }])
  })

  it('keeps only unbound chats and never includes tool output', async () => {
    const backend = daemon()
    const history = backend.launch()
    const row = { ...record('chat_a', '2026-12-27T00:00:00Z'), channel: 'desktop', workspace_id: null }
    const runSession = 'sess_01KQ00X1K609V3PDBC6D8W67CC'
    for (const id of [row.id, runSession, 'chat_bound', 'chat_other']) seed(id)
    await history.start()
    backend.request.mockResolvedValueOnce({ ok: true, data: { sessions: [
      row, { ...row, id: runSession }, { ...row, id: 'chat_cli', channel: 'cli' },
      { ...row, id: 'chat_bound', workspace_id: 'ws_1' }, { ...row, id: 'chat_other', channel: 'wechat' },
      { ...row, id: 'chat_acp', channel: 'acp' }, { ...row, id: '../path' },
    ] } })
    expect((await history.list()).map(r => r.id)).toEqual(['chat_a', runSession, 'chat_cli'])
    backend.request.mockResolvedValueOnce({ ok: true, data: { messages: [
      { role: 'user', content: '问题', created_at: row.created_at },
      { role: 'tool', content: 'hidden' }, { role: 'assistant', content: null },
      { role: 'assistant', content: '答复', created_at: row.updated_at, run_id: 'run_1' },
    ] } })
    expect((await history.get(runSession))?.messages.map(m => m.content)).toEqual(['问题', '答复'])
    backend.request.mockClear()
    expect(await history.search('x'.repeat(1001))).toEqual([])
    expect(backend.request).not.toHaveBeenCalled()
  })

  it('keeps task badges, unread and pending state on v4 across restarts', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    const { id } = await history.routing.create({ title: '日报', title_source: 'schedule', initiator: 'schedule' })
    history.routing.appendRun(id, 'run_schedule', 'schedule')
    history.local().setPending(id, { id: 'ask', label: '批准', kind: 'approval', at: '2026-12-27T00:00:00Z' })
    const next = backend.launch()
    await next.start()
    expect(next.routing.get(id)?.unseen).toEqual(['run_schedule'])
    expect(await next.list()).toMatchObject([{ id, initiator: 'schedule', tasks: [{ run_id: 'run_schedule' }],
      unseen: ['run_schedule'], pending: [{ id: 'ask' }] }])
    next.local().markSeen(id)
    next.local().clearPending(id, 'ask')
    expect(await next.list()).toMatchObject([{ id, unseen: [], pending: [] }])
    const group_id = next.local().createGroup('提醒').groups[0].id
    await next.organize(id, { group_id })
    next.routing.appendRun(id, 'run_next', 'schedule')
    expect(await next.list()).toMatchObject([{ id, group_id, unseen: ['run_next'] }])
    fs.renameSync(root(), root() + '-aside')
    const restored = backend.launch()
    await restored.start()
    expect(await restored.list()).toMatchObject([{ id, title: '日报', group_id: null, unseen: [] }])
  })

  it('keeps the first prompt as a prompt title until a rename', async () => {
    const backend = daemon()
    const history = backend.launch()
    const chat = record('chat_fresh', '2026-12-27T00:00:00Z', '')
    await history.start()
    await history.append({ ...chat, messages: [] })
    expect(await history.setTitle(chat.id, '问题', 'prompt')).toMatchObject({ title: '问题', title_source: 'prompt' })
    await history.setTitle(chat.id, '新名称', 'user')
    expect(await history.setTitle(chat.id, '旧问题', 'prompt')).toMatchObject({ title: '新名称', title_source: 'user' })
  })

  it('rejects a mismatched patch and never forwards a weaker title over a rename', async () => {
    seed('chat_a')
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    backend.request.mockResolvedValueOnce({ ok: true, data: { id: 'chat_b' } })
    await expect(history.setTitle('chat_a', '错误', 'user')).rejects.toThrow()
    await history.setTitle('chat_a', '用户标题', 'user')
    backend.request.mockClear()
    await history.setTitle('chat_a', '较弱', 'model')
    expect(backend.request).not.toHaveBeenCalled()
  })

  it('rejects unconfirmed background sessions', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    backend.request.mockResolvedValueOnce({ ok: true, data: { id: 'chat_other', status: 'imported' } })
    await expect(history.routing.create({ title: '日报', title_source: 'schedule', initiator: 'schedule' })).rejects.toThrow()
    expect(history.local().list()).toEqual([])
  })

  it('does not write during startup', async () => {
    const history = daemon().launch()
    const started = history.start()
    expect(() => history.local().save(record('chat_a', '2026-12-27T00:00:00Z'))).toThrow()
    await started
    expect(fs.existsSync(root())).toBe(false)
  })

  it('rejects invalid ids before any daemon call and propagates list failures', async () => {
    const backend = daemon()
    const history = backend.launch()
    await history.start()
    backend.request.mockClear()
    await expect(history.get('../other')).rejects.toThrow()
    expect(backend.request).not.toHaveBeenCalled()
    backend.request.mockResolvedValueOnce({ ok: true, data: {} })
    await expect(history.list()).rejects.toThrow('Invalid sessions')
    backend.request.mockResolvedValueOnce({ ok: false, data: { sessions: [] } })
    await expect(history.list()).rejects.toThrow()
    backend.request.mockRejectedValueOnce(new Error('offline'))
    await expect(history.list()).rejects.toThrow()
    expect(await history.list()).toEqual([])
  })
})
