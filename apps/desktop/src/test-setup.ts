import '@testing-library/jest-dom/vitest'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterAll } from 'vitest'

// Main-process tests resolve the default data directory even with a fake child.
if (typeof window === 'undefined') {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'a24-vitest-'))
  const saved = { HOME: process.env.HOME, LOCALAPPDATA: process.env.LOCALAPPDATA, AGENT24_DATA_DIR: process.env.AGENT24_DATA_DIR }
  process.env.HOME = home
  process.env.LOCALAPPDATA = home
  delete process.env.AGENT24_DATA_DIR
  // appDaemonLog (backend-manager.ts) opens ~/.agent24/logs with createWriteStream.
  // The open and the flush are asynchronous; child 'close' only calls end().
  // rmSync then races that late create and rmdir(logs) fails with ENOTEMPTY.
  const openUnderHome = new Set<fs.WriteStream>()
  const originalCreateWriteStream = fs.createWriteStream
  const homePrefix = home.endsWith(path.sep) ? home : home + path.sep
  fs.createWriteStream = ((...args: Parameters<typeof fs.createWriteStream>) => {
    const stream = originalCreateWriteStream(...args)
    const file = args[0]
    const target = file instanceof URL ? file.pathname : String(file)
    if (target.startsWith(homePrefix)) {
      openUnderHome.add(stream)
      stream.on('close', () => openUnderHome.delete(stream))
    }
    return stream
  }) as typeof fs.createWriteStream
  afterAll(async () => {
    fs.createWriteStream = originalCreateWriteStream
    await Promise.all([...openUnderHome].map((stream) => {
      if (stream.closed) return Promise.resolve()
      return new Promise<void>((resolve) => {
        const done = () => resolve()
        stream.once('close', done)
        if (stream.closed) done()
        else if (!stream.writableEnded) stream.end()
      })
    }))
    for (const [name, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
    fs.rmSync(home, { recursive: true, force: true })
  })
}

// jsdom doesn't implement scrollIntoView
if (typeof window !== 'undefined') {
  window.HTMLElement.prototype.scrollIntoView = () => {}
}

// jsdom doesn't implement ResizeObserver (used by Creative.tsx to keep the
// Open Design WebContentsView's bounds in sync with its host element).
if (typeof window !== 'undefined' && typeof window.ResizeObserver === 'undefined') {
  class NoopResizeObserver {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  }
  window.ResizeObserver = NoopResizeObserver as unknown as typeof ResizeObserver
}

// UI language: every test starts from the shipped default (English) with
// nothing persisted; suites that assert another language opt in themselves.
if (typeof window !== 'undefined') {
  const { beforeEach } = await import('vitest')
  const { DEFAULT_LOCALE, LOCALE_STORAGE_KEY, setLocale } = await import('./renderer/i18n')
  beforeEach(() => {
    setLocale(DEFAULT_LOCALE)
    window.localStorage.removeItem(LOCALE_STORAGE_KEY)
    // Settings remembers its tab here. Drop it so a later file still opens General.
    window.localStorage.removeItem('agent24:settings-tab')
  })
}
