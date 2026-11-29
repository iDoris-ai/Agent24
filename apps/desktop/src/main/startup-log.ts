// Open the daemon log the app already writes. The renderer names no path.
// App-spawned daemon: logs/agent24d.app.log. Resident service: the CLI's
// agent24d.out.log / agent24d.err.log beside it.

import path from 'node:path'

export const DAEMON_LOG_FILES = ['agent24d.app.log', 'agent24d.err.log', 'agent24d.out.log'] as const

export interface DaemonLogDeps {
  dataDir: () => string | null
  stat: (file: string) => { mtimeMs: number; isFile: boolean } | null
  show: (file: string) => void
}

/** Reveal the newest known daemon log, or the logs directory when it exists and is still empty. */
export function revealDaemonLog(deps: DaemonLogDeps): boolean {
  const root = deps.dataDir()
  if (root === null || root.trim() === '') return false
  const logs = path.join(root, 'logs')
  const files: { file: string; mtimeMs: number }[] = []
  for (const name of DAEMON_LOG_FILES) {
    const file = path.join(logs, name)
    const info = deps.stat(file)
    if (info?.isFile) files.push({ file, mtimeMs: info.mtimeMs })
  }
  files.sort((a, b) => b.mtimeMs - a.mtimeMs || a.file.localeCompare(b.file))
  const newest = files[0]
  if (newest) {
    deps.show(newest.file)
    return true
  }
  const dir = deps.stat(logs)
  if (!dir || dir.isFile) return false
  deps.show(logs)
  return true
}
