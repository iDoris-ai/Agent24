import { ipcMain } from 'electron'
import { IpcChannels, type ReplyExportRequest, type ReplyExportResult } from '../../shared/ipc-types'
import { exportReply } from '../reply-export'
import type { IpcGuard } from './guard'

const MAX_TITLE = 500
const MAX_TEXT_BYTES = 5 * 1024 * 1024

/** One `{ title, text, format }` object, or null. */
export function replyExportRequestOf(raw: unknown): ReplyExportRequest | null {
  if (!raw || typeof raw !== 'object') return null
  const { title, text, format, ...rest } = raw as Record<string, unknown>
  if (Object.keys(rest).length > 0) return null
  if (typeof title !== 'string' || title.length > MAX_TITLE) return null
  if (typeof text !== 'string' || text.trim() === '' || Buffer.byteLength(text) > MAX_TEXT_BYTES) return null
  if (format !== 'docx' && format !== 'md') return null
  return { title, text, format }
}

/** D2: a reply's text → a file of the Downloads folder. */
export function registerReplyExport(options: { guard: IpcGuard; downloadsDir: () => string }): void {
  ipcMain.handle(IpcChannels.ChatSaveReply, options.guard((_event, ...args: unknown[]): ReplyExportResult => {
    const req = args.length === 1 ? replyExportRequestOf(args[0]) : null
    return req ? exportReply(options.downloadsDir(), req) : { ok: false }
  }))
}
