// M1 (General/PM 11-21): what a run's document writes came to, said by the
// page from the run's trajectory (`GET /runs/{id}/trajectory`), never from
// the answer's words: 0.6.82's model said 「已保存为新文档」 with
// nothing made. Every documents write goes through here (compose, fill,
// patch, and later delete or a saved version); a translation exported on the
// page says its own outcome already.

import { useContext, useEffect, useState, type ReactNode } from 'react'
import { CapabilitiesContext } from '../../capabilities/types'
import { openDocument } from '../documents/doc-focus'
import { useT } from '../../i18n'
import { chatMessages } from '../Chat.i18n'
import { Icon } from '../../components/Icon'
import { Note } from './Note'

/** L6-F5: `revisions`, the writes saved as a document's next version. */
export interface RunDocuments { attempted: boolean; jobs: string[]; failed: string[]; revisions?: SavedRevision[] }
export interface SavedRevision { document_id: string; title: string; revision: number }

/** The documents module's read-only operations, the `risk: read` tools of
 * `rust/apps/agent24-documents/domain-os.yml`; every other `documents.*`
 * tool is a write. run-documents.test.ts checks this list against the yml,
 * so a newly declared read cannot drift here unnoticed. */
export const DOCUMENT_READ_OPERATIONS = ['list', 'get', 'paragraphs', 'compare', 'preflight', 'fields'] as const

/** Whether the module tool `name` (`documents.operation`) writes: anything
 * the module does not declare `risk: read` (COMPONENT-SPEC 乙.8: told by the
 * declaration, not by the tool's name). */
export function isDocumentWriteTool(name: string): boolean {
  return name.startsWith('documents.')
    && !(DOCUMENT_READ_OPERATIONS as readonly string[]).includes(name.slice('documents.'.length))
}

/** One message of `GET /api/v1/runs/{id}/trajectory`, as the daemon returns
 * it (`role`, `content`, `tool_calls`, `tool_call_id`). */
export interface TrajectoryMessage { role?: unknown; content?: unknown; tool_calls?: unknown; tool_call_id?: unknown }

/** The document a write call was aimed at, as the call named it: its
 * `document_id` (an id or a file name), else the new document's `title`. */
function writeTarget(call: Record<string, unknown>): string {
  const args = call['arguments']
  let parsed: unknown = null
  if (typeof args === 'string') {
    try { parsed = JSON.parse(args) } catch { parsed = null }
  } else if (args !== undefined) {
    parsed = args
  }
  if (parsed === null || typeof parsed !== 'object') return ''
  for (const key of ['document_id', 'title']) {
    const v = (parsed as Record<string, unknown>)[key]
    if (typeof v === 'string') return v
  }
  return ''
}

/** L6-F5: a patch or fill the module saved as the document's next version. */
function savedRevision(payload: unknown): SavedRevision | null {
  if (payload === null || typeof payload !== 'object') return null
  const p = payload as Record<string, unknown>
  // `committed: false` is content equal to the head: the module wrote
  // nothing (and told the model so), so it is no saved version.
  if (p['saved_as'] !== 'new_revision' || p['committed'] !== true) return null
  const documentId = p['document_id']
  const revision = p['revision']
  if (typeof documentId !== 'string' || typeof revision !== 'number' || !Number.isInteger(revision)) return null
  return { document_id: documentId, title: typeof p['title'] === 'string' ? p['title'] : '', revision }
}

/** M1 (General/PM 11-21): what a run's document writes came to, told from
 * its trajectory messages, never from the answer's text; null when the run
 * asked for no document write. A port of the computation the daemon used to
 * do on `GET /runs/{id}` (runs.rs `run_documents`, removed in S2). */
