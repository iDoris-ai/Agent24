import fs from 'node:fs'
import path from 'node:path'
import { describe, expect, it } from 'vitest'

// UI-08: the first window is created after the IPC the shell calls, and the
// bundled-module gate still holds the daemon. That gate's synchronous install
// work runs only from the ready-to-show path, on a later turn.
describe('desktop first-frame boot order', () => {
  const main = fs.readFileSync(path.join(__dirname, 'main.ts'), 'utf8')
  const ready = main.slice(main.indexOf('app.whenReady().then'))
  it('registers the bridge before loading a window and waits for its first frame before starting hosts', () => {
    const bridge = ready.indexOf('registerIpcHandlers(')
    const show = ready.indexOf('mainWin = createMainWindow()')
    const painted = ready.indexOf('onFirstFrame = undefined')
    expect(bridge).toBeGreaterThan(-1)
    expect(show).toBeGreaterThan(bridge)
    expect(painted).toBeGreaterThan(show)
    for (const host of ['new OpenDesignComponentInstaller', 'ensureBundledOsModules(', 'backendManager.start()', 'new KnowledgeLoginStore']) {
      expect(ready.indexOf(host)).toBeGreaterThan(painted)
    }
  })
})
