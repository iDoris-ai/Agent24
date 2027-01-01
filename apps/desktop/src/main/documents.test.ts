// documentsCall runs `agent24-documents-client request` (documents-cli.ts): which
// operations are allowed, and how each maps to its route, is the CLI's,
// tested in rust/crates/agent24-documents-client (ops). The bridge itself is
// tested through importFile in documents-import.test.ts.

import { EventEmitter } from 'node:events'
import { PassThrough } from 'node:stream'
import type { ChildProcess } from 'node:child_process'
import { describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest, BackendProxyResponse } from '../shared/ipc-types'
import { resolveCliBinary } from './backend-manager'
import { documentsCall, documentsEvent } from './documents'
import { cliBinary, type Spawner } from './documents-cli'
import type { DelegationDeps } from './module-delegation'

const DOC = 'doc_01K74Z3QJ8V5N2W9RTX6YB4MCD'
const JOB = 'job_01K75A0B1C2D3E4F5G6H7J8K9M'
const EP = { port: 4321, token: 'tok-secret' }

/** A CLI that answers one result line once its stdin is read. */
function fakeCli(result: object) {
  const calls: { bin: string; args: string[]; stdin: string }[] = []
  const spawn: Spawner = (bin, args) => {
    const call = { bin, args, stdin: '' }
    calls.push(call)
    const child = new EventEmitter() as ChildProcess & EventEmitter
    const stdin = new PassThrough()
    const stdout = new PassThrough()
    Object.assign(child, { stdin, stdout, stderr: new PassThrough(), kill: () => true })
    stdin.on('data', (c: Buffer) => (call.stdin += c.toString()))
    stdin.on('end', () => {
      stdout.end(`${JSON.stringify({ type: 'result', ...result })}\n`)
      stdout.on('end', () => setImmediate(() => child.emit('close', 0)))
    })
    return child
  }
  return { spawn, calls }
}

describe('documentsCall', () => {
  it('uses the bundled client or its own override, independent of the CLI', () => {
    vi.stubEnv('AGENT24_CLI_BIN', '/other/agent24')
    vi.stubEnv('AGENT24_DOCUMENTS_CLIENT_BIN', '')
    vi.stubGlobal('process', { ...process, resourcesPath: '/app' })
    try {
      expect(cliBinary()).toMatch(/backend[\\/]agent24-documents-client(?:\.exe)?$/)
      vi.stubEnv('AGENT24_DOCUMENTS_CLIENT_BIN', '/custom/client')
      expect(cliBinary()).toBe('/custom/client')
      expect(resolveCliBinary()).toBe('/other/agent24')
      vi.stubEnv('AGENT24_CLI_BIN', '')
      expect(resolveCliBinary()).toMatch(/backend[\\/]agent24(?:\.exe)?$/)
    } finally {
      vi.unstubAllGlobals()
      vi.unstubAllEnvs()
    }
  })

  it('runs `agent24-documents-client request` with the endpoint, token and request on stdin', async () => {
    const data = { documents: [], next_cursor: null }
    const cli = fakeCli({ ok: true, status: 200, data })
    const req = { op: 'list', cursor: 'ab12', limit: 20 }
    expect(await documentsCall(req, () => EP, cli.spawn, '/app/agent24-documents-client')).toEqual({ ok: true, status: 200, data })
    expect(cli.calls.map(({ bin, args }) => ({ bin, args }))).toEqual([
      { bin: '/app/agent24-documents-client', args: ['request', '--host-stdin', '--json'] },
    ])
    expect(JSON.parse(cli.calls[0]!.stdin)).toEqual({ base: 'http://127.0.0.1:4321', token: 'tok-secret', request: req })
  })

  it("gives the CLI's answer as it is, a refusal included", async () => {
    const error = { code: 'invalid_request', message: 'not an allowed documents operation' }
    const cli = fakeCli({ ok: false, status: 400, error })
    const res = await documentsCall({ op: 'get', documentId: '../../runs' }, () => EP, cli.spawn, 'agent24-documents-client')
    expect(res).toEqual({ ok: false, status: 400, error })
    const job = { job_id: JOB, kind: 'import', status: 'cancelling' }
    const cancel = fakeCli({ ok: true, status: 202, data: job })
    expect(await documentsCall({ op: 'cancelJob', jobId: JOB }, () => EP, cancel.spawn, 'agent24-documents-client')).toEqual({
      ok: true,
      status: 202,
      data: job,
    })
  })

  it('no daemon yet is backend_not_ready, and the CLI is not run', async () => {
    const cli = fakeCli({ ok: true, status: 200, data: {} })
    const res = await documentsCall({ op: 'get', documentId: DOC }, () => null, cli.spawn, 'agent24-documents-client')
    expect(res).toEqual({ ok: false, status: 503, error: { code: 'backend_not_ready', message: 'Backend daemon has not announced readiness yet' } })
    expect(cli.calls).toEqual([])
  })

  it('a request that is not JSON is refused in main, and the CLI is not run', async () => {
    const cli = fakeCli({ ok: true, status: 200, data: {} })
    for (const req of [undefined, { op: 'list', limit: 1n }, () => 'list']) {
      const res = await documentsCall(req, () => EP, cli.spawn, 'agent24-documents-client')
      expect(res).toEqual({ ok: false, status: 400, error: { code: 'invalid_request', message: 'not an allowed documents operation' } })
    }
    expect(cli.calls).toEqual([])
  })

  it('delegates the module that owns /api/v1/documents and runs the CLI once more', async () => {
    const lines = [
      { ok: false, status: 403, error: { code: 'module_delegation_required', message: 'Module surface requires delegation' } },
      { ok: true, status: 201, data: { job_id: JOB, kind: 'import', status: 'queued' } },
    ]
    let n = 0
    const calls: string[] = []
    const spawn: Spawner = (bin, args) => {
      calls.push(args.join(' '))
      const result = lines[n] ?? lines[lines.length - 1]
      n += 1
      return scripted(result)(bin, args)
    }
    const sent: BackendProxyRequest[] = []
    const delegation = scriptedDelegation(sent)
    const res = await documentsCall({ op: 'import' }, () => EP, spawn, 'agent24-documents-client', delegation)
    expect(res).toEqual({ ok: true, status: 201, data: lines[1]!.data })
    expect(calls).toHaveLength(2)
    expect(sent.map((r) => `${r.method} ${r.path}`)).toEqual([
      'GET /api/v1/os',
      'POST /api/v1/os/docmod/delegation',
    ])
  })

  it('returns the refusal and does not run the CLI again', async () => {
    let n = 0
    const spawn: Spawner = (bin, args) => {
      n += 1
      return scripted({ ok: false, status: 403, error: { code: 'module_delegation_required', message: 'Module surface requires delegation' } })(bin, args)
    }
    const delegation: DelegationDeps = {
      connection: () => ({ port: 1, authHeaders: { Authorization: 'Bearer t' } }),
      elevation: () => null,
      send: vi.fn(async (_endpoint, req: BackendProxyRequest) => {
        if (req.path === '/api/v1/os') {
          return { ok: true, status: 200, data: { modules: [{ name: 'docmod', namespace: '/api/v1/documents' }] } }
        }
        return { ok: false, status: 403, data: { error: { code: 'presence_denied', message: 'The action was not confirmed' } } }
      }),
    }
    const res = await documentsCall({ op: 'import' }, () => EP, spawn, 'agent24-documents-client', delegation)
    expect(n).toBe(1)
    expect(res).toEqual({ ok: false, status: 403, error: { code: 'presence_denied', message: 'The action was not confirmed' } })
  })
})

