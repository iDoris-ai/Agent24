#!/usr/bin/env node
// COMPONENT-SPEC-v1 甲.8. The Rust CI job runs before any pnpm install.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, realpathSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const BASELINE = 'scripts/kernel-module-ids.baseline.json';
const OPENAPI = 'protocol/openapi.yaml';
const IGNORE = new Set(['.git', '.wt', 'node_modules', 'target', 'dist', 'out', 'coverage', '.pnpm-store']);

function* files(root, dir = '') {
  for (const entry of readdirSync(path.join(root, dir), { withFileTypes: true })) {
    const file = dir ? dir + '/' + entry.name : entry.name;
    if (entry.isDirectory() && !IGNORE.has(entry.name) && !entry.name.startsWith('.cs1-')) {
      yield* files(root, file);
    } else if (entry.isFile()) yield file;
  }
}

// In a git checkout, scan what git tracks plus untracked files it does not
// ignore: a gitignored local clone (vendor/berd) is not part of the tree.
function treeFiles(root) {
  try {
    const out = execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
      { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'ignore'] });
    const top = execFileSync('git', ['rev-parse', '--show-toplevel'],
      { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    if (realpathSync(top) !== realpathSync(root)) return files(root);
    return out.split('\0').filter(f => f && !f.split('/').some(part => IGNORE.has(part) || part.startsWith('.cs1-')) && existsSync(path.join(root, f)));
  } catch {
    return files(root);
  }
}

