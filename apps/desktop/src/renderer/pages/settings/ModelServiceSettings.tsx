import { useEffect, useState } from 'react'
import { useT } from '../../i18n'
import { localChatModelIds, type IdorisStatus } from '../../components/idoris/api'
import { idorisMessages } from '../../components/idoris/IdorisPanel.i18n'
import { settingsMessages } from '../Settings.i18n'
import { isChatModelId } from './chatModels'
import { CHAT_DEFAULT_MODEL_EVENT } from '../../shell-status'
import IdorisReadiness from '../../components/idoris/IdorisReadiness'
import { Icon } from '../../components/Icon'
import { Badge } from '../../ui'
import { SettingRow, SettingsCard, SettingsGroup, SettingsNotice } from './parts'

const IDORIS_STATE: Record<IdorisStatus['state'], 'state.not_installed' | 'state.not_configured' | 'state.stopped' | 'state.starting' | 'state.recovering' | 'state.running' | 'state.failed' | 'state.instance_conflict'> = {
  not_installed: 'state.not_installed',
  not_configured: 'state.not_configured',
  stopped: 'state.stopped',
  starting: 'state.starting',
  degraded: 'state.recovering',
  running: 'state.running',
  failed: 'state.failed',
  instance_conflict: 'state.instance_conflict',
}

// The status as a tag: state colour on a neutral ground, never gold.
const IDORIS_TONE: Record<IdorisStatus['state'], 'neutral' | 'success' | 'warning' | 'danger'> = {
  not_installed: 'neutral',
  not_configured: 'neutral',
  stopped: 'neutral',
  starting: 'warning',
  degraded: 'warning',
  running: 'success',
  failed: 'danger',
  instance_conflict: 'danger',
}

const REASONS = {
  tier_below_16gib: 'models.reason.tier_below_16gib',
  tier_16_48gib: 'models.reason.tier_16_48gib',
  tier_48_64gib: 'models.reason.tier_48_64gib',
  tier_64gib_plus: 'models.reason.tier_64gib_plus',
  fallback_does_not_fit: 'models.reason.fallback_does_not_fit',
  insufficient_memory: 'models.reason.insufficient_memory',
} satisfies Record<string, keyof typeof settingsMessages.en>

function isObject(data: unknown): data is Record<string, unknown> {
  return data !== null && typeof data === 'object' && !Array.isArray(data)
}

type Recommendation = { modelId: string; installed: boolean; sizeBytes: number | null; reason: string }

/** iDoris is the only source of a recommendation. While it is not serving the
 *  daemon says so (`starting` / `unavailable`) and names no model. */
export type RecommendationPending = 'starting' | 'unavailable'

export function recommendationPending(data: unknown): RecommendationPending | null {
  if (!isObject(data)) return null
  return data.status === 'starting' || data.status === 'unavailable' ? data.status : null
}

function parseRecommendation(data: unknown): Recommendation | null {
  if (!isObject(data) || data.status !== 'ready' || !isObject(data.recommendation)) return null
  const rec = data.recommendation
  if (typeof rec.model_id !== 'string' || typeof rec.installed !== 'boolean' || typeof rec.reason !== 'string') return null
  return {
    modelId: rec.model_id, installed: rec.installed, reason: rec.reason,
    sizeBytes: typeof rec.size_bytes === 'number' ? rec.size_bytes : null,
  }
}

function chatModelIds(data: unknown): { ids: string[]; defaultModel: string } {
  const body = data as { models?: unknown; default_model?: unknown } | null
  const raw = Array.isArray(body?.models) ? body.models : []
  const ids = raw.map((entry) => {
    if (typeof entry === 'string') return entry
    if (entry && typeof entry === 'object' && typeof (entry as { id?: unknown }).id === 'string') return (entry as { id: string }).id
    return ''
  }).filter((id) => id !== '' && isChatModelId(id))
  const defaultModel = typeof body?.default_model === 'string' ? body.default_model : ''
  return { ids, defaultModel }
}

/** Models tab: the chat-model list and the default come only from the daemon.
 *  Custom upstreams are managed by iDoris (ID-4). */
