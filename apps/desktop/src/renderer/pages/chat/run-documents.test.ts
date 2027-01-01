// S2: the document-write outcome the daemon used to compute on
// `GET /runs/{id}` (runs.rs `run_documents` + `documents_tests`, removed in
// S2), now computed by the page from the run's trajectory. These tests port
// `documents_tests` case by case; the read/write classification is checked
// against the module's own declaration, `domain-os.yml`.

import fs from 'node:fs'
import { fileURLToPath } from 'node:url'
import { describe, expect, it, vi } from 'vitest'
import {
  DOCUMENT_READ_OPERATIONS,
  isDocumentWriteTool,
  runDocumentsFromMessages,
  runDocumentsOfRun,
  type TrajectoryMessage,
} from './DocumentsOutcome'

const DOMAIN_OS_YML = fileURLToPath(new URL('../../../../../../rust/apps/agent24-documents/domain-os.yml', import.meta.url))

/** The tools `domain-os.yml` declares, each with its `risk`, parsed the way
 * runs.rs `every_declared_documents_operation_is_classed_by_its_risk` did. */
function declaredTools(): { op: string; risk: string }[] {
  const yml = fs.readFileSync(DOMAIN_OS_YML, 'utf8')
  const tools: { op: string; risk: string }[] = []
  let op: string | null = null
  for (const line of yml.split('\n')) {
    const trimmed = line.trim()
    if (trimmed.startsWith('- operation:')) {
      op = trimmed.slice('- operation:'.length).trim()
    } else if (trimmed.startsWith('risk:') && op !== null) {
      tools.push({ op, risk: trimmed.slice('risk:'.length).trim() })
      op = null
    }
  }
  return tools
}

const msg = (role: string, content: string | null, calls: unknown, id: string | null): TrajectoryMessage =>
  ({ role, content, tool_calls: calls, tool_call_id: id })

const ask = (id: string, name: string, args: unknown = '{}'): TrajectoryMessage =>
  msg('assistant', null, [{ id, name, arguments: args }], null)

const answer = (id: string, content: string): TrajectoryMessage => msg('tool', content, [], id)

const job = '{"kind":"completed","payload":{"job_id":"job_1","kind":"import","status":"queued"}}'
const refused = '{"kind":"completed","payload":{"written":false,"reason":"anchor_mismatch"}}'

/** A patch call aimed at `doc`, its arguments a JSON string as the model
 * sends them. */
const to = (id: string, doc: string): TrajectoryMessage =>
  ask(id, 'documents.patch', `{"document_id": "${doc}", "edits": []}`)

describe('the read/write classification agrees with domain-os.yml (DK-3 port)', () => {
  it('classes every declared tool by its declared risk, tool by tool', () => {
    const tools = declaredTools()
    expect(tools).toHaveLength(10)
    const writes: string[] = []
    for (const { op, risk } of tools) {
      const tool = `documents.${op}`
      expect(isDocumentWriteTool(tool), tool).toBe(risk !== 'read')
      if (isDocumentWriteTool(tool)) writes.push(op)
    }
    expect(writes).toEqual(['compose', 'patch', 'fill', 'delete'])
  })

  it('classes every declared operation by its risk, and knows a non-documents tool is no write', () => {
    const tools = declaredTools()
    expect(tools.length).toBeGreaterThanOrEqual(7)
    for (const { op, risk } of tools) {
      expect(isDocumentWriteTool(`documents.${op}`), `documents.${op} is declared ${risk}`).toBe(risk !== 'read')
    }
    expect(isDocumentWriteTool('documents.get')).toBe(false)
    expect(isDocumentWriteTool('knowledge_search')).toBe(false)
    expect(isDocumentWriteTool('documents.fill')).toBe(true)
    expect(isDocumentWriteTool('documents.delete')).toBe(true)
  })

  it('keeps the read-only list in step with the yml (drift check)', () => {
    const reads = declaredTools().filter((t) => t.risk === 'read').map((t) => t.op)
    expect([...DOCUMENT_READ_OPERATIONS].sort()).toEqual([...reads].sort())
  })
})

