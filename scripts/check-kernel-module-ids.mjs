#!/usr/bin/env node
// R-01: count quoted kernel module id literals in agent24d non-test code.
// Report-only by default (exit 0 even with hits); --enforce exits 1 on any
// counted hit. `idoris` is listed separately and never counted.
// Test code is excluded: tests/ directories, tests.rs, *_tests.rs, and
// everything after the first #[cfg(test)] in a file. Comment lines are
// stripped before counting.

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

// Test sources only: tests/ directories, tests.rs, *_tests.rs.
function skipped(rel) {
  const parts = rel.split(path.sep);
  if (parts.includes('tests')) return true;
  const base = path.basename(rel);
  return base === 'tests.rs' || base.endsWith('_tests.rs');
}

// Cut the file at the first #[cfg(test)]: everything from there on is the
// test module.
function truncateAtCfgTest(text) {
  const index = text.indexOf('#[cfg(test)]');
  return index === -1 ? text : text.slice(0, index);
}

// Remove // line comments and /* */ block comments while preserving line
// numbers. String literals are tracked so a // inside a string survives.
function stripComments(text) {
  let out = '';
  let i = 0;
  let inBlock = false;
  let inString = false;
  while (i < text.length) {
    const c = text[i];
    const n = text[i + 1];
    if (inBlock) {
      if (c === '*' && n === '/') {
        inBlock = false;
        i += 2;
      } else {
        if (c === '\n') out += '\n';
        i += 1;
      }
      continue;
    }
    if (inString) {
      out += c;
      if (c === '\\') {
        out += n ?? '';
        i += 2;
        continue;
      }
      if (c === '"') inString = false;
      i += 1;
      continue;
    }
    if (c === '/' && n === '/') {
      while (i < text.length && text[i] !== '\n') i += 1;
      continue;
    }
    if (c === '/' && n === '*') {
      inBlock = true;
      i += 2;
      continue;
    }
    if (c === '"') inString = true;
    out += c;
    i += 1;
  }
  return out;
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
    const text = stripComments(truncateAtCfgTest(readFileSync(abs, 'utf8')));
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
    plant(src('b.rs'), 'fn f() {}\n#[cfg(test)]\nmod tests {\n    const M: &str = "hyphae";\n}\n');
    plant(src('c.rs'), '// "documents"\nconst X: &str = "http://x"; // "ark"\n');
    plant(src(path.join('tests', 'd.rs')), 'const M: &str = "knowledge";\n');
    plant(src('e_tests.rs'), 'const M: &str = "cos72";\n');
    plant(src('tests.rs'), 'const M: &str = "email";\n');
    plant(src('f.rs'), 'const M: &str = "idoris";\n');
    const byId = scanTree(dir);
    const count = (id) => (byId.get(id) ?? []).length;
    const ok = count('sin90') === 1
      && count('hyphae') === 0
      && count('documents') === 0
      && count('ark') === 0
      && count('knowledge') === 0
      && count('cos72') === 0
      && count('email') === 0
      && count('idoris') === 1;
    if (!ok) {
      console.error('self-test: planted literals not handled as expected', [...byId.entries()]);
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