export function ModelServiceSettings(): JSX.Element {
  const t = useT(settingsMessages)
  const idorisT = useT(idorisMessages)
  const [models, setModels] = useState<string[]>([])
  const [recommendation, setRecommendation] = useState<Recommendation | null>(null)
  const [pending, setPending] = useState<RecommendationPending | null>(null)
  const [active, setActive] = useState('')
  const [daemonOffline, setDaemonOffline] = useState(true)
  const [saveError, setSaveError] = useState(false)
  // The daemon rebinds iDoris and waits for the model: up to minutes for a large one, and it
  // answers 409 to a second change meanwhile. One at a time, and say so.
  const [saving, setSaving] = useState<string | null>(null)
  const [idorisState, setIdorisState] = useState<IdorisStatus['state'] | null>(null)

  useEffect(() => { void load() }, [])

  async function load() {
    const proxy = window.agent24.backendProxy
    if (typeof proxy !== 'function') {
      setDaemonOffline(true)
      setModels([])
      return
    }
    try {
      const [res, local, recommended] = await Promise.all([
        proxy({ method: 'GET', path: '/api/v1/models' }),
        proxy({ method: 'GET', path: '/api/v1/models/local' }).catch(() => null),
        proxy({ method: 'GET', path: '/api/v1/models/recommendation?role=chat' }).catch(() => null),
      ])
      setRecommendation(recommended?.ok ? parseRecommendation(recommended.data) : null)
      setPending(recommended?.ok ? recommendationPending(recommended.data) : null)
      if (!res.ok) {
        setDaemonOffline(true)
        setModels([])
      } else {
        const parsed = chatModelIds(res.data)
        setModels((local?.ok ? localChatModelIds(local.data) : null) ?? parsed.ids)
        setActive(parsed.defaultModel)
        setDaemonOffline(false)
      }
    } catch {
      setDaemonOffline(true)
      setModels([])
    }
  }

  async function selectDefault(model: string) {
    if (daemonOffline || saving !== null || model === active) return
    const proxy = window.agent24.backendProxy
    if (typeof proxy !== 'function') {
      setDaemonOffline(true)
      return
    }
    setSaveError(false)
    setSaving(model)
    try {
      const res = await proxy({ method: 'PUT', path: '/api/v1/models/default', body: { model } })
      if (!res.ok) {
        setSaveError(true)
        // Show what is in effect now, not the mark from before the attempt.
        await load()
        return
      }
      setActive(model)
      window.dispatchEvent(new Event(CHAT_DEFAULT_MODEL_EVENT))
    } catch {
      setSaveError(true)
    } finally {
      setSaving(null)
    }
  }

  const listedModels = recommendation && !recommendation.installed && !models.includes(recommendation.modelId)
    ? [...models, recommendation.modelId] : models
  const reasonKey = Object.entries(REASONS).find(([code]) => code === recommendation?.reason)?.[1]

  return (
    <>
      <IdorisReadiness onState={setIdorisState} />
      <SettingsGroup title={t('service.title')} description={t('service.hint')}>
        <SettingsCard>
          <SettingRow title={t('idoris.heading')}
            control={(
              <span role="status">
                <Badge tone={idorisState === null ? 'neutral' : IDORIS_TONE[idorisState]}>
                  {idorisState === null ? t('idoris.unavailable') : idorisT(IDORIS_STATE[idorisState])}
                </Badge>
              </span>
            )} />
        </SettingsCard>
        {daemonOffline && <SettingsNotice tone="warning">{t('models.daemonOffline')}</SettingsNotice>}
        {saveError && <SettingsNotice tone="danger">{t('models.saveError')}</SettingsNotice>}
        {saving !== null && <SettingsNotice tone="warning"><span role="status">{t('models.saving', { model: saving })}</span></SettingsNotice>}
        <h4 className="set-subtitle">{t('models.heading')}</h4>
        {pending !== null && !daemonOffline && (
          <SettingsNotice tone={pending === 'starting' ? 'warning' : 'info'}>
            <span role="status">{t(pending === 'starting' ? 'models.recommendation.starting' : 'models.recommendation.unavailable')}</span>
          </SettingsNotice>
        )}
        <SettingsCard>
          {listedModels.length === 0 && idorisState !== 'failed' && <p className="set-empty">{t('models.empty')}</p>}
          {listedModels.map((model) => {
            const isActive = active === model
            const recommended = recommendation?.modelId === model ? recommendation : null
            const selectable = !daemonOffline && saving === null && recommended?.installed !== false
            return (
              <div key={model} className="set-row set-model"
                onClick={() => { if (selectable) void selectDefault(model) }}
                role={recommended?.installed === false ? 'group' : 'button'}
                aria-label={model}
                aria-pressed={recommended?.installed === false ? undefined : isActive}
                aria-disabled={!selectable}
                tabIndex={selectable ? 0 : -1}
                onKeyDown={(e) => { if (selectable && e.key === 'Enter') void selectDefault(model) }}
              >
                <span className="set-model-mark">{isActive && <Icon name="check" />}</span>
                <div className="set-row-main">
                  <span className="set-row-title set-model-name">
                    {model}
                    {recommended && <Badge>{t('models.recommended')}</Badge>}
                  </span>
                  {recommended && <p>{reasonKey ? t(reasonKey) : recommended.reason}</p>}
                  {recommended?.installed === false && (
                    <>
                      <p className="set-model-download">{t('models.notDownloaded', {
                        size: recommended.sizeBytes === null ? t('models.unknownSize') : t('models.approxSize', { size: (recommended.sizeBytes / 1_000_000_000).toFixed(1) }),
                      })}</p>
                      <p>{t('models.addInIdoris')}</p>
                    </>
                  )}
                </div>
              </div>
            )
          })}
        </SettingsCard>
      </SettingsGroup>
    </>
  )
}
