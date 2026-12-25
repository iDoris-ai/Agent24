import fs from 'node:fs'
import path from 'node:path'
import { describe, expect, it } from 'vitest'

// main.ts boots Electron at import. The wiring is the snapshot, the progress
// notify, the daemon-ready resend, and stop on quit.
describe('Ark report wiring in main', () => {
  it('reports Ark the same way Open Design reports', () => {
    const source = fs.readFileSync(path.join(__dirname, '../main.ts'), 'utf8')
    expect(source).toContain('snapshot: () => mapArkReport(arkComponent.status(), runtimeVersion),')
    expect(source).toContain('send: postArkReport,')
    expect(source).toContain('arkComponent.onProgress(() => arkReporter?.notify())')
    expect(source).toContain('arkReporter?.reportNow()')
    expect(source).toContain('arkReporter?.stop()')
  })
})