export function runDocumentsFromMessages(messages: readonly TrajectoryMessage[]): RunDocuments | null {
  // PR-Daemon #1986 Low 1: a model may reuse a tool_call id across turns, so
  // each result is paired with the call of that id seen most recently before
  // it, in thread order, never with a later one.
  const names = new Map<string, { name: string; target: string }>()
  let attempted = false
  const jobs: string[] = []
  const made: string[] = []
  const tried: string[] = []
  let deletedAny = false
  const revisions: SavedRevision[] = []
  // PR-Daemon #1994 B1: a document named by its file name in one call and
  // by its id in another is one document. What the module answered (the
  // `document_id` of a read, the `source_document_id` of a write) says
  // which document a name stood for; both sides are compared by that.
  const alias = new Map<string, string>()
  for (const m of messages) {
    if (m.role === 'assistant') {
      for (const call of (Array.isArray(m.tool_calls) ? m.tool_calls : [])) {
        const c = call as Record<string, unknown> | null
        if (c && typeof c['id'] === 'string' && typeof c['name'] === 'string') {
          names.set(c['id'], { name: c['name'], target: writeTarget(c) })
        }
      }
      continue
    }
    if (m.role !== 'tool') continue
    const entry = typeof m.tool_call_id === 'string' ? names.get(m.tool_call_id) : undefined
    if (!entry) continue
    const { name, target } = entry
    if (!name.startsWith('documents.')) continue
    let payload: unknown = null
    if (typeof m.content === 'string') {
      try {
        const parsed = JSON.parse(m.content) as Record<string, unknown> | null
        if (parsed && parsed['kind'] === 'completed') payload = parsed['payload'] ?? null
      } catch { /* not a JSON answer: no payload */ }
    }
    const write = isDocumentWriteTool(name)
    const p = (payload !== null && typeof payload === 'object' ? payload : null) as Record<string, unknown> | null
    const resolved = p?.[write ? 'source_document_id' : 'document_id']
    if (typeof resolved === 'string' && target !== '') alias.set(target, resolved)
    if (!write) continue
    // L6-F2: a delete that went through makes no document and changed
    // what it was asked to; it is not a write that came to nothing, and
    // it settles earlier tries at that document (refused by the user,
    // then approved). PR-Daemon #2026 ①.
    if (p?.['deleted'] === true) {
      const id = p['document_id']
      if (typeof id === 'string' && target !== '') alias.set(target, id)
      made.push(target)
      deletedAny = true
      continue
    }
    // L6-F5: saved as the document's next version: a write that went
    // through, with no import job.
    const saved = savedRevision(payload)
    if (saved) {
      attempted = true
      made.push(target)
      if (!revisions.some((r) => r.document_id === saved.document_id && r.title === saved.title && r.revision === saved.revision)) {
        revisions.push(saved)
      }
      continue
    }
    // A delete the kernel refused before any card (a file name for its
    // id, `off_pattern`) asked nothing of the user: the model is told
    // to call again with the id, so it is not a try that failed.
    // Only the two pre-card refusals (`missing_required`, `off_pattern`);
    // an approved call refused later (`unknown tool`) still counts.
    if (name === 'documents.delete' && typeof m.content === 'string'
      && m.content.startsWith('tool error: invalid: ')
      && (m.content.includes(' needs the argument ') || m.content.includes(' is not in the form it needs '))) {
      continue
    }
    attempted = true
    const job = p?.['job_id']
    if (typeof job === 'string') {
      jobs.push(job)
      made.push(target)
    } else {
      tried.push(target)
    }
  }
  const key = (t: string) => alias.get(t) ?? t
  const madeSet = new Set(made.map(key))
  const failed: string[] = []
  for (const t of tried.filter((t) => t !== '').map(key)) {
    if (!madeSet.has(t) && !failed.includes(t)) failed.push(t)
  }
  // PR-Daemon #2026 round 2: every try was a delete that a later delete of
  // the same document settled (refused, then approved): nothing reads as
  // unchanged. A try with no target (never settled) keeps it as before.
  const unsettled = tried.some((t) => t === '' || !madeSet.has(key(t)))
  if (deletedAny && jobs.length === 0 && !unsettled) return null
  if (!attempted) return null
  return { attempted, jobs, failed, ...(revisions.length > 0 ? { revisions } : {}) }
}

/** One read of a completed run's trajectory. `null` when it was read and no
 * write was asked for; `undefined` when the body could not be read (not ok,
 * thrown, or not a message list) — unknown, not "wrote nothing". */
async function readRunDocuments(
  proxy: Window['agent24']['backendProxy'],
  runId: string,
): Promise<RunDocuments | null | undefined> {
  const res = await proxy({ method: 'GET', path: `/api/v1/runs/${encodeURIComponent(runId)}/trajectory` }).catch(() => null)
  if (!res?.ok) return undefined
  const messages = (res.data as { messages?: unknown } | null)?.messages
  return Array.isArray(messages) ? runDocumentsFromMessages(messages as TrajectoryMessage[]) : undefined
}

/** A completed run's document writes. A read that fails is tried once more
 * on the next turn (a timer would stick under the page's fake-timer tests,
 * which stop advancing once the run answer is due). Still unreadable is
 * `undefined`, never the "wrote nothing" `null`. */
export async function runDocumentsOfRun(
  proxy: Window['agent24']['backendProxy'],
  runId: string,
): Promise<RunDocuments | null | undefined> {
  const first = await readRunDocuments(proxy, runId)
  if (first !== undefined) return first
  await Promise.resolve()
  return readRunDocuments(proxy, runId)
}

type Made = { kind: 'made'; title: string; documentId?: string } | { kind: 'failed' } | { kind: 'pending' }

/** L6-F5: a document's current version, by its id or the name the model gave; null when unread. */
export async function headOf(api: Window['agent24']['documents'] | undefined, ref: string): Promise<number | null> {
  if (!api) return null
  let id = ref
  if (!/^doc_[0-9A-Z]+$/.test(ref)) {
    const listed = await api.request({ op: 'list', limit: 200 }).catch(() => null)
    const want = ref.trim().toLowerCase().replace(/\.[a-z0-9]{1,5}$/, '')
    const docs = listed && listed.ok ? listed.data.documents : []
    // The exact title first: 《合同.docx》 and its converted 《合同.pdf》 share a stem.
    const exact = docs.filter((d) => d.title.trim().toLowerCase() === ref.trim().toLowerCase())
    const hits = exact.length === 1 ? exact : docs.filter((d) => d.title.toLowerCase().replace(/\.[a-z0-9]{1,5}$/, '') === want)
    if (hits.length !== 1) return null
    id = hits[0]!.document_id
  }
  const doc = await api.request({ op: 'get', documentId: id }).catch(() => null)
  return doc && doc.ok && typeof doc.data.head_revision === 'number' ? doc.data.head_revision : null
}

