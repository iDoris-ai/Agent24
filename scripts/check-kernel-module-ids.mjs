#!/usr/bin/env node
// R-01: count quoted kernel module id literals in agent24d non-test code.
// Report-only by default (exit 0 even with hits); --enforce exits 1 on any
// counted hit. `idoris` is listed separately and never counted.
// Test code is excluded: tests/ directories, tests.rs, *_tests.rs, and each
// item annotated with #[cfg(test)] (one fn/impl/field/use/mod, not the rest
// of the file). Comment lines are stripped before counting. Raw strings and
// character literals are lexed so their quotes do not shift later counts.

import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SCAN_SUBDIR = path.join('rust', 'apps', 'agent24d', 'src');
const MODULE_IDS = [
  'sin90',
  'documents',
  'email',
  'forms',
  'agentear',
  'hyphae',
  'open-design',
  'weknora-lite',
  'ark',
  'knowledge',
  'cos72',
];
// Listed in the report but never counted toward --enforce.
const SEPARATE_IDS = ['idoris'];
const LITERAL = new RegExp(`"(${[...MODULE_IDS, ...SEPARATE_IDS].join('|')})"`, 'g');
const CFG_TEST = '#[cfg(test)]';

// Test sources only: tests/ directories, tests.rs, *_tests.rs.
function skipped(rel) {
  const parts = rel.split(path.sep);
  if (parts.includes('tests')) return true;
  const base = path.basename(rel);
  return base === 'tests.rs' || base.endsWith('_tests.rs');
}

function isIdentChar(c) {
  return c !== undefined && /[A-Za-z0-9_]/.test(c);
}

