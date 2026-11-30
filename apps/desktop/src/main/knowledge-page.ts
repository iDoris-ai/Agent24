// FU-271: the knowledge page the local WeKnora Lite serves. The Lite is
// headless and carries no web page; the App ships one built from the commit
// the Lite is pinned to (scripts/build-knowledge-page.sh) and names its
// directory when it launches the Lite.

import fs from 'node:fs'
import path from 'node:path'

export const KNOWLEDGE_PAGE_FILE = 'embed-admin.html'

/** Where the page is: the App's resources when packaged, the source tree otherwise. */
export function knowledgePageDir(packaged: boolean, resourcesPath: string, appPath: string): string | null {
  const dir = packaged ? path.join(resourcesPath, 'knowledge-page') : path.join(appPath, 'assets', 'knowledge-page')
  try {
    // The Lite's own rule: a regular file, not a link. It would not start on anything else.
    return fs.lstatSync(path.join(dir, KNOWLEDGE_PAGE_FILE)).isFile() ? dir : null
  } catch {
    return null
  }
}
