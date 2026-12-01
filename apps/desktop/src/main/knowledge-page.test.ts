import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { describe, expect, it } from 'vitest'
import { knowledgePageDir } from './knowledge-page'
import { WEKNORA_LITE_PIN } from './weknora-lite-pin'

const appPath = path.resolve(__dirname, '../..')
const page = path.join(appPath, 'assets/knowledge-page')

describe('the knowledge page shipped for the local Lite (FU-271)', () => {
  it('is the build recorded in source.json, from the commit the Lite is pinned to', () => {
    const source = JSON.parse(fs.readFileSync(path.join(page, 'source.json'), 'utf8')) as { sourceSha: string; files: Record<string, string> }
    expect(source.sourceSha).toBe(WEKNORA_LITE_PIN.sourceSha)
    const shipped = ['embed-admin.html', ...fs.readdirSync(path.join(page, 'assets')).sort().map((f) => `assets/${f}`)]
    expect(Object.keys(source.files)).toEqual(shipped)
    for (const [name, sha] of Object.entries(source.files)) {
      expect(crypto.createHash('sha256').update(fs.readFileSync(path.join(page, name))).digest('hex')).toBe(sha)
    }
    expect(fs.statSync(path.join(page, 'THIRD_PARTY_NOTICES.txt')).size).toBeGreaterThan(0)
  })

  it('is packaged where a packaged App looks for it', () => {
    const pkg = JSON.parse(fs.readFileSync(path.join(appPath, 'package.json'), 'utf8')) as { build: { mac: { extraResources: { from: string; to: string }[] } } }
    expect(pkg.build.mac.extraResources).toContainEqual(expect.objectContaining({ from: 'assets/knowledge-page', to: 'knowledge-page' }))
    const resources = fs.mkdtempSync(path.join(os.tmpdir(), 'kb-page-'))
    try {
      expect(knowledgePageDir(true, resources, appPath)).toBeNull()
      fs.cpSync(page, path.join(resources, 'knowledge-page'), { recursive: true })
      expect(knowledgePageDir(true, resources, appPath)).toBe(path.join(resources, 'knowledge-page'))
      expect(knowledgePageDir(false, resources, appPath)).toBe(page)
    } finally {
      fs.rmSync(resources, { recursive: true, force: true })
    }
  })
})
