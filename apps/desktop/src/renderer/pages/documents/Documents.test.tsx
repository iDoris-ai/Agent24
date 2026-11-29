// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import DocumentsPage from './Documents'
import { readableSize } from './DocumentDetail'
import { cancelImport, getImportState, resetImportStore } from './importStore'
import { setLocale } from '../../i18n'

const doc = (n: number) => ({
  document_id: `doc_01K74Z3QJ8V5N2W9RTX6YB4M${String(n).padStart(2, '0')}`,
  title: `通告 ${n}`,
  media_type: 'application/pdf',
  head_revision: 1,
  created_at: '2026-10-08T09:00:00.000Z',
  updated_at: '2026-10-08T09:00:00.000Z',
})
const job = (status: string, error: unknown = null) => ({
  job_id: 'job_01K75A0B1C2D3E4F5G6H7J8K9M',
  kind: 'import',
  status,
  attempt: 1,
  error,
  result: null,
  created_at: '2026-10-08T09:00:00.000Z',
  updated_at: '2026-10-08T09:00:00.000Z',
})
type Res = { ok: boolean; status: number; data?: unknown; error?: unknown }
const ok = (data: unknown): Promise<Res> => Promise.resolve({ ok: true, status: 200, data })
const err = (status: number, code: string, message: string, details?: unknown): Promise<Res> =>
  Promise.resolve({ ok: false, status, error: { code, message, ...(details ? { details } : {}) } })
const IMPORT = { name: '导入文件' }

interface Mock {
  request: ReturnType<typeof vi.fn>
  importFile: ReturnType<typeof vi.fn>
  progress: ((p: { sent: number; total: number }) => void) | null
  event: ((e: { kind: string; payload: Record<string, unknown> }) => void) | null
}

/** `list` answers from `lists` in turn (the last one repeats); `job` from `jobs`. */
function mount(opts: { lists?: Array<() => Promise<Res>>; jobs?: Array<() => Promise<Res>>; capabilities?: () => Promise<Res>; moduleStatus?: () => Promise<{ bundled: boolean; installed: boolean; externalDaemon: boolean; turnedOff?: boolean }>; agentAccess?: ReturnType<typeof vi.fn> }): Mock {
  const lists = [...(opts.lists ?? [() => ok({ documents: [], next_cursor: null })])]
  const jobs = [...(opts.jobs ?? [])]
  const m: Mock = { request: vi.fn(), importFile: vi.fn(() => Promise.resolve(null)), progress: null, event: null }
  m.request.mockImplementation((req: { op: string }) => {
    if (req.op === 'capabilities') return (opts.capabilities ?? (() => ok({ storage: { state: 'ready' } })))()
    if (req.op === 'list') return (lists.length > 1 ? lists.shift()! : lists[0]!)()
    if (req.op === 'job') return jobs.shift()!()
    return err(400, 'invalid_request', 'unexpected')
  })
  // No backendProxy at all: the page must not need it (README §10.3).
  window.agent24 = {
    documents: {
      request: m.request,
      importFile: m.importFile,
      ...(opts.moduleStatus ? { moduleStatus: opts.moduleStatus } : {}),
      ...(opts.agentAccess ? { agentAccess: opts.agentAccess } : {}),
      onImportProgress: (cb: Mock['progress']) => {
        m.progress = cb
        return () => {
          m.progress = null
        }
      },
      onEvent: (cb: Mock['event']) => {
        m.event = cb
        return () => {
          m.event = null
        }
      },
    },
  } as never
  return m
}

const page = (docs: number[], next: string | null = null) => () =>
  ok({ documents: docs.map(doc), next_cursor: next })

beforeEach(() => {
  resetImportStore()
  vi.useFakeTimers({ shouldAdvanceTime: true })
})
afterEach(() => {
  vi.useRealTimers()
})

const tick = (ms: number) => act(async () => {
  await vi.advanceTimersByTimeAsync(ms)
})

it('renders the English documents title by default', () => {
  mount({})
  render(<DocumentsPage />)
  expect(screen.getByRole('heading', { name: 'Documents' })).toBeInTheDocument()
  expect(screen.queryByRole('switch', { name: 'Allow Agent to use documents' })).not.toBeInTheDocument()
})

describe('DocumentsPage: Agent access', () => {
  beforeEach(() => { setLocale('zh') })
  it('shows the grant button and turns it on', async () => {
    const until = '2026-12-18T00:00:00.000Z'
    const agentAccess = vi.fn(async (action: string) => {
      if (action === 'enable') return { enabled: true, until, ok: true }
      return { enabled: false, until: null }
    })
    mount({ agentAccess })
    render(<DocumentsPage />)
    await waitFor(() => expect(agentAccess).toHaveBeenCalledWith('state'))
    const toggle = screen.getByRole('switch', { name: '允许 Agent 使用文档' })
    expect(toggle).toHaveAttribute('aria-checked', 'false')
    fireEvent.click(toggle)
    await waitFor(() => expect(agentAccess).toHaveBeenCalledWith('enable'))
    expect(await screen.findByText(/Agent 可使用文档（到 .*）/)).toBeInTheDocument()
    expect(toggle).toHaveAttribute('aria-checked', 'true')
  })
})