describe('a run\'s document writes are told from their results (M1 port)', () => {
  it('told from the tool results, never the answer', () => {
    // Only reads: nothing to say.
    expect(runDocumentsFromMessages([ask('a', 'documents.paragraphs'), answer('a', '{}')])).toBeNull()
    // A patch the card sent back, then the answer 「已保存」: asked, no job.
    expect(runDocumentsFromMessages([
      ask('b', 'documents.patch'),
      answer('b', 'denied by policy: denied by user: 【未完成】…'),
      msg('assistant', '已保存为新文档《x》', [], null),
    ])).toEqual({ attempted: true, jobs: [], failed: [] })
    // The module's own refusal and an error: asked, no job.
    expect(runDocumentsFromMessages([
      ask('c', 'documents.patch'),
      answer('c', refused),
      ask('d', 'documents.compose'),
      answer('d', 'tool error: failed: {}'),
    ])).toEqual({ attempted: true, jobs: [], failed: [] })
    // Sent back, then retried right: the job.
    expect(runDocumentsFromMessages([
      ask('e', 'documents.patch'),
      answer('e', refused),
      ask('f', 'documents.patch'),
      answer('f', job),
    ])).toEqual({ attempted: true, jobs: ['job_1'], failed: [] })
    // PR-Daemon #1986 Low 1: the same call id reused, a read then a write:
    // each result goes with the call just before it.
    expect(runDocumentsFromMessages([
      ask('x', 'documents.patch'),
      answer('x', job),
      ask('x', 'documents.paragraphs'),
      answer('x', '{}'),
    ])).toEqual({ attempted: true, jobs: ['job_1'], failed: [] })
    expect(runDocumentsFromMessages([
      ask('y', 'documents.paragraphs'),
      answer('y', '{}'),
      ask('y', 'documents.patch'),
      answer('y', refused),
    ])).toEqual({ attempted: true, jobs: [], failed: [] })
    // General 0.6.94: two documents in one run, A made, B refused by the
    // module (a pending revision): both told. A's earlier refusal is not
    // a failure once A was made.
    expect(runDocumentsFromMessages([
      to('g', 'doc_A'),
      answer('g', refused),
      to('h', 'doc_A'),
      answer('h', job),
      to('i', 'doc_B'),
      answer('i', '{"kind":"completed","payload":{"written":false,"reason":"invalid_request"}}'),
      to('j', 'doc_B'),
      answer('j', 'tool error: failed: {}'),
    ])).toEqual({ attempted: true, jobs: ['job_1'], failed: ['doc_B'] })
    // PR-Daemon #1994 B1: refused under its file name, made under its id:
    // one document, made. The module's answers say which id a name is.
    expect(runDocumentsFromMessages([
      ask('p', 'documents.paragraphs', { document_id: '合同.docx' }),
      answer('p', '{"kind":"completed","payload":{"document_id":"doc_X","paragraphs":[]}}'),
      to('q', '合同.docx'),
      answer('q', 'denied by policy: denied by user: 【未完成】…'),
      to('r', 'doc_X'),
      answer('r', '{"kind":"completed","payload":{"job_id":"job_9","source_document_id":"doc_X"}}'),
    ])).toEqual({ attempted: true, jobs: ['job_9'], failed: [] })
    // The same the other way: the write's own answer names the document.
    expect(runDocumentsFromMessages([
      to('s', '合同.docx'),
      answer('s', '{"kind":"completed","payload":{"written":false,"source_document_id":"doc_X"}}'),
      to('t', 'doc_X'),
      answer('t', '{"kind":"completed","payload":{"job_id":"job_9"}}'),
    ])?.failed).toEqual([])
    // A compose names its new document by title.
    expect(runDocumentsFromMessages([
      ask('k', 'documents.compose', { title: '周报' }),
      answer('k', 'tool error: failed: {}'),
    ])?.failed).toEqual(['周报'])
  })

  it('L6-F2: a delete that went through is not 「没有改动」; a denied one is', () => {
    const del = (id: string, result: string, doc = 'doc_A'): TrajectoryMessage[] => [
      ask(id, 'documents.delete', { document_id: doc }),
      answer(id, result),
    ]
    const done = del('d1', '{"kind":"completed","payload":{"deleted":true,"document_id":"doc_A"}}')
    expect(runDocumentsFromMessages(done)).toBeNull()
    const denied = del('d2', 'denied by user: 不删')
    expect(runDocumentsFromMessages(denied)?.failed).toEqual(['doc_A'])
    // PR-Daemon #2026 ①: a file name refused before any card, then the id
    // (with or without a get between), or a refusal then an approval of
    // the same id: the delete went through, nothing reads as unchanged.
    const refusedPreCard = del(
      'd3',
      'tool error: invalid: documents.delete: the argument "document_id" is not in the form it needs (its id); call it again with such a value',
      '合同.pdf',
    )
    const get: TrajectoryMessage[] = [
      ask('g', 'documents.get', { document_id: '合同.pdf' }),
      answer('g', '{"kind":"completed","payload":{"document_id":"doc_A"}}'),
    ]
    for (const between of [[], get]) {
      expect(runDocumentsFromMessages([...refusedPreCard, ...between, ...done])).toBeNull()
    }
    expect(runDocumentsFromMessages([...denied, ...done])).toBeNull()
    // An approved delete the kernel could not run afterwards still counts.
    expect(runDocumentsFromMessages(del('d4', 'tool error: invalid: unknown tool: documents.delete'))?.failed).toEqual(['doc_A'])
  })
})

