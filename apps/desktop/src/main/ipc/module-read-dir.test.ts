import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterAll, beforeEach, expect, it, vi } from 'vitest'
import { IpcChannels } from '../../shared/ipc-types'
import { daemonModuleOperations } from '../daemon-module-operations'
import { registerIpcHandlers } from './index'

const { handlers, pick, confirm, send } = vi.hoisted(() => ({
  handlers: new Map<string, (...args: unknown[]) => unknown>(),
  pick: vi.fn(), confirm: vi.fn(), send: vi.fn(),
}))
vi.mock('electron', () => ({
  app: { on: vi.fn() },
  ipcMain: { handle: handlers.set.bind(handlers) },
  BrowserWindow: { fromWebContents: () => null },
  dialog: { showOpenDialog: pick, showMessageBox: confirm },
}))
vi.mock('../backend-manager', () => ({ daemonConnection: vi.fn(), daemonElevation: vi.fn() }))
vi.mock('../module-delegation', () => ({ sendModuleWrite: send }))

registerIpcHandlers({ guard: fn => fn })
const call = (channel: string, ...args: unknown[]) => handlers.get(channel)!({}, ...args)
const grant = 'modules:grant-read-dir'
const revoke = 'modules:revoke-read-dir'
const route = '/api/v1/modules/sin90/read-dir'
const installed = (name: string, enabled = true) => ({
  name, namespace: `/api/v1/${name}`, mounted: true, enabled, operations: null,
})
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'read-dir-'))
const alias = path.join(root, 'alias')
fs.mkdirSync(path.join(root, '.ssh'))
const dir = fs.realpathSync(path.join(root, '.ssh'))
fs.symlinkSync(dir, alias)
afterAll(() => fs.rmSync(root, { recursive: true, force: true }))
beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(daemonModuleOperations, 'list').mockResolvedValue([installed('sin90')])
})

it.each(['PUT', 'DELETE'])('blocks %s on the renderer proxy', async method => {
  expect(await call(IpcChannels.BackendProxy, { method, path: route })).toMatchObject({ status: 403 })
  expect(send).not.toHaveBeenCalled()
})
it.each([grant, revoke])('rejects other modules and renderer paths on %s', async channel => {
  // A revoke for an unknown name is left to the daemon; see the forwarding test below.
  if (channel === grant) expect(await call(channel, 'other')).toEqual({ code: 'invalid_request' })
  expect(await call(channel, 'sin90', root)).toEqual({ code: 'invalid_request' })
  expect(pick).not.toHaveBeenCalled()
  expect(confirm).not.toHaveBeenCalled()
  expect(send).not.toHaveBeenCalled()
})
it('sends nothing if selection or confirmation is cancelled', async () => {
  pick.mockResolvedValueOnce({ canceled: true, filePaths: [] })
  expect(await call(grant, 'sin90')).toBeNull()
  pick.mockResolvedValueOnce({ canceled: false, filePaths: [alias] })
  confirm.mockResolvedValueOnce({ response: 1 })
  expect(await call(grant, 'sin90')).toBeNull()
  confirm.mockResolvedValueOnce({ response: 1 })
  expect(await call(revoke, 'sin90')).toBeNull()
  expect(send).not.toHaveBeenCalled()
})
it('confirms and grants the real directory with a sensitive folder warning', async () => {
  pick.mockResolvedValueOnce({ canceled: false, filePaths: [alias] })
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: true, data: { dir } })
  expect(await call(grant, 'sin90')).toEqual({ dir })
  expect(pick).toHaveBeenCalledWith(expect.objectContaining({ properties: ['openDirectory'] }))
  expect(confirm.mock.calls[0]![0].message).toContain(dir)
  expect(confirm.mock.calls[0]![0].detail).toMatch(/sensitive/i)
  expect(send.mock.calls[0]![0]).toEqual({ method: 'PUT', path: route, body: { dir } })
})
it('revokes via DELETE without taking a path', async () => {
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: true, data: { dir: null } })
  expect(await call(revoke, 'sin90')).toEqual({ dir: null })
  expect(send.mock.calls[0]![0]).toEqual({ method: 'DELETE', path: route })
  expect(pick).not.toHaveBeenCalled()
})
it('returns only the daemon error code', async () => {
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: false, data: { error: { code: 'module_not_ready', message: 'details' } } })
  expect(await call(revoke, 'sin90')).toEqual({ code: 'module_not_ready' })
})

