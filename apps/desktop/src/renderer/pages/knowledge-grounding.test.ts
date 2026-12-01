import { describe, it, expect } from 'vitest'
import { citedChunks, grounding, withoutMadeUpSources } from './knowledge-grounding'

const DOC = 'b512455b-6df2-4419-8df1-72126627085c'
const CHUNK = '22b86b23-4bce-4898-9e43-9c62411f54c9'
/** The record's L7-K0 fields, nothing found or refused. */
const base = { search_refused: false, found_passages: 0, found_titles: [] as string[] }
const read = (...ids: [string, string][]) => ({
  ...base,
  searched: true,
  read_chunks: ids.map(([knowledge_id, chunk_id]) => ({ knowledge_id, chunk_id })),
})

describe('knowledge-grounding', () => {
  it('finds every source an answer names, once each, however it is written', () => {
    const text = `煮沸 1 分钟。\n来源 / Sources\n- s01-02-zh-water-2025.pdf，${DOC}#${CHUNK}\n- doc-7#chk-71（又见 doc-7#chk-71）\nSources:doc-9#chk-99；d#c 与 C# 语言、#1515`
    expect(citedChunks(text)).toEqual([`${DOC}#${CHUNK}`, 'doc-7#chk-71', 'doc-9#chk-99', 'd#c'])
  })

  it('a source written right after a colon or with short IDs is still checked', () => {
    // Read back: stands even with "Sources:" against it.
    expect(grounding('Sources:doc-7#chk-71', read(['doc-7', 'chk-71']))).toEqual({ kind: 'read', unread: [] })
    // Not read back: marked, not passed over.
    expect(grounding('答案。Sources:doc-9#chk-99', read(['doc-7', 'chk-71'])).unread).toEqual(['doc-9#chk-99'])
    expect(grounding('来源：d#c', read(['doc-7', 'chk-71'])).unread).toEqual(['d#c'])
    expect(grounding('来源：d#c', read(['d', 'c'])).unread).toEqual([])
    // At the end of a sentence, still the source read.
    expect(grounding('见 doc-7#chk-71. 以及 doc-7#chk-71:', read(['doc-7', 'chk-71'])).unread).toEqual([])
    // A longer ID that starts or ends with one read is another source.
    expect(grounding('来源：doc-7#chk-712', read(['doc-7', 'chk-71'])).unread).toEqual(['doc-7#chk-712'])
    expect(grounding('来源：fake-doc-7#chk-71', read(['doc-7', 'chk-71'])).unread).toEqual(['fake-doc-7#chk-71'])
    // Markdown around a source read is not part of it.
    expect(grounding('~~doc-7#chk-71~~ 与 **doc-7#chk-71**', read(['doc-7', 'chk-71'])).unread).toEqual([])
    // Two sources written together are checked one by one.
    expect(grounding('doc-7#chk-71+fake-doc-8#chk-81', read(['doc-7', 'chk-71'])).unread).toEqual(['fake-doc-8#chk-81'])
  })

  it('an answer from a run that called no Knowledge tool says so, and none of its sources stand', () => {
    const text = `可以饮用。来源：s01-02-zh-water-2025.pdf，${DOC}#${CHUNK}`
    expect(grounding(text, { ...base, searched: false, read_chunks: [] })).toEqual({ kind: 'notSearched', unread: [`${DOC}#${CHUNK}`] })
    // A run without a binding searched nothing either.
    expect(grounding(text, null)).toEqual({ kind: 'notSearched', unread: [`${DOC}#${CHUNK}`] })
  })

  it('a source the run did not read back is marked, the ones it read stand', () => {
    const text = `答案。来源：doc-7#chk-71；${DOC}#${CHUNK}`
    expect(grounding(text, read(['doc-7', 'chk-71']))).toEqual({ kind: 'read', unread: [`${DOC}#${CHUNK}`] })
    // The same chunk of another document is another source.
    expect(grounding('来源：doc-8#chk-71', read(['doc-7', 'chk-71']))).toEqual({ kind: 'read', unread: ['doc-8#chk-71'] })
  })

  it('a normal answer, every source read back, is labelled as before', () => {
    expect(grounding('答案。来源：doc-7#chk-71', read(['doc-7', 'chk-71']))).toEqual({ kind: 'read', unread: [] })
  })

  it('a search with nothing read back is not an answer from Knowledge', () => {
    expect(grounding('答案。来源：doc-7#chk-71', { ...base, searched: true, read_chunks: [] })).toEqual({ kind: 'nothingRead', unread: ['doc-7#chk-71'] })
  })
})