describe('DocumentsPage: the list', () => {
  beforeEach(() => { setLocale('zh') })
  it('lists documents and loads the next page once, however often it is clicked', async () => {
    let release: () => void = () => {}
    const m = mount({
      lists: [page([1, 2], 'ab12'), () => new Promise((r) => (release = () => r({ ok: true, status: 200, data: { documents: [doc(3)], next_cursor: null } })))],
    })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByText('通告 2')).toBeInTheDocument())
    expect(screen.getByRole('heading', { name: '文档' })).toBeInTheDocument()
    expect(screen.getByText('本地单用户：文档只保存在这台电脑上。')).toBeInTheDocument()
    const more = screen.getByRole('button', { name: '加载更多' })
    fireEvent.click(more)
    fireEvent.click(more)
    expect(more).toBeDisabled()
    await act(async () => release())
    await waitFor(() => expect(screen.getByText('通告 3')).toBeInTheDocument())
    expect(m.request.mock.calls.filter(([r]) => r.op === 'list' && r.cursor === 'ab12')).toHaveLength(1)
    expect(screen.getAllByText(/^通告 \d$/)).toHaveLength(3)
    expect(screen.queryByRole('button', { name: '加载更多' })).not.toBeInTheDocument()
  })

  it('says when storage is unavailable, with the cause, apart from the list', async () => {
    mount({ capabilities: () => err(503, 'storage_unavailable', 'storage is not available', { retryable: true, cause: 'locked' }) })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：locked'))
    expect(screen.getByText('还没有文档。')).toBeInTheDocument()
  })

  it('a list that loads again does not take away the storage note (only a turned-off one)', async () => {
    const m = mount({ capabilities: () => err(503, 'storage_unavailable', 'storage is not available', { retryable: true, cause: 'locked' }) })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：locked'))
    act(() => m.event?.({ kind: 'document.imported', payload: { document_id: doc(1).document_id } }))
    await waitFor(() => expect(m.request.mock.calls.filter(([r]) => (r as { op: string }).op === 'list')).toHaveLength(2))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：locked'))
  })

  it('module not installed (no v1 route): neutral note with install guide, import disabled, no red alert', async () => {
    const noRoute = () => err(404, 'not_found', 'No v1 route')
    mount({ capabilities: noRoute, lists: [noRoute] })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块未安装')).toBeInTheDocument()
    expect(screen.getByText(/agent24-documents\/README\.md/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: IMPORT.name })).toBeDisabled()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.queryByText(/No v1 route/)).toBeNull()
  })

  it('module installed on disk but the daemon is external: says to restart it with the CLI', async () => {
    const noRoute = () => err(404, 'not_found', 'No v1 route')
    const moduleStatus = vi.fn(() => Promise.resolve({ bundled: true, installed: true, externalDaemon: true }))
    mount({ capabilities: noRoute, lists: [noRoute], moduleStatus })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已安装，重启 daemon 后生效')).toBeInTheDocument()
    expect(screen.getByText('agent24 daemon stop && agent24 daemon start')).toBeInTheDocument()
    expect(screen.queryByText('文档模块未安装')).toBeNull()
    expect(screen.getByRole('button', { name: IMPORT.name })).toBeDisabled()
  })

  it('installed on disk, daemon started by the app: says to restart it from the menu bar', async () => {
    const noRoute = () => err(404, 'not_found', 'No v1 route')
    const moduleStatus = vi.fn(() => Promise.resolve({ bundled: true, installed: true, externalDaemon: false }))
    mount({ capabilities: noRoute, lists: [noRoute], moduleStatus })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已安装，重启 daemon 后生效')).toBeInTheDocument()
    expect(screen.getByText('在菜单栏图标里选「重启 daemon」。')).toBeInTheDocument()
    expect(screen.queryByText('agent24 daemon stop && agent24 daemon start')).toBeNull()
  })

  it('T1-2: not installed but the app carries it: points to the Modules page, no hand install', async () => {
    const noRoute = () => err(404, 'not_found', 'No v1 route')
    const moduleStatus = vi.fn(() => Promise.resolve({ bundled: true, installed: false, externalDaemon: false }))
    mount({ capabilities: noRoute, lists: [noRoute], moduleStatus })
    render(<DocumentsPage />)
    expect(await screen.findByText('到「模块管理」页安装（Agent24 自带这个模块），装好后重启 daemon。')).toBeInTheDocument()
    expect(screen.getByText('文档模块未安装')).toBeInTheDocument()
    expect(screen.queryByText(/agent24-documents\/README\.md/)).toBeNull()
    expect(screen.queryByText('文档模块已安装，重启 daemon 后生效')).toBeNull()
  })

  it('T1-2: turned off (503 module_disabled): says so and where to turn it on, once, not as not-installed', async () => {
    const off = () => err(503, 'module_disabled', 'module documents is disabled')
    mount({ capabilities: off, lists: [off] })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    expect(screen.queryByText('文档模块未安装')).toBeNull()
    expect(screen.queryByText(/module documents is disabled/)).toBeNull()
  })

  it('T1-2: turned off while the daemon runs (503 module_stopping, os.json says off): the same notice, no raw error', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    mount({
      capabilities: stopping,
      lists: [stopping],
      moduleStatus: () => Promise.resolve({ bundled: true, installed: true, externalDaemon: false, turnedOff: true }),
    })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    await waitFor(() => expect(screen.getAllByRole('alert')).toHaveLength(1))
    expect(screen.queryByText(/will not restart on its own/)).toBeNull()
    expect(screen.queryByText('文档模块未安装')).toBeNull()
  })

  it('T1-2: turned off after capabilities answered (only the list says module_stopping): the notice still shows', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    mount({
      lists: [stopping],
      moduleStatus: () => Promise.resolve({ bundled: true, installed: true, externalDaemon: false, turnedOff: true }),
    })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    expect(screen.queryByText(/will not restart on its own/)).toBeNull()
  })

  it('T1-2: the turned-off notice goes once the list is served again', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    const m = mount({
      lists: [stopping, () => ok({ documents: [doc(1)], next_cursor: null })],
      moduleStatus: () => Promise.resolve({ bundled: true, installed: true, externalDaemon: false, turnedOff: true }),
    })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    act(() => m.event?.({ kind: 'document.imported', payload: { document_id: doc(1).document_id } }))
    await waitFor(() => expect(screen.queryByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeNull())
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('T1-2: a slow capabilities reply from before the module was turned off does not take the notice away', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    let answerCaps: (r: Res) => void = () => {}
    mount({
      capabilities: () => new Promise<Res>((r) => { answerCaps = r }),
      lists: [stopping],
      moduleStatus: () => Promise.resolve({ bundled: true, installed: true, externalDaemon: false, turnedOff: true }),
    })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    await act(async () => answerCaps({ ok: true, status: 200, data: { storage: { state: 'ready' } } }))
    expect(screen.getByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
  })

  it('T1-2: a slow "turned off" for capabilities does not bring the notice back after a newer list was served', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    const statusFor = { bundled: true, installed: true, externalDaemon: false, turnedOff: true }
    let answerCapsStatus: (s: typeof statusFor) => void = () => {}
    let calls = 0
    const m = mount({
      capabilities: stopping,
      lists: [stopping, () => ok({ documents: [doc(1)], next_cursor: null })],
      // The first ask is the capabilities reply's (its effect runs first); it is held back.
      moduleStatus: () => (++calls === 1 ? new Promise((r) => { answerCapsStatus = r }) : Promise.resolve(statusFor)),
    })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    act(() => m.event?.({ kind: 'document.imported', payload: { document_id: doc(1).document_id } }))
    await waitFor(() => expect(screen.queryByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeNull())
    await act(async () => answerCapsStatus(statusFor))
    expect(screen.queryByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeNull()
  })

  it('T1-2: capabilities alone saying "turned off" is enough (the list failed some other way)', async () => {
    mount({ capabilities: () => err(503, 'module_disabled', 'module documents is disabled'), lists: [() => err(500, 'internal', 'list exploded')] })
    render(<DocumentsPage />)
    expect(await screen.findByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeInTheDocument()
    expect(screen.getByText(/list exploded/)).toBeInTheDocument()
  })

  it('module_stopping while os.json says on (a crash): the raw error stays, no turned-off notice', async () => {
    const stopping = () => err(503, 'module_stopping', 'this run has stopped and will not restart on its own')
    mount({
      capabilities: stopping,
      lists: [stopping],
      moduleStatus: () => Promise.resolve({ bundled: true, installed: true, externalDaemon: false, turnedOff: false }),
    })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getAllByText(/will not restart on its own/)).toHaveLength(2))
    expect(screen.queryByText('文档模块已停用。到「模块管理」页启用后即可使用。')).toBeNull()
  })

  it('capabilities says no route but the list has a real error: the error is still shown', async () => {
    mount({ capabilities: () => err(404, 'not_found', 'No v1 route'), lists: [() => err(500, 'internal', 'list exploded')] })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('list exploded'))
    expect(screen.getByText('文档模块未安装')).toBeInTheDocument()
  })

  it('a real list error (500) is still shown as an alert and import stays enabled', async () => {
    mount({ lists: [() => err(500, 'internal', 'boom')] })
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('boom'))
    expect(screen.queryByText('文档模块未安装')).toBeNull()
    expect(screen.getByRole('button', { name: IMPORT.name })).toBeEnabled()
  })

  it('a page from before a reload is dropped, not mixed into the new list', async () => {
    let releaseOld: () => void = () => {}
    mount({
      lists: [
        page([1], 'ab12'),
        () => new Promise((r) => (releaseOld = () => r({ ok: true, status: 200, data: { documents: [doc(5)], next_cursor: null } }))),
        page([9, 1]),
      ],
      jobs: [() => ok(job('succeeded'))],
    })
    const m = window.agent24.documents as unknown as Mock
    ;(m.importFile as ReturnType<typeof vi.fn>).mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByText('通告 1')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: '加载更多' })) // stays pending
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100) // the import succeeds and the list reloads
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
    await act(async () => releaseOld())
    expect(screen.queryByText('通告 5')).not.toBeInTheDocument()
  })

  it('no paging while the list reloads: an old cursor never continues the new list', async () => {
    let releaseNew: () => void = () => {}
    mount({
      lists: [
        page([2, 1], 'c1'),
        () => new Promise((r) => (releaseNew = () => r({ ok: true, status: 200, data: { documents: [doc(9), doc(2)], next_cursor: 'c2' } }))),
        page([0]),
      ],
      jobs: [() => ok(job('succeeded'))],
    })
    const m = window.agent24.documents as unknown as Mock
    ;(m.importFile as ReturnType<typeof vi.fn>).mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByRole('button', { name: '加载更多' })).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100) // the import succeeds; the reload is pending
    await waitFor(() => expect(m.request.mock.calls.filter(([r]) => r.op === 'list')).toHaveLength(2))
    expect(screen.queryByRole('button', { name: '加载更多' })).not.toBeInTheDocument()
    await act(async () => releaseNew())
    fireEvent.click(screen.getByRole('button', { name: '加载更多' }))
    await waitFor(() => expect(screen.getByText('通告 0')).toBeInTheDocument())
    const cursors = m.request.mock.calls.filter(([r]) => r.op === 'list').map(([r]) => r.cursor)
    expect(cursors).toEqual([undefined, undefined, 'c2'])
  })
})

