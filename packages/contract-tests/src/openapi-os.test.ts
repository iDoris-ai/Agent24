// M2-02: check a serialized DomainOsList-shaped response against the public
// OpenAPI schema, including the registry error and missing-resource case.

import { beforeAll, describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'
import Ajv2020 from 'ajv/dist/2020.js'
import { parse } from 'yaml'

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
let sample: unknown
let attachedSample: unknown
const moduleNames = new Map<string, (name: string) => boolean>()
let validate: ((doc: unknown) => boolean) & { errors?: unknown } = Object.assign(() => false, {})
let validateHealth: typeof validate
let validateAttached: ((doc: unknown) => boolean) & { errors?: unknown } = Object.assign(() => false, {})

beforeAll(() => {
  const openapi = parse(readFileSync(join(repoRoot, 'protocol', 'openapi.yaml'), 'utf8')) as Record<string, any>
  sample = JSON.parse(readFileSync(join(repoRoot, 'protocol', 'fixtures', 'os', 'list.json'), 'utf8')) as unknown
  attachedSample = JSON.parse(readFileSync(join(repoRoot, 'protocol', 'fixtures', 'attached', 'list.json'), 'utf8')) as unknown
  const ajv = new Ajv2020.default({ strict: false, allErrors: true })
  for (const action of ['adopt', 'bundled-install']) {
    const parameters = openapi.paths[`/os/{name}/${action}`].post.parameters
    const name = parameters.find((p: { name: string }) => p.name === 'name')
    moduleNames.set(action, ajv.compile(name.schema))
  }
  validate = ajv.compile({ ...openapi, $ref: '#/components/schemas/DomainOsList' }) as typeof validate
  validateHealth = ajv.compile({ ...openapi, $ref: '#/components/schemas/Health' }) as typeof validate
  validateAttached = ajv.compile({ ...openapi, $ref: '#/components/schemas/AttachedList' }) as typeof validateAttached
})

describe('Bundled OS module path parameters', () => {
  it.each(['adopt', 'bundled-install'])('%s accepts new module names within the manifest format', (action) => {
    const valid = moduleNames.get(action)!
    for (const name of ['widget-2_beta', '0', 'a'.repeat(64)]) expect(valid(name)).toBe(true)
    for (const name of ['', '-widget', 'A', 'a/b', 'a'.repeat(65)]) expect(valid(name)).toBe(false)
  })
})

describe('Bundled resources in health and OS responses', () => {
  it('validates the startup state and nullable path on both endpoints', () => {
    const health = { status: 'ok', version: '1', backend: 'rust', protocol_version: 1, migrations: { store: 0, memory: 0 } }
    for (const [check, body] of [[validate, { modules: [] }], [validateHealth, health]] as const) {
      for (const state of ['missing', 'empty', 'found']) {
        const path = state === 'missing' ? null : '/app/Resources'
        expect(check({ ...body, bundled_resources: { state, path } })).toBe(true)
      }
      expect(check({ ...body, bundled_resources: { state: 'unknown', path: null } })).toBe(false)
      expect(check({ ...body, bundled_resources: { state: 'missing' } })).toBe(false)
    }
  })
})

describe('DomainOsList OpenAPI schema', () => {
  it('accepts verified permission sources and rejects unknown sources', () => {
    const doc = sample as { modules: Array<Record<string, unknown>> }
    for (const source of ['first_party', 'market', 'development', 'trusted_team']) {
      expect(validate({ modules: [{ ...doc.modules[0], source }] })).toBe(true)
    }
    expect(validate({ modules: [{ ...doc.modules[0], source: 'self_declared' }] })).toBe(false)
  })

  it('accepts the representative daemon response with registry_error and missing resources', () => {
    expect(validate(sample), JSON.stringify(validate.errors)).toBe(true)
  })

  it('rejects a response missing the required resources field', () => {
    const malformed = JSON.parse(JSON.stringify(sample)) as { modules: Array<Record<string, unknown>> }
    delete malformed.modules[0].resources
    expect(validate(malformed)).toBe(false)
  })

  it('accepts the list_attached response shape and rejects token leakage', () => {
    expect(validateAttached(attachedSample), JSON.stringify(validateAttached.errors)).toBe(true)
    const doc = attachedSample as { modules: Array<Record<string, unknown>> }
    for (const field of ['token', 'token_sha256']) expect(validateAttached({ ...doc, modules: [{ ...doc.modules[0], [field]: 'secret' }] })).toBe(false)
  })
})
