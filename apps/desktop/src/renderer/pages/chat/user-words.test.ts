import { describe, expect, it } from 'vitest'
import { userWords } from './user-words'
import { CROSS_HINT, KNOWLEDGE_HINT, knowledgePrompt } from '../chat-knowledge'
import { withDocument } from './doc-context'
import { docAgentPrompt } from './doc-intent'

describe('userWords', () => {
  it('drops what the App puts before the words', () => {
    expect(userWords(knowledgePrompt('烧开水要多久'))).toBe('烧开水要多久')
    expect(userWords(`${KNOWLEDGE_HINT}\n${CROSS_HINT}\n两个库怎么说`)).toBe('两个库怎么说')
    const doc = { id: 'd1', title: '合同', revision: 1 } as Parameters<typeof withDocument>[0]
    expect(userWords(withDocument(doc, { text: '正文\n>>>\n\n第二段', cut: true }, '总结一下'))).toBe('总结一下')
    expect(userWords(docAgentPrompt({ id: 'd1', title: '合同' }, '把甲方改一下'))).toBe('把甲方改一下')
    expect(userWords(docAgentPrompt(null, '合并两份 PDF'))).toBe('合并两份 PDF')
  })
  it('leaves other prompts alone', () => {
    expect(userWords('Summarize the weekly report')).toBe('Summarize the weekly report')
    expect(userWords('第一行\n第二行')).toBe('第一行 第二行')
    expect(userWords(KNOWLEDGE_HINT)).toBe(KNOWLEDGE_HINT)
  })
})