describe('DocumentsPage: importing', () => {
  beforeEach(() => { setLocale('zh') })
  it('shows progress, follows the job to the end, then shows the new list', async () => {
    const m = mount({ lists: [page([]), page([9])], jobs: [() => ok(job('running')), () => ok(job('succeeded'))] })
    let resolveImport: (v: unknown) => void = () => {}
    m.importFile.mockImplementation(() => new Promise((r) => (resolveImport = r)))
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByText('还没有文档。')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', IMPORT))
    expect(screen.getByRole('button', IMPORT)).toBeDisabled()
    act(() => m.progress?.({ sent: 50, total: 200 }))
    expect(screen.getByText('上传 25%')).toBeInTheDocument()
    await act(async () => resolveImport({ ok: true, status: 202, data: job('queued') }))
    expect(screen.getByText('排队中')).toBeInTheDocument()
    await tick(2100)
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
    expect(screen.getByText('已导入')).toBeInTheDocument()
    expect(m.request.mock.calls.filter(([r]) => r.op === 'job')).toHaveLength(2)
    expect(screen.getByRole('button', IMPORT)).not.toBeDisabled()
  })

  it('keeps following through transient read errors, and stops on a definite one', async () => {
    const m = mount({
      lists: [page([]), page([9])],
      jobs: [() => err(503, 'backend_unreachable', 'down'), () => err(504, 'backend_timeout', 'slow'), () => ok(job('succeeded'))],
    })
    m.importFile.mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100 + 2100 + 4100)
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    // A job the OS no longer knows: no more polling, and it says so.
    m.request.mockImplementation((req: { op: string }) =>
      req.op === 'job' ? err(404, 'not_found', 'no such job') : ok({ documents: [], next_cursor: null }),
    )
    m.importFile.mockImplementation(() => ok(job('queued')))
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('no such job（not_found）'))
    const reads = m.request.mock.calls.filter(([r]) => r.op === 'job').length
    await tick(5000)
    expect(m.request.mock.calls.filter(([r]) => r.op === 'job').length).toBe(reads)
  })

  it('a read error the OS says is not retryable stops following and says why', async () => {
    const m = mount({
      jobs: [() => err(503, 'storage_unavailable', 'storage is not available', { retryable: false, cause: 'corrupt' })],
    })
    m.importFile.mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：corrupt'))
    await tick(20_000)
    expect(m.request.mock.calls.filter(([r]) => r.op === 'job')).toHaveLength(1)
    expect(screen.getByRole('button', IMPORT)).not.toBeDisabled()
  })

  it('an import goes on while the page is away, and is shown on return', async () => {
    const m = mount({ lists: [page([]), page([9])], jobs: [() => ok(job('succeeded'))] })
    m.importFile.mockImplementation(() => ok(job('queued')))
    const first = render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await waitFor(() => expect(getImportState().job?.status).toBe('queued'))
    first.unmount()
    await tick(1100)
    expect(getImportState().job?.status).toBe('succeeded')
    render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
    expect(screen.getByText('已导入')).toBeInTheDocument()
  })

  it('a new import clears the last one; a refused import and a failed job say why', async () => {
    const m = mount({ lists: [page([]), page([9])], jobs: [() => ok(job('succeeded'))] })
    m.importFile.mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
    m.importFile.mockImplementation(() => Promise.resolve(null)) // the dialog is cancelled
    fireEvent.click(screen.getByRole('button', IMPORT))
    await waitFor(() => expect(screen.queryByText('已导入')).not.toBeInTheDocument())
    m.importFile.mockImplementation(() => err(400, 'file_unreadable', 'the file could not be read'))
    fireEvent.click(screen.getByRole('button', IMPORT))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('the file could not be read（file_unreadable）'))
    m.importFile.mockImplementation(() => ok(job('queued')))
    m.request.mockImplementation((req: { op: string }) =>
      req.op === 'job'
        ? ok(job('failed', { code: 'unsupported_format', message: '不支持这种格式' }))
        : ok({ documents: [], next_cursor: null }),
    )
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('导入失败：不支持这种格式')).toBeInTheDocument())
  })
})

