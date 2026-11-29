// 界面写法的「只减不增」检查（docs/ui/REVAMP-PLAN.md P1）。
// 扫描渲染层的非测试 .ts/.tsx/.css，按文件数四项：行内样式、散落颜色、非六档字号、emoji。
// 任一文件、任一项和基线（style-ratchet.baseline.json）不一致就失败：多了要改代码，
// 少了说明改好了，跑下面的命令把基线收紧：
//   UPDATE_UI_BASELINE=1 pnpm exec vitest run src/renderer/ui/style-ratchet.test.ts
import { readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join, relative } from 'node:path'
import { describe, expect, it } from 'vitest'

type Counts = { inlineStyle: number; color: number; fontSize: number; emoji: number }
const KEYS: Array<keyof Counts> = ['inlineStyle', 'color', 'fontSize', 'emoji']
const ROOT = join(__dirname, '..')
const BASELINE = join(__dirname, 'style-ratchet.baseline.json')
const UPDATE_COMMAND = 'UPDATE_UI_BASELINE=1 pnpm exec vitest run src/renderer/ui/style-ratchet.test.ts'

// VI 字号六档：22/700、16/600、14/600、13/400、12/400、11/600。
const SIX = new Set(['22', '16', '14', '13', '12', '11'])
// 只有全局主题块里的变量定义可以写颜色字面量。
const THEME_BLOCKS = new Set([':root', '.app.light'])

const HEX = /(?<![\w&#$])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![\w-])/g
const FUNC_COLOR = /\b(?:rgba?|hsla?)\(/g
const EMOJI = /\p{Extended_Pictographic}/gu
const NOT_EMOJI = new Set(['©', '®', '™'])

function count(text: string, re: RegExp): number { return (text.match(re) ?? []).length }
function colors(text: string): number { return count(text, HEX) + count(text, FUNC_COLOR) }
function emoji(text: string): number { return (text.match(EMOJI) ?? []).filter((c) => !NOT_EMOJI.has(c)).length }

function cssFontSizeBad(value: string): boolean {
  const v = value.trim().replace(/\s*!important$/, '')
  if (v.includes('var(--fs-') || v === 'inherit') return false
  const px = /^(\d+(?:\.\d+)?)px$/.exec(v)
  return !(px && SIX.has(px[1]))
}
function cssFontShorthandBad(value: string): boolean {
  if (value.includes('var(--fs-')) return false
  const m = /(?:^|\s)(\d+(?:\.\d+)?)(px|em|rem|%)(?=\s|\/|$)/.exec(value)
  return m != null && !(m[2] === 'px' && SIX.has(m[1]))
}

function scanCss(source: string): Counts {
  const text = source.replace(/\/\*[\s\S]*?\*\//g, '')
  const out: Counts = { inlineStyle: 0, color: 0, fontSize: 0, emoji: emoji(text) }
  const stack: string[] = []
  let buf = ''
  const declaration = (raw: string) => {
    const decl = raw.trim()
    const colon = decl.indexOf(':')
    if (colon < 0) return
    const prop = decl.slice(0, colon).trim().toLowerCase()
    const value = decl.slice(colon + 1)
    const isThemeVar = prop.startsWith('--') && THEME_BLOCKS.has(stack[stack.length - 1] ?? '')
    if (!isThemeVar) out.color += colors(value)
    if (prop === 'font-size' && cssFontSizeBad(value)) out.fontSize++
    if (prop === 'font' && cssFontShorthandBad(value)) out.fontSize++
  }
  for (const ch of text) {
    if (ch === '{') { stack.push(buf.trim()); buf = '' } else if (ch === '}') { declaration(buf); buf = ''; stack.pop() } else if (ch === ';') { declaration(buf); buf = '' } else buf += ch
  }
  return out
}

function scanTs(source: string): Counts {
  const text = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:\\'"`])\/\/.*$/gm, '$1')
  let fontSize = 0
  for (const m of text.matchAll(/\bfontSize\s*[:=]\s*\{?\s*([^,}\n]+)/g)) {
    const v = m[1].trim().replace(/^['"`]|['"`]$/g, '')
    if (v.includes('var(--fs-')) continue
    const n = /^(\d+(?:\.\d+)?)(px)?$/.exec(v)
    if (!(n && SIX.has(n[1]))) fontSize++
  }
  for (const m of text.matchAll(/font-size\s*:\s*([^;'"`}\n]+)/g)) if (cssFontSizeBad(m[1])) fontSize++
  return { inlineStyle: count(text, /style=\{\{/g), color: colors(text), fontSize, emoji: emoji(text) }
}

function walk(dir: string, files: string[] = []): string[] {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) walk(path, files)
    else if (/\.(tsx?|css)$/.test(entry.name) && !/\.(test|spec)\.tsx?$/.test(entry.name) && !entry.name.endsWith('.d.ts')) files.push(path)
  }
  return files
}

function scanAll(): Record<string, Counts> {
  const result: Record<string, Counts> = {}
  for (const path of walk(ROOT).sort()) {
    const source = readFileSync(path, 'utf8')
    const counts = path.endsWith('.css') ? scanCss(source) : scanTs(source)
    if (KEYS.some((k) => counts[k] > 0)) result[relative(ROOT, path).split('\\').join('/')] = counts
  }
  return result
}

function totals(table: Record<string, Counts>): Counts {
  const sum: Counts = { inlineStyle: 0, color: 0, fontSize: 0, emoji: 0 }
  for (const c of Object.values(table)) for (const k of KEYS) sum[k] += c[k]
  return sum
}

describe('界面写法只减不增', () => {
  it('四项计数和基线一致', () => {
    const now = scanAll()
    if (process.env.UPDATE_UI_BASELINE) {
      writeFileSync(BASELINE, `${JSON.stringify({ totals: totals(now), files: now }, null, 2)}\n`)
      return
    }
    const base = JSON.parse(readFileSync(BASELINE, 'utf8')) as { files: Record<string, Counts> }
    const zero: Counts = { inlineStyle: 0, color: 0, fontSize: 0, emoji: 0 }
    const more: string[] = []
    const fewer: string[] = []
    for (const file of new Set([...Object.keys(now), ...Object.keys(base.files)])) {
      const a = base.files[file] ?? zero
      const b = now[file] ?? zero
      for (const k of KEYS) {
        if (b[k] > a[k]) more.push(`${file} ${k}: ${a[k]} → ${b[k]}`)
        else if (b[k] < a[k]) fewer.push(`${file} ${k}: ${a[k]} → ${b[k]}`)
      }
    }
    expect(more, '这些文件比基线多了，改用变量、六档字号、ui/ 组件或 Icon，不要加新的').toEqual([])
    expect(fewer, `比基线少了，跑 ${UPDATE_COMMAND} 收紧基线并一起提交`).toEqual([])
  })
})
