import { useEffect, useState } from 'react'
import { isChatModelId } from '../../pages/settings/chatModels'
import { getCandidates, type IdorisStatus } from './api'

export const OMLX_RELEASES_URL = 'https://github.com/jundot/omlx/releases'

export type SetupHint = 'engine_not_installed' | 'model_not_installed'

/** What the user has to do before the automatic setup can finish, or null.
 *  The status says why setup rejected the last connect. No connect runs when
 *  no local chat model exists; that case reads the model inventory instead,
 *  once each time the status comes to rest on `omlx_unreachable`. */
export function useSetupHint(status: IdorisStatus | null): SetupHint | null {
  const [noModel, setNoModel] = useState(false)
  const settled = status !== null && !status.current_operation && status.state !== 'running' && status.state !== 'starting'
  const code = settled ? status.last_setup_code : null
  const rejected = code === 'engine_not_installed' || code === 'model_not_installed' ? code : null
  const askInventory = settled && rejected === null && status.last_error === 'omlx_unreachable'

  useEffect(() => {
    setNoModel(false)
    if (!askInventory) return
    let alive = true
    void getCandidates()
      .then(found => found.candidates.some(item => item.models.some(isChatModelId)), () => true)
      .then(hasModel => { if (alive) setNoModel(!hasModel) })
    return () => { alive = false }
  }, [askInventory])

  return rejected ?? (askInventory && noModel ? 'model_not_installed' : null)
}