describe('DocumentsPage: cancel and retry', () => {
  beforeEach(() => { setLocale('zh') })
  const CANCEL = { name: '取消' }
  const RETRY = { name: '重试' }
  const ops = (m: Mock, op: string) => m.request.mock.calls.filter(([r]) => r.op === op)
  /** `job` reads answer from `reads` in turn (the last one repeats); `cancelJob` / `retryJob` from `acts`. */
  const bases = new WeakMap<Mock, (req: { op: string }) => Promise<Res>>()
  function answer(m: Mock, reads: Array<() => Promise<Res>>, acts: Record<string, () => Promise<Res>> = {}) {
    if (!bases.has(m)) bases.set(m, m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>)
    const base = bases.get(m)!
    m.request.mockImplementation((req: { op: string }) => {
      if (req.op === 'job') return (reads.length > 1 ? reads.shift()! : reads[0]!)()
      if (acts[req.op]) return acts[req.op]!()
      return base(req)
    })
  }
  const attempt = (status: string, n: number, error: unknown = null) => ({ ...job(status, error), attempt: n })

  it('cancels the job being followed, which ends cancelled and can then be restarted', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let ended: () => void = () => {}
    const cancelled = () => new Promise<Res>((r) => (ended = () => r({ ok: true, status: 200, data: job('cancelled', { code: 'cancelled', message: 'cancelled' }) })))
    answer(m, [() => ok(job('running')), cancelled], { cancelJob: () => ok(job('cancelling')) })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('导入中')).toBeInTheDocument())
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', CANCEL))
    void cancelImport(window.agent24.documents) // while the first is on its way
    await waitFor(() => expect(screen.getByText('取消中')).toBeInTheDocument())
    expect(ops(m, 'cancelJob')).toEqual([[{ op: 'cancelJob', jobId: job('x').job_id }]])
    expect(screen.queryByRole('button', CANCEL)).not.toBeInTheDocument()
    await act(async () => ended())
    await waitFor(() => expect(screen.getByRole('button', RETRY)).toBeInTheDocument())
    expect(screen.getByRole('button', IMPORT)).not.toBeDisabled()
  })

  it('restarts a job that failed for a passing cause and follows it again; not one the file itself fails', async () => {
    const m = mount({ lists: [page([]), page([9])] })
    m.importFile.mockImplementation(() => ok(job('queued')))
    answer(m, [() => ok(job('failed', { code: 'engine_unavailable', message: '引擎不可用' })), () => ok(attempt('succeeded', 2))], {
      retryJob: () => ok(attempt('queued', 2)),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('导入失败：引擎不可用')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', RETRY))
    await waitFor(() => expect(screen.getByText('排队中')).toBeInTheDocument())
    expect(screen.getByRole('button', IMPORT)).toBeDisabled()
    await tick(1100)
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
    expect(ops(m, 'retryJob')).toHaveLength(1)
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()

    for (const [code, message] of [['unsupported_format', '不支持这种格式'], ['not_found', '上传已过期']]) {
      answer(m, [() => ok(job('failed', { code, message }))])
      fireEvent.click(screen.getByRole('button', IMPORT))
      await tick(1100)
      await waitFor(() => expect(screen.getByText(`导入失败：${message}`)).toBeInTheDocument())
      expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()
    }
  })

  it('a retry whose answer is lost is read again a while, never sent again: a later restart is followed', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    answer(m, [() => ok(job('interrupted')), () => ok(job('interrupted')), () => ok(attempt('running', 2)), () => ok(attempt('succeeded', 2))], {
      retryJob: () => err(504, 'backend_timeout', 'slow'),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', RETRY))
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()
    await tick(1100) // the restart lands only now
    await waitFor(() => expect(screen.getByText('导入中')).toBeInTheDocument())
    await tick(1100)
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(ops(m, 'retryJob')).toHaveLength(1)
  })

  it('a lost retry answer with no restart in the window says so; a refused retry says why at once', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    answer(m, [() => ok(job('interrupted'))], { retryJob: () => err(504, 'backend_timeout', 'slow') })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', RETRY))
    await tick(5000)
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument() // still reading
    await tick(6000)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('无法确定重试是否生效，请稍后再看：slow（backend_timeout）'))
    expect(ops(m, 'retryJob')).toHaveLength(1)
    expect(ops(m, 'job')).toHaveLength(11)

    answer(m, [() => ok(job('interrupted'))], { retryJob: () => err(400, 'invalid_request', '不能重试', { retryable: false }) })
    fireEvent.click(screen.getByRole('button', RETRY))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('不能重试（invalid_request）'))
    expect(ops(m, 'job')).toHaveLength(11)
  })

  it('a cancel answer older than what was read does not take the job back', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let answered: () => void = () => {}
    answer(m, [() => ok(job('running')), () => ok(job('cancelled', { code: 'cancelled', message: 'cancelled' }))], {
      cancelJob: () => new Promise<Res>((r) => (answered = () => r({ ok: true, status: 200, data: job('cancelling') }))),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', CANCEL))
    await tick(1100) // the job is read cancelled before the cancel answers
    await waitFor(() => expect(screen.getByText(/^已取消/)).toBeInTheDocument())
    await act(async () => answered())
    expect(screen.getByText(/^已取消/)).toBeInTheDocument()
    expect(screen.getByRole('button', RETRY)).toBeInTheDocument()
  })

  it('a cancel after following stopped follows the job to its end', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    answer(m, [() => ok(job('running')), () => err(503, 'storage_unavailable', 'storage is not available', { retryable: false, cause: 'corrupt' })])
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(2200)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：corrupt'))
    let answered: () => void = () => {}
    answer(m, [() => ok(job('cancelled', { code: 'cancelled', message: 'cancelled' }))], {
      cancelJob: () => new Promise<Res>((r) => (answered = () => r({ ok: true, status: 200, data: job('cancelling') }))),
    })
    fireEvent.click(screen.getByRole('button', CANCEL))
    fireEvent.click(screen.getByRole('button', IMPORT)) // not while the cancel is on its way
    expect(m.importFile).toHaveBeenCalledTimes(1)
    await act(async () => answered())
    await waitFor(() => expect(screen.getByText('取消中')).toBeInTheDocument())
    expect(screen.getByRole('button', IMPORT)).toBeDisabled() // following again
    await tick(1100)
    await waitFor(() => expect(screen.getByText(/^已取消/)).toBeInTheDocument())
    expect(screen.getByRole('button', RETRY)).toBeInTheDocument()
  })
  it('a cancel answering after the job was read failed shows it cancelled, which can be restarted', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let answered: () => void = () => {}
    answer(m, [() => ok(job('running')), () => ok(job('failed', { code: 'unsupported_format', message: '不支持这种格式' }))], {
      cancelJob: () => new Promise<Res>((r) => (answered = () => r({ ok: true, status: 200, data: job('cancelled', { code: 'cancelled', message: 'cancelled' }) }))),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', CANCEL))
    await tick(1100) // the job is read failed before the cancel answers
    await waitFor(() => expect(screen.getByText('导入失败：不支持这种格式')).toBeInTheDocument())
    await act(async () => answered())
    expect(screen.getByText(/^已取消/)).toBeInTheDocument()
    expect(screen.getByRole('button', RETRY)).toBeInTheDocument()
    expect(ops(m, 'job')).toHaveLength(2)
  })

  it('a read older than the cancel answer does not take the job back', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let read: () => void = () => {}
    answer(m, [
      () => ok(job('running')),
      () => new Promise<Res>((r) => (read = () => r({ ok: true, status: 200, data: job('failed', { code: 'engine_unavailable', message: '引擎不可用' }) }))),
    ], { cancelJob: () => ok(job('cancelled', { code: 'cancelled', message: 'cancelled' })) })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await screen.findByRole('button', CANCEL)
    await tick(1100) // a read is on its way
    fireEvent.click(screen.getByRole('button', CANCEL))
    await waitFor(() => expect(screen.getByText(/^已取消/)).toBeInTheDocument())
    await act(async () => read())
    await tick(1100)
    expect(screen.getByText(/^已取消/)).toBeInTheDocument()
    expect(screen.getByRole('button', RETRY)).toBeInTheDocument()
    expect(ops(m, 'job')).toHaveLength(2)
  })

  it('a read sent before the cancel answered does not take the job back to running', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let read: () => void = () => {}
    answer(m, [
      () => ok(job('running')),
      () => new Promise<Res>((r) => (read = () => r({ ok: true, status: 200, data: job('running') }))),
      () => ok(job('cancelled', { code: 'cancelled', message: 'cancelled' })),
    ], { cancelJob: () => ok(job('cancelling')) })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await screen.findByRole('button', CANCEL)
    await tick(1100) // a read is on its way
    fireEvent.click(screen.getByRole('button', CANCEL))
    await waitFor(() => expect(screen.getByText('取消中')).toBeInTheDocument())
    await act(async () => read())
    expect(screen.getByText('取消中')).toBeInTheDocument()
    expect(screen.queryByRole('button', CANCEL)).not.toBeInTheDocument()
    await tick(1100)
    await waitFor(() => expect(screen.getByText(/^已取消/)).toBeInTheDocument())
  })

  it('a read of an earlier attempt does not take a restarted job back', async () => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    answer(m, [() => ok(job('interrupted')), () => ok(job('interrupted')), () => ok(attempt('succeeded', 2))], {
      retryJob: () => ok(attempt('running', 2)),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', RETRY))
    await tick(1100) // the read still shows attempt 1
    expect(screen.getByText('导入中')).toBeInTheDocument()
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()
    await tick(1100)
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
  })

  it.each([
    ['answers', (): Promise<Res> => ok(attempt('cancelled', 2, { code: 'cancelled', message: 'cancelled' }))],
    ['fails', (): Promise<Res> => err(503, 'storage_unavailable', 'storage is not available')],
  ])('a cancel that %s after another import started leaves that import shown', async (_, late) => {
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let answered: () => void = () => {}
    answer(m, [() => ok(job('interrupted')), () => ok(attempt('running', 2)), () => ok(attempt('cancelled', 2, { code: 'cancelled', message: 'cancelled' }))], {
      retryJob: () => ok(attempt('queued', 2)),
      cancelJob: () => new Promise<Res>((r) => (answered = () => r(late()))),
    })
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', RETRY))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', CANCEL))
    await tick(1100) // the retry's following ends before the cancel answers
    await waitFor(() => expect(screen.getByText(/^已取消/)).toBeInTheDocument())
    const other = (status: string) => ({ ...job(status), job_id: 'job_01K75A0B1C2D3E4F5G6H7J8K00' })
    m.importFile.mockImplementation(() => ok(other('queued')))
    answer(m, [() => ok(other('succeeded'))])
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
    await act(async () => answered())
    await tick(1100)
    expect(screen.getByText('已导入')).toBeInTheDocument()
    expect(screen.queryByRole('button', RETRY)).not.toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('an import is counted once, whether its success is first heard from a read or from a cancel', async () => {
    const lists = () => m.request.mock.calls.filter(([r]) => r.op === 'list')
    const m = mount({})
    m.importFile.mockImplementation(() => ok(job('queued')))
    let answered: () => void = () => {}
    answer(m, [() => ok(job('running')), () => ok(job('succeeded'))], {
      cancelJob: () => new Promise<Res>((r) => (answered = () => r({ ok: true, status: 200, data: job('succeeded') }))),
    })
    render(<DocumentsPage />)
    await waitFor(() => expect(lists()).toHaveLength(1))
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(1100)
    fireEvent.click(await screen.findByRole('button', CANCEL))
    await tick(1100)
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
    await waitFor(() => expect(lists()).toHaveLength(2))
    await act(async () => answered())
    await tick(1100)
    expect(lists()).toHaveLength(2)

    // Following stopped on a read error; the cancel is the first to hear of the success.
    const other = (status: string) => ({ ...job(status), job_id: 'job_01K75A0B1C2D3E4F5G6H7J8K00' })
    m.importFile.mockImplementation(() => ok(other('queued')))
    answer(m, [() => ok(other('running')), () => err(503, 'storage_unavailable', 'storage is not available', { retryable: false, cause: 'corrupt' })], {
      cancelJob: () => ok(other('succeeded')),
    })
    fireEvent.click(screen.getByRole('button', IMPORT))
    await tick(2200)
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('storage_unavailable：corrupt'))
    fireEvent.click(screen.getByRole('button', CANCEL))
    await waitFor(() => expect(screen.getByText('已导入')).toBeInTheDocument())
    await waitFor(() => expect(lists()).toHaveLength(3))
    await tick(1100)
    expect(lists()).toHaveLength(3)
  })
})

