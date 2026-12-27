import fs from 'node:fs/promises'
import path from 'node:path'
import { CHAT_HISTORY_ID, type ChatHistoryRecord } from '../shared/chat-history'
import { createChatHistoryStore } from './chat-history'

export async function uploadChatHistory(
  dir: string,
  send: (record: ChatHistoryRecord) => Promise<{ ok: boolean; data: unknown }>,
) {
  const result = { imported: 0, existing: 0, failed: 0 }
  const root = path.join(dir, 'chat-history')
  const store = createChatHistoryStore(dir)
  const names = new Set(await fs.readdir(root).catch((err: NodeJS.ErrnoException) => {
    if (err.code !== 'ENOENT') throw err
    return []
  }))
  for (const name of names) {
    const id = name.slice(0, -5)
    const marker = name + '.imported'
    if (!name.endsWith('.json') || !CHAT_HISTORY_ID.test(id) || names.has(marker)) continue
    const record = store.get(id)
    if (!record) continue
    try {
      const response = await send(record)
      const data = response.data as { id?: unknown; status?: unknown } | null
      if (!response.ok || data?.id !== id || (data.status !== 'imported' && data.status !== 'already_exists')) {
        result.failed++
        continue
      }
      await fs.writeFile(path.join(root, marker), '', { flag: 'wx', mode: 0o600 })
      if (data.status === 'imported') result.imported++
      else result.existing++
    } catch {
      result.failed++
    }
  }
  return result
}
