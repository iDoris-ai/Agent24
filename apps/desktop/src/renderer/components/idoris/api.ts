// SW-5: the model gateway is an ordinary component. The desktop finds the
// provider by the `model-gateway` capability (never by component id) and
// drives it through the generic component lifecycle routes
// (componentApi.componentAction). The per-component iDoris routes and the
// connect / candidate / key flows are gone.

import { findProvider, type ComponentView } from '../componentApi'
import { isChatModelId } from '../../pages/settings/chatModels'

export const MODEL_GATEWAY_CAPABILITY = 'model-gateway'

/** The first component row that provides the model-gateway capability. */
export function findModelGateway(components: readonly ComponentView[]): ComponentView | undefined {
  return findProvider(components, MODEL_GATEWAY_CAPABILITY)
}

// A failed inventory read is unknown. The gateway can classify embedders as chat.
export function localChatModelIds(data: unknown): string[] | null {
  if (!data || typeof data !== 'object' || !('models' in data) || !Array.isArray(data.models)) return null
  const ids: string[] = []
  for (const item of data.models as unknown[]) {
    if (!item || typeof item !== 'object' || !('kind' in item) || typeof item.kind !== 'string') return null
    if (item.kind !== 'chat' && item.kind !== 'vision') continue
    if (!('omlx_id' in item)) return null
    const { omlx_id: id } = item
    if (typeof id !== 'string' || !id) return null
    if (isChatModelId(id)) ids.push(id)
  }
  return ids
}