describe('DocumentsPage: a document and its text', () => {
  beforeEach(() => { setLocale('zh') })
  const detail = (n: number, size = 2048) => ({
    ...doc(n),
    head: { revision: 2, content_sha256: `sha256:${'a'.repeat(64)}`, size, media_type: 'application/pdf' },
  })
  const block = (id: string, text: string, page?: number) =>
    ({ block_id: id, text, text_sha256: `sha256:${'b'.repeat(64)}`, ...(page ? { page, geometry: { x: 0, y: 0, width: 1, height: 1 } } : {}) })
  const text = (blocks: unknown[], next: string | null = null, regions: unknown[] = []) => ({
    document_id: doc(1).document_id, revision: 2, content_sha256: `sha256:${'a'.repeat(64)}`, media_type: 'application/pdf',
    text_layer_sha256: `sha256:${'c'.repeat(64)}`, engine: { name: 'pdfkit', version: '1' },
    parse_status: regions.length ? 'partial' : 'complete', unparsed_regions: regions, blocks, next_cursor: next,
  })
  /** Answers `get` and `readText` from the queues, the rest as `mount` does. */
  function reading(m: Mock, gets: Array<() => Promise<Res>>, texts: Array<() => Promise<Res>>) {
    const base = m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>
    m.request.mockImplementation((req: { op: string }) => {
      if (req.op === 'get') return gets.shift()!()
      if (req.op === 'readText') return texts.shift()!()
      return base(req)
    })
  }
  const reads = (m: Mock) => m.request.mock.calls.filter(([r]) => r.op === 'readText').map(([r]) => r)

  it('opens a document: its details, its head revision\'s text by page, then the next page on demand', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [
      () => ok(text([block('b1', '第一段', 1), block('b2', '第二段', 1), block('b3', '第三段', 2)], 'cc01', [{ reason: 'image', page: 2 }, { reason: 'image', page: 3 }])),
      // Page 3 was cut short and is read on: its region comes again.
      () => ok(text([block('b4', '第四段', 3)], null, [{ reason: 'image', page: 3 }, { reason: 'image', page: 4 }])),
    ])
    render(<DocumentsPage />)
    const title = await screen.findByRole('button', { name: '通告 1' })
    title.focus()
    fireEvent.click(title)
    const panel = await screen.findByRole('region', { name: '文档详情' })
    expect(within(panel).getByRole('heading')).toHaveFocus()
    await waitFor(() => expect(panel).toHaveTextContent('第三段'))
    expect(panel).toHaveTextContent('PDF · 2.0 KB · 第 2 版')
    expect(screen.getByRole('note')).toHaveTextContent('部分内容未能识别（涉及 2 页）')
    expect(screen.getAllByText(/^第 \d 页$/).map((e) => e.textContent)).toEqual(['第 1 页', '第 2 页'])
    expect(reads(m)).toEqual([{ op: 'readText', documentId: doc(1).document_id, revision: 2 }])
    fireEvent.click(screen.getByRole('button', { name: '加载更多正文' }))
    await waitFor(() => expect(panel).toHaveTextContent('第四段'))
    expect(screen.getByRole('note')).toHaveTextContent('部分内容未能识别（涉及 3 页）')
    expect(reads(m)[1]).toEqual({ op: 'readText', documentId: doc(1).document_id, revision: 2, cursor: 'cc01' })
    expect(panel).toHaveTextContent('第一段')
    fireEvent.click(screen.getByRole('button', { name: '关闭' }))
    expect(screen.queryByRole('region', { name: '文档详情' })).not.toBeInTheDocument()
    expect(title).toHaveFocus()
  })

  it('the details replace the list; 「文档」 brings the list back as it was', async () => {
    const m = mount({ lists: [page([1, 2])] })
    reading(m, [() => ok(detail(2))], [() => ok(text([block('b1', '第一段', 1)]))])
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('checkbox', { name: '选中「通告 1」用于合并' }))
    const title = screen.getByRole('button', { name: '通告 2' })
    title.focus()
    fireEvent.click(title)
    await screen.findByRole('region', { name: '文档详情' })
    expect(screen.queryByRole('heading', { level: 1 })).toBeNull()
    expect(screen.queryByRole('button', { name: '通告 1' })).toBeNull()
    expect(within(screen.getByRole('navigation')).getByText('通告 2')).toBeInTheDocument()
    fireEvent.click(within(screen.getByRole('navigation')).getByRole('button', { name: '文档' }))
    expect(screen.queryByRole('region', { name: '文档详情' })).toBeNull()
    expect(screen.getByRole('checkbox', { name: '选中「通告 1」用于合并' })).toBeChecked()
    expect(title).toHaveFocus()
  })

  it('closing a document whose row a reload took away gives focus to the page\'s title', async () => {
    // Document 2 is on the second page; the reload after an import shows a first page without it.
    const m = mount({ lists: [page([1], 'c1'), page([2]), page([3])] })
    reading(m, [() => ok(detail(2))], [() => ok(text([block('b1', '第一段', 1)]))])
    render(<DocumentsPage />)
    await screen.findByRole('button', { name: '通告 1' })
    fireEvent.click(screen.getByRole('button', { name: '加载更多' }))
    const title = await screen.findByRole('button', { name: '通告 2' })
    fireEvent.click(title)
    await screen.findByRole('region', { name: '文档详情' })
    act(() => m.event?.({ kind: 'document.imported', payload: { document_id: doc(3).document_id } }))
    await waitFor(() => expect(screen.getByText('通告 3')).toBeInTheDocument())
    expect(title).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '关闭' }))
    expect(screen.getByRole('heading', { level: 1 })).toHaveFocus()
  })

  it('a next page read after a failed one clears what the failure said', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [
      () => ok(text([block('b1', '第一段', 1)], 'cc01')),
      () => err(503, 'engine_unavailable', '引擎忙'),
      () => ok(text([block('b2', '第二段', 2)])),
    ])
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    fireEvent.click(await screen.findByRole('button', { name: '加载更多正文' }))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('引擎忙（engine_unavailable）'))
    fireEvent.click(screen.getByRole('button', { name: '加载更多正文' }))
    await waitFor(() => expect(screen.getByText('第二段')).toBeInTheDocument())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(reads(m)[2]).toMatchObject({ cursor: 'cc01' })
  })

  it('no text on a page read is not "no text": more may follow, or the pages were not parsed', async () => {
    const m = mount({ lists: [page([1, 2])] })
    reading(m, [() => ok(detail(1)), () => ok(detail(2))], [
      () => ok(text([], 'cc01')),
      () => ok(text([], null, [{ reason: 'image', page: 1 }])),
    ])
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await screen.findByRole('button', { name: '加载更多正文' })
    expect(screen.queryByText('这份文档没有读出文字。')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '文档' })) // the details are their own page: back to the list first
    fireEvent.click(screen.getByRole('button', { name: '通告 2' }))
    await waitFor(() => expect(screen.getByRole('note')).toHaveTextContent('涉及 1 页'))
    expect(screen.queryByText('这份文档没有读出文字。')).not.toBeInTheDocument()
  })

  it('a reply for a document no longer open is dropped', async () => {
    const m = mount({ lists: [page([1, 2])] })
    let late: () => void = () => {}
    reading(m, [() => ok(detail(1)), () => ok(detail(2))], [
      () => new Promise((r) => (late = () => r({ ok: true, status: 200, data: text([block('x', '旧文档的字')]) }))),
      () => ok(text([block('y', '新文档的字')])),
    ])
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await waitFor(() => expect(reads(m)).toHaveLength(1))
    fireEvent.click(screen.getByRole('button', { name: '文档' })) // the details are their own page: back to the list first
    fireEvent.click(screen.getByRole('button', { name: '通告 2' }))
    await waitFor(() => expect(screen.getByText('新文档的字')).toBeInTheDocument())
    await act(async () => late())
    expect(screen.queryByText('旧文档的字')).not.toBeInTheDocument()
  })

  it('says why the text could not be read, and when none was read', async () => {
    const m = mount({ lists: [page([1, 2])] })
    reading(m, [() => ok(detail(1)), () => ok(detail(2))], [
      () => err(422, 'parse_failed', '解析失败'),
      () => ok(text([])),
    ])
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('解析失败（parse_failed）'))
    expect(screen.queryByText('这份文档没有读出文字。')).not.toBeInTheDocument() // unread is not empty
    fireEvent.click(screen.getByRole('button', { name: '文档' })) // the details are their own page: back to the list first
    fireEvent.click(screen.getByRole('button', { name: '通告 2' }))
    await waitFor(() => expect(screen.getByText('这份文档没有读出文字。')).toBeInTheDocument())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  /** Answers `renderPage` from `pages` by page number (a missing page is 404). */
  function rendering(m: Mock, pages: Record<number, () => Promise<Res>>) {
    const base = m.request.getMockImplementation() as (req: { op: string; page?: number }) => Promise<Res>
    m.request.mockImplementation((req: { op: string; page?: number }) => {
      if (req.op !== 'renderPage') return base(req)
      const answer = pages[req.page!]
      return answer ? answer() : err(404, 'not_found', '没有这一页')
    })
  }
  const png = (tag: string) => () => ok({ media_type: 'image/png', bytes: 3, scale: 2, png: tag })
  const renders = (m: Mock) => m.request.mock.calls.filter(([r]) => r.op === 'renderPage').map(([r]) => r)

  it('shows the head revision\'s first page as rendered, pages through it, and stops at the last', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [() => ok(text([block('b1', '第一段', 1)]))])
    rendering(m, { 1: png('UDE='), 2: png('UDI=') })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    const first = await screen.findByRole('img', { name: '第 1 页原图' })
    expect(first).toHaveAttribute('src', 'data:image/png;base64,UDE=')
    expect(renders(m)).toEqual([{ op: 'renderPage', documentId: doc(1).document_id, revision: 2, page: 1, scale: 2 }])
    expect(screen.getByText('第一段')).toBeInTheDocument() // the text stays
    const prev = screen.getByRole('button', { name: '上一页' })
    const next = screen.getByRole('button', { name: '下一页' })
    expect(prev).toBeDisabled()
    fireEvent.click(next)
    expect(await screen.findByRole('img', { name: '第 2 页原图' })).toHaveAttribute('src', 'data:image/png;base64,UDI=')
    expect(screen.getByText('原页面 · 第 2 页')).toBeInTheDocument()
    // Page 3 is past the end: page 2 stays, and there is no next page.
    fireEvent.click(next)
    await waitFor(() => expect(next).toBeDisabled())
    expect(screen.getByRole('img', { name: '第 2 页原图' })).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
    fireEvent.click(prev)
    expect(await screen.findByRole('img', { name: '第 1 页原图' })).toBeInTheDocument()
    expect(renders(m).map((r) => r.page)).toEqual([1, 2, 3, 1])
  })

  it('says why a page could not be rendered, apart from the text, and shows the next one that can', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [() => ok(text([block('b1', '第一段', 1)]))])
    rendering(m, { 1: () => err(503, 'engine_unavailable', '渲染引擎不可用'), 2: png('UDI=') })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('渲染引擎不可用（engine_unavailable）'))
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(screen.getByText('第一段')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '下一页' }))
    expect(await screen.findByRole('img', { name: '第 2 页原图' })).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  // F3: a source clicked in the conversation's 「抽取结果」 card.
  it('opens the focused document at its page, reading on until the block is there, and highlights it', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [
      () => ok(text([block('b1', '第一段', 1)], 'cc01')),
      () => ok(text([block('b2', '甲方：张三', 2)])),
    ])
    rendering(m, { 1: png('UDE='), 2: png('UDI=') })
    const { focusDocument, pendingDocFocus } = await import('./doc-focus')
    focusDocument({ documentId: doc(1).document_id, page: 2, blockId: 'b2' })
    render(<DocumentsPage />)
    expect(await screen.findByRole('img', { name: '第 2 页原图' })).toBeInTheDocument()
    await waitFor(() => expect(screen.getByText('甲方：张三')).toHaveClass('doc-block--hit'))
    expect(reads(m)).toHaveLength(2)
    expect(pendingDocFocus()).toBeNull()
  })

  // F3: the document page's 「抽取字段…」, field names comma-separated.
  it('extracts the typed fields and shows them with their sources', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [() => ok(text([block('b1', '甲方：张三', 1)]))])
    const base = m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>
    m.request.mockImplementation((req: { op: string }) => {
      if (req.op === 'get') return ok(detail(1))
      if (req.op === 'extract') return ok({ ...job('succeeded'), kind: 'extract', result: { extraction_id: 'ext_1' } })
      if (req.op === 'getExtraction') return ok({ next_cursor: null, values: [
        { key: 'f1', status: 'present', value: '张三', anchors: [{ block_id: 'b1', page: 1, quote: '甲方：张三' }] },
        { key: 'f2', status: 'missing', missing_reason: 'not_in_document' },
      ] })
      return base(req)
    })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    fireEvent.click(await screen.findByRole('button', { name: '更多' }))
    fireEvent.click(screen.getByRole('menuitem', { name: '抽取字段…' }))
    fireEvent.change(screen.getByRole('textbox', { name: /字段名/ }), { target: { value: '甲方，开户银行' } })
    fireEvent.click(screen.getByRole('button', { name: '抽取' }))
    await waitFor(() => expect(screen.getByRole('group', { name: '抽取结果' })).toBeInTheDocument())
    const asked = m.request.mock.calls.find(([r]) => r.op === 'extract')![0]
    expect(asked.schema.fields.map((f: { description: string }) => f.description)).toEqual(['甲方', '开户银行'])
    expect(within(screen.getByRole('group', { name: '抽取结果' })).getByText('文档里没找到')).toBeInTheDocument()
  })

  // PR-Daemon #2020 (Medium): switching documents while an extraction runs
  // leaves the new one idle, and the first one's result never lands in it.
  it('an extraction still running when another document is opened stays with its own document', async () => {
    const m = mount({ lists: [page([1, 2])] })
    const base = m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>
    let finish: () => void = () => {}
    m.request.mockImplementation((req: { op: string; documentId?: string }) => {
      if (req.op === 'get') return ok(detail(req.documentId === doc(2).document_id ? 2 : 1))
      if (req.op === 'readText') return ok(text([]))
      if (req.op === 'extract') return new Promise<Res>((resolve) => { finish = () => resolve({ ok: true, status: 200, data: { ...job('succeeded'), kind: 'extract', result: { extraction_id: 'ext_1' } } }) })
      if (req.op === 'getExtraction') return ok({ next_cursor: null, values: [{ key: 'f1', status: 'present', value: '张三', anchors: [] }] })
      return base(req)
    })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    fireEvent.click(await screen.findByRole('button', { name: '更多' }))
    fireEvent.click(screen.getByRole('menuitem', { name: '抽取字段…' }))
    fireEvent.change(screen.getByRole('textbox', { name: /字段名/ }), { target: { value: '甲方' } })
    fireEvent.click(screen.getByRole('button', { name: '抽取' }))
    expect(await screen.findByText('正在抽取…长文档要几分钟')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '文档' })) // the details are their own page: back to the list first
    fireEvent.click(screen.getByRole('button', { name: '通告 2' }))
    await waitFor(() => expect(screen.getByRole('region', { name: '文档详情' })).toHaveTextContent('通告 2'))
    expect(screen.queryByText('正在抽取…长文档要几分钟')).toBeNull()
    fireEvent.click(await screen.findByRole('button', { name: '更多' }))
    fireEvent.click(screen.getByRole('menuitem', { name: '抽取字段…' }))
    fireEvent.change(screen.getByRole('textbox', { name: /字段名/ }), { target: { value: '乙方' } })
    expect(screen.getByRole('button', { name: '抽取' })).toBeEnabled()
    await act(async () => { finish(); await vi.advanceTimersByTimeAsync(3000) })
    expect(screen.queryByRole('group', { name: '抽取结果' })).toBeNull()
  })

  // PR-Daemon #2019 ②: a page of text that fails to read is not asked for again and again.
  it('stops reading on for the focused block when a page fails, and keeps the page shown', async () => {
    const m = mount({ lists: [page([1])] })
    reading(m, [() => ok(detail(1))], [
      () => ok(text([block('b1', '第一段', 1)], 'cc01')),
      () => err(400, 'invalid_request', '游标失效'),
      () => ok(text([block('b9', '不该读到', 3)])),
    ])
    rendering(m, { 1: png('UDE='), 2: png('UDI=') })
    const { focusDocument } = await import('./doc-focus')
    focusDocument({ documentId: doc(1).document_id, page: 2, blockId: 'b2' })
    render(<DocumentsPage />)
    expect(await screen.findByRole('img', { name: '第 2 页原图' })).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('游标失效'))
    await tick(100)
    expect(reads(m)).toHaveLength(2)
  })

  it('a page rendered for a document no longer open is dropped', async () => {
    const m = mount({ lists: [page([1, 2])] })
    let late: () => void = () => {}
    reading(m, [() => ok(detail(1)), () => ok(detail(2))], [() => ok(text([])), () => ok(text([]))])
    rendering(m, {
      1: () => (renders(m).length === 1
        ? new Promise((r) => (late = () => r({ ok: true, status: 200, data: { media_type: 'image/png', bytes: 3, scale: 2, png: 'T0xE' } })))
        : ok({ media_type: 'image/png', bytes: 3, scale: 2, png: 'TkVX' })),
    })
    render(<DocumentsPage />)
    fireEvent.click(await screen.findByRole('button', { name: '通告 1' }))
    await waitFor(() => expect(renders(m)).toHaveLength(1))
    fireEvent.click(screen.getByRole('button', { name: '文档' })) // the details are their own page: back to the list first
    fireEvent.click(screen.getByRole('button', { name: '通告 2' }))
    expect(await screen.findByRole('img', { name: '第 1 页原图' })).toHaveAttribute('src', 'data:image/png;base64,TkVX')
    await act(async () => late())
    expect(screen.getByRole('img', { name: '第 1 页原图' })).toHaveAttribute('src', 'data:image/png;base64,TkVX')
    expect(renders(m).map((r) => r.documentId)).toEqual([doc(1).document_id, doc(2).document_id])
  })

  it('sizes read as bytes, KB or MB', () => {
    expect([readableSize(512), readableSize(1536), readableSize(3 * 1024 * 1024)]).toEqual(['512 B', '1.5 KB', '3.0 MB'])
  })
})

