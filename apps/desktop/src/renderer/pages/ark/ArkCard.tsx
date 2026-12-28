// 方舟 Ark 卡片：可选的离线求生知识库。阅读器（kiwix-serve）和资料包（ZIM）
// 都在运行时从 Kiwix 官方下载，见 shared/ark-types.ts；这里只负责把状态画出来，
// 把按钮接到 preload 暴露的 ArkApi 上。样式复用 tools.css 的 tl-* 类。

import { useEffect, useState, type ReactNode } from 'react'
import arkLock from '../../../../../../locks/ark.lock.json'
import type { ArkApi, ArkPackView, ArkProgress, ArkStatus } from '../../../shared/ark-types'
import { useLocale, useT, type Locale } from '../../i18n'
import { Badge, Button, ConfirmDialog } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolLoading, ToolNotice, ToolProgress } from '../toolParts'
import { arkCardMessages } from './ArkCard.i18n'

// 内核连不上时也能列出有哪些资料包：直接读通用格式的锁（`name` 即界面上的标题）。
const content = arkLock.content.map(({ name, ...item }) => ({ ...item, title: name }))

// preload 的方舟接口由另一个 worker 同时写入；这里用局部类型访问，
// 不依赖 window.agent24 的声明里已经有它。
const ark = (): ArkApi => (window as unknown as { agent24: ArkApi }).agent24

const GB = 1024 * 1024 * 1024
const MB = 1024 * 1024

/** 界面上的文件大小：1 GB 以上用 GB，否则用 MB，都保留一位小数。 */
export function formatSize(bytes: number): string {
  return bytes >= GB ? `${(bytes / GB).toFixed(1)} GB` : `${(bytes / MB).toFixed(1)} MB`
}

/** 资料包的三语文本按当前界面语言取，取不到回退英文。 */
function pick(text: { en: string; zh: string; th: string }, locale: Locale): string {
  return text[locale] ?? text.en
}

