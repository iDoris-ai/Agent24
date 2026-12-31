import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import test from 'node:test'

const workflow = (name) => readFileSync(new URL(`../.github/workflows/${name}.yml`, import.meta.url), 'utf8')
const triggers = (yaml) => yaml.split('\non:\n')[1].split('\npermissions:')[0]
const stableTag = /push:\n    tags:\n      - 'v\[0-9\]\+\.\[0-9\]\+\.\[0-9\]\+'/

test('releases ship no Linux packages: the Linux desktop workflow is gone', () => {
  // 2026-12-29 (owner): Linux users build from source (docs/BUILD-LINUX.md).
  assert.equal(existsSync(new URL('../.github/workflows/release-desktop.yml', import.meta.url)), false)
})

test('CLI release builds macOS artifacts only, on stable tags and manual runs', () => {
  const yaml = workflow('release')
  const events = triggers(yaml)
  assert.match(events, stableTag)
  assert.match(events, /workflow_dispatch:/)
  assert.doesNotMatch(events, /pull_request|branches:/)
  const matrix = yaml.split('      matrix:\n')[1].split('\n    steps:')[0]
  assert.match(matrix, /os: \[macos\]/)
  assert.doesNotMatch(matrix, /linux/)
  assert.doesNotMatch(yaml, /ubuntu-22\.04/)
  assert.match(matrix, /arch: \[x64, arm64\]/)
  assert.doesNotMatch(matrix, /include:/)
  assert.match(yaml.split('\n  release:\n')[1], /if: github\.event_name == 'push' && github\.ref_type == 'tag'/)
})