describe('DocumentsPage: OS events (hints only)', () => {
  beforeEach(() => { setLocale('zh') })
  it('an event about the job being followed reads it at once; one about another job does not', async () => {
    const m = mount({ lists: [page([]), page([9])], jobs: [() => ok(job('succeeded'))] })
    m.importFile.mockImplementation(() => ok(job('queued')))
    render(<DocumentsPage />)
    fireEvent.click(screen.getByRole('button', IMPORT))
    await waitFor(() => expect(screen.getByText('排队中')).toBeInTheDocument())
    const reads = () => m.request.mock.calls.filter(([r]) => r.op === 'job').length
    act(() => m.event?.({ kind: 'job.finished', payload: { job_id: 'job_01K75A0B1C2D3E4F5G6H7J8K00' } }))
    await tick(10)
    expect(reads()).toBe(0)
    act(() => m.event?.({ kind: 'job.finished', payload: { job_id: job('x').job_id } }))
    await tick(10)
    expect(reads()).toBe(1)
    await waitFor(() => expect(screen.getByText('通告 9')).toBeInTheDocument())
  })

  it('a document imported from anywhere reloads the list; after leaving, events are not heard', async () => {
    const m = mount({ lists: [page([]), page([7])] })
    const { unmount } = render(<DocumentsPage />)
    await waitFor(() => expect(screen.getByText('还没有文档。')).toBeInTheDocument())
    act(() => m.event?.({ kind: 'document.imported', payload: { document_id: doc(7).document_id } }))
    await waitFor(() => expect(screen.getByText('通告 7')).toBeInTheDocument())
    unmount()
    expect(m.event).toBeNull()
  })
})

