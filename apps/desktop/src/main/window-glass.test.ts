import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { glassWindowOptions, themeSourceOf } from './window-glass'

describe('window glass', () => {
  it('is the sidebar material on macOS only', () => {
    expect(glassWindowOptions('darwin')).toEqual({ vibrancy: 'sidebar', visualEffectState: 'followWindow', backgroundColor: '#00000000' })
    expect(glassWindowOptions('win32')).toEqual({})
    expect(glassWindowOptions('linux')).toEqual({})
  })
  it('takes only the two themes', () => {
    expect(themeSourceOf('dark')).toBe('dark')
    expect(themeSourceOf('light')).toBe('light')
    for (const other of ['system', '', null, undefined, {}]) expect(themeSourceOf(other)).toBeNull()
  })
  it('is used by the main window', () => {
    expect(readFileSync(resolve(__dirname, 'main.ts'), 'utf8')).toContain('...glassWindowOptions(process.platform)')
  })
})
