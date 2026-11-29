import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { readInstalledHumanKey, humanKey } from './sin90-key'

const HUMAN = 'h'.repeat(48)
const AUTO = 'a'.repeat(48)

describe('humanKey', () => {
  const dirs: string[] = []
  afterEach(() => { for (const dir of dirs) fs.rmSync(dir, { recursive: true, force: true }) })

  it('reads human from a 0600 file owned by this user and refuses a looser mode', () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'sin90-key-'))
    dirs.push(root)
    const data = path.join(root, 'os')
    fs.mkdirSync(data)
    const file = path.join(data, 'actor-keys.json')
    fs.writeFileSync(file, JSON.stringify({ human: HUMAN, automation: AUTO }), { mode: 0o600 })
    const uid = process.getuid?.() ?? -1
    const files = {
      moduleDir: data,
      uid,
      stat: (p: string) => {
        const info = fs.statSync(p)
        return { mode: info.mode, uid: info.uid }
      },
      readFile: (p: string) => fs.readFileSync(p, 'utf8'),
    }
    expect(humanKey(files)).toEqual({ ok: true, human: HUMAN })
    fs.chmodSync(file, 0o644)
    const loose = humanKey(files)
    expect(loose.ok).toBe(false)
    expect(JSON.stringify(loose)).not.toContain(HUMAN)
  })

  it('reads the key from the same profile as the database', () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'sin90-profile-'))
    dirs.push(root)
    const moduleDir = path.join(root, 'os', 'sin90')
    const pkgDir = path.join(root, 'packages', 'sin90')
    fs.mkdirSync(moduleDir, { recursive: true })
    fs.mkdirSync(pkgDir, { recursive: true })
    fs.writeFileSync(path.join(pkgDir, 'domain-os.yml'), 'data_dir: ~/.agent24/os/sin90/')
    fs.writeFileSync(path.join(moduleDir, 'actor-keys.json'), JSON.stringify({ human: HUMAN }), { mode: 0o600 })
    vi.stubEnv('AGENT24_DATA_DIR', root)
    try {
      expect(readInstalledHumanKey({})).toEqual({ ok: true, human: HUMAN })
    } finally {
      vi.unstubAllEnvs()
    }
  })

  it('refuses a file owned by someone else', () => {
    const result = humanKey({
      moduleDir: '/tmp/sin90',
      uid: 1,
      stat: () => ({ mode: 0o600, uid: 2 }),
      readFile: () => JSON.stringify({ human: HUMAN, automation: AUTO }),
    })
    expect(result).toEqual({ ok: false })
  })
})
