import { mkdirSync, writeFileSync } from 'node:fs'
import { placeholder, postScan, preRedact } from '../apps/desktop/src/main/knowledge-entry-redact.ts'
import corpus from '../rust/crates/agent24-redact/tests/shared_corpus.json' with { type: 'json' }

// The desktop's fixed examples omitted from the original leak-check corpus.
const chain = 'localhost:1'.repeat(8)
const desktop = [
  '-----BEGIN RSA PRIVATE KEY-----\nMIIBogIBAAJB\n-----END RSA PRIVATE KEY-----',
  '1110101199003078873', '1101011990030788731', '9110101199003078873', chain,
  'order 123456789012345 shipped', 'ref110101199003078879z', 'see file:/srv/data/x',
  'password=hunter2 a@b.co 4111111111111111 /Users/x 10.0.0.1 https://example.com/home/y 12345678901234567',
  'profile:/x',
]
const boundaries = [
  'Bearer', 'flagbearer abc123', 'Bearer: abc123', 'Cookie: recipe notes', 'MyCookie: sid=test',
  'ghr_abcdefghijklmnopqrs', 'ASIAABCDEFGHIJKLMNO', 'ASIAabcdefghijklmnop',
  'order 12345678901234', 'ref11010119900307887x', 'ref11010119900307887X',
  '41111111111111115500000000000004', '110101199003078873110101199003078873',
  '🔎 https://example.com/UsErs/ada/x。', 'https://example.com/HOME/ada',
  String.raw`read \Users\ada\a.txt`, 'https://example.com/homepage/ada', 'https://example.com/users-guide',
  'filed:/srv/data',
]

// Only Rust expectations are specified here. Both desktop outputs always come from the TS module.
const exceptions = new Map([
  [chain, { reason: 'TS 最多替换四轮，Rust 继续到不动点', rust_text: placeholder('internal_address').repeat(8) }],
])
for (const [input, secret, reason] of [
  ['Bearer abc123', 'Bearer abc123', 'Rust 也覆盖短 Bearer 令牌'],
  ['use bEaReR a now', 'bEaReR a', 'Rust 也覆盖短 Bearer 令牌'],
  ['Cookie: sid=abc; lang=zh\r\nAccept: text/plain', 'sid=abc; lang=zh', 'Rust 也覆盖 Cookie 请求头'],
  ['set-cookie: sid=test; Path=/', 'sid=test; Path=/', 'Rust 也覆盖 Set-Cookie 响应头'],
  ['use ghr_abcdefghijklmnopqrst now', 'ghr_abcdefghijklmnopqrst', 'Rust 也覆盖 ghr_ 令牌'],
  ['ASIAABCDEF1234567890', 'ASIAABCDEF1234567890', 'Rust 也覆盖 ASIA 临时访问密钥'],
]) {
  const start = Buffer.byteLength(input.slice(0, input.indexOf(secret)))
  exceptions.set(input, {
    reason, rust_text: input.replace(secret, placeholder('credential')),
    rust_post_scan: [['credential', start, start + Buffer.byteLength(secret)]],
  })
}

const cases = []
const known_differences = []
const inputs = new Set([...corpus.cases.map(c => c.input), ...desktop, ...boundaries, ...exceptions.keys()])
for (const input of inputs) {
  const byte = offset => Buffer.byteLength(input.slice(0, offset))
  const row = {
    input, text: preRedact(input).text,
    post_scan: postScan(input).map(h => [h.category, byte(h.start), byte(h.end)]),
  }
  const difference = /^(open|see) file:\//.test(input)
    ? { reason: 'Rust 已整段替换 file: URL，TS 仅替换其中匹配的本地路径', rust_text: input.replace(/file:.*/, placeholder('path')) }
    : exceptions.get(input)
  if (difference) known_differences.push({ ...row, ...difference })
  else cases.push(row)
}

const dir = new URL('../rust/crates/agent24-redact/tests/fixtures/', import.meta.url)
mkdirSync(dir, { recursive: true })
const rows = list => list.map(row => '    ' + JSON.stringify(row)).join(',\n')
writeFileSync(new URL('redaction.json', dir), `{
  "generated_by": "node scripts/gen-redact-corpus.mjs",
  "cases": [
${rows(cases)}
  ],
  "known_differences": [
${rows(known_differences)}
  ]
}
`)
console.log(`${cases.length} 条对账语料，${known_differences.length} 条已知差异`)
