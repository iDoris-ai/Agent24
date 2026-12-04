// A whole plain-text turn that only asks which model is in use. The match is
// the normalized message itself, so a task, a second sentence, or a file
// note is left on the ordinary send path.

const ZH = new Set([
  '你现在是啥模型',
  '你现在是什么模型',
  '你是啥模型',
  '你是什么模型',
  '你现在是哪个模型',
  '你是哪个模型',
  '你现在用的是啥模型',
  '你现在用的是什么模型',
  '你现在用的啥模型',
  '你现在用的什么模型',
  '你用的是啥模型',
  '你用的是什么模型',
  '你的模型是啥',
  '你的模型是什么',
  '你模型是啥',
  '你模型是什么',
  '当前模型是什么',
  '当前模型是啥',
  '你模型规格型号是',
  '你模型规格型号是什么',
  '你模型规格型号是啥',
  '你的模型规格型号是',
  '你的模型规格型号是什么',
  '你的模型规格型号是啥',
])

const EN = new Set([
  'what model are you',
  'which model are you',
  'what is your model',
  "what's your model",
  'whats your model',
  'what model are you using',
  'which model are you using',
  'what model is this',
])

const TRAIL_PUNCT = /[?？!！。．.]+$/u
const WRAP = /^[「『"'“](.+)[」』"'”]$/u

/** True only when the whole message is one of the pure identity asks. */
export function asksCurrentModel(text: string): boolean {
  const raw = text.trim()
  if (!raw || raw.includes('\n')) return false
  let s = raw.replace(/\s+/g, ' ')
  const wrapped = WRAP.exec(s)
  if (wrapped?.[1]) s = wrapped[1].trim().replace(/\s+/g, ' ')
  s = s.replace(TRAIL_PUNCT, '').trim()
  if (!s || /[?？!！。．.,，、;；:：]/.test(s)) return false
  const zh = s.replace(/ /g, '').replace(/^(?:请问|请告诉我)/, '').replace(/(?:吗|呢|啊|呀)$/, '')
  if (ZH.has(zh)) return true
  return EN.has(s.toLowerCase().replace(/[’‘]/g, "'"))
}
