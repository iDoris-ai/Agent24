import { beforeEach, describe, expect, it, vi } from 'vitest'
import { convertedPdf, convertedTitle, resetConvertedForTest } from './compose'

beforeEach(() => { resetConvertedForTest(); globalThis.localStorage?.clear() })

describe('L6-F5: the PDF an Office document is read from is its current version\'s', () => {
  it('names version 2 on apart, version 1 as before', () => {
    expect(convertedTitle('合同.docx')).toBe('合同（转换）.pdf')
    expect(convertedTitle('合同.docx', 1)).toBe('合同（转换）.pdf')
    expect(convertedTitle('合同.docx', 2)).toBe('合同（第 2 版，转换）.pdf')
  })

  it("does not take version 1's PDF for version 2", async () => {
    const request = vi.fn(async (req: { op: string }) => {
      if (req.op === 'get') return { ok: true, data: { head_revision: 2 } }
      if (req.op === 'list') return { ok: true, data: { documents: [
        { document_id: 'doc_v1pdf', title: '合同（转换）.pdf', media_type: 'application/pdf', created_at: '2026-11-22T00:00:00Z' },
      ] } }
      if (req.op === 'convert') return { ok: true, data: { job_id: 'job_1', status: 'succeeded', result: { document_id: 'doc_v2pdf' } } }
      return { ok: false, error: { code: 'x', message: 'x' } }
    })
    const out = await convertedPdf({ request } as unknown as Window['agent24']['documents'], 'doc_docx', '合同.docx')
    expect(out).toEqual({ ok: true, documentId: 'doc_v2pdf', made: true })
    expect(request).toHaveBeenCalledWith({ op: 'convert', documentId: 'doc_docx', title: '合同（第 2 版，转换）.pdf' })
  })

  it('reuses the PDF it made of this document, never one of the same title from another, and makes it again once deleted', async () => {
    let n = 0
    const gone = new Set<string>()
    const request = vi.fn(async (req: { op: string; documentId?: string }) => {
      if (req.op === 'get') return gone.has(req.documentId!) ? { ok: false, error: { code: 'not_found', message: 'x' } } : { ok: true, data: { head_revision: 1 } }
      if (req.op === 'list') return { ok: true, data: { documents: [
        { document_id: 'doc_other', title: '合同（转换）.pdf', media_type: 'application/pdf', created_at: '2026-11-22T00:00:00Z' },
      ] } }
      return { ok: true, data: { job_id: 'job_1', status: 'succeeded', result: { document_id: `doc_pdf${++n}` } } }
    })
    const api = { request } as unknown as Window['agent24']['documents']
    expect(await convertedPdf(api, 'doc_docx', '合同.docx')).toEqual({ ok: true, documentId: 'doc_pdf1', made: true })
    expect(await convertedPdf(api, 'doc_xlsx', '合同.xlsx')).toEqual({ ok: true, documentId: 'doc_pdf2', made: true })
    expect(await convertedPdf(api, 'doc_docx', '合同.docx')).toEqual({ ok: true, documentId: 'doc_pdf1' })
    gone.add('doc_pdf1')
    expect(await convertedPdf(api, 'doc_docx', '合同.docx')).toEqual({ ok: true, documentId: 'doc_pdf3', made: true })
  })

  it('asked twice at once, converts once', async () => {
    const request = vi.fn(async (req: { op: string }) => {
      if (req.op === 'get') return { ok: true, data: { head_revision: 1 } }
      if (req.op === 'list') return { ok: true, data: { documents: [] } }
      return { ok: true, data: { job_id: 'job_1', status: 'succeeded', result: { document_id: 'doc_pdf' } } }
    })
    const api = { request } as unknown as Window['agent24']['documents']
    const both = await Promise.all([convertedPdf(api, 'doc_docx', '合同.docx'), convertedPdf(api, 'doc_docx', '合同.docx')])
    expect(both.map((o) => o.ok && o.documentId)).toEqual(['doc_pdf', 'doc_pdf'])
    expect(request.mock.calls.filter(([r]) => r.op === 'convert')).toHaveLength(1)
  })
})

describe('L12-3: convert says which engine is missing and why a job failed', () => {
  it('marks either converter missing, with its name', async () => {
    for (const engine of ['libreoffice', 'pdf2docx']) {
      const api = { request: vi.fn(() => Promise.resolve({ ok: false, status: 503, error: { code: 'engine_unavailable', message: 'not installed', details: { engine, retryable: true } } })) }
      const { convert } = await import('./compose')
      expect(await convert(api as never, 'doc_01K74Z3QJ8V5N2W9RTX6YB4M01')).toMatchObject({ ok: false, engineMissing: true, engine })
    }
  })

  it('passes the failed job\'s code on', async () => {
    const api = { request: vi.fn(() => Promise.resolve({ ok: true, status: 202, data: {
      job_id: 'job_01K74Z3QJ8V5N2W9RTX6YB4M01', kind: 'convert', status: 'failed', attempt: 1,
      error: { code: 'unsupported_format', message: 'a scan' },
      created_at: '2026-11-28T09:00:00.000Z', updated_at: '2026-11-28T09:00:00.000Z',
    } })) }
    const { convert } = await import('./compose')
    expect(await convert(api as never, 'doc_01K74Z3QJ8V5N2W9RTX6YB4M01')).toEqual({ ok: false, message: 'a scan', code: 'unsupported_format' })
  })
})
