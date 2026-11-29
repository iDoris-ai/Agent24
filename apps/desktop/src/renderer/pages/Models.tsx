import { useState, useEffect } from 'react'
import IdorisPanel from '../components/idoris/IdorisPanel'
import { translate, useT } from '../i18n'
import { modelsMessages } from './Models.i18n'
import { Badge, Button, PageHeader } from '../ui'
import { Icon } from '../components/Icon'
import { ToolGroup, ToolNotice } from './toolParts'

// Shape of one entry in `GET /api/v1/models`'s `models` array
// (`agent24_protocol::Model`, `rust/crates/agent24-protocol/src/types.rs`):
// `{ id, provider, tier, loaded }`. Mirrors how `App.tsx`'s
// `extractDaemonDefaultModel` reads the same endpoint's `default_model`.
interface OmlxModel {
  id: string
  provider?: string
  tier?: string
  loaded?: boolean
}

const STATIC_MODELS = [
  { name: 'Qwen3-30B-A3B', desc: 'model.qwen30', mem: '32 GB', badge: 'badge-fixed', label: 'badge.resident' },
  { name: 'bge-m3', desc: 'model.bge', mem: '1.5 GB', badge: 'badge-fixed', label: 'badge.resident' },
  { name: 'ModernBERT-reranker', desc: 'model.reranker', mem: '0.5 GB', badge: 'badge-fixed', label: 'badge.resident' },
  { name: 'Qwen3.6-27B', desc: 'model.qwen27', mem: '35 GB', badge: 'badge-ondemand', label: 'badge.onDemand' },
  { name: 'Qwen3-32B', desc: 'model.qwen32', mem: '41 GB', badge: 'badge-ondemand', label: 'badge.onDemand' },
  { name: 'mlx-whisper large-v3', desc: 'model.whisper', mem: '~3 GB', badge: 'badge-unload', label: 'badge.unload' },
  { name: 'FLUX.1-schnell', desc: 'model.flux', mem: '16 GB', badge: 'badge-unload', label: 'badge.unload' },
  { name: 'LTX-2.3 Distilled Q4', desc: 'model.ltx', mem: '19 GB', badge: 'badge-unload', label: 'badge.unload' },
  { name: 'CosyVoice2-0.5B', desc: 'model.cosy', mem: '3 GB', badge: 'badge-unload', label: 'badge.unload' },
] as const

function statusDot(model: OmlxModel) {
  const loaded = model.loaded === true
  const title = translate(modelsMessages, loaded ? 'live.loaded' : 'live.unloaded')
  return <span title={title} className={`models-dot${loaded ? ' is-loaded' : ''}`} />
}

export default function ModelsPage() {
  const t = useT(modelsMessages)
  const [liveModels, setLiveModels] = useState<OmlxModel[]>([])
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
        if (Array.isArray(data?.models)) setLiveModels(data.models as OmlxModel[])
      })
      .catch(() => {/* oMLX not running */})
      .finally(() => setLoading(false))
  }, [])

  const hasLive = liveModels.length > 0

  return (
    <div className="content tl-page">
      {/* 「+ 下载模型」还没有绑定动作，去留等 David 定（PAGES.md 待定 2）；这里只把外观改成次要描边。 */}
      <PageHeader title={t('page.title')} subtitle={t('page.subtitle')}
        actions={<Button type="button" size="sm">{t('action.download')}</Button>} />

      <IdorisPanel />

      {/* Live oMLX model status */}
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

      {/* Static model catalog */}
      <ToolGroup title={t('catalog.heading')}>
        <ul className="tl-card tl-list">
          {STATIC_MODELS.map(m => (
            <li key={m.name} className="tl-row">
              <span className="tl-row-icon"><Icon name="spark" /></span>
              <div className="tl-row-main">
                <div className="tl-row-title">
                  <span>{m.name}</span>
                  <span className={`model-badge ${m.badge}`}>{t(m.label)}</span>
                </div>
                <p className="tl-row-desc">{t(m.desc)}</p>
              </div>
              <span className="models-mem">{m.mem}</span>
            </li>
          ))}
        </ul>
      </ToolGroup>
    </div>
  )
}