function collectIds(paths, read) {
  const sources = new Map();
  for (const file of paths) {
    let id;
    if (file.endsWith('.lock.json')) {
      id = JSON.parse(read(file)).id;
    } else if (/^rust\/apps\/[^/]+\/domain-os\.yml$/.test(file) ||
               /(?:^|\/)locks\/expected\/(?:[^/.]+|.*\.(?:json|ya?ml))$/.test(file)) {
      const text = read(file);
      if (file.endsWith('.json') || text.trimStart().startsWith('{')) {
        const manifest = JSON.parse(text);
        id = manifest.id ?? manifest.name;
      } else {
        id = text.match(/^name:[ \t]*["']?([\w.-]+)["']?[ \t]*(?:#.*)?\r?$/m)?.[1];
        if (!id && file.includes('locks/expected/')) id = text.match(/^id:[ \t]*["']?([\w.-]+)/m)?.[1];
      }
    } else if (/^apps\/desktop\/(?:scripts|src\/(?:main|shared))\/[^/]+[.-]pin\.(?:json|ts)$/.test(file)) {
      // Legacy pins identify the component by filename, not by an asset or version.
      id = path.basename(file).replace(/[.-]pin\.(json|ts)$/, '');
    } else continue;
    if (typeof id !== 'string' || !/^[\w.-]+$/.test(id)) throw new Error(`${file}: missing or invalid module id`);
    if (!sources.has(id)) sources.set(id, []);
    sources.get(id).push(file);
  }
  return sources;
}

// Cargo's inline and [dependencies.name] forms, including target tables.
// Exclude dev-dependencies and bin/lib source paths from the production graph.
function kernelCrates(paths, read) {
  const crates = new Set(['rust/apps/agent24d', 'rust/apps/agent24-cli']);
  for (const dir of crates) {
    let dependencies = false;
    for (const line of read(dir + '/Cargo.toml').split('\n')) {
      const code = line.split('#')[0].trim();
      if (code.startsWith('[')) {
        dependencies = /(?:^\[|\.)(?:build-)?dependencies(?:\.|\])/.test(code);
      } else if (dependencies) {
        const dep = code.match(/(?:^|[{,\s])path\s*=\s*["']([^"']+)["']/)?.[1];
        if (!dep) continue;
        const child = path.posix.join(dir, dep);
        if (paths.has(child + '/domain-os.yml')) continue;
        if (!paths.has(child + '/Cargo.toml')) throw new Error(`${dir}: missing local dependency ${child}`);
        crates.add(child);
      }
    }
  }
  return crates;
}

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

// Item-boundary helpers operate on the masked source returned by rustSource.
function skipBalanced(text, i, open, close) {
  let depth = 0;
  while (i < text.length) {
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

// Mask comments and literals before looking for attributes. The mask preserves
// source offsets, so comments cannot change a snippet or braces inside a raw
// string change where a test item ends.
function rustSource(source, file, testFiles) {
  const strings = [];
  let clean = '';
  let mask = '';
  let start = 0;
  for (let i = 0; i < source.length;) {
    const end = scanStringOrChar(source, i);
    if (end === null && !source.startsWith('//', i) && !source.startsWith('/*', i)) {
      i++;
      continue;
    }
    clean += source.slice(start, i);
    mask += source.slice(start, i);
    const from = i;
    if (end !== null) {
      i = end;
      const raw = source.slice(from, end);
      const quoted = raw.match(/^(?:[bc]?r(#+)?|[bc]?)"([\s\S]*)"\1$/);
      if (quoted) strings.push({ from, value: quoted[2] });
      clean += raw;
    } else {
      if (source.startsWith('//', i)) {
        i = source.indexOf('\n', i);
        if (i < 0) i = source.length;
      } else {
        i += 2;
        for (let depth = 1; depth && i < source.length;) {
          if (source.startsWith('/*', i)) { depth++; i += 2; }
          else if (source.startsWith('*/', i)) { depth--; i += 2; }
          else i++;
        }
      }
      clean += blankKeepNewlines(source.slice(from, i));
    }
    mask += blankKeepNewlines(source.slice(from, i));
    start = i;
  }
  clean += source.slice(start);
  mask += source.slice(start);

  const cfg = /#\s*(!?)\s*\[\s*(?:test|cfg\s*\(\s*(?:test|all\s*\(\s*test\s*,[^\]]*\))\s*\))\s*\]/g;
  const excluded = [];
  for (let match; (match = cfg.exec(mask));) {
    if (match[1]) return null;
    const end = endOfAnnotatedItem(mask, cfg.lastIndex);
    const mod = mask.slice(cfg.lastIndex, end).match(/\bmod\s+(\w+)\s*;$/);
    if (mod) {
      const parent = /\/(lib|main|mod)\.rs$/.test(file) ? path.dirname(file) : file.slice(0, -3);
      testFiles.add(parent + '/' + mod[1]);
    }
    excluded.push([match.index, end]);
    cfg.lastIndex = end;
  }
  for (const [from, end] of excluded.reverse()) {
    const blank = blankKeepNewlines(mask.slice(from, end));
    mask = mask.slice(0, from) + blank + mask.slice(end);
    clean = clean.slice(0, from) + blank + clean.slice(end);
  }
  return { clean, mask, strings: strings.filter(s => clean[s.from] !== ' ') };
}

function compact(value) {
  return value.replace(/[-_ ]/g, '').toLowerCase();
}

// Word boundaries include snake_case and camelCase, so mark/markdown do
// not match ark. Compare the whole candidate ignoring separators and case.
function identifiers(word, ids, emit) {
  const parts = word.split(/[-_.]+|(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])/).filter(Boolean);
  for (let i = 0; i < parts.length; i++) {
    let candidate = '';
    for (let j = i; j < parts.length; j++) {
      candidate += parts[j].toLowerCase();
      const id = ids.get(candidate);
      if (id) emit(id);
    }
  }
}

function literal(value, ids, emit) {
  const exact = ids.get(compact(value));
  if (exact) return emit('literal', exact);
  const dot = value.indexOf('.');
  if (dot > 0) {
    const prefix = ids.get(compact(value.slice(0, dot)));
    if (prefix) emit('prefix', prefix);
  }
  if (value.includes('/')) {
    for (const segment of value.split(/[/?#]/)) {
      const id = ids.get(compact(segment));
      if (id) emit('path', id);
    }
  }
}

function scanRust({ clean, mask, strings }, ids, add) {
  const lines = clean.split('\n');
  let offset = 0;
  let s = 0;
  for (const [index, line] of mask.split('\n').entries()) {
    const emit = (rule, id) => add(rule, id, lines[index].trim(), index + 1);
    for (const [word] of line.matchAll(/[A-Za-z_][A-Za-z_0-9]*/g)) {
      identifiers(word, ids, id => emit('identifier', id));
    }
    offset += line.length + 1;
    while (s < strings.length && strings[s].from < offset) literal(strings[s++].value, ids, emit);
  }
}

// Inspect contract keys, paths, scalar identifiers (including operationId),
// references and inline lists. Skip prose and comments, keeping quoted "#/..." refs.
function scanOpenApi(source, ids, add) {
  let block = -1;
  for (const [index, raw] of source.split('\n').entries()) {
    const indent = raw.search(/\S/);
    if (indent < 0 || (block >= 0 && indent > block)) continue;
    block = -1;
    const line = raw.replace(/"[^"]*"|'[^']*'|(?:^|\s)#.*/g, chunk => chunk.trimStart().startsWith('#') ? '' : chunk).trim();
    if (/^[\w-]+:\s*[|>][-+]?$/u.test(line)) { block = indent; continue; }
    if (/^(?:description|summary|title):/.test(line)) continue;
    const emit = (rule, id) => add(rule, id, line, index + 1);
    for (const match of line.matchAll(/"([^"]*)"|'([^']*)'|[#\w./-]+/g)) {
      const token = match[1] ?? match[2] ?? match[0];
      if (token.startsWith('#/')) {
        identifiers(token.split('/').at(-1), ids, id => emit('reference', id));
      } else if (token.includes('/') || token.includes('.') || token.includes(' ')) {
        literal(token, ids, emit);
      } else {
        identifiers(token, ids, id => emit('identifier', id));
      }
    }
  }
}

function scanTree(root) {
  const read = file => readFileSync(path.join(root, file), 'utf8');
  const paths = new Set(treeFiles(root));
  const sources = collectIds(paths, read);
  const ids = new Map([...sources.keys()].map(id => [compact(id), id]));
  const crates = kernelCrates(paths, read);
  const hits = [];
  const testFiles = new Set();
  const kernelFiles = [];
  for (const file of paths) {
    if (skipped(file)) continue;
    let parent = path.dirname(file);
    while (parent !== '.' && !paths.has(parent + '/Cargo.toml')) parent = path.dirname(parent);
    if (!crates.has(parent)) continue;
    if (file.endsWith('.rs')) {
      const source = rustSource(read(file), file, testFiles);
      if (!source) continue;
      scanRust(source, ids, (rule, id, snippet, line) => hits.push({ file, rule, id, snippet, line }));
    }
    kernelFiles.push(file);
  }
  // External #[cfg(test)] modules can be discovered after their file was scanned.
  const isTest = file => [...testFiles].some(t => file === t + '.rs' || file.startsWith(t + '/'));
  const directories = new Set();
  for (const file of kernelFiles) {
    if (isTest(file)) continue;
    const name = path.basename(file);
    identifiers(path.parse(name).name, ids, id => hits.push({ file, rule: 'file', id, snippet: name }));
    for (let dir = path.dirname(file); dir !== '.' && !directories.has(dir); dir = path.dirname(dir)) {
      directories.add(dir);
      identifiers(path.basename(dir), ids, id => hits.push({ file: dir, rule: 'directory', id, snippet: path.basename(dir) }));
    }
  }
  scanOpenApi(read(OPENAPI), ids, (rule, id, snippet, line) => hits.push({ file: OPENAPI, rule, id, snippet, line }));
  return { sources, crates, hits: hits.filter(h => !isTest(h.file)) };
}

// Compare multisets: adding a second identical call or removing only one of
// several identical literals must also change the baseline.
function compare(hits, baseline) {
  // CS-1 inventory: a dedicated code, b1 identity lists/registration,
  // b2 pending classification, c allowed uses or unrelated names.
  const counts = { a: 0, b1: 0, b2: 0, c: 0 };
  const key = h => JSON.stringify([h.file, h.rule, h.id, h.snippet]);
  const remaining = new Map();
  for (const entry of baseline) {
    if (!Object.hasOwn(counts, entry.category) || typeof entry.reason !== 'string' || !entry.reason.trim()) {
      throw new Error(`${BASELINE}: invalid category or missing reason: ${key(entry)}`);
    }
    counts[entry.category]++;
    const k = key(entry);
    if (!remaining.has(k)) remaining.set(k, []);
    remaining.get(k).push(entry);
  }
  const added = hits.filter(hit => !remaining.get(key(hit))?.pop());
  const removed = [...remaining.values()].flat();
  return { counts, added, removed, ok: !added.length && !removed.length };
}

// --update: rewrite the baseline after code moved, changed or went away. It is
// a ratchet: it refuses when any module id would have more hits than before,
// so it can never admit net-new module-specific code. Rewritten entries keep
// the category and reason of the entry they replace (same file first).
function rebase(hits, baseline) {
  const total = list => list.reduce((m, h) => m.set(h.id, (m.get(h.id) ?? 0) + 1), new Map());
  const before = total(baseline), after = total(hits);
  const grown = [...after].filter(([id, n]) => n > (before.get(id) ?? 0)).map(([id, n]) => [id, before.get(id) ?? 0, n]);
  if (grown.length) return { grown, next: null };
  const key = h => JSON.stringify([h.file, h.rule, h.id, h.snippet]);
  const kept = new Map();
  for (const e of baseline) (kept.get(key(e)) ?? kept.set(key(e), []).get(key(e))).push(e);
  const exact = hits.map(h => kept.get(key(h))?.shift());
  const spare = [...kept.values()].flat();
  const next = hits.map((h, n) => {
    if (exact[n]) return exact[n];
    let i = spare.findIndex(e => e.id === h.id && e.file === h.file);
    if (i < 0) i = spare.findIndex(e => e.id === h.id);
    const from = spare.splice(i, 1)[0];
    return { file: h.file, rule: h.rule, id: h.id, snippet: h.snippet, category: from.category, reason: from.reason };
  });
  return { grown, next };
}

function selfTest() {
  const dir = mkdtempSync(path.join(tmpdir(), 'cs1-'));
  function plant(file, source) {
    const dest = path.join(dir, file);
    mkdirSync(path.dirname(dest), { recursive: true });
    writeFileSync(dest, source);
  }
  try {
    plant('rust/apps/agent24d/Cargo.toml', '[dependencies]\nmid = { path = "../../crates/mid" }');
    plant('rust/apps/agent24-cli/Cargo.toml', '[dependencies]');
    plant('rust/crates/mid/Cargo.toml', "[dependencies.core]\npath = '../core'");
    plant('rust/crates/core/Cargo.toml', '[dependencies]\napp = { path = "../../apps/sample" }');
    plant('rust/apps/sample/domain-os.yml', 'name: "own-module" # fixture');
    plant('rust/apps/sample/src/foo.rs', 'struct Foo;');
    plant('rust/crates/unreachable/src/foo.rs', 'struct Foo;');
    plant('protocol/openapi.yaml', 'paths: {}');
    const file = 'rust/crates/core/src/foo.rs';
    const source = [
      'enum X { Foo }', 'fn register_foo() {}',
      'const ROUTE: &str = "/api/v1/components/foo/packs";',
      'const OP: &str = "foo.bar";', 'struct FooBar;',
    ];
    plant(file, source.join('\n'));
    assert.equal(scanTree(dir).hits.length, 0);
    plant('locks/fixture.lock.json', '{"id":"foo"}');
    const { hits } = scanTree(dir);
    assert.deepEqual(hits.map(h => h.snippet).sort(), ['foo.rs', ...source].sort());
    assert.deepEqual(hits.map(h => h.rule).sort(),
      ['file', 'identifier', 'identifier', 'identifier', 'path', 'prefix']);
    const baseline = hits.map(h => ({ ...h, category: 'a', reason: 'fixture' }));
    assert.equal(compare(hits, []).added.length, 6);
    assert.throws(() => compare(hits, [{ ...baseline[0], reason: ' ' }]), /reason/);
    plant(file, '\n// foo\n' + source.join('\n'));
    assert.equal(compare(scanTree(dir).hits, baseline).ok, true);
    plant(file, source.slice(0, -1).join('\n'));
    const stale = compare(scanTree(dir).hits, baseline);
    assert.equal(stale.ok, false);
    assert.deepEqual(stale.removed.map(h => h.snippet), ['struct FooBar;']);
    assert.equal(compare([...hits, hits[0]], baseline).added.length, 1);
    assert.equal(compare(hits, [...baseline, baseline[0]]).removed.length, 1);

    // --update: moved or rewritten code keeps its category and reason; growth is refused.
    const tagged = hits.map((h, n) => ({ ...h, category: n ? 'a' : 'b1', reason: 'r' + n }));
    assert.deepEqual(rebase(hits, tagged).next, tagged);
    const moved = hits.map((h, n) => n ? h : { ...h, file: 'rust/crates/core/src/moved.rs', snippet: h.snippet + ' // edited' });
    const rebased = rebase(moved, tagged);
    assert.deepEqual(rebased.grown, []);
    assert.deepEqual([rebased.next[0].category, rebased.next[0].reason, rebased.next[0].snippet], ['b1', 'r0', moved[0].snippet]);
    assert.equal(compare(moved, rebased.next).ok, true);
    assert.equal(rebase(hits.slice(1), tagged).next.length, hits.length - 1);
    assert.deepEqual(rebase([...hits, hits[0]], tagged).grown, [['foo', 6, 7]]);
    assert.deepEqual(rebase(hits, []).grown, [['foo', 0, 6]]);

    plant('rust/crates/core/old.lock.json', '{"id":"old"}');
    plant('locks/expected/ear.yml', 'name: agentear');
    plant('locks/expected/gateway.json', '{"id":"idoris"}');
    plant('apps/desktop/src/shared/open-design.pin.json', '{}');
    plant('apps/desktop/src/main/weknora-lite-pin.ts', '');
    plant('apps/desktop/scripts/sin90-pin.json', '{}');
    plant('rust/apps/agent24d/src/open_design/mod.rs', 'enum Operation { OpenDesignStart, DownloadFooPack }');
    plant('rust/apps/agent24-cli/src/main.rs', 'struct AgentEar; struct iDoris; struct WeKnoraLite;');
    plant('protocol/openapi.yaml', 'paths:\n  /foo/packs: # foo\n    get:\n      operationId: listFooPacks\n');
    for (const name of ['tests.rs', 'foo_tests.rs', 'tests/foo.rs', 'foo/probe.rs']) {
      plant('rust/crates/core/src/' + name, 'struct Foo;');
    }
    plant(file, `
      // Foo
      /* /* foo */ "foo" */
      #[cfg(test)] mod probe;
      #[cfg(test)] mod tests { fn f() { let _ = r#"} foo"#; } }
      #[cfg(test)] fn hidden() { foo(); }
      struct Row { #[cfg(test)] foo: String, live: String }
      const QUOTE: char = '"';
      const URL: &str = "http://host"; // foo
      const RAW: &str = r#"#[cfg(test)] //"#;
      fn food() { let _ = seafood; }
      const ID: &str = r#"foo"#;
      fn register_OPEN_DESIGN() {}
      fn old() {}
      struct Sin90;
      struct OwnModule;
    `);
    const more = scanTree(dir).hits;
    assert.deepEqual(more.map(h => h.id).sort(), [
      'agentear', 'foo', 'foo', 'foo', 'foo', 'foo', 'idoris', 'old', 'old',
      'open-design', 'open-design', 'open-design', 'own-module', 'sin90', 'weknora-lite',
    ]);
    // A gitignored directory is not part of the tree: a lock file there with
    // no id must not stop the scan, and its id must not become a module name.
    const git = (...args) => execFileSync('git', args, { cwd: dir, stdio: 'ignore' });
    git('init', '-q');
    plant('.gitignore', 'vendor/local/\n');
    plant('vendor/local/broken.lock.json', '{}');
    plant('vendor/local/other.lock.json', '{"id":"sample"}');
    assert.deepEqual(scanTree(dir).hits.map(h => h.id).sort(), more.map(h => h.id).sort());
    plant('.gitignore', '');
    assert.throws(() => scanTree(dir), /missing or invalid module id/);
    console.log('self-test: PASS (6 planted hits, stale baseline, update ratchet, duplicates, reason, sources, scope, variants, exclusions, OpenAPI, gitignored)');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function main() {
  const { sources, crates, hits } = scanTree(ROOT);
  for (const [id, paths] of [...sources].sort()) {
    console.log(`${id}: ${hits.filter(h => h.id === id).length} (${paths.join(', ')})`);
  }
  const baseline = JSON.parse(readFileSync(path.join(ROOT, BASELINE), 'utf8'));
  const { counts, added, removed, ok } = compare(hits, baseline);
  console.log(`${crates.size} crates + OpenAPI: ${hits.length} hits; baseline: a=${counts.a} b1=${counts.b1} b2=${counts.b2} c=${counts.c}`);
  console.log(`new=${added.length} stale=${removed.length}`);
  for (const h of added) console.error(`NEW ${h.file}:${h.line ?? 1} [${h.rule} ${h.id}] ${h.snippet}`);
  for (const h of removed) console.error(`STALE delete from ${BASELINE}: ${h.file} [${h.rule} ${h.id}] ${h.snippet}`);
  if (process.argv.includes('--update')) {
    const { grown, next } = rebase(hits, baseline);
    if (grown.length) {
      for (const [id, was, now] of grown) console.error(`REFUSED ${id}: ${was} -> ${now}; remove the new module-specific code or get the standard changed (COMPONENT-SPEC-v1 甲.7)`);
      process.exitCode = 1;
      return;
    }
    const file = path.join(ROOT, BASELINE);
    writeFileSync(file + '.tmp', '[\n' + next.map(e => '  ' + JSON.stringify(e)).join(',\n') + '\n]\n');
    renameSync(file + '.tmp', file);
    console.log(`updated ${BASELINE}: ${added.length} rewritten, ${removed.length - added.length} dropped, ${next.length} left`);
    return;
  }
  if (!ok) console.error(`If this is existing code that moved or changed, run: node scripts/check-kernel-module-ids.mjs --update`);
  if (process.argv.includes('--enforce') && !ok) process.exitCode = 1;
}

if (process.argv.includes('--self-test')) selfTest();
else main();
