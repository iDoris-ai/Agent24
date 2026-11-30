// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import DocumentsPage from './Documents'
import { byDate, byName, dateKey, stemOf, titleMatches, type Doc } from './doc-list'
import { resetImportStore } from './importStore'
import { setLocale } from '../../i18n'

const PDF = 'application/pdf'
const DOCX = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'
let n = 0
const doc = (title: string, media = PDF, at = new Date().toISOString()): Doc => ({
  document_id: `doc_${title}_${n++}`, title, media_type: media as Doc['media_type'], head_revision: 1, created_at: at, updated_at: at,
})
const ok = (data: unknown) => Promise.resolve({ ok: true, status: 200, data })
type Req = { op: string; documentId?: string; query?: string; cursor?: string }

function mount(docs: Doc[], extra: (req: Req) => Promise<unknown> | undefined = () => undefined) {
  const request = vi.fn((req: Req) => extra(req)
    ?? (req.op === 'capabilities' ? ok({ storage: { state: 'ready' } })
      : req.op === 'list' ? ok({ documents: docs, next_cursor: null })
      : req.op === 'find' ? ok({ parse_status: 'complete', matches: [], next_cursor: null })
      : req.op === 'paragraphs' ? ok({ document_id: req.documentId, revision: 1, paragraphs: [] })
      : Promise.resolve({ ok: false, status: 400, error: { code: 'invalid_request', message: 'unexpected' } })))
  window.agent24 = { documents: { request, importFile: vi.fn(), onImportProgress: () => () => {}, onEvent: () => () => {} } } as never
  render(<DocumentsPage />)
  return request
}
const search = (value: string) => fireEvent.change(screen.getByRole('searchbox', { name: '搜索文档' }), { target: { value } })
const titles = () => [...document.querySelectorAll('.docs-table .tl-title-button')].map((b) => b.textContent)

beforeEach(() => { resetImportStore(); setLocale('zh'); localStorage.clear() })
afterEach(() => { vi.useRealTimers() })

it('groups by day, then by month', () => {
  const now = new Date(2026, 10, 30, 1)
  const at = (...a: [number, number, number, number]) => new Date(...a).toISOString()
  expect(dateKey(at(2026, 10, 30, 0), now)).toBe('today')
  expect(dateKey(at(2026, 10, 29, 23), now)).toBe('yesterday')
  expect(dateKey(at(2026, 10, 24, 1), now)).toBe('week')
  expect(dateKey(at(2026, 10, 23, 23), now)).toBe('2026-11')
  const groups = byDate([doc('旧', PDF, at(2026, 9, 1, 1)), doc('新', PDF, at(2026, 10, 30, 0))], now)
  expect(groups.map((g) => g.key)).toEqual(['today', '2026-10'])
})

it('puts a PDF and the Word file of the same name together', () => {
  expect(stemOf('合同 1.2.docx')).toBe('合同 1.2')
  const groups = byName([doc('putuo.docx', DOCX), doc('alpha.pdf'), doc('putuo.pdf')], 'zh-CN')
  expect(groups.map((g) => [g.key, g.docs.length])).toEqual([['alpha', 1], ['putuo', 2]])
  expect(titleMatches('ＣＯＮＴＲＡＣＴ-realistic.pdf', 'real contract')).toBe(true)
})

it('finds by title and by text, and opens the text hit where it is', async () => {
  const a = doc('租赁合同.pdf'), b = doc('扫描件.pdf'), c = doc('说明.docx', DOCX), d = doc('别的.pdf')
  const request = mount([a, b, c, d], (req) =>
    req.op === 'find' && req.documentId === b.document_id ? ok({ parse_status: 'complete', next_cursor: null, matches: [{ quote: '合同', page: 3, block_id: 'b7' }] })
    : req.op === 'paragraphs' ? ok({ document_id: c.document_id, revision: 1, paragraphs: [{ index: 0, text: '本合同一式两份', in_table: false }] })
    : undefined)
  await screen.findByText('别的.pdf')
  search('合同')
  expect(titles()).toEqual(['租赁合同.pdf'])
  await screen.findByText('第 3 页：合同')
  expect(await screen.findByText('正文：本合同一式两份')).toBeInTheDocument()
  expect(await screen.findByText('找到 3 份')).toBeInTheDocument()
  expect(titles()).not.toContain('别的.pdf')
  expect(request).toHaveBeenCalledWith({ op: 'find', documentId: b.document_id, revision: 1, query: '合同', limit: 1 })
  fireEvent.click(screen.getByText('扫描件.pdf'))
  await waitFor(() => expect(request).toHaveBeenCalledWith(expect.objectContaining({ op: 'get', documentId: b.document_id })))
})

