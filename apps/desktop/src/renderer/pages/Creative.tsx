import { useEffect, useRef, useState, type ReactNode } from 'react'
import type { DesignStatus } from '../../shared/design-types'
import { Icon, type IconName } from '../components/Icon'
import { translate, useT } from '../i18n'
import { Button } from '../ui'
import { embedRect, onModalChange } from '../ui/modal'
import { creativeMessages } from './Creative.i18n'
import './frame.css'

const CHECKING: DesignStatus = { state: 'checking', progress: null, failure: null, url: null, error: null }

function mib(bytes: number): string {
  return Math.max(1, Math.round(bytes / (1024 * 1024))).toString()
}

/** 安装失败的固定码 → 文案键；拿不到或不认识的码用通用提示。 */
const FAILURE_KEYS = {
  download_failed: 'failed.download_failed',
  hash_mismatch: 'failed.hash_mismatch',
  signature_rejected: 'failed.signature_rejected',
  insufficient_space: 'failed.insufficient_space',
  install_failed: 'failed.install_failed',
  install_cancelled: 'failed.install_cancelled',
  /** 桌面本地码：安装进度 10 分钟没变（内核那边可能仍在装）。 */
  stalled: 'failed.stalled',
} as const

export function failureKey(failure: string | null): (typeof FAILURE_KEYS)[keyof typeof FAILURE_KEYS] | 'failed.generic' {
  return failure && Object.prototype.hasOwnProperty.call(FAILURE_KEYS, failure) ? FAILURE_KEYS[failure as keyof typeof FAILURE_KEYS] : 'failed.generic'
}

/** 每种状态都画在同一张卡里；只负责显示。 */
function StateCard({ icon, tone, children }: { icon: IconName | 'spinner'; tone?: 'danger'; children: ReactNode }): JSX.Element {
  return (
    <div className="creative-download frame-state">
      {icon === 'spinner'
        ? <span className="frame-spinner frame-spinner--large" aria-hidden="true" />
        : <span className={`frame-state-icon${tone === 'danger' ? ' frame-state-icon--danger' : ''}`} aria-hidden="true"><Icon name={icon} size={20} /></span>}
      {children}
    </div>
  )
}

/** 安装中的一张卡：阶段 + 下载时的字节进度。 */
function InstallingCard({ status }: { status: DesignStatus }): JSX.Element {
  const t = useT(creativeMessages)
  const progress = status.progress
  if (!progress) return <StateCard icon="spinner"><div className="frame-state-text">{t('install.waiting')}</div></StateCard>
  if (progress.phase === 'unpacking') return <StateCard icon="spinner"><div className="frame-state-text">{t('install.unpacking')}</div></StateCard>
  if (progress.phase === 'verifying') return <StateCard icon="spinner"><div className="frame-state-text">{t('install.verifying')}</div></StateCard>
  const received = progress.receivedBytes ?? 0
  const total = progress.totalBytes ?? 0
  const pct = total > 0 ? Math.min(100, Math.round((received / total) * 100)) : 0
  return (
    <StateCard icon="download">
      <div className="frame-state-text">{t('install.downloading')}</div>
      {total > 0 && <progress className="frame-progress" value={pct} max={100} />}
      <div className="creative-download-hint">
        {total > 0
          ? t('install.size', { received: mib(received), total: mib(total), percent: pct })
          : t('install.received', { received: mib(received) })}
      </div>
    </StateCard>
  )
}

/** Design 页。Open Design 由内核按锁托管：进入时问内核，没装显示安装入口，
 * 装好后由内核起到就绪，主进程把内核给的地址载入嵌入视图。离开时还租约。 */
export default function CreativePage(): JSX.Element {
  const t = useT(creativeMessages)
  const hostRef = useRef<HTMLDivElement>(null)
  const [status, setStatus] = useState<DesignStatus>(CHECKING)
  const [viewError, setViewError] = useState<string | null>(null)

  const enter = (): void => {
    setViewError(null)
    void window.agent24.designEnter().then(setStatus, (reason: unknown) => {
      setStatus({ ...CHECKING, state: 'error', error: reason instanceof Error ? reason.message : String(reason) })
    })
  }

  useEffect(() => {
    let live = true
    const off = window.agent24.onDesignStatus((next) => { if (live) setStatus(next) })
    void window.agent24.designEnter().then(
      (next) => { if (live) setStatus(next) },
      (reason: unknown) => {
        if (live) setStatus({ ...CHECKING, state: 'error', error: reason instanceof Error ? reason.message : String(reason) })
      },
    )
    return () => {
      live = false
      off()
      void window.agent24.designLeave()
    }
  }, [])

  const readyUrl = status.state === 'ready' ? status.url : null

  useEffect(() => {
    const host = hostRef.current
    if (!host || !readyUrl) return
    let cancelled = false
    const syncBounds = () => {
      if (!cancelled) void window.agent24.creativeBounds(embedRect(host))
    }
    const observer = new ResizeObserver(syncBounds)
    observer.observe(host)
    const offModal = onModalChange(syncBounds)
    void window.agent24.creativeShow(embedRect(host)).then(
      (result) => {
        if (!cancelled) setViewError(result.ok ? null : (result.error ?? translate(creativeMessages, 'starting')))
      },
      (reason: unknown) => {
        if (!cancelled) setViewError(reason instanceof Error ? reason.message : String(reason))
      },
    )
    window.addEventListener('resize', syncBounds)
    return () => {
      cancelled = true
      observer.disconnect()
      offModal()
      window.removeEventListener('resize', syncBounds)
      void window.agent24.creativeHide()
    }
  }, [readyUrl])

  const install = (): void => {
    void window.agent24.designInstall().then(setStatus)
  }

  const error = status.state === 'error' ? status.error : viewError
  let card: ReactNode = null
  if (error) {
    card = (
      <StateCard icon="warning" tone="danger">
        <div className="frame-state-text">{t('error.unavailable', { error })}</div>
        <Button type="button" variant="primary" onClick={enter}><Icon name="refresh" size={14} />{t('action.retry')}</Button>
      </StateCard>
    )
  } else if (status.state === 'checking') {
    card = <StateCard icon="spinner"><div className="frame-state-text">{t('checking')}</div></StateCard>
  } else if (status.state === 'starting') {
    card = <StateCard icon="spinner"><div className="frame-state-text">{t('starting')}</div></StateCard>
  } else if (status.state === 'unsupported') {
    card = <StateCard icon="box"><div className="frame-state-text">{t('unsupported')}</div></StateCard>
  } else if (status.state === 'absent') {
    card = (
      <StateCard icon="download">
        <div className="frame-state-text">{t('install.prompt')}</div>
        <Button type="button" variant="primary" onClick={install}><Icon name="download" size={14} />{t('action.download')}</Button>
      </StateCard>
    )
  } else if (status.state === 'installing') {
    card = <InstallingCard status={status} />
  } else if (status.state === 'failed') {
    card = (
      <StateCard icon="warning" tone="danger">
        <div className="frame-state-text">{t(failureKey(status.failure))}</div>
        <Button type="button" variant="primary" onClick={install}><Icon name="refresh" size={14} />{t('action.retry')}</Button>
      </StateCard>
    )
  }

  return (
    <div ref={hostRef} className="creative-host">
      {card}
    </div>
  )
}
