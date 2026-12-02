import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const workflow = (name) => readFileSync(new URL(`../.github/workflows/${name}.yml`, import.meta.url), 'utf8')
const triggers = (yaml) => yaml.split('\non:\n')[1].split('\npermissions:')[0]
const stableTag = /push:\n    tags:\n      - 'v\[0-9\]\+\.\[0-9\]\+\.\[0-9\]\+'/

test('Linux desktop packages require a stable release tag', () => {
  const events = triggers(workflow('release-desktop'))
  assert.match(events, stableTag)
  assert.doesNotMatch(events, /pull_request|workflow_dispatch|branches:/)
})

test('manual CLI builds produce macOS artifacts only, stable tags also build Linux', () => {
  const yaml = workflow('release')
  const events = triggers(yaml)
  assert.match(events, stableTag)
  assert.match(events, /workflow_dispatch:/)
  assert.doesNotMatch(events, /pull_request|branches:/)
  const matrix = yaml.split('      matrix:\n')[1].split('\n    steps:')[0]
  const axis = matrix.match(/fromJSON\(github\.event_name == 'push' && '([^']+)' \|\| '([^']+)'\)/)
  assert.ok(axis, 'select operating systems by event')
  assert.deepEqual(JSON.parse(axis[1]), ['macos', 'linux'])
  assert.deepEqual(JSON.parse(axis[2]), ['macos'])
  assert.match(matrix, /arch: \[x64, arm64\]/)
  assert.doesNotMatch(matrix, /include:/)
  assert.match(yaml.split('\n  release:\n')[1], /if: github\.event_name == 'push' && github\.ref_type == 'tag'/)
})
