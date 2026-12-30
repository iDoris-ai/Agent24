import { describe, expect, it, vi } from 'vitest'
import {
  createModuleOperations, findOperation, isReservedPath, parseOsModules, resolveOperation,
  type DeclaredModule, type DeclaredOperation,
} from './module-operations'
import { SIN90_0131_OPERATIONS, osBody } from './__fixtures__/sin90-0.13.1-operations'

const op = (name: string, method: string, path: string, access: DeclaredOperation['access'] = 'read'): DeclaredOperation =>
  ({ name, method, path, access })

// The cases below are the kernel's own (rust/crates/agent24-domain/src/operation.rs tests).
describe('findOperation matches the way the kernel does', () => {
  it('param_matches_exactly_one_segment', () => {
    const ops = [op('notes.get', 'GET', '/notes/{id}'), op('notes.archived', 'GET', '/notes/archived'), op('root', 'GET', '/')]
    const find = (m: string, p: string) => findOperation(ops, m, p)?.name ?? null
    expect(find('GET', '/notes/7')).toBe('notes.get')
    expect(find('HEAD', '/notes/7')).toBe('notes.get')
    expect(find('GET', '/notes/archived')).toBe('notes.archived')
    expect(find('GET', '/notes/7/8')).toBeNull()
    expect(find('GET', '/notes/')).toBeNull()
    expect(find('GET', '/notes')).toBeNull()
    expect(find('POST', '/notes/7')).toBeNull()
    expect(find('GET', '')).toBe('root')
    expect(find('GET', '/')).toBe('root')
  })

  it('request_segments_are_decoded_before_matching', () => {
    const ops = [
      op('items.delete', 'DELETE', '/items/{id}', 'write'),
      op('items.purge', 'DELETE', '/items/purge', 'confirm'),
      op('items.tag', 'PUT', '/items/{id}/tags/{tag}', 'write'),
    ]
    const find = (m: string, p: string) => findOperation(ops, m, p)?.name ?? null
    for (const p of [
      '/items/purge', '/items/%70urge', '/items/%50URGE', '/items/%70%75rge', '/items/%2570urge',
      '/items/pur%67e', '/items/purge;x=1', '/items/purge.', '/items//purge/',
    ]) expect(find('DELETE', p), p).toBe('items.purge')
    expect(find('DELETE', '/items/7')).toBe('items.delete')
    expect(find('PUT', '/items/a%20b/tags/x%2Dy')).toBe('items.tag')
    expect(find('PUT', '/items/a%2Fb/tags/x')).toBeNull()
    for (const p of ['/items/%zz', '/items/%2e%2e', '/items/..', '/items/a%5Cb', '/items/%00']) {
      expect(find('DELETE', p), p).toBeNull()
    }
  })

  it('reserved_path_is_first_segment_only', () => {
    expect(isReservedPath('/_a24')).toBe(true)
    expect(isReservedPath('/_a24/scheduler/fired')).toBe(true)
    expect(isReservedPath('/x/_a24')).toBe(false)
    expect(isReservedPath('/_a24x')).toBe(false)
    expect(isReservedPath('/%5Fa24/x')).toBe(true)
    expect(isReservedPath('/_A24')).toBe(true)
  })

  it('a deeper %-nesting than the kernel decodes matches nothing', () => {
    const ops = [op('a', 'GET', '/{id}')]
    // Four extra rounds would still change it: refused, as path_segment.rs does.
    expect(findOperation(ops, 'GET', '/%2525252541')).toBeNull()
    expect(findOperation(ops, 'GET', '/%25252541')?.name).toBe('a')
  })
})