function scripted(result: object): Spawner {
  return () => {
    const child = new EventEmitter() as ChildProcess & EventEmitter
    const stdin = new PassThrough()
    const stdout = new PassThrough()
    Object.assign(child, { stdin, stdout, stderr: new PassThrough(), kill: () => true })
    stdin.on('data', () => {})
    stdin.on('end', () => {
      stdout.end(`${JSON.stringify({ type: 'result', ...result })}\n`)
      stdout.on('end', () => setImmediate(() => child.emit('close', 0)))
    })
    return child
  }
}

function scriptedDelegation(sent: BackendProxyRequest[]): DelegationDeps {
  return {
    connection: () => ({ port: 1, authHeaders: { Authorization: 'Bearer t' } }),
    elevation: () => null,
    send: vi.fn(async (_endpoint, req: BackendProxyRequest): Promise<BackendProxyResponse> => {
      sent.push(req)
      if (req.method === 'GET') {
        return { ok: true, status: 200, data: { modules: [{ name: 'docmod', namespace: '/api/v1/documents' }] } }
      }
      return { ok: true, status: 200, data: { delegated: true } }
    }),
  }
}

describe('documentsEvent', () => {
  const ev = (module: string, kind: string, payload: Record<string, unknown>) => ({ module, kind, payload })

  it('passes the Documenting OS\'s known events on', () => {
    for (const [kind, payload] of [
      ['job.finished', { job_id: JOB, status: 'succeeded' }],
      ['job.progress', { job_id: JOB }],
      ['document.imported', { document_id: DOC, job_id: JOB, revision: 1 }],
      ['revision.committed', { document_id: DOC, revision: 2 }],
    ] as const) {
      expect(documentsEvent(ev('documents', kind, payload))).toEqual({ kind, payload })
    }
  })

  it('drops another module\'s event, an unknown kind, and one without a well-formed id', () => {
    expect(documentsEvent(ev('agentear', 'job.finished', { job_id: JOB }))).toBeNull()
    expect(documentsEvent(ev('documents', 'document.deleted', { document_id: DOC }))).toBeNull()
    expect(documentsEvent(ev('documents', 'job.finished', { job_id: 'job_x' }))).toBeNull()
    expect(documentsEvent(ev('documents', 'job.finished', { document_id: DOC }))).toBeNull()
    expect(documentsEvent(ev('documents', 'document.imported', { job_id: JOB }))).toBeNull()
  })
})
