import { describe, it, expect } from 'vitest'
import { existsSync } from 'node:fs'
import { resolve } from 'node:path'
import { parseSystemUsesLightTheme, trayImageFor } from './tray-icon'

const assets = resolve(__dirname, '../../assets')

describe('tray image per platform (FU-322)', () => {
  it('macOS keeps the template image', () => {
    expect(trayImageFor('darwin', false)).toEqual({ file: 'trayTemplate.png', template: true })
    expect(trayImageFor('darwin', true)).toEqual({ file: 'trayTemplate.png', template: true })
  })
  it('Windows follows the taskbar: dark symbol on a light taskbar, light symbol on a dark one', () => {
    expect(trayImageFor('win32', true)).toEqual({ file: 'trayDark.png', template: false })
    expect(trayImageFor('win32', false)).toEqual({ file: 'trayLight.png', template: false })
  })
  it('Linux uses the warm-white symbol', () => {
    expect(trayImageFor('linux', false)).toEqual({ file: 'trayLinux.png', template: false })
  })
  it('every picked file is shipped', () => {
    for (const [p, light] of [['darwin', false], ['win32', true], ['win32', false], ['linux', false]] as const) {
      expect(existsSync(resolve(assets, trayImageFor(p, light).file)), `${p}/${light}`).toBe(true)
    }
  })
})

describe('parseSystemUsesLightTheme', () => {
  const out = (v: string) => `\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\r\n    SystemUsesLightTheme    REG_DWORD    ${v}\r\n\r\n`
  it('reads the DWORD', () => {
    expect(parseSystemUsesLightTheme(out('0x1'))).toBe(true)
    expect(parseSystemUsesLightTheme(out('0x0'))).toBe(false)
  })
  it('counts a missing or unreadable value as a dark taskbar', () => {
    expect(parseSystemUsesLightTheme('')).toBe(false)
    expect(parseSystemUsesLightTheme('ERROR: The system was unable to find the specified registry key or value.')).toBe(false)
  })
})
