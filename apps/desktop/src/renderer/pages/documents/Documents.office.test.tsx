// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import DocumentsPage from './Documents'
import { resetConvertedForTest } from './compose'
import { resetImportStore } from './importStore'
import { setLocale } from '../../i18n'
import { pendingDocument, resetDocContextForTests } from '../chat/doc-context'

const DOCX = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'
const XLSX = 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'
const PPTX = 'application/vnd.openxmlformats-officedocument.presentationml.presentation'

const doc = (n: number, media: string) => ({
  document_id: `doc_01K74Z3QJ8V5N2W9RTX6YB4M${String(n).padStart(2, '0')}`,
  title: `通告 ${n}`,
  media_type: media,
  head_revision: 1,
  created_at: '2026-10-08T09:00:00.000Z',
  updated_at: '2026-10-08T09:00:00.000Z',
})
const detail = (n: number, media: string) => ({
  ...doc(n, media),
  head: { revision: 2, content_sha256: `sha256:${'a'.repeat(64)}`, size: 2048, media_type: media },
})
type Res = { ok: boolean; status: number; data?: unknown; error?: unknown }
const ok = (data: unknown): Promise<Res> => Promise.resolve({ ok: true, status: 200, data })
const err = (status: number, code: string, message: string, details?: unknown): Promise<Res> =>
  Promise.resolve({ ok: false, status, error: { code, message, ...(details ? { details } : {}) } })

const PDF = doc(9, 'application/pdf')
const pdfDetail = { ...PDF, title: '通告 1（转换）.pdf', head: { revision: 1, content_sha256: `sha256:${'b'.repeat(64)}`, size: 4096, media_type: 'application/pdf' } }
const job = { job_id: 'job_01K74Z3QJ8V5N2W9RTX6YB4M01', kind: 'convert', status: 'succeeded', attempt: 1,
  result: { document_id: PDF.document_id, revision: 1 },
  created_at: '2026-10-08T09:00:00.000Z', updated_at: '2026-10-08T09:00:00.000Z' }
const textPage = {
  document_id: PDF.document_id, revision: 1, content_sha256: `sha256:${'b'.repeat(64)}`, media_type: 'application/pdf',
  text_layer_sha256: `sha256:${'c'.repeat(64)}`, engine: { name: 'pdfkit', version: '1' }, parse_status: 'complete', unparsed_regions: [],
  blocks: [{ block_id: 'blk-1', text: '付款期限三十天。', text_sha256: `sha256:${'d'.repeat(64)}`, page: 1 }], next_cursor: null,
}

type Req = { op: string; documentId?: string; title?: string; revision?: number }
function mount(docs: Array<ReturnType<typeof doc>>, onGet: (id: string) => Promise<Res>, onConvert?: () => Promise<Res>) {
  const request = vi.fn((req: Req) => {
    if (req.op === 'capabilities') return ok({ storage: { state: 'ready' } })
    if (req.op === 'list') return ok({ documents: docs, next_cursor: null })
    if (req.op === 'get') return req.documentId === PDF.document_id ? ok(pdfDetail) : onGet(req.documentId ?? '')
    if (req.op === 'convert') return (onConvert ?? (() => err(500, 'internal', 'no convert')))()
    if (req.op === 'readText') return ok(textPage)
    if (req.op === 'renderPage') return ok({ media_type: 'image/png', bytes: 3, scale: 2, png: 'UDE=' })
    return err(400, 'invalid_request', 'unexpected')
  })
  window.agent24 = {
    documents: {
      request,
      importFile: vi.fn(() => Promise.resolve(null)),
      onImportProgress: () => () => {},
      onEvent: () => () => {},
      installOfficeEngine: vi.fn(() => Promise.resolve({ state: 'ready' })),
      onOfficeEngineChanged: () => () => {},
    },
  } as never
  return request
}
const calls = (request: ReturnType<typeof mount>, op: string) => request.mock.calls.map(([r]) => r).filter((r) => r.op === op)

beforeEach(() => {
  resetImportStore()
  resetConvertedForTest()
  localStorage.clear()
  resetDocContextForTests()
  setLocale('zh')
})

