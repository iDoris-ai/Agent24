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
  afterAll(() => {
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
