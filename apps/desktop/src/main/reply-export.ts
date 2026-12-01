// D2 (David 2026-12-01): an assistant reply saved as a file of the Downloads
// folder, when the user presses the button under it. No model, no tool, no
// daemon: the reply's text goes in, a DOCX or a Markdown file comes out.

import fs from 'node:fs'
import { docxBytes, type DocxParagraph } from './docx-write'
import { safeTitle, writeUnique } from './translation-export'
import type { ReplyExportRequest, ReplyExportResult } from '../shared/ipc-types'

const FALLBACK_TITLE = '对话'

const INLINE = /`([^`]+)`|!?\[([^\]]*)\]\(([^)\s]+)\)|\*\*(.+?)\*\*|__(.+?)__|(?<![*\w])\*([^*\s][^*]*)\*(?![*\w])/g

/** Bold, code and links as the words a reader sees. One pass, code first:
 * what is inside backticks keeps its `*` and `_`. */
function plain(text: string): string {
  return text.replace(INLINE, (_m, code?: string, label?: string, url?: string, bold?: string, strong?: string, em?: string) => {
    if (code !== undefined) return code
    if (url !== undefined) return label && label !== url ? `${label}（${url}）` : url
    return plain(bold ?? strong ?? em ?? '')
  })
}

/** The reply's lines as paragraphs: headings keep their level, a list item its
 * mark, a table row its cells on one line, code its characters as they are. */
export function replyParagraphs(text: string): DocxParagraph[] {
  const out: DocxParagraph[] = []
  let code = false
  for (const line of text.replace(/\r\n?/g, '\n').split('\n')) {
    if (line.trimStart().startsWith('```')) { code = !code; continue }
    if (code) { out.push({ text: line, pageBreakBefore: false }); continue }
    const trimmed = line.trim()
    if (trimmed === '' || /^([-*_])(\s*\1){2,}$/.test(trimmed)) continue
    const heading = /^(#{1,6})\s+(.*?)(?:\s+#+)?$/.exec(trimmed)
    if (heading) {
      out.push({ text: plain(heading[2]), pageBreakBefore: false, level: Math.min(heading[1].length, 3) as 1 | 2 | 3 })
      continue
    }
    if (/^\|.*\|$/.test(trimmed)) {
      if (/^\|[\s:|-]+\|$/.test(trimmed)) continue
      out.push({ text: trimmed.slice(1, -1).split('|').map((c) => plain(c.trim())).join('　'), pageBreakBefore: false })
      continue
    }
    const bullet = /^(\s*)[-*•+]\s+(.*)$/.exec(line)
    const body = bullet ? `${bullet[1]}• ${plain(bullet[2])}` : plain(line.replace(/^\s*>\s?/, '').trimEnd())
    out.push({ text: body, pageBreakBefore: false })
  }
  return out
}

export function exportReply(downloadsDir: string, req: ReplyExportRequest): ReplyExportResult {
  try {
    // A leading dot would hide the file (「.NET 入门」).
    const stem = safeTitle(req.title.trim().replace(/^[.\s]+/, ''))
    const name = stem === 'translation' ? FALLBACK_TITLE : stem
    const bytes = req.format === 'docx' ? docxBytes(replyParagraphs(req.text)) : Buffer.from(req.text, 'utf8')
    fs.mkdirSync(downloadsDir, { recursive: true })
    return { ok: true, name: writeUnique(downloadsDir, name, req.format === 'docx' ? '.docx' : '.md', bytes) }
  } catch (error) {
    console.warn('[reply-export] failed', error instanceof Error ? error.message : String(error))
    return { ok: false }
  }
}
