import { useEffect, useRef, useState } from 'react'
import { isChatModelId } from '../../pages/settings/chatModels'
import { getCandidates, getOperation, type IdorisStatus } from './api'

export const OMLX_RELEASES_URL = 'https://github.com/jundot/omlx/releases'

export type SetupHint = 'engine_not_installed' | 'model_not_installed'

/** What the user has to do before the automatic setup can finish, or null.
 *  The status carries no setup code, so this remembers the operation the status
 *  named while it ran and reads that operation's code once it has ended. No
 *  operation runs when no local chat model exists; that case reads the model
 *  inventory instead. Asked once per status change, not on every poll. */
export function useSetupHint(status: IdorisStatus | null): SetupHint | null {
  const lastOperation = useRef<string | null>(null)
  const [hint, setHint] = useState<SetupHint | null>(null)
  const operation = status?.current_operation ?? null
  const state = status?.state
  const lastError = status?.last_error ?? null

  useEffect(() => {
    if (operation) { lastOperation.current = operation; setHint(null); return }
    if (!state || state === 'running' || state === 'starting') { setHint(null); return }
    let alive = true
    void (async () => {
      const id = lastOperation.current
      const code = id ? await getOperation(id).then(op => op.setup_code, () => undefined) : undefined
      if (code === 'engine_not_installed' || code === 'model_not_installed') { if (alive) setHint(code); return }
      if (lastError !== 'omlx_unreachable') { if (alive) setHint(null); return }
      const hasModel = await getCandidates().then(found => found.candidates.some(item => item.models.some(isChatModelId)), () => true)
      if (alive) setHint(hasModel ? null : 'model_not_installed')
    })()
    return () => { alive = false }
  }, [operation, state, lastError])

  return hint
}
