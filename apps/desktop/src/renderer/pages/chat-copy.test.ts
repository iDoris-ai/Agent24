import { describe, expect, it } from 'vitest'
import { chatMessages } from './Chat.i18n'

// UI polish 04 (David): what the assistant page tells the user carries no
// program names, commands or ids: 「agent24 tui」「agent24d」「schema」「agent 模式」.
const KEYS = ['task.decideInTui', 'knowledge.via', 'knowledge.inactive', 'reply.backendNotReady'] as const
const INTERNAL = /agent24d|daemon|schema|agent24 (tui|service)|agent 模式|agent mode|โหมด agent/i

describe('assistant page copy', () => {
  for (const locale of ['en', 'zh', 'th'] as const) {
    it.each(KEYS)(`${locale} %s says nothing internal`, (key) => {
      expect(chatMessages[locale][key]).not.toMatch(INTERNAL)
    })
  }
})

// Knowledge on but not in effect is a binding gap. The line must not tell
// every user to turn off "start at login".
const LOGIN_START = /登录启动|start at login|เข้าสู่ระบบ/

describe('knowledge inactive copy', () => {
  it.each(['en', 'zh', 'th'] as const)('%s does not tell everyone to turn off start at login', (locale) => {
    expect(chatMessages[locale]['knowledge.inactive']).not.toMatch(LOGIN_START)
  })
})