describe('resolveOperation', () => {
  const sin90 = parseOsModules(osBody()) as DeclaredModule[]

  it('finds the access Sin90 declares, query ignored', () => {
    const r = resolveOperation(sin90, 'GET', '/api/v1/sin90/progress?direction_id=d1')
    expect(r.ok && r.operation.name).toBe('progress.get')
    const w = resolveOperation(sin90, 'PATCH', '/api/v1/sin90/tasks/t1')
    expect(w.ok && w.operation.access).toBe('write')
    const c = resolveOperation(sin90, 'POST', '/api/v1/sin90/data/reset')
    expect(c.ok && c.operation.access).toBe('confirm')
  })

  it('the fixture is the declaration of Sin90 0.13.1: 33 read, 47 write, 4 confirm', () => {
    const count = (a: string) => SIN90_0131_OPERATIONS.filter((o) => o.access === a).length
    expect([count('read'), count('write'), count('confirm')]).toEqual([33, 47, 4])
  })

  it('refuses with a reason', () => {
    expect(resolveOperation(sin90, 'GET', '/api/v1/sin90/nope')).toEqual({ ok: false, reason: 'not_declared' })
    expect(resolveOperation(sin90, 'GET', '/api/v1/sin90x/today')).toEqual({ ok: false, reason: 'no_module' })
    expect(resolveOperation(sin90, 'GET', '/api/v1/SIN90/today')).toEqual({ ok: false, reason: 'no_module' })
    expect(resolveOperation(sin90, 'POST', '/api/v1/sin90/_a24/scheduler/fired')).toEqual({ ok: false, reason: 'reserved' })
    expect(resolveOperation(sin90, 'GET', '/api/v1/sin90/today#x')).toEqual({ ok: false, reason: 'no_module' })
    expect(resolveOperation(parseOsModules(osBody({ state: 'degraded' })) as DeclaredModule[], 'GET', '/api/v1/sin90/today'))
      .toEqual({ ok: false, reason: 'not_mounted' })
    expect(resolveOperation(parseOsModules(osBody({ operations: null })) as DeclaredModule[], 'GET', '/api/v1/sin90/today'))
      .toEqual({ ok: false, reason: 'undeclared_module' })
  })

  it('a declaration with an entry it cannot read counts as none', () => {
    const mods = parseOsModules(osBody({ operations: [...SIN90_0131_OPERATIONS, { name: 'x', method: 'GET' }] })) as DeclaredModule[]
    expect(mods[0]?.operations).toBeNull()
  })

  it('reads enabled only when the list says true', () => {
    expect(parseOsModules(osBody())?.[0]?.enabled).toBe(false)
    expect(parseOsModules(osBody({ enabled: true }))?.[0]?.enabled).toBe(true)
    expect(parseOsModules(osBody({ enabled: 'true' }))?.[0]?.enabled).toBe(false)
  })
})

describe('createModuleOperations', () => {
  it('keeps a good list for the TTL and does not keep a failure', async () => {
    let t = 0
    const fetchOs = vi.fn()
      .mockResolvedValueOnce({ ok: false, status: 503, data: null })
      .mockResolvedValue({ ok: true, status: 200, data: osBody() })
    const ops = createModuleOperations(fetchOs, { ttlMs: 1000, now: () => t })
    expect(await ops.resolve('GET', '/api/v1/sin90/today')).toEqual({ ok: false, reason: 'unavailable' })
    expect((await ops.resolve('GET', '/api/v1/sin90/today')).ok).toBe(true)
    expect(await ops.list()).toEqual([expect.objectContaining({ name: 'sin90', enabled: false })])
    expect((await ops.resolve('GET', '/api/v1/sin90/weeks')).ok).toBe(true)
    expect(fetchOs).toHaveBeenCalledTimes(2)
    t = 1000
    await ops.resolve('GET', '/api/v1/sin90/today')
    expect(fetchOs).toHaveBeenCalledTimes(3)
  })

  it('a rejected fetch is unavailable', async () => {
    const ops = createModuleOperations(() => Promise.reject(new Error('down')))
    expect(await ops.resolve('GET', '/api/v1/sin90/today')).toEqual({ ok: false, reason: 'unavailable' })
    expect(await ops.list()).toBeNull()
  })

  it('list() does not keep a failed read and then shares the cached list', async () => {
    let calls = 0
    const fetchOs = vi.fn(async () => {
      calls += 1
      if (calls === 1) return { ok: false as const, status: 503, data: null }
      return { ok: true as const, status: 200, data: osBody({ enabled: true }) }
    })
    const ops = createModuleOperations(fetchOs, { ttlMs: 1000, now: () => 0 })
    expect(await ops.list()).toBeNull()
    expect(await ops.list()).toEqual([expect.objectContaining({ name: 'sin90', enabled: true })])
    expect(await ops.list()).toEqual([expect.objectContaining({ name: 'sin90', enabled: true })])
    expect(fetchOs).toHaveBeenCalledTimes(2)
  })
})