describe('DocumentsPage: Office documents', () => {
  // David 11-30: opened, previewed and asked about where it is; no PDF to go and open.
  it('is previewed and read on its own page, as its PDF', async () => {
    const request = mount([doc(1, DOCX), doc(2, XLSX), doc(3, PPTX)], () => ok(detail(1, DOCX)), () => ok(job))
    render(<DocumentsPage />)
    expect(await screen.findByText('DOCX')).toBeInTheDocument()
    expect(screen.getByText('XLSX')).toBeInTheDocument()
    const listed = calls(request, 'list').length
    expect(screen.getByText('PPTX')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '通告 1' }))
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
    expect(await screen.findByRole('img')).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent(/^通告 1$/)
    expect(screen.getByRole('button', { name: '总结并检查' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '转换为 PDF' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '转换为 Word' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '填写模板…' })).toBeInTheDocument()
    expect(calls(request, 'convert')).toEqual([{ op: 'convert', documentId: doc(1, DOCX).document_id, title: '通告 1（转换）.pdf' }])
    expect(calls(request, 'renderPage').every((r) => r.documentId === PDF.document_id)).toBe(true)
    expect(calls(request, 'readText').every((r) => r.documentId === PDF.document_id && r.revision === 1)).toBe(true)
    // General 11-19 (0.6.37): the list is read again for the PDF just made.
    expect(calls(request, 'list').length).toBeGreaterThan(listed)
  })

  it('uses the PDF made before, and makes none', async () => {
    // As an earlier run of the app left it.
    localStorage.setItem('agent24.documents.converted', JSON.stringify({ [`${doc(1, DOCX).document_id}@1`]: PDF.document_id }))
    const request = mount([doc(1, DOCX), { ...PDF, title: '通告 1（转换）.pdf' }], () => ok(detail(1, DOCX)))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
    expect(calls(request, 'convert')).toEqual([])
  })

  it("is not shown another document's PDF of the same title", async () => {
    const request = mount([doc(1, DOCX), { ...doc(8, 'application/pdf'), title: '通告 1（转换）.pdf' }], () => ok(detail(1, DOCX)), () => ok(job))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
    expect(calls(request, 'readText').every((r) => r.documentId === PDF.document_id)).toBe(true)
  })

  it('asks about the Office document, read as its PDF', async () => {
    mount([doc(1, DOCX)], () => ok(detail(1, DOCX)), () => ok(job))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    fireEvent.click(await screen.findByRole('button', { name: '在对话里问' }))
    expect(pendingDocument()).toEqual({
      id: doc(1, DOCX).document_id, title: '通告 1', revision: 2, readAs: { id: PDF.document_id, revision: 1 },
    })
  })

  it('offers the download when LibreOffice is missing, then shows the preview', async () => {
    let installed = false
    const request = mount(
      [doc(1, DOCX)],
      () => ok(detail(1, DOCX)),
      () => installed ? ok(job) : err(503, 'engine_unavailable', 'LibreOffice is not installed', { engine: 'libreoffice', retryable: false }),
    )
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    expect(await screen.findByRole('button', { name: '下载' })).toBeInTheDocument()
    expect(screen.getByText('需要先下载转换组件（约 340 MB，只需一次）')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '在对话里问' })).not.toBeInTheDocument()
    expect(calls(request, 'renderPage')).toEqual([])
    installed = true
    fireEvent.click(screen.getByRole('button', { name: '下载' }))
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '下载' })).not.toBeInTheDocument()
  })

  it('says why the preview could not be made, and tries again', async () => {
    let broken = true
    mount([doc(1, DOCX)], () => ok(detail(1, DOCX)), () => broken ? err(500, 'internal', 'boom') : ok(job))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    expect(await screen.findByText(/没能生成预览/)).toBeInTheDocument()
    broken = false
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
    expect(screen.queryByText(/没能生成预览/)).not.toBeInTheDocument()
  })

  it('keeps the download at hand when it did not finish', async () => {
    mount([doc(1, DOCX)], () => ok(detail(1, DOCX)),
      () => err(503, 'engine_unavailable', 'LibreOffice is not installed', { engine: 'libreoffice', retryable: false }))
    Object.assign(window.agent24.documents, { installOfficeEngine: vi.fn(() => Promise.resolve({ state: 'failed', error: 'offline' })) })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    fireEvent.click(await screen.findByRole('button', { name: '下载' }))
    expect(await screen.findByText('下载没有完成：offline')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '下载' })).toBeEnabled()
  })

  it('shows the new current version once one is restored', async () => {
    let head = 2
    const request = mount([doc(1, DOCX)], () => ok({ ...detail(1, DOCX), head_revision: head, head: { ...detail(1, DOCX).head, revision: head } }), () => ok(job))
    const plain = request.getMockImplementation()!
    request.mockImplementation((req) => {
      if (req.op === 'revisions') return ok({ document_id: req.documentId, title: '通告 1', head_revision: head, revisions: Array.from({ length: head }, (_, i) => ({
        revision: head - i, created_at: '2026-10-08T09:00:00.000Z', size: 1, origin: 'import' })) })
      if (req.op === 'restoreRevision') { head = 3; return ok({ title: '通告 1', revision: 3, committed: true }) }
      return plain(req)
    })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await screen.findByText('付款期限三十天。')
    fireEvent.click((await screen.findAllByRole('button', { name: '恢复这个版本' }))[0]!)
    await waitFor(() => expect(calls(request, 'convert').at(-1)?.title).toBe('通告 1（第 3 版，转换）.pdf'))
    expect(await screen.findByText(/第 3 版 · 导入于/)).toBeInTheDocument()
    expect(await screen.findByText('付款期限三十天。')).toBeInTheDocument()
  })

  it('still makes a PDF of its own from 「更多」', async () => {
    const request = mount([doc(1, DOCX)], () => ok(detail(1, DOCX)), () => ok(job))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await screen.findByText('付款期限三十天。')
    fireEvent.click(screen.getByRole('button', { name: '更多' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: '转换为 PDF' }))
    expect(await screen.findByText('完成：新文档已出现在列表里。')).toBeInTheDocument()
    expect(calls(request, 'convert').at(-1)).toEqual({ op: 'convert', documentId: doc(1, DOCX).document_id })
    expect(screen.getByText('付款期限三十天。')).toBeInTheDocument()
  })

  // L12-3: a PDF document offers 「转换为 Word」.
  it('offers Convert to Word on a PDF document', async () => {
    mount([doc(1, 'application/pdf')], () => ok(detail(1, 'application/pdf')))
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    expect(await screen.findByRole('button', { name: '转换为 Word' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '转换为 PDF' })).not.toBeInTheDocument()
  })
})
