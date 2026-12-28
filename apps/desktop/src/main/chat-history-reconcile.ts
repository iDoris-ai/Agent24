import type { ChatHistoryRecord } from '../shared/chat-history'
import { daemonConnection } from './backend-manager'
import { proxyRequest } from './backend-proxy'

export async function reconcileChatHistory({ id, messages: local }: ChatHistoryRecord): Promise<number> {
  const skip = () => {
    console.debug('[chat-history] reconciliation skipped', id)
    return 0
  }
  try {
    const connection = daemonConnection()
    if (!connection) return skip()
    const response = await proxyRequest(connection, { method: 'GET', path: `/api/v1/sessions/${id}/messages` })
    const kernel = (response.data as { messages?: unknown } | null)?.messages
    if (!response.ok || !Array.isArray(kernel) || !kernel.every(m =>
      (m?.role === 'user' || m?.role === 'assistant' || m?.role === 'tool')
      && (m.content === null || typeof m.content === 'string'))) return skip()

    // Compare by position, with exact text and at most one mismatch per message.
    let count = 0
    for (let i = 0; i < Math.max(local.length, kernel.length); i++) {
      const a = local[i]
      const b = kernel[i]
      const category = !a ? 'kernel_only' : !b ? 'local_only'
        : a.role !== b.role ? 'role' : a.content !== b.content ? 'content' : null
      if (category) {
        count++
        console.info('[chat-history]', { id, position: i + 1, category })
      }
    }
    return count
  } catch {
    return skip()
  }
}