/** A document a call named, by its title when the name is a document id. */
export async function documentName(api: Window['agent24']['documents'] | undefined, name: string): Promise<string> {
  if (!api || !/^doc_[0-9A-Z]+$/.test(name)) return name
  const doc = await api.request({ op: 'get', documentId: name }).catch(() => null)
  return doc && doc.ok && typeof doc.data.title === 'string' && doc.data.title ? doc.data.title : name
}

/** What one import job made: its document's title once it has one. */
export async function jobOutcome(
  api: Window['agent24']['documents'] | undefined,
  jobId: string,
  sleep: (ms: number) => Promise<unknown> = (ms) => new Promise((r) => setTimeout(r, ms)),
): Promise<Made> {
  if (!api) return { kind: 'pending' }
  for (let i = 0; i < 120; i++) {
    const res = await api.request({ op: 'job', jobId }).catch(() => null)
    if (!res || !res.ok) return { kind: 'pending' }
    const job = res.data
    if (job.status === 'succeeded') {
      const id = job.result?.document_id
      if (!id) return { kind: 'made', title: '' }
      const doc = await api.request({ op: 'get', documentId: id }).catch(() => null)
      return { kind: 'made', title: doc && doc.ok ? doc.data.title : '', documentId: id }
    }
    if (job.status !== 'queued' && job.status !== 'running') return { kind: 'failed' }
    await sleep(1000)
  }
  return { kind: 'pending' }
}

/** L7-K0 (FU-139): a line that names a document opens it on the documents
 * page; one that cannot say which (no id) stays a plain line. */
function DocLine({ documentId, children }: { documentId?: string; children: ReactNode }) {
  const { open } = useContext(CapabilitiesContext)
  if (!documentId) return <div className="chat-doc-line"><Icon name="doc" size={14} /><span>{children}</span></div>
  return (
    <div className="chat-doc-line">
      <Icon name="doc" size={14} />
      <button type="button" className="chat-doc-link" onClick={() => { openDocument(documentId); open('documents', 'other') }}>{children}</button>
    </div>
  )
}

/** The line under an answer: 「已生成：《…》」 for each new document, or
 * 「这次没有改动文档」 when a write was asked for and none went through. */
export function DocumentsOutcome({ documents }: { documents: RunDocuments | null | undefined }) {
  const t = useT(chatMessages)
  const [made, setMade] = useState<Made[] | null>(null)
  const [failed, setFailed] = useState<string[]>([])
  const jobs = documents?.jobs.join(',') ?? ''
  const failedKey = documents?.failed.join('\n') ?? ''
  // General 0.6.94: A made and B refused read only 「已生成：《A》」 while the
  // model said both were made; B is said too.
  useEffect(() => {
    setFailed([])
    if (!failedKey) return
    let live = true
    void Promise.all(failedKey.split('\n').map((n) => documentName(window.agent24?.documents, n))).then((n) => { if (live) setFailed(n) })
    return () => { live = false }
  }, [failedKey])
  useEffect(() => {
    setMade(null)
    if (!jobs) return
    let live = true
    void Promise.all(jobs.split(',').map((j) => jobOutcome(window.agent24?.documents, j))).then((m) => { if (live) setMade(m) })
    return () => { live = false }
  }, [jobs])
  // Unread (`undefined`) is not a write that came to nothing: no line, and
  // not 「这次没有改动文档」, which needs a read that found a write asked.
  if (documents == null || !documents.attempted) return null
  const saved = documents.revisions ?? []
  const unchanged = saved.length === 0 && (documents.jobs.length === 0 || (made !== null && made.every((m) => m.kind === 'failed')))
  if (unchanged) return <Note role="note" tone="danger">{t('task.documentUnchanged')}</Note>
  return (
    <div role="note" className="documents-outcome">
      {saved.map((r, i) => <DocLine key={`s${i}`} documentId={r.document_id}>{t('task.documentSaved', { title: r.title || t('task.documentUntitled'), v: String(r.revision) })}</DocLine>)}
      {(made ?? documents.jobs.map(() => ({ kind: 'pending' as const }))).map((m, i) => (m.kind === 'failed'
        ? <Note key={i} tone="warning">{t('task.documentFailed')}</Note>
        : (
          <DocLine key={i} documentId={m.kind === 'made' ? m.documentId : undefined}>
            {m.kind === 'made' ? t('task.documentMade', { title: m.title || t('task.documentUntitled') }) : t('task.documentMaking')}
          </DocLine>
        )))}
      {failed.map((title, i) => (
        <Note key={`f${i}`} tone="danger">{t('task.documentNotChanged', { title })}</Note>
      ))}
    </div>
  )
}
