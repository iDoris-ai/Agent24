// @vitest-environment jsdom
import { describe, it, expect } from 'vitest'
import { render } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { BrandMark, Wordmark } from './Brand'

const root = resolve(__dirname, '../../../../..')
const read = (p: string) => readFileSync(resolve(root, p), 'utf8')

describe('BrandMark (VI V1.0 简化符号)', () => {
  it('draws a gold core and three nodes at 0° / 120° / 240°, with no 24', () => {
    const { container } = render(<BrandMark className="x" />)
    const svg = container.querySelector('svg.x')!
    expect(svg).toHaveAttribute('aria-hidden', 'true')
    const circles = [...svg.querySelectorAll('circle')]
    expect(circles).toHaveLength(4)
    const nodes = circles.filter((c) => c.getAttribute('fill') === 'var(--text)')
    expect(nodes.map((c) => [c.getAttribute('cx'), c.getAttribute('cy')])).toEqual([['82.04', '50'], ['33.98', '22.25'], ['33.98', '77.75']])
    const core = circles.find((c) => c.getAttribute('fill') === 'var(--accent)')!
    expect(core).toHaveAttribute('r', '13.23')
    expect(svg.querySelectorAll('line')).toHaveLength(3)
    // Same drawing as the VI asset: same view box, lines in the weak text colour.
    const asset = read('docs/design/vi/assets/agent24-symbol-small-dark.svg')
    expect(asset).toContain(`viewBox="${svg.getAttribute('viewBox')}"`)
    expect(asset).toContain('r="13.23"')
    expect(svg.querySelector('line')).toHaveAttribute('stroke', 'var(--weak)')
    expect(svg.querySelector('path, text')).toBeNull()
  })
})

describe('Wordmark', () => {
  it('is the outlined wordmark in the current text colour, named Agent24', () => {
    const { container, getByRole } = render(<Wordmark className="w" />)
    expect(getByRole('img', { name: 'Agent24' })).toHaveClass('w')
    expect(container.querySelector('svg path')).not.toBeNull()
    expect(container.querySelector('svg')).not.toHaveAttribute('color')
  })
})

describe('brand assets shipped with the renderer', () => {
  it.each([
    ['docs/design/vi/assets/agent24-icon.svg', 'agent24-icon.svg'],
    ['docs/design/vi/assets/agent24-wordmark.svg', 'agent24-wordmark.svg'],
    ['docs/design/assets/idoris-mascot/idle.svg', 'idoris-idle.svg'],
  ])('%s is copied unchanged', (source, copy) => {
    expect(read(`apps/desktop/src/renderer/assets/brand/${copy}`)).toBe(read(source))
  })
})

describe('styles.css follows the VI', () => {
  const css = read('apps/desktop/src/renderer/styles.css') + read('apps/desktop/src/renderer/shell.css') + read('apps/desktop/src/renderer/ui/ui.css') + read('apps/desktop/src/renderer/pages/chat/chat.css')
  const rule = (selector: string) => {
    const at = css.indexOf(`${selector} {`)
    expect(at, selector).toBeGreaterThanOrEqual(0)
    return css.slice(at, css.indexOf('}', at))
  }
  it('user bubble is surface2 with a fine border, not solid gold', () => {
    const r = rule('.message.user .message-bubble')
    expect(r).toContain('background: var(--surface2)')
    expect(r).toContain('var(--border-strong)')
    expect(r).not.toContain('--accent')
  })
  it('a switch that is on uses the text colour, not gold', () => {
    expect(rule('.settings-switch[aria-checked="true"]')).not.toContain('--accent')
    expect(rule('.settings-switch[aria-checked="true"] .settings-switch-knob')).not.toContain('--accent')
    expect(rule('.settings-switch[aria-checked="true"]')).toContain('background: var(--text)')
  })
  it('the sidebar brand is text colour, and a disabled send key stays neutral', () => {
    expect(rule('.sidebar-logo')).not.toContain('--accent')
    // VI-04: clear the macOS traffic lights (hiddenInset title bar).
    expect(rule('.app.mac .sidebar-logo')).toContain('padding-top: 40px')
    expect(rule('.send-btn:disabled')).toContain('background: var(--surface2)')
  })
})
