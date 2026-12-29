import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterEach, describe, expect, it } from 'vitest'
import { ilinkAccountKey, loadBridgeCursor, saveBridgeCursor } from './config.js'

const dirs: string[] = []
afterEach(() => {
  delete process.env.AGENT24_DATA_DIR
  for (const dir of dirs.splice(0)) fs.rmSync(dir, { recursive: true, force: true })
})

function dataDir(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-cursor-'))
  const dev = path.join(dir, 'dev')
  fs.mkdirSync(dev, { mode: 0o700 })
  fs.chmodSync(dev, 0o700)
  process.env.AGENT24_DATA_DIR = dir
  dirs.push(dir)
  return dir
}

describe('bridge cursor account', () => {
  it('ignores a cursor saved for another iLink account', () => {
    dataDir()
    const errors: string[] = []
    const previous = console.error
    console.error = (...args: unknown[]) => {
      errors.push(args.map(String).join(' '))
    }
    try {
      saveBridgeCursor('11', 'bot-a')
      expect(loadBridgeCursor('bot-a')).toBe('11')
      expect(loadBridgeCursor('bot-b')).toBe('')
      expect(errors.join('\n')).toContain('忽略旧游标')
      expect(ilinkAccountKey('same')).toBe(ilinkAccountKey('same'))
      expect(ilinkAccountKey('same')).not.toBe(ilinkAccountKey('other'))
    } finally {
      console.error = previous
    }
  })

  it('refuses a fifo token file without blocking', () => {
    const dir = dataDir()
    const dev = path.join(dir, 'dev')
    const fifo = path.join(dev, 'wechat-bridge.token')
    expect(spawnSync('mkfifo', [fifo]).status).toBe(0)
    const config = fileURLToPath(new URL('./config.ts', import.meta.url))
    const probe = path.join(dir, 'probe.ts')
    // writeSync(1, …) instead of console.log: a blocking open() freezes the
    // event loop, and console.log to a pipe is flushed by the event loop, so
    // the START marker must be written synchronously to survive a block.
    fs.writeFileSync(
      probe,
      `import fs from 'node:fs'\n` +
        `import { loadBridgeCredential } from ${JSON.stringify(config)}\n` +
        `fs.writeSync(1, 'START\\n')\n` +
        `try { loadBridgeCredential(1); fs.writeSync(1, 'OPENED\\n') } catch (err) { fs.writeSync(1, 'ERR ' + (err instanceof Error ? err.message : err) + '\\n') }\n`,
    )
    // The verdict comes from the child's output, never from a tight
    // wall-clock timeout: under heavy load, booting node + tsx alone can
    // take seconds. 60 s is only a backstop for a genuinely blocking open
    // (the child then never exits); START tells "blocked inside the call"
    // apart from "never even started".
    const result = spawnSync(process.execPath, ['--import', 'tsx', probe], {
      cwd: fileURLToPath(new URL('..', import.meta.url)),
      env: { ...process.env, AGENT24_DATA_DIR: dir },
      encoding: 'utf8',
      timeout: 60_000,
    })
    const code = result.error && 'code' in result.error ? result.error.code : undefined
    if (code === 'ETIMEDOUT') {
      const started = (result.stdout ?? '').includes('START')
      throw new Error(
        started
          ? 'probe printed START but did not exit within 60 s: loadBridgeCredential blocked on the FIFO open'
          : 'probe did not even print START within 60 s (process startup alone timed out); cannot judge blocking',
      )
    }
    expect(result.status).toBe(0)
    expect(result.stdout).toContain('START')
    expect(result.stdout).toContain('ERR')
    expect(result.stdout).not.toContain('OPENED')
  })
})
