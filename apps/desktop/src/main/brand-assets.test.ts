import { describe, it, expect } from 'vitest'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

// VI V1.0: the icons (and the tray images, FU-322) are rendered from docs/design/vi/assets by
// tools/vi/render_icons.py. This checks what the app ships, not the drawing.
const desktop = resolve(__dirname, '../..')
const png = (name: string) => {
  const b = readFileSync(resolve(desktop, 'assets', name))
  expect(b.subarray(1, 4).toString('latin1'), name).toBe('PNG')
  // IHDR: width, height, bit depth, colour type (6 = RGBA)
  return { w: b.readUInt32BE(16), h: b.readUInt32BE(20), colour: b[25], bytes: b }
}

describe('brand assets', () => {
  it('ships the tray template image at 1x and 2x, with alpha', () => {
    expect(png('trayTemplate.png')).toMatchObject({ w: 16, h: 16, colour: 6 })
    expect(png('trayTemplate@2x.png')).toMatchObject({ w: 32, h: 32, colour: 6 })
  })
  it('ships the Windows tray images in both colours at 1x, 1.5x and 2x, and the Linux one (FU-322)', () => {
    for (const base of ['trayLight', 'trayDark']) {
      expect(png(`${base}.png`)).toMatchObject({ w: 16, h: 16, colour: 6 })
      expect(png(`${base}@1.5x.png`)).toMatchObject({ w: 24, h: 24, colour: 6 })
      expect(png(`${base}@2x.png`)).toMatchObject({ w: 32, h: 32, colour: 6 })
    }
    expect(png('trayLinux.png')).toMatchObject({ w: 32, h: 32, colour: 6 })
  })
  it('packs the tray images and loads the picked one in main', () => {
    const pkg = JSON.parse(readFileSync(resolve(desktop, 'package.json'), 'utf8'))
    expect(pkg.build.files).toContain('assets/tray*.png')
    const main = readFileSync(resolve(desktop, 'src/main/main.ts'), 'utf8')
    expect(main).toContain('trayImageFor(process.platform')
    expect(main).toContain('setTemplateImage(true)')
    expect(main).not.toContain('nativeImage.createEmpty()')
  })
  it('app icon is the 1024 VI icon and records which drawing it came from', () => {
    expect(png('icon.png')).toMatchObject({ w: 1024, h: 1024 })
    const stamp = JSON.parse(readFileSync(resolve(desktop, 'assets/brand-source.json'), 'utf8'))
    for (const [file, sha] of Object.entries(stamp.sources as Record<string, string>)) {
      const now = createHash('sha256').update(readFileSync(resolve(desktop, '../..', file))).digest('hex')
      expect(now, `${file} changed: rerun python3 tools/vi/render_icons.py`).toBe(sha)
    }
    expect(Object.keys(stamp.sources).sort()).toEqual([
      'docs/design/vi/assets/agent24-icon-small.svg',
      'docs/design/vi/assets/agent24-icon.svg',
      'docs/design/vi/assets/agent24-symbol-mono.svg',
    ])
  })
})