// L6-F2: delete from the page, see it under 「最近删除」, restore it.
it('deletes a document after confirming, lists it as recently deleted, and restores it', async () => {
  setLocale('zh')
  const m = mount({ lists: [page([1, 2]), page([2]), page([1, 2])] })
  let deleted: unknown[] = []
  const base = m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>
  m.request.mockImplementation((req: { op: string; documentId?: string }) => {
    if (req.op === 'delete') {
      deleted = [{ ...doc(1), deleted_at: '2026-11-22T09:00:00.000Z', restorable_until: '2026-11-29T09:00:00.000Z' }]
      return ok(deleted[0])
    }
    if (req.op === 'recentlyDeleted') return ok({ documents: deleted })
    if (req.op === 'restore') {
      deleted = []
      return ok({ ...doc(1), head: { revision: 1 } })
    }
    return base(req)
  })
  render(<DocumentsPage />)
  const deleteButton = await screen.findByRole('button', { name: '删除《通告 1》' })
  deleteButton.focus()
  fireEvent.click(deleteButton)
  // Not confirmed (取消, Esc, a click outside): nothing is sent.
  let dialog = screen.getByRole('dialog', { name: '删除《通告 1》？' })
  expect(dialog).toHaveTextContent('7 天内可以在下方「最近删除」里恢复')
  expect(within(dialog).getByRole('button', { name: '删除' })).not.toHaveFocus()
  fireEvent.click(within(dialog).getByRole('button', { name: '取消' }))
  expect(screen.queryByRole('dialog')).toBeNull()
  expect(deleteButton).toHaveFocus()
  fireEvent.click(deleteButton)
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
  expect(screen.queryByRole('dialog')).toBeNull()
  fireEvent.click(deleteButton)
  fireEvent.mouseDown(document.querySelector('.ui-dialog-backdrop')!)
  expect(screen.queryByRole('dialog')).toBeNull()
  expect(m.request).not.toHaveBeenCalledWith({ op: 'delete', documentId: doc(1).document_id })
  fireEvent.click(deleteButton)
  dialog = screen.getByRole('dialog', { name: '删除《通告 1》？' })
  fireEvent.click(within(dialog).getByRole('button', { name: '删除' }))
  await waitFor(() => expect(m.request).toHaveBeenCalledWith({ op: 'delete', documentId: doc(1).document_id }))
  const trash = await screen.findByRole('region', { name: '最近删除（7 天内可恢复）' })
  expect(within(trash).getByText('通告 1')).toBeInTheDocument()
  await waitFor(() => expect(screen.queryByRole('button', { name: '删除《通告 1》' })).toBeNull())
  fireEvent.click(within(trash).getByRole('button', { name: '恢复' }))
  await waitFor(() => expect(m.request).toHaveBeenCalledWith({ op: 'restore', documentId: doc(1).document_id }))
  expect(await screen.findByRole('button', { name: '删除《通告 1》' })).toBeInTheDocument()
  await waitFor(() => expect(screen.queryByRole('region', { name: '最近删除（7 天内可恢复）' })).toBeNull())
})

