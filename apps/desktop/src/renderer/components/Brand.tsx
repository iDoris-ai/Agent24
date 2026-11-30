// VI V1.0 (docs/design/vi/README.md). The simplified symbol and the outlined
// wordmark, drawn with theme variables so they follow dark / light.
// Geometry is docs/design/vi/assets/agent24-symbol-small-dark.svg: 100-unit
// grid, core r 13.23, nodes r 6.96 at 0° / 120° / 240°, round-capped lines
// 4.88 wide in the logo line colour. Do not redraw or retype.
import wordmarkSvg from '../assets/brand/agent24-wordmark.svg?raw'

const NODES = [[82.04, 50], [33.98, 22.25], [33.98, 77.75]] as const

/** 简化符号（不带 24）：小于 64 px，或和字标并排时用。 */
export function BrandMark({ className }: { className?: string }) {
  return (
    <svg className={className} viewBox="25.02 13.29 65.98 73.41" aria-hidden="true">
      {NODES.map(([x, y]) => (
        <line key={`l${y}`} x1={50} y1={50} x2={x} y2={y} stroke="var(--brand-line)" strokeWidth={4.88} strokeLinecap="round" />
      ))}
      {NODES.map(([x, y]) => <circle key={`n${y}`} cx={x} cy={y} r={6.96} fill="var(--text)" />)}
      <circle cx={50} cy={50} r={13.23} fill="var(--accent)" />
    </svg>
  )
}

// The asset's own markup, minus the root colour so it takes the page's.
const WORDMARK = /<svg[^>]*viewBox="([^"]+)"[^>]*>(.*)<\/svg>/s.exec(wordmarkSvg)

/** 字标：Inter Bold 已转曲，颜色跟随 `color`。 */
export function Wordmark({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      viewBox={WORDMARK?.[1]}
      role="img"
      aria-label="Agent24"
      fill="currentColor"
      dangerouslySetInnerHTML={{ __html: WORDMARK?.[2] ?? '' }}
    />
  )
}
