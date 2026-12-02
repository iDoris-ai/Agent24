import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { replyExportRequestOf } from './ipc/reply-export'
import { exportReply, replyParagraphs } from './reply-export'

vi.mock('electron', () => ({ ipcMain: { handle: vi.fn() } }))

const roots: string[] = []
afterEach(() => {
  for (const root of roots.splice(0)) fs.rmSync(root, { recursive: true, force: true })
})
const tempDir = (): string => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'reply-export-'))
  roots.push(dir)
  return dir
}

const REPLY = [
  '好的，这是同意书：', '', '# 同意书', '## 一、双方', '本人 **林芳**，见 [官网](https://a.example/x)。',
  '- 护照原件', '  - 复印件', '1. 签字', '---', '| 材料 | 份数 |', '|---|:-:|', '| `护照` | 1 |', '> 备注', '```', '  a **b**', '```',
].join('\n')

describe('replyParagraphs (D2)', () => {
  it('keeps headings, list marks, table rows and code; drops Markdown marks and rules', () => {
    expect(replyParagraphs(REPLY)).toEqual([
      { text: '好的，这是同意书：', pageBreakBefore: false },
      { text: '同意书', pageBreakBefore: false, level: 1 },
      { text: '一、双方', pageBreakBefore: false, level: 2 },
      { text: '本人 林芳，见 官网（https://a.example/x）。', pageBreakBefore: false },
      { text: '• 护照原件', pageBreakBefore: false },
      { text: '  • 复印件', pageBreakBefore: false },
      { text: '1. 签字', pageBreakBefore: false },
      { text: '材料　份数', pageBreakBefore: false },
      { text: '护照　1', pageBreakBefore: false },
      { text: '备注', pageBreakBefore: false },
      { text: '  a **b**', pageBreakBefore: false },
    ])
    expect(replyParagraphs('#### 深层\r\n标题')[0].level).toBe(3)
    // Codex C1/C3: inline code keeps its characters; a heading's own # stays.
    expect(replyParagraphs('把 `*.ts` 和 `*.js`、`__name__` 删掉，**见 `a*b*c`**')[0].text).toBe('把 *.ts 和 *.js、__name__ 删掉，见 a*b*c')
    expect(replyParagraphs('## C#\n## 闭合 ##').map((p) => p.text)).toEqual(['C#', '闭合'])
    expect(replyParagraphs('2*3*4，*重点*')[0].text).toBe('2*3*4，重点')
    expect(replyParagraphs('2 * 3 = 6，file_name_x')[0].text).toBe('2 * 3 = 6，file_name_x')
    // PR-Daemon #2177 N2: bold around code does not eat the code's `**`.
    expect(replyParagraphs('**算 `2**3`**，再看 [`a*b`](https://a.example)')[0].text).toBe('算 2**3，再看 a*b（https://a.example）')
  })
  it('keeps a shorter fence inside a longer one as code (PR-Daemon #2177 N2)', () => {
    expect(replyParagraphs(['````md', '```js', 'literal', '```', '````', '之后'].join('\n')).map((p) => p.text))
      .toEqual(['```js', 'literal', '```', '之后'])
    expect(replyParagraphs(['~~~', '```', '~~~', '正文 **粗**'].join('\n')).map((p) => p.text)).toEqual(['```', '正文 粗'])
  })
})

describe('exportReply (D2)', () => {
  it('writes a DOCX with the reply in it, and a second one beside it, never over it', () => {
    const dir = path.join(tempDir(), 'Downloads')
    expect(exportReply(dir, { title: '申根/签证', text: REPLY, format: 'docx' })).toEqual({ ok: true, name: '申根签证.docx' })
    expect(exportReply(dir, { title: '申根/签证', text: REPLY, format: 'docx' })).toEqual({ ok: true, name: '申根签证 (2).docx' })
    const bytes = fs.readFileSync(path.join(dir, '申根签证.docx'))
    expect(bytes.subarray(0, 2).toString()).toBe('PK')
    expect(bytes.includes(Buffer.from('本人 林芳'))).toBe(true)
    expect(bytes.includes(Buffer.from('Heading1'))).toBe(true)
  })
  it('writes Markdown as it was said; without a title the name is 对话', () => {
    const dir = tempDir()
    expect(exportReply(dir, { title: ' ', text: REPLY, format: 'md' })).toEqual({ ok: true, name: '对话.md' })
    expect(fs.readFileSync(path.join(dir, '对话.md'), 'utf8')).toBe(REPLY)
    // Codex C5: never a hidden file.
    expect(exportReply(dir, { title: '.NET 入门', text: 'x', format: 'md' })).toEqual({ ok: true, name: 'NET 入门.md' })
    // PR-Daemon #2177 N1: nor once the characters before a dot are dropped.
    expect(exportReply(dir, { title: '*.ts 和 *.js 的区别', text: 'x', format: 'md' })).toEqual({ ok: true, name: 'ts 和 .js 的区别.md' })
    expect(exportReply(dir, { title: '/.env 是什么', text: 'x', format: 'md' })).toEqual({ ok: true, name: 'env 是什么.md' })
    expect(exportReply(dir, { title: '*...', text: 'x', format: 'md' })).toEqual({ ok: true, name: '对话 (2).md' })
  })
  it('says so when the folder cannot be written, with no path in the answer', () => {
    const file = path.join(tempDir(), 'not-a-folder')
    fs.writeFileSync(file, '')
    expect(exportReply(path.join(file, 'x'), { title: 'a', text: 'b', format: 'md' })).toEqual({ ok: false })
  })
})

describe('chat:save-reply takes one well-formed request', () => {
  it('keeps a good one and refuses the rest', () => {
    const good = { title: '', text: 'x', format: 'docx' }
    expect(replyExportRequestOf(good)).toEqual(good)
    for (const bad of [null, 'x', { ...good, text: '  ' }, { ...good, format: 'pdf' }, { ...good, title: 'a'.repeat(501) }, { ...good, text: 'a'.repeat(5 * 1024 * 1024 + 1) }, { ...good, dir: '/etc' }]) {
      expect(replyExportRequestOf(bad)).toBeNull()
    }
  })
})