// General (L6-F2): past 7 days it is never called erased, only past its restore period.
it('a restore past the 7 days says it is past its restore period, never that it was erased', async () => {
  setLocale('zh')
  const m = mount({ lists: [page([2])] })
  const base = m.request.getMockImplementation() as (req: { op: string }) => Promise<Res>
  m.request.mockImplementation((req: { op: string }) => {
    if (req.op === 'recentlyDeleted') return ok({ documents: [{ ...doc(1), deleted_at: '2026-11-15T09:00:00.000Z', restorable_until: '2026-11-22T09:00:00.000Z' }] })
    if (req.op === 'restore') return err(404, 'not_found', 'no recently deleted document')
    return base(req)
  })
  render(<DocumentsPage />)
  const trash = await screen.findByRole('region', { name: '最近删除（7 天内可恢复）' })
  // Folded at first: opened from its title.
  expect(within(trash).queryByRole('button', { name: '恢复' })).toBeNull()
  fireEvent.click(within(trash).getByRole('button', { name: /最近删除/ }))
  fireEvent.click(within(trash).getByRole('button', { name: '恢复' }))
  expect(await screen.findByText('《通告 1》已过恢复期，无法恢复。')).toBeInTheDocument()
  expect(document.body.textContent).not.toMatch(/彻底删除|已清除/)
})
