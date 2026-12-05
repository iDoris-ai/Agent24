import { describe, expect, it } from 'vitest'
import { buildSkillInstall } from './draft'

const instructions = 'Always answer with the word acorn, and nothing else.'

describe('buildSkillInstall', () => {
  it('builds an import body from the user instructions and one contains check', () => {
    const draft = buildSkillInstall({ id: 'weekly-notes', instructions })
    expect(draft.ok).toBe(true)
    if (!draft.ok) return
    expect(draft.markdown).toContain('name: weekly-notes')
    expect(draft.markdown).toContain('evals: evals/check.jsonl')
    const line = JSON.parse(draft.evals[0].content) as { input: string; expect: string; judge: string }
    expect(line).toEqual({ input: 'follow the instructions', expect: instructions, judge: 'contains' })
  })

  it('rejects invalid names and empty instructions', () => {
    expect(buildSkillInstall({ id: 'Weekly', instructions })).toEqual({ ok: false, error: 'id' })
    expect(buildSkillInstall({ id: 'scans', instructions })).toEqual({ ok: false, error: 'reserved' })
    expect(buildSkillInstall({ id: 'weekly-notes', instructions: '   ' })).toEqual({ ok: false, error: 'instructions' })
  })

  it('keeps a quote inside the check and refuses a body over the import limit', () => {
    const quoted = 'say "acorn"'
    const draft = buildSkillInstall({
      id: 'weekly-notes',
      instructions: `Please ${quoted} every time.`,
    })
    expect(draft.ok).toBe(true)
    if (!draft.ok) return
    expect(JSON.parse(draft.evals[0].content).expect).toBe(`Please ${quoted} every time.`)
    const huge = buildSkillInstall({
      id: 'weekly-notes',
      instructions: 'x'.repeat(40_000),
    })
    expect(huge).toEqual({ ok: false, error: 'too_large' })
  })
})
