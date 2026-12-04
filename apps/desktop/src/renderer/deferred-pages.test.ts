import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

// UI-38: Settings and Models stay out of the first-screen module graph.
// Production renderer files may import their i18n or settings/* helpers.
// They must not statically import the page modules themselves.

const RENDERER = join(__dirname)
const PAGE = /^(?:.*\/)?(?:Settings|Models)$/

function productionFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name)
    if (statSync(path).isDirectory()) return productionFiles(path)
    if (!/\.tsx?$/.test(name) || /\.(test|spec)\./.test(name)) return []
    return [path]
  })
}

function code(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:\\])\/\/.*$/gm, '$1')
}

function specifiers(src: string, kind: 'static' | 'dynamic'): string[] {
  const text = code(src)
  const out: string[] = []
  if (kind === 'static') {
    const from = /\b(?:import|export)\s+(?:type\s+)?(?:[^'";]*?\s+from\s+)?['"]([^'"]+)['"]/g
    for (const match of text.matchAll(from)) out.push(match[1])
  } else {
    const dynamic = /\bimport\s*\(\s*['"]([^'"]+)['"]\s*\)/g
    for (const match of text.matchAll(dynamic)) out.push(match[1])
  }
  return out.filter((spec) => PAGE.test(spec))
}

describe('deferred Settings and Models pages', () => {
  const files = productionFiles(RENDERER)

  it('has no static production import of the Settings or Models page', () => {
    const hits = files.flatMap((file) => specifiers(readFileSync(file, 'utf8'), 'static').map((spec) => `${file} ${spec}`))
    expect(hits).toEqual([])
  })

  it('loads both pages only from App, and only on demand', () => {
    const hits = files.flatMap((file) => specifiers(readFileSync(file, 'utf8'), 'dynamic').map((spec) => ({
      file: file.slice(RENDERER.length + 1),
      spec,
    })))
    expect(hits.map((hit) => hit.file).sort()).toEqual(['App.tsx', 'App.tsx'])
    expect(hits.map((hit) => hit.spec).sort()).toEqual(['./pages/Models', './pages/Settings'])
  })
})