function skipWs(text, i) {
  while (i < text.length && (text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')) i += 1;
  return i;
}

function isWordAt(text, i, word) {
  if (!text.startsWith(word, i)) return false;
  return !isIdentChar(text[i + word.length]);
}

function readIdent(text, i) {
  if (!/[A-Za-z_]/.test(text[i] || '')) return '';
  let j = i + 1;
  while (isIdentChar(text[j])) j += 1;
  return text.slice(i, j);
}

// End index of a raw string, character literal, or normal string starting at
// i. Null when i is not the start of one. Lifetimes (`'a`) are not chars.
function scanStringOrChar(text, i) {
  if (i > 0 && isIdentChar(text[i - 1])) return null;
  const raw = matchRawString(text, i);
  if (raw !== null) return raw;
  const ch = matchCharLiteral(text, i);
  if (ch !== null) return ch;
  return matchNormalString(text, i);
}

function matchRawString(text, i) {
  let j = i;
  if ((text[j] === 'b' || text[j] === 'c') && text[j + 1] === 'r') j += 1;
  if (text[j] !== 'r') return null;
  j += 1;
  let hashes = 0;
  while (text[j] === '#') {
    hashes += 1;
    j += 1;
  }
  if (text[j] !== '"') return null;
  j += 1;
  const closer = `"${'#'.repeat(hashes)}`;
  const end = text.indexOf(closer, j);
  return end < 0 ? text.length : end + closer.length;
}

function matchCharLiteral(text, i) {
  let j = i;
  if (text[j] === 'b' && text[j + 1] === "'") j += 1;
  if (text[j] !== "'") return null;
  j += 1;
  if (text[j] === '\\') {
    if (text[j + 1] === 'u' && text[j + 2] === '{') {
      const end = text.indexOf('}', j + 2);
      if (end < 0 || text[end + 1] !== "'") return null;
      return end + 2;
    }
    if (text[j + 1] === undefined || text[j + 1] === '\n' || text[j + 2] !== "'") return null;
    return j + 3;
  }
  if (text[j] === undefined || text[j] === '\n' || text[j + 1] !== "'") return null;
  return j + 2;
}

function matchNormalString(text, i) {
  let j = i;
  if ((text[j] === 'b' || text[j] === 'c') && text[j + 1] === '"') j += 1;
  if (text[j] !== '"') return null;
  j += 1;
  while (j < text.length) {
    if (text[j] === '\\') {
      j += 2;
      continue;
    }
    if (text[j] === '"') return j + 1;
    j += 1;
  }
  return text.length;
}

function skipBalanced(text, i, open, close) {
  let depth = 0;
  while (i < text.length) {
    const lit = scanStringOrChar(text, i);
    if (lit !== null) {
      i = lit;
      continue;
    }
    if (text[i] === open) depth += 1;
    else if (text[i] === close) {
      depth -= 1;
      i += 1;
      if (depth === 0) return i;
      continue;
    }
    i += 1;
  }
  return text.length;
}

function skipVisibility(text, i) {
  if (!isWordAt(text, i, 'pub')) return i;
  i += 3;
  i = skipWs(text, i);
  if (text[i] === '(') i = skipBalanced(text, i, '(', ')');
  return i;
}

function skipQualifiers(text, i) {
  for (;;) {
    i = skipWs(text, i);
    if (isWordAt(text, i, 'async')) {
      i += 5;
      continue;
    }
    if (isWordAt(text, i, 'unsafe')) {
      i += 6;
      continue;
    }
    if (isWordAt(text, i, 'extern')) {
      i += 6;
      i = skipWs(text, i);
      const lit = scanStringOrChar(text, i);
      if (lit !== null && (text[i] === '"' || text[i] === 'b' || text[i] === 'c')) i = lit;
      continue;
    }
    if (isWordAt(text, i, 'const')) {
      const next = skipWs(text, i + 5);
      if (isWordAt(text, next, 'fn')) {
        i += 5;
        continue;
      }
    }
    return i;
  }
}

// End of one item. `endOnComma` is for tuple variants and other expressions
// whose item stops at a depth-0 comma; fn/impl/mod/use do not.
function scanBlockOrSemi(text, i, endOnComma) {
  let paren = 0;
  let bracket = 0;
  let brace = 0;
  while (i < text.length) {
    const lit = scanStringOrChar(text, i);
    if (lit !== null) {
      i = lit;
      continue;
    }
    const c = text[i];
    if (c === '(') paren += 1;
    else if (c === ')') { if (paren > 0) paren -= 1; }
    else if (c === '[') bracket += 1;
    else if (c === ']') { if (bracket > 0) bracket -= 1; }
    else if (c === '{') brace += 1;
    else if (c === '}') {
      if (brace > 0) brace -= 1;
      if (paren === 0 && bracket === 0 && brace === 0) {
        i += 1;
        const k = skipWs(text, i);
        if (isWordAt(text, k, 'else')) {
          i = k;
          continue;
        }
        if (text[k] === ';') return k + 1;
        if (endOnComma && text[k] === ',') return k + 1;
        return i;
      }
    } else if (c === ';' && paren === 0 && bracket === 0 && brace === 0) {
      return i + 1;
    } else if (endOnComma && c === ',' && paren === 0 && bracket === 0 && brace === 0) {
      return i + 1;
    }
    i += 1;
  }
  return i;
}

// A struct or struct-literal field ends at its comma, or just before the
// closing `}` when the comma is omitted.
function scanField(text, i) {
  let paren = 0;
  let bracket = 0;
  let brace = 0;
  let angle = 0;
  while (i < text.length) {
    const lit = scanStringOrChar(text, i);
    if (lit !== null) {
      i = lit;
      continue;
    }
    const c = text[i];
    const prev = text[i - 1];
    const next = text[i + 1];
    if (c === '(') paren += 1;
    else if (c === ')') { if (paren > 0) paren -= 1; }
    else if (c === '[') bracket += 1;
    else if (c === ']') { if (bracket > 0) bracket -= 1; }
    else if (c === '{') brace += 1;
    else if (c === '}') {
      if (brace > 0) brace -= 1;
      else if (paren === 0 && bracket === 0 && angle === 0) return i;
    } else if (
      c === '<' && next !== '=' && next !== '<' && prev && /[A-Za-z0-9_>:]/.test(prev)
    ) {
      angle += 1;
    } else if (c === '>' && prev !== '-' && prev !== '=') {
      if (angle > 0) angle -= 1;
    } else if (c === ',' && paren === 0 && bracket === 0 && brace === 0 && angle === 0) {
      return i + 1;
    }
    i += 1;
  }
  return i;
}

const BLOCK_WORDS = new Set(['mod', 'fn', 'impl', 'struct', 'enum', 'trait', 'use', 'type', 'let', 'const', 'static', 'if', 'while', 'for', 'loop', 'match']);

function endOfItem(text, start) {
  let j = skipWs(text, start);
  j = skipVisibility(text, j);
  j = skipQualifiers(text, j);
  j = skipWs(text, j);
  if (text[j] === '{') return scanBlockOrSemi(text, start, false);
  const word = readIdent(text, j);
  const after = skipWs(text, j + word.length);
  if (word && text[after] === ':' && text[after + 1] !== ':') return scanField(text, start);
  const endOnComma = !BLOCK_WORDS.has(word);
  return scanBlockOrSemi(text, start, endOnComma);
}

function endOfAnnotatedItem(text, i) {
  let j = skipWs(text, i);
  while (text.startsWith('#[', j)) {
    j = skipBalanced(text, j, '[', ']');
    j = skipWs(text, j);
  }
  if (j >= text.length) return j;
  return endOfItem(text, j);
}

function blankKeepNewlines(chunk) {
  return chunk.replace(/[^\n]/g, ' ');
}

// Drop each #[cfg(test)] item. A following `mod name { ... }` loses the whole
// brace-matched block; `mod name;` loses that one line; fn, impl, field, and
// use lose that one item. Later production code stays, and line numbers stay.
function removeCfgTestItems(text) {
  let out = '';
  let i = 0;
  while (i < text.length) {
    const lit = scanStringOrChar(text, i);
    if (lit !== null) {
      out += text.slice(i, lit);
      i = lit;
      continue;
    }
    if (text.startsWith(CFG_TEST, i)) {
      const end = endOfAnnotatedItem(text, i + CFG_TEST.length);
      out += blankKeepNewlines(text.slice(i, end));
      i = end;
      continue;
    }
    out += text[i];
    i += 1;
  }
  return out;
}

// Remove // line comments and /* */ block comments while preserving line
// numbers. Strings, raw strings, and character literals are copied through.
function stripComments(text) {
  let out = '';
  let i = 0;
  while (i < text.length) {
    const lit = scanStringOrChar(text, i);
    if (lit !== null) {
      out += text.slice(i, lit);
      i = lit;
      continue;
    }
    const c = text[i];
    const n = text[i + 1];
    if (c === '/' && n === '/') {
      while (i < text.length && text[i] !== '\n') i += 1;
      continue;
    }
    if (c === '/' && n === '*') {
      i += 2;
      while (i < text.length && !(text[i] === '*' && text[i + 1] === '/')) {
        if (text[i] === '\n') out += '\n';
        i += 1;
      }
      if (i < text.length) i += 2;
      continue;
    }
    out += c;
    i += 1;
  }
  return out;
}

function productionSource(text) {
  return removeCfgTestItems(stripComments(text));
}

function walk(dir, root, hits) {
  let entries;
  try {
    entries = readdirSync(dir);
  } catch {
    return;
  }
  for (const name of entries) {
    const abs = path.join(dir, name);
    const rel = path.relative(root, abs);
    if (skipped(rel)) continue;
    let info;
    try {
      info = statSync(abs);
    } catch {
      continue;
    }
    if (info.isDirectory()) {
      walk(abs, root, hits);
      continue;
    }
    if (path.extname(name) !== '.rs') continue;
    const text = productionSource(readFileSync(abs, 'utf8'));
    const relPosix = rel.split(path.sep).join('/');
    text.split('\n').forEach((line, index) => {
      for (const match of line.matchAll(LITERAL)) {
        hits.push({ id: match[1], file: relPosix, line: index + 1 });
      }
    });
  }
}

// Returns a Map of id -> [{ file, line }] for every scanned literal.
function scanTree(root = ROOT) {
  const hits = [];
  walk(path.join(root, SCAN_SUBDIR), root, hits);
  const byId = new Map();
  for (const hit of hits) {
    if (!byId.has(hit.id)) byId.set(hit.id, []);
    byId.get(hit.id).push(hit);
  }
  return byId;
}

function report(byId) {
  let counted = 0;
  for (const id of MODULE_IDS) {
    const hits = byId.get(id) ?? [];
    counted += hits.length;
    console.log(`${id}: ${hits.length}`);
    for (const hit of hits) console.log(`  ${hit.file}:${hit.line}`);
  }
  for (const id of SEPARATE_IDS) {
    const hits = byId.get(id) ?? [];
    console.log(`${id} (separate, not counted): ${hits.length}`);
    for (const hit of hits) console.log(`  ${hit.file}:${hit.line}`);
  }
  console.log(`total counted: ${counted}`);
  return counted;
}

// Runs the real traversal on a planted tree: a production literal must be
// counted, while test modules, test files, and comment-only mentions must
// not be; `idoris` is recorded but kept out of the counted ids.
function selfTest() {
  const dir = mkdtempSync(path.join(tmpdir(), 'a24-kernel-module-ids-'));
  try {
    const plant = (rel, text) => {
      const abs = path.join(dir, rel);
      mkdirSync(path.dirname(abs), { recursive: true });
      writeFileSync(abs, text);
    };
    const src = (name) => path.join('rust', 'apps', 'agent24d', 'src', name);
    plant(src('a.rs'), 'const M: &str = "sin90";\n');
    // Test mod block is not counted; production code after it still is.
    plant(src('b.rs'), 'fn f() {}\n#[cfg(test)]\nmod tests {\n    const M: &str = "hyphae";\n}\nconst N: &str = "open-design";\n');
    plant(src('c.rs'), '// "documents"\nconst X: &str = "http://x"; // "ark"\n');
    plant(src(path.join('tests', 'd.rs')), 'const M: &str = "knowledge";\n');
    plant(src('e_tests.rs'), 'const M: &str = "cos72";\n');
    plant(src('tests.rs'), 'const M: &str = "email";\n');
    plant(src('f.rs'), 'const M: &str = "idoris";\n');
    // cfg(test) on a function drops that function only.
    plant(src('g.rs'), '#[cfg(test)]\nfn hidden() -> &\'static str {\n    "email"\n}\nconst M: &str = "forms";\n');
    // Raw-string quotes, and a cfg(test) mentioned inside one, must not move
    // the following literal into or out of the count.
    plant(src('h.rs'), 'const PLAIN: &str = r"keep // quoted";\nconst HASHED: &str = r#" #[cfg(test)] mod tests { " "#;\nconst M: &str = "agentear";\n');
    // Character literal `'"'` must not start a string.
    plant(src('i.rs'), 'const Q: char = \'"\'; // "documents"\nconst M: &str = "knowledge";\n');
    // External test module is one line; the next item stays.
    plant(src('j.rs'), '#[cfg(test)]\nmod tests;\nconst M: &str = "weknora-lite";\n');
    // cfg(test) on a field drops that field, not the rest of the struct.
    plant(src('k.rs'), 'struct Row {\n    live: &\'static str,\n    #[cfg(test)]\n    probe: &\'static str,\n}\nconst M: &str = "cos72";\n');
    const byId = scanTree(dir);
    const count = (id) => (byId.get(id) ?? []).length;
    const expected = {
      sin90: 1,
      hyphae: 0,
      documents: 0,
      ark: 0,
      knowledge: 1,
      cos72: 1,
      email: 0,
      forms: 1,
      agentear: 1,
      'open-design': 1,
      'weknora-lite': 1,
      idoris: 1,
    };
    const mismatches = Object.entries(expected).filter(([id, n]) => count(id) !== n);
    if (mismatches.length > 0) {
      console.error('self-test: planted literals not handled as expected', mismatches, [...byId.entries()]);
      process.exit(1);
    }
    console.log('self-test: production literal counted, test code and comments skipped, idoris separate');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

if (process.argv.includes('--self-test')) selfTest();

const counted = report(scanTree());
if (process.argv.includes('--enforce') && counted > 0) {
  console.error(`kernel module id literals present: ${counted}`);
  process.exit(1);
}
