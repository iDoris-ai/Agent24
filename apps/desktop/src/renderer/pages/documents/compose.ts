// D2 拆分合并 PDF: a new document of pages of existing ones. The OS answers
// with the import job of the new document, which the list picks up when it
// is imported (`document.imported`); this waits for the job to say how it went.

import type { DocumentsRequest, DocumentsResponse } from '../../../shared/ipc-types'
import { describeError } from './importStore'

type Api = Window['agent24']['documents']
type Parts = Extract<DocumentsRequest, { op: 'compose' }>['parts']
type Job = Extract<DocumentsResponse<'compose'>, { ok: true }>['data']
type Sleep = (ms: number) => Promise<unknown>

/** `all`, or pages and ranges like `1-3,5` or `2-`, as the OS takes them. */
export function pagesOk(spec: string): boolean {
  const n = '[1-9][0-9]{0,5}'
  // `2-`: to the last page (Loop 4).
  return spec === 'all' || new RegExp(`^${n}(-(${n})?)?(,${n}(-(${n})?)?)*$`).test(spec)
}

/** `made`: `convertedPdf` had to make the document now; it was not there before. */
export type ComposeOutcome =
  | { ok: true; documentId: string | null; made?: true }
  | { ok: false; message: string; engineMissing?: true; engine?: string; code?: string }

async function waitJob(api: Api, job: Job, sleep: Sleep): Promise<ComposeOutcome> {
  // An Office conversion runs up to 120 s before its import (PR-Daemon #1909 ③): wait up to 5 minutes.
  for (let i = 0; i < 300 && (job.status === 'queued' || job.status === 'running'); i++) {
    await sleep(1000)
    const next = await api.request({ op: 'job', jobId: job.job_id })
    if (!next.ok) break
    job = next.data
  }
  if (job.status === 'succeeded') return { ok: true, documentId: job.result?.document_id ?? null }
  const message = job.error?.message ?? job.status
  const code = job.error?.code
  if (typeof code === 'string') return { ok: false, message, code }
  return { ok: false, message }
}

export async function compose(api: Api, parts: Parts, title: string, sleep: Sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))): Promise<ComposeOutcome> {
  const res = await api.request({ op: 'compose', parts, title })
  if (!res.ok) return { ok: false, message: describeError(res) }
  return waitJob(api, res.data, sleep)
}

/** E1b/D5a: a DOCX filled or patched into a new document; waits for its import. */
export async function makeDocx(
  api: Api,
  req: Extract<DocumentsRequest, { op: 'fill' | 'patch' }>,
  sleep: Sleep = (ms: number) => new Promise((r) => setTimeout(r, ms)),
): Promise<ComposeOutcome> {
  const res = await api.request(req)
  if (!res.ok) return { ok: false, message: describeError(res) }
  return waitJob(api, res.data as Job, sleep)
}

/** Office → PDF, or PDF → Word. `engineMissing` names libreoffice or pdf2docx. */
export async function convert(api: Api, documentId: string, title?: string, sleep: Sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))): Promise<ComposeOutcome> {
  const res = await api.request(title === undefined ? { op: 'convert', documentId } : { op: 'convert', documentId, title })
  if (!res.ok) {
    const message = describeError(res)
    const engine = res.error.details?.engine
    if (res.error.code === 'engine_unavailable' && (engine === 'libreoffice' || engine === 'pdf2docx')) {
      return { ok: false, message, engineMissing: true, engine }
    }
    return { ok: false, message }
  }
  return waitJob(api, res.data, sleep)
}

/** The title of the PDF a document is converted to for checking or translating.
 * L6-F5: version 2 on has its own (「<名>（第 2 版，转换）.pdf」), so a later
 * version is never read from an earlier version's PDF; version 1 keeps the
 * title it always had, so its conversions made before are still found. */
export function convertedTitle(title: string, revision = 1): string {
  const version = revision > 1 ? `第 ${revision} 版，` : ''
  return `${title.replace(/\.(docx?|xlsx?|pptx?)$/i, '')}（${version}转换）.pdf`.slice(0, 500)
}

/** The name {@link convertedTitle} was made from, without its extension; null for any other title. */
export function convertedStem(title: string): string | null {
  return /^(.+)（(?:第 \d+ 版，)?转换）\.pdf$/.exec(title)?.[1] ?? null
}

/** Conversions under way, by document and version: opening a page twice, or a
 * page and a check at once, makes one PDF, not two of the same title. */
const converting = new Map<string, Promise<ComposeOutcome>>()

/** Which PDF each document's version was converted to. Two documents may have
 * one title (the same name imported again, or 合同.docx and 合同.xlsx), so a
 * title does not say which document a PDF was made from. */
const CONVERTED_KEY = 'agent24.documents.converted'
let convertedIds: Record<string, string> | null = null
function readConverted(): Record<string, string> {
  if (convertedIds) return convertedIds
  let saved: unknown = null
  try { saved = JSON.parse(globalThis.localStorage?.getItem(CONVERTED_KEY) ?? 'null') } catch { /* 读不出就当没有转过 */ }
  convertedIds = typeof saved === 'object' && saved !== null ? Object.fromEntries(
    Object.entries(saved).filter((e): e is [string, string] => typeof e[1] === 'string')) : {}
  return convertedIds
}
function saveConverted(of: string, pdf: string): void {
  readConverted()[of] = pdf
  try { globalThis.localStorage?.setItem(CONVERTED_KEY, JSON.stringify(convertedIds)) } catch { /* 这次运行里还记得 */ }
}
export function resetConvertedForTest(): void { convertedIds = null }

/** D3/D4: the PDF of an Office document's current version, the one it was
 * converted to before if that is still in the library, else converted now
 * under {@link convertedTitle}. */
export async function convertedPdf(api: Api, documentId: string, title: string): Promise<ComposeOutcome> {
  const got = await api.request({ op: 'get', documentId })
  // 不知道是第几版，就不能认定以前转的是这一版。
  if (!got.ok) return { ok: false, message: describeError(got) }
  const of = `${documentId}@${got.data.head_revision}`
  const before = readConverted()[of]
  if (before) {
    const pdf = await api.request({ op: 'get', documentId: before })
    if (pdf.ok) return { ok: true, documentId: before }
  }
  let under = converting.get(of)
  if (!under) {
    under = convert(api, documentId, convertedTitle(title, got.data.head_revision))
      .then((out): ComposeOutcome => {
        if (!out.ok) return out
        if (out.documentId) saveConverted(of, out.documentId)
        return { ...out, made: true }
      })
      .finally(() => converting.delete(of))
    converting.set(of, under)
  }
  return under
}