describe('L6-F5: a write saved as a new version (port)', () => {
  it('is made, not unchanged, and an earlier denied try at it is settled', () => {
    const saved = '{"kind":"completed","payload":{"document_id":"doc_X","title":"合同.docx","revision":2,"previous_revision":1,"committed":true,"saved_as":"new_revision","source_document_id":"doc_X"}}'
    const run = [
      ask('a', 'documents.patch', { document_id: '合同.docx' }),
      answer('a', 'denied by policy: denied by user: 不对'),
      ask('b', 'documents.patch', { document_id: '合同.docx' }),
      answer('b', saved),
    ]
    expect(runDocumentsFromMessages(run)).toEqual({
      attempted: true,
      jobs: [],
      failed: [],
      revisions: [{ document_id: 'doc_X', title: '合同.docx', revision: 2 }],
    })
    // Without any, the key is left out, as the daemon's answer did.
    const none = runDocumentsFromMessages([
      ask('b', 'documents.patch'),
      answer('b', 'denied by policy: denied by user: 【未完成】…'),
    ])
    expect(none).toEqual({ attempted: true, jobs: [], failed: [] })
    expect(none && 'revisions' in none).toBe(false)
    // A call with no result at all asked for nothing.
    expect(runDocumentsFromMessages([to('c', 'doc_Y')])).toBeNull()
  })

  it('PR-Daemon #2034 Medium: a save whose content equals the head wrote nothing', () => {
    const same = '{"kind":"completed","payload":{"document_id":"doc_X","title":"合同.docx","revision":1,"previous_revision":1,"committed":false,"saved_as":"new_revision","source_document_id":"doc_X"}}'
    const got = runDocumentsFromMessages([
      ask('a', 'documents.fill', { document_id: 'doc_X' }),
      answer('a', same),
    ])
    expect(got?.attempted).toBe(true)
    expect(got?.jobs).toEqual([])
    expect(got?.revisions).toBeUndefined()
  })
})

describe('runDocumentsOfRun: an unread trajectory is unknown, not "wrote nothing"', () => {
  const wrote = [
    ask('b', 'documents.fill', '{}'),
    answer('b', job),
  ]
  const proxyOf = (answers: Array<{ ok: boolean; status: number; data: unknown } | 'throw'>) => {
    let i = 0
    return vi.fn(async () => {
      const next = answers[Math.min(i, answers.length - 1)]!
      i += 1
      if (next === 'throw') throw new Error('trajectory down')
      return next
    })
  }

  it('returns the writes when the first read fails and the second succeeds', async () => {
    const proxy = proxyOf([
      { ok: false, status: 500, data: null },
      { ok: true, status: 200, data: { messages: wrote } },
    ])
    await expect(runDocumentsOfRun(proxy as unknown as Window['agent24']['backendProxy'], 'run_1')).resolves.toEqual({ attempted: true, jobs: ['job_1'], failed: [] })
    expect(proxy).toHaveBeenCalledTimes(2)
  })

  it('returns undefined when both reads fail (thrown, then payload_too_large)', async () => {
    const proxy = proxyOf([
      'throw',
      { ok: false, status: 413, data: { error: { code: 'payload_too_large', message: 'too big' } } },
    ])
    await expect(runDocumentsOfRun(proxy as unknown as Window['agent24']['backendProxy'], 'run_1')).resolves.toBeUndefined()
    expect(proxy).toHaveBeenCalledTimes(2)
  })
})
