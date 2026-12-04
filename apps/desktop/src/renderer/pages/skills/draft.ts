// Activation checks that the imported body still contains the authored instructions.

const SKILL_ID = /^[a-z0-9][a-z0-9-]{1,31}$/
const EVAL_NAME = 'evals/check.jsonl'
const BODY_MAX_BYTES = 32 * 1024

export type SkillDraftError = 'id' | 'reserved' | 'instructions' | 'too_large'

export interface SkillInstallDraft {
  markdown: string
  evals: Array<{ name: string; content: string }>
}

export function buildSkillInstall(input: {
  id: string
  instructions: string
}): { ok: true } & SkillInstallDraft | { ok: false; error: SkillDraftError } {
  const id = input.id.trim()
  if (id === 'scans') return { ok: false, error: 'reserved' }
  if (!SKILL_ID.test(id)) return { ok: false, error: 'id' }
  const instructions = input.instructions.trim()
  if (instructions.length === 0) return { ok: false, error: 'instructions' }
  const summary = instructions.split(/\r?\n/, 1)[0].slice(0, 120)
  const markdown = [
    '---',
    `name: ${id}`,
    'version: 0.1.0',
    `description: ${JSON.stringify(summary)}`,
    'requires: []',
    'mode: manual',
    `evals: ${EVAL_NAME}`,
    '---',
    instructions,
    '',
  ].join('\n')
  const content = JSON.stringify({ input: 'follow the instructions', expect: instructions, judge: 'contains' })
  if (byteLength(markdown) > BODY_MAX_BYTES || byteLength(content) > BODY_MAX_BYTES) {
    return { ok: false, error: 'too_large' }
  }
  return { ok: true, markdown, evals: [{ name: EVAL_NAME, content }] }
}

function byteLength(text: string): number {
  return new TextEncoder().encode(text).length
}