export function ArkCard() {
  const t = useT(arkCardMessages)
  const locale = useLocale()
  const [status, setStatus] = useState<ArkStatus | null>(null)
  const [removing, setRemoving] = useState<ArkPackView | null>(null)
  const [busy, setBusy] = useState(false)
  // IPC 层自己抛的错（接口返回的 error 状态走 status.error）。
  const [actionError, setActionError] = useState<string | null>(null)

  useEffect(() => {
    let alive = true
    ark().arkStatus()
      .then((s) => { if (alive) setStatus(s) })
      .catch(() => { /* 主进程不可用：保持加载态，不伪造状态 */ })
    const unsubscribe = ark().onArkProgress((s) => setStatus(s))
    // 页面开着期间算「在用」：内核按需把阅读器起起来，关掉页面后空闲自动停。
    ark().arkEnter()
      .then((s) => { if (alive) setStatus(s) })
      .catch(() => { /* 起不来不挡页面：点「打开」时会再试并给出原因 */ })
    return () => {
      alive = false
      unsubscribe()
      void ark().arkLeave().catch(() => undefined)
    }
  }, [])

  /** 调一个方舟接口，用它返回的状态刷新界面。 */
  async function run(action: () => Promise<ArkStatus>): Promise<void> {
    setBusy(true)
    setActionError(null)
    try {
      setStatus(await action())
    } catch (e) {
      setActionError(t('error.action', { msg: e instanceof Error ? e.message : String(e) }))
    } finally {
      setBusy(false)
    }
  }

  const downloading = status?.state === 'downloading'
  const progress: ArkProgress | null = downloading ? status.progress : null

  const installingReader = progress?.item === 'runtime' && progress.totalBytes === 0

  const progressName = (): string => {
    if (!progress) return ''
    if (progress.item === 'runtime') return t('downloading.runtime')
    const pack = status?.packs.find((p) => p.id === progress.item)
    return pack ? pick(pack.title, locale) : progress.item
  }

  // 「获取求生基础包」按钮上的大小：所有 default 资料包字节数之和，按 GB 一位小数。
  const defaultBytes = status ? status.packs.filter((p) => p.default).reduce((sum, p) => sum + p.bytes, 0) : 0
  const defaultSize = `${(defaultBytes / GB).toFixed(1)} GB`

  let action: ReactNode = null
  if (status?.state === 'absent') {
    action = (
      <Button type="button" variant="primary" disabled={busy} onClick={() => void run(() => ark().arkInstallDefault())}>
        {t('installDefault', { size: defaultSize })}
      </Button>
    )
  } else if (downloading && !installingReader) {
    action = (
      <Button type="button" disabled={busy} onClick={() => void run(() => ark().arkCancel())}>
        {t('cancel')}
      </Button>
    )
  } else if (status?.state === 'ready') {
    // 基础包中途取消过：已装的能先打开，剩下的从这里接着下（.part 会续传）。
    const missingDefault = status.packs.some((p) => p.default && !p.installed)
    action = (
      <>
        {missingDefault && (
          <Button type="button" disabled={busy} onClick={() => void run(() => ark().arkInstallDefault())}>
            {t('resumeDefault')}
          </Button>
        )}
        <Button type="button" variant="primary" disabled={busy || status.starting} onClick={() => void run(() => ark().arkOpen())}>
          {status.starting ? t('starting') : t('open')}
        </Button>
      </>
    )
  }

  function renderPack(pack: ArkPackView | typeof content[number]) {
    const known = 'installed' in pack
    return (
      <div key={pack.id} className="tl-row" title={pick(pack.summary, locale)}>
        <span className="tl-row-icon"><Icon name="book" /></span>
        <div className="tl-row-main">
          <div className="tl-row-title">
            <span>{pick(pack.title, locale)}</span>
            <span className="tag">{formatSize(pack.bytes)}</span>
            <span className="tag">{pack.lang}</span>
            {pack.default && <Badge tone="neutral">{t('pack.default')}</Badge>}
            {!known && <Badge tone="neutral">{t('pack.unknown')}</Badge>}
            {known && pack.installed && <Badge tone="success">{t('pack.installed')}</Badge>}
          </div>
        </div>
        <div className="tl-row-side">
          {known && pack.installed && (
            <Button type="button" size="sm" disabled={downloading || busy} onClick={() => setRemoving(pack)}>
              {t('pack.remove')}
            </Button>
          )}
          {known && !pack.installed && !pack.default && (
            <Button type="button" size="sm" disabled={downloading || busy} onClick={() => void run(() => ark().arkInstallPack(pack.id))}>
              {t('pack.download')}
            </Button>
          )}
        </div>
      </div>
    )
  }

  return (
    <div className="tl-card">
      <div className="tl-row tl-row--top">
        <span className="tl-row-icon"><Icon name="book" /></span>
        <div className="tl-row-main">
          <div className="tl-row-title">{t('title')}</div>
          <div className="tl-row-desc">{t('sub')}</div>
          {status === null && <ToolLoading>{t('loading')}</ToolLoading>}
          {status?.state === 'unsupported' && <div className="tl-row-desc">{t('unsupported')}</div>}
          {progress && (
            <>
              <div className="tl-row-desc">
                {installingReader ? t('installing.reader') : t('downloading', {
                  name: progressName(),
                  index: progress.index,
                  count: progress.count,
                  received: formatSize(progress.receivedBytes),
                  total: formatSize(progress.totalBytes),
                })}
              </div>
              <ToolProgress ratio={progress.totalBytes > 0 ? progress.receivedBytes / progress.totalBytes : null} />
            </>
          )}
          {status?.state === 'error' && (
            <ToolNotice
              tone="danger"
              action={
                <Button type="button" size="sm" disabled={busy} onClick={() => void run(() => ark().arkInstallDefault())}>
                  {t('retry')}
                </Button>
              }
            >
              {status.error ?? t('error.unknown')}
            </ToolNotice>
          )}
          {actionError && <ToolNotice tone="danger">{actionError}</ToolNotice>}
        </div>
        <div className="tl-row-side">{action}</div>
      </div>
      {(status?.state === 'error' && !status.packs.length ? content : status?.packs)?.map(renderPack)}
      {removing && (
        <ConfirmDialog
          title={t('pack.remove')}
          message={t('pack.confirmRemove', { name: pick(removing.title, locale) })}
          confirmLabel={t('pack.remove')}
          cancelLabel={t('cancel')}
          closeLabel={t('cancel')}
          onCancel={() => setRemoving(null)}
          onConfirm={() => {
            setRemoving(null)
            void run(() => ark().arkRemovePack(removing.id))
          }}
        />
      )}
    </div>
  )
}