it('says when nothing matches, and Esc or the clear button brings the list back', async () => {
  mount([doc('甲.pdf')])
  await screen.findByText('甲.pdf')
  search('乙')
  expect(screen.getByText('没有找到符合的文档。')).toBeInTheDocument()
  fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'Escape' })
  expect(screen.getByText('甲.pdf')).toBeInTheDocument()
  search('乙')
  fireEvent.click(screen.getByRole('button', { name: '清除搜索' }))
  expect(screen.getByText('甲.pdf')).toBeInTheDocument()
})

it('says how many could not be searched', async () => {
  mount([doc('甲.pdf')], (req) => req.op === 'find' ? Promise.resolve({ ok: false, status: 500, error: { code: 'x', message: 'x' } }) : undefined)
  await screen.findByText('甲.pdf')
  search('合同')
  expect(await screen.findByText('找到 0 份；有 1 份的正文没能搜')).toBeInTheDocument()
})

it('filters by format, with counts', async () => {
  mount([doc('甲.pdf'), doc('乙.pdf'), doc('丙.docx', DOCX)])
  await screen.findByText('甲.pdf')
  fireEvent.click(screen.getByRole('button', { name: 'Word1' }))
  expect(titles()).toEqual(['丙.docx'])
  fireEvent.click(screen.getByRole('button', { name: '全部3' }))
  expect(titles()).toHaveLength(3)
})

it('folds a group, and remembers the arrangement', async () => {
  mount([doc('甲.pdf'), doc('甲.docx', DOCX), doc('乙.pdf')])
  await screen.findByText('甲.pdf')
  const today = screen.getByRole('button', { name: '今天3' })
  expect(today).toHaveAttribute('aria-expanded', 'true')
  fireEvent.click(today)
  expect(titles()).toEqual([])
  fireEvent.click(screen.getByRole('tab', { name: '按名称' }))
  expect(titles()).toEqual(['乙.pdf'])
  fireEvent.click(screen.getByRole('button', { name: '甲2' }))
  expect(titles()).toHaveLength(3)
  expect(localStorage.getItem('agent24.documents.arrange')).toBe('name')
})

it('reads every page before it narrows, and stops when one fails', async () => {
  let fail = true
  const request = mount([], (req) => {
    if (req.op !== 'list') return undefined
    if (!req.cursor) return ok({ documents: [doc('甲.pdf')], next_cursor: 'c1' })
    return fail ? Promise.resolve({ ok: false, status: 500, error: { code: 'x', message: '没取到' } }) : ok({ documents: [doc('乙.pdf')], next_cursor: null })
  })
  await screen.findByText('甲.pdf')
  search('乙')
  await screen.findByRole('button', { name: '加载更多' })
  await waitFor(() => expect(request.mock.calls.filter(([r]) => r.cursor).length).toBe(1))
  await act(async () => { await new Promise((r) => setTimeout(r, 50)) })
  expect(request.mock.calls.filter(([r]) => r.cursor).length).toBe(1)
  fail = false
  fireEvent.click(screen.getByRole('button', { name: '加载更多' }))
  expect(await screen.findByText('乙.pdf')).toBeInTheDocument()
})

it('leaves out the PDFs made by opening Office documents, and shows them on their own', async () => {
  mount([doc('合同.docx', DOCX), doc('合同（转换）.pdf'), doc('合同（第 2 版，转换）.pdf'), doc('合同.pdf'), doc('原件已删（转换）.pdf')])
  await screen.findByText('合同.docx')
  expect(titles().sort()).toEqual(['合同.docx', '合同.pdf', '原件已删（转换）.pdf'].sort())
  expect(screen.getByRole('button', { name: /^全部/ })).toHaveTextContent('全部3')
  expect(screen.getByRole('button', { name: /^PDF/ })).toHaveTextContent('PDF2')
  fireEvent.click(screen.getByRole('button', { name: /^自动转换/ }))
  expect(titles().sort()).toEqual(['合同（转换）.pdf', '合同（第 2 版，转换）.pdf'].sort())
})

it('finds a spreadsheet by the text of its PDF, and a Word document only once', async () => {
  const sheet = doc('报价.xlsx', 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'), word = doc('说明.docx', DOCX)
  const sheetPdf = doc('报价（转换）.pdf'), wordPdf = doc('说明（转换）.pdf')
  mount([sheet, word, sheetPdf, wordPdf], (req) =>
    req.op === 'find' ? ok({ parse_status: 'complete', next_cursor: null, matches: [{ quote: '税率', page: 1, block_id: 'b1' }] })
    : req.op === 'paragraphs' ? ok({ document_id: word.document_id, revision: 1, paragraphs: [{ index: 0, text: '税率 6%', in_table: false }] })
    : undefined)
  await screen.findByText('说明.docx')
  search('税率')
  await screen.findByText('找到 2 份')
  expect(titles().sort()).toEqual(['报价（转换）.pdf', '说明.docx'].sort())
})
