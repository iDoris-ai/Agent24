import assert from 'node:assert/strict'
import fs from 'node:fs'
import test from 'node:test'

const desktop = new URL('../', import.meta.url)
const read = (file) => fs.readFileSync(new URL(file, desktop), 'utf8')

test('all release and runtime consumers use the single pin', async () => {
  const pin = JSON.parse(read('src/shared/open-design.pin.json'))
  assert.match(pin.version, /^\d+\.\d+\.\d+$/)
  assert.match(pin.sha, /^[a-f0-9]{40}$/)
  for (const script of ['pack-open-design-component', 'prepare-open-design-linux-resources']) {
    const consumer = await import(`./${script}.mjs`)
    assert.equal(consumer.OPEN_DESIGN_PIN_VERSION, pin.version)
    assert.equal(consumer.OPEN_DESIGN_SHA, pin.sha)
  }
  const runtime = read('src/main/creative-serve-web.ts')
  assert.match(runtime, /import openDesignPin from '\.\.\/shared\/open-design.pin.json'/)
  assert.match(runtime, /OPEN_DESIGN_PIN_VERSION = openDesignPin.version/)
  const stage = read('scripts/stage-open-design-resources.mjs')
  assert.match(stage, /OPEN_DESIGN_PIN_VERSION.*from '\.\/pack-open-design-component.mjs'/)
  // The Linux desktop release workflow (release-desktop.yml) that also loaded
  // this pin was removed on 2026-12-29; releases no longer ship Linux packages.
})
