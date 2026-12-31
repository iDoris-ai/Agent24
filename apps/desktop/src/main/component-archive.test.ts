import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'

import {
  assertExtractedEntriesAreRegular,
  makeInstalledTreeReadOnly,
  makeInstalledTreeWritableForRemoval,
  resolveLocalDownloadOverride,
} from './component-archive'

const tempDirs: string[] = []
function tmpDir(prefix: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}
afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    makeInstalledTreeWritableForRemoval(dir)
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

describe('loopback download override (release verification hook)', () => {
  const ENV = 'A24_TEST_LOCAL_BASE_URL'

  it('is off unless set, and only accepts plain-http loopback URLs without credentials', () => {
    expect(resolveLocalDownloadOverride({}, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: '' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'not a url' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'https://127.0.0.1:8080/' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://example.com:8080/' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://192.168.1.5:8080/' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://user:pw@127.0.0.1:8080/' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://127.0.0.1:8080' }, ENV)?.href).toBe('http://127.0.0.1:8080/')
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://[::1]:9000/dist' }, ENV)?.href).toBe('http://[::1]:9000/dist/')
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://localhost:9000/dist' }, ENV)).toBeNull()
    expect(resolveLocalDownloadOverride({ [ENV]: 'http://127.0.0.1.example:8080/' }, ENV)).toBeNull()
  })
})

describe('read-only installed tree', () => {
  it('clears only the write bits, so a bundled executable stays executable, and can be made writable again', () => {
    const root = tmpDir('a24-archive-ro-')
    fs.mkdirSync(path.join(root, 'bin'))
    fs.writeFileSync(path.join(root, 'bin', 'tool'), '#!/bin/sh\n', { mode: 0o755 })
    fs.writeFileSync(path.join(root, 'data.txt'), 'x', { mode: 0o644 })
    makeInstalledTreeReadOnly(root)
    expect(fs.statSync(path.join(root, 'bin', 'tool')).mode & 0o777).toBe(0o555)
    expect(fs.statSync(path.join(root, 'data.txt')).mode & 0o777).toBe(0o444)
    expect(fs.statSync(root).mode & 0o222).toBe(0)
    makeInstalledTreeWritableForRemoval(root)
    expect(fs.statSync(root).mode & 0o777).toBe(0o700)
  })
})

describe('extracted component entries', () => {
  it('rejects hardlinks and non-regular files, and leaves directories and symlinks to the other checks', async () => {
    const root = tmpDir('a24-archive-irregular-')
    fs.mkdirSync(path.join(root, 'sub'))
    fs.writeFileSync(path.join(root, 'sub', 'plain.txt'), 'ok')
    fs.symlinkSync('plain.txt', path.join(root, 'sub', 'link.txt'))
    expect(() => assertExtractedEntriesAreRegular(root)).not.toThrow()

    const file = path.join(root, 'sub', 'a.txt')
    fs.writeFileSync(file, 'x')
    fs.linkSync(file, path.join(root, 'sub', 'b.txt'))
    expect(() => assertExtractedEntriesAreRegular(root)).toThrow(/hardlink/)
    fs.unlinkSync(path.join(root, 'sub', 'b.txt'))
    fs.unlinkSync(file)

    const fifo = path.join(root, 'sub', 'pipe')
    execFileSync('mkfifo', [fifo])
    expect(() => assertExtractedEntriesAreRegular(root)).toThrow(/non-regular/)
    fs.unlinkSync(fifo)

    const sockPath = path.join(root, 'sub', 's.sock')
    const sock = net.createServer()
    await new Promise<void>((resolve) => sock.listen(sockPath, resolve))
    try {
      expect(() => assertExtractedEntriesAreRegular(root)).toThrow(/non-regular/)
    } finally {
      await new Promise((resolve) => sock.close(resolve))
    }
  })
})