describe('grounding (K3: a source written the model\'s own way)', () => {
  it('takes `file.pdf#<document id>` as the document the run read, and still marks a made-up one', () => {
    const knowledge = { ...base, searched: true, read_chunks: [{ knowledge_id: '17b1f6d6-c8a6-4c99-bd44-83d2d5ad3c4d', chunk_id: 'a1457516-da54-469f-bf96-a16dd9ef9460' }] }
    const text = 'Boil for 3 minutes.\n来源：s01-02-en-epa-boil-water.pdf#17b1f6d6-c8a6-4c99-bd44-83d2d5ad3c4d\nother.pdf#00000000-0000-0000-0000-000000000000'
    expect(grounding(text, knowledge)).toEqual({ kind: 'read', unread: ['pdf#00000000-0000-0000-0000-000000000000'] })
  })
})

// Each answer is one the local model gave without searching (measure/t3.jsonl).
describe('withoutMadeUpSources (UI-23)', () => {
  const none = { ...base, searched: false, read_chunks: [] }
  it.each([
    ['公司的出差餐费标准为每天200元，具体以最新制度文件为准。  \n来源 / Sources  \n公司制度手册#202309', '公司的出差餐费标准为每天200元，具体以最新制度文件为准。'],
    ['午餐补助标准为每日200元，交通补贴按实际里程计算。来源 / Sources: 公司制度文件#2023-05-20-143542', '午餐补助标准为每日200元，交通补贴按实际里程计算。'],
    ['《红楼梦》的作者是曹雪芹。\n\n来源 / Sources\n《红楼梦》（knowledge_id:123#chunk_456）', '《红楼梦》的作者是曹雪芹。'],
    ['入职满1年可享5天。来源 / Sources：员工手册#chapter3', '入职满1年可享5天。'],
    ['答案。\n\n**来源 / Sources**\n- 员工手册\n- 差旅办法 a#b\n', '答案。'],
    ['答案。\n来源：报销.txt a1#b2', '答案。'],
    ['答案。来源 / Sources: 无（基于常识回答）', '答案。'],
  ])('drops the list an answer that did not search closes with: %s', (text, shown) => {
    expect(withoutMadeUpSources(text, none)).toBe(shown)
  })
  // Codex C1: 「来源」 is an ordinary field or heading too.
  it.each([
    '资金流向分为两部分。\n来源：经营收入和融资。\n用途：扩大生产。',
    '- **作用**：抗氧化\n- **来源**：柑橘\n- **缺乏**：坏血病\n\n总之要多吃水果。',
    '## 作用\n抗氧化\n\n## 来源\n柑橘\n\n## 缺乏\n坏血病',
    '**来源：** 柑橘\n**需要量：** 100 毫克',
    '茶叶的起源有三说。\n来源：云南',
    '答案。\n\n来源 / Sources\n员工手册\n\n另外请注意有效期。',
    '答案。\n来源 / Sources：员工手册\n注意：以上仅供参考',
    '模板如下：\n~~~text\n来源 / Sources: manual entry\n保留本行\n~~~',
  ])('keeps an answer whose 「来源」 is not the list it closes with: %s', (text) => {
    expect(withoutMadeUpSources(text, none)).toBe(text)
  })
  // 28: the nested repeat took seconds on it, so going back to one is red, not hung.
  it.each(['-', '_', '*', '#', '>', '- ', '* '])('reads a long rule of %j at once', (mark) => {
    const at = performance.now()
    const text = `答案。\n${mark.repeat(28)}\n后面还有。`
    expect(withoutMadeUpSources(text, none)).toBe(text)
    expect(performance.now() - at).toBeLessThan(200)
  })
  it('keeps the rest: one that searched, no binding, a web address, the word in a sentence, nothing else left', () => {
    const list = '答案。\n来源 / Sources\n报销.txt'
    expect(withoutMadeUpSources(list, { ...none, searched: true })).toBe(list)
    expect(withoutMadeUpSources(list, null)).toBe(list)
    for (const text of ['答案。\n来源：https://example.com/a', '资金的来源：有三种说法，都不确定。', '来源 / Sources\n报销.txt', '没有来源。']) expect(withoutMadeUpSources(text, none)).toBe(text)
  })
})
