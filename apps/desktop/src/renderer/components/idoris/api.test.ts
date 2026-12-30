import { describe, expect, it } from 'vitest'
import type { ComponentView } from '../componentApi'
import { findModelGateway, localChatModelIds } from './api'

function row(id: string, provides: string[], state: ComponentView['state'] = 'ready'): ComponentView {
  return { id, version: '1', state, provides: provides.map((provide) => ({ id: provide })) }
}

describe('findModelGateway (SW-5: by capability, never by component id)', () => {
  it('finds the first row providing model-gateway, whatever its id', () => {
    const components = [
      row('other', ['something-else']),
      row('gateway-a', ['model-gateway']),
      row('gateway-b', ['model-gateway']),
    ]
    expect(findModelGateway(components)?.id).toBe('gateway-a')
  })

  it('matches a row whose id says nothing about gateways', () => {
    expect(findModelGateway([row('resident-7', ['model-gateway', 'embeddings'])])?.id).toBe('resident-7')
  })

  it('returns undefined when no row provides the capability', () => {
    expect(findModelGateway([row('a', []), row('b', ['model-gatewayx'])])).toBeUndefined()
    expect(findModelGateway([])).toBeUndefined()
  })
})

describe('localChatModelIds', () => {
  it('keeps chat and vision kinds whose id reads as a chat model', () => {
    expect(localChatModelIds({
      models: [
        { omlx_id: 'Qwen3-8B', kind: 'chat' },
        { omlx_id: 'Llava-7B', kind: 'vision' },
        { omlx_id: 'Qwen3-Embedding', kind: 'embedding' },
        { omlx_id: 'FLUX.1-schnell', kind: 'chat' },
        { omlx_id: 'Qwen3-VL', kind: 'vision' },
      ],
    })).toEqual(['Qwen3-8B', 'Llava-7B'])
  })

  it('reads an unknown inventory as unknown, not as empty', () => {
    expect(localChatModelIds(null)).toBeNull()
    expect(localChatModelIds({})).toBeNull()
    expect(localChatModelIds({ models: null })).toBeNull()
    expect(localChatModelIds({ models: [{ kind: 'chat' }] })).toBeNull()
    expect(localChatModelIds({ models: [{ omlx_id: 'x', kind: 1 }] })).toBeNull()
  })
})
