import { describe, expect, it, vi } from 'vitest'

import { CreativeViewRequestFence, classifyCreativeUrl, loadCreativeView, shouldReloadCreativeView } from './creative-view'

describe('Creative view', () => {
  it('invalidates an in-flight view request when the view is hidden', () => {
    const fence = new CreativeViewRequestFence()
    const first = fence.begin()
    expect(fence.isCurrent(first)).toBe(true)

    fence.invalidate()
    expect(fence.isCurrent(first)).toBe(false)
    expect(fence.wantsVisible()).toBe(false)

    const second = fence.begin()
    expect(fence.isCurrent(second)).toBe(true)
    expect(fence.isCurrent(first)).toBe(false)
  })

  it('classifies exact-origin navigation without prefix trust', () => {
    const origin = 'http://127.0.0.1:17456'
    expect(classifyCreativeUrl(`${origin}/project/1?tab=files#active`, origin)).toBe('same-origin')
    expect(classifyCreativeUrl('https://example.com/docs', origin)).toBe('external-http')
    expect(classifyCreativeUrl('http://127.0.0.1:17457/project', origin)).toBe('external-http')
    expect(classifyCreativeUrl('https://127.0.0.1:17456/project', origin)).toBe('external-http')
    expect(classifyCreativeUrl('http://127.0.0.1.evil.example:17456/project', origin)).toBe('external-http')
    expect(classifyCreativeUrl('blob:http://127.0.0.1:17456/preview', origin)).toBe('blocked')
    expect(classifyCreativeUrl('javascript:alert(1)', origin)).toBe('blocked')
    expect(classifyCreativeUrl('file:///tmp/secret', origin)).toBe('blocked')
    expect(classifyCreativeUrl('not a url', origin)).toBe('blocked')
  })
})

describe('shouldReloadCreativeView', () => {
  const base = { forceReload: false, currentUrl: 'http://127.0.0.1:17456/', origin: 'http://127.0.0.1:17456/', loadedInstanceId: 'a', instanceId: 'a' as string | undefined }

  it('retries loading on the next show after navigation fails', async () => {
    let loadedInstanceId: string | null = 'a'
    const loadURL = vi.fn().mockRejectedValueOnce(new Error('navigation failed')).mockResolvedValue(undefined)
    const show = () => loadCreativeView({
      ...base, instanceId: 'b', loadedInstanceId, loadURL,
      isCurrent: () => true,
      rememberInstance: (id) => { loadedInstanceId = id },
    })
    await expect(show()).rejects.toThrow('navigation failed')
    expect(loadedInstanceId).toBe('a')
    await show()
    expect(loadURL).toHaveBeenCalledTimes(2)
    expect(loadedInstanceId).toBe('b')
  })

  it('does not remember a successful navigation from a superseded view request', async () => {
    const rememberInstance = vi.fn()
    await loadCreativeView({ ...base, instanceId: 'b', loadURL: async () => {}, isCurrent: () => false, rememberInstance })
    expect(rememberInstance).not.toHaveBeenCalled()
  })

  it('keeps the page for the same instance on the same origin', () => {
    expect(shouldReloadCreativeView(base)).toBe(false)
  })

  it('reloads when a new instance reuses the old port', () => {
    expect(shouldReloadCreativeView({ ...base, instanceId: 'b' })).toBe(true)
  })

  it('still reloads on force and on a different origin', () => {
    expect(shouldReloadCreativeView({ ...base, forceReload: true })).toBe(true)
    expect(shouldReloadCreativeView({ ...base, currentUrl: 'about:blank' })).toBe(true)
  })
})
