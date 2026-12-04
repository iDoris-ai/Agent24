import { describe, expect, it } from 'vitest'
import { asksCurrentModel } from './model-status'

describe('asksCurrentModel', () => {
  it.each([
    '你现在是啥模型',
    '你模型规格型号是?',
    '你模型规格型号是？',
    '  你现在是啥模型  ',
    '你现在是什么模型',
    '你是什么模型吗',
    'what model are you',
    'What model are you?',
    "what's your model",
  ])('matches a pure identity ask: %s', (text) => {
    expect(asksCurrentModel(text)).toBe(true)
  })

  it.each([
    '你现在是啥模型？帮我写一段介绍',
    '帮我写一段产品介绍',
    '你现在是啥模型，用它翻译这段',
    '你现在是啥模型\n再帮我总结',
    '你的参数量是多少',
    '你跑在哪张 GPU 上',
    '用当前模型翻译 hello',
    '你是谁',
    '记住我喜欢喝茶',
    '你模型规格型号是什么意思',
    'what model are you and summarize this',
    'what model should I use for translation',
    '',
    '   ',
  ])('does not match: %s', (text) => {
    expect(asksCurrentModel(text)).toBe(false)
  })
})
