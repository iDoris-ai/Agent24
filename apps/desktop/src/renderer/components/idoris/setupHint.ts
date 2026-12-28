import { useEffect, useState } from 'react'
import { getLocalChatModels, type IdorisEngine, type IdorisStatus } from './api'

export function engineRetryHint(reason?: string) {
  if (reason === 'engine_verify_timeout') return 'engines.verifyTimeout'
  if (reason === 'startup_timeout') return 'engines.startupTimeout'
  return null
}

/** Only the initial, unconfigured bootstrap can stop before setup because
 *  the iDoris inventory contains no chat model. Never infer this from a
 *  lifecycle failure or from the absence of a gateway. */
export function useSetupHint(status: IdorisStatus, engines?: IdorisEngine[] | null) {
  const preparing = status.state === 'starting' || Boolean(status.current_operation)
  const checkInventory = !preparing && status.state === 'not_configured'
    && status.roles.length === 0 && status.last_error === 'omlx_unreachable'
  const [empty, setEmpty] = useState(false)
  useEffect(() => {
    if (!checkInventory) { setEmpty(false); return }
    let alive = true
    void getLocalChatModels().then(ids => {
      if (alive) setEmpty(ids?.length === 0)
    }, () => { if (alive) setEmpty(false) })
    return () => { alive = false }
  }, [checkInventory, status])

  if (preparing) return { key: status.state === 'starting' ? 'readiness.starting' : 'readiness.preparing' } as const
  if (status.state === 'stopped') return { key: 'readiness.stopped' } as const
  if (status.state === 'running' || status.state === 'degraded') {
    if (!engines?.length || engines.some(engine => engine.state === 'ready')) return null
    if (engines.some(engine => ['starting', 'restarting'].includes(engine.state))) return { key: 'readiness.preparing' } as const
    for (const { reason } of engines) {
      const key = engineRetryHint(reason)
      if (key) return { key, reason, retrying: true } as const
    }
    const reason = engines.find(engine => engine.reason)?.reason
    if (reason === 'engine_not_found') {
      return { key: 'setup.engineMissing', reason } as const
    }
    if (reason === 'model_not_installed') return { key: 'setup.modelMissing', reason } as const
    return { key: 'readiness.notReady', reason } as const
  }
  // last_setup_code belongs to the last connect, not a subsequent start.
  if (status.last_error === 'setup_failed') {
    if (status.last_setup_code === 'engine_not_installed') return { key: 'setup.engineMissing' } as const
    if (status.last_setup_code === 'model_not_installed') return { key: 'setup.modelMissing' } as const
  }
  if (checkInventory && empty) return { key: 'setup.noChatModel' } as const
  return null
}
