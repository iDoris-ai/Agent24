import { useState, useEffect } from 'react'
import IdorisPanel from '../components/idoris/IdorisPanel'
import { translate, useT } from '../i18n'
import { modelsMessages } from './Models.i18n'
import { Badge, PageHeader } from '../ui'
import { ToolGroup, ToolNotice } from './toolParts'

// Shape of one entry in `GET /api/v1/models`'s `models` array
// (`agent24_protocol::Model`, `rust/crates/agent24-protocol/src/types.rs`):
// `{ id, provider, tier, loaded }`. Mirrors how `App.tsx`'s
// `extractDaemonDefaultModel` reads the same endpoint's `default_model`.
interface LiveModel {
  id: string
  provider?: string
  tier?: string
  loaded?: boolean
}

function statusDot(model: LiveModel) {
  const loaded = model.loaded === true
  const title = translate(modelsMessages, loaded ? 'live.loaded' : 'live.unloaded')
  return <span title={title} className={`models-dot${loaded ? ' is-loaded' : ''}`} />
}

export default function ModelsPage() {
  const t = useT(modelsMessages)
  const [liveModels, setLiveModels] = useState<LiveModel[]>([])
  const [loading, setLoading] = useState(true)

  useEffect(() => {
    // AUDIT-1: the daemon's real route is `/api/v1/models`, returning
    // `{ models: Model[], default_model: string | null }` (`routes.rs`
    // `get_models`) — not a bare array at `/api/llm/models` (404, doesn't
    // exist). Same endpoint the topbar (`App.tsx`) already polls.
    void window.agent24.backendProxy({ method: 'GET', path: '/api/v1/models' })
      .then((res) => {
        if (!res.ok) return
        const data = res.data as { models?: unknown } | null
        if (Array.isArray(data?.models)) setLiveModels(data.models as LiveModel[])
      })
      .catch(() => {/* no live models to show */})
      .finally(() => setLoading(false))
  }, [])

  const hasLive = liveModels.length > 0

  return (
    <div className="content tl-page">
      <PageHeader title={t('page.title')} subtitle={t('page.subtitle')} />

      <IdorisPanel />

      {/* Live model status */}
      {hasLive && (
        <ToolGroup title={t('live.heading')}>
          <ul className="tl-card tl-list">
            {liveModels.map((m) => (
              <li key={m.id} className="tl-row">
                {statusDot(m)}
                <span className="tl-row-main tl-mono">{m.id}</span>
                <Badge tone={m.loaded === true ? 'success' : 'neutral'}>
                  {t(m.loaded === true ? 'live.loaded' : 'live.unloaded')}
                </Badge>
              </li>
            ))}
          </ul>
        </ToolGroup>
      )}
      {!hasLive && !loading && <ToolNotice>{t('live.unavailable')}</ToolNotice>}
    </div>
  )
}