it('rejects a grant for a name that is not an enabled installed module', async () => {
  vi.mocked(daemonModuleOperations.list).mockResolvedValue([installed('sin90'), installed('documents', false)])
  expect(await call(grant, 'other')).toEqual({ code: 'invalid_request' })
  expect(await call(grant, 'documents')).toEqual({ code: 'invalid_request' })
  expect(pick).not.toHaveBeenCalled()
  expect(confirm).not.toHaveBeenCalled()
  expect(send).not.toHaveBeenCalled()
})

it('forwards a revoke for a disabled module and leaves an unknown one to the daemon', async () => {
  vi.mocked(daemonModuleOperations.list).mockResolvedValue([installed('documents', false)])
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: true, data: { dir: null } })
  expect(await call(revoke, 'documents')).toEqual({ dir: null })
  expect(send.mock.calls[0]![0]).toEqual({ method: 'DELETE', path: '/api/v1/modules/documents/read-dir' })
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: false, data: { error: { code: 'not_found' } } })
  expect(await call(revoke, 'other')).toEqual({ code: 'not_found' })
  expect(daemonModuleOperations.list).not.toHaveBeenCalled()
})

it.each([
  'Sin90', 'sin.90', 'sin/90', 'sin%90', 'a b', '', `${'a'.repeat(65)}`,
])('rejects an unsafe module name %j', async name => {
  expect(await call(grant, name)).toEqual({ code: 'invalid_request' })
  expect(await call(revoke, name)).toEqual({ code: 'invalid_request' })
  expect(daemonModuleOperations.list).not.toHaveBeenCalled()
  expect(pick).not.toHaveBeenCalled()
  expect(send).not.toHaveBeenCalled()
})

it('rejects a grant when the module list cannot be read', async () => {
  vi.mocked(daemonModuleOperations.list).mockResolvedValue(null)
  expect(await call(grant, 'sin90')).toEqual({ code: 'invalid_request' })
  expect(pick).not.toHaveBeenCalled()
  expect(confirm).not.toHaveBeenCalled()
  expect(send).not.toHaveBeenCalled()
})

it('grants and revokes an enabled installed module on its own path', async () => {
  vi.mocked(daemonModuleOperations.list).mockResolvedValue([installed('documents')])
  const documents = '/api/v1/modules/documents/read-dir'
  pick.mockResolvedValueOnce({ canceled: false, filePaths: [dir] })
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: true, data: { dir } })
  expect(await call(grant, 'documents')).toEqual({ dir })
  expect(send.mock.calls[0]![0]).toEqual({ method: 'PUT', path: documents, body: { dir } })
  // The dialogs name the module the request goes to.
  expect(pick.mock.calls[0]!.at(-1).title).toContain('documents')
  expect(confirm.mock.calls[0]![0].message).toContain('documents')
  expect(confirm.mock.calls[0]![0].message).not.toMatch(/sin90/i)
  confirm.mockResolvedValueOnce({ response: 0 })
  send.mockResolvedValueOnce({ ok: true, data: { dir: null } })
  expect(await call(revoke, 'documents')).toEqual({ dir: null })
  expect(send.mock.calls[1]![0]).toEqual({ method: 'DELETE', path: documents })
  expect(confirm.mock.calls[1]![0].message).toContain('documents')
  expect(confirm.mock.calls[1]![0].message).not.toMatch(/sin90/i)
})
