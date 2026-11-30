import { useEffect, useState } from 'react'
import type { AppUpdateState } from '../../shared/ipc-types'
import { useT } from '../i18n'
import { listRuns } from '../pages/agent/api'
import { Button, Dialog, IconButton, Notice } from '../ui'
import { appUpdateMessages } from './AppUpdate.i18n'
import { Icon } from './Icon'

const UPDATED_SHOWN_MS = 15_000
const GOING = ['queued', 'running', 'awaiting_approval']

/** main/app-update.ts 的状态；没有这个接口（测试、旧的主进程）时为 null。 */
export function useAppUpdate(): AppUpdateState | null {
  const [state, setState] = useState<AppUpdateState | null>(null)
  useEffect(() => {
    const api = window.agent24?.appUpdate
    if (!api) return
    let live = true
    const off = api.onChange(next => { if (live) setState(next) })
    // 先问到的可能比通知旧：已经有通知就用通知的
    void api.status().then(now => { if (live) setState(current => current ?? now) }).catch(() => {})
    return () => { live = false; off() }
  }, [])
  return state
}

/** 顶栏：新版本准备好了就有一颗按钮；刚更新完显示一会儿「已更新到…」。 */
export function AppUpdateBadge() {
  const t = useT(appUpdateMessages)
  const state = useAppUpdate()
  const [open, setOpen] = useState(false)
  const updated = state?.updatedTo ?? null
  const dismiss = () => { void window.agent24.appUpdate.dismissUpdated() }
  useEffect(() => {
    if (!updated) return
    const timer = setTimeout(dismiss, UPDATED_SHOWN_MS)
    return () => clearTimeout(timer)
  }, [updated])
  if (state?.phase === 'ready' && state.version) return <>
    <Button type="button" size="sm" className="app-update-badge" aria-haspopup="dialog" onClick={() => setOpen(true)}>
      <Icon name="download" size={14} />{t('ready', { version: state.version })}
    </Button>
    {open && <AppUpdateDialog state={state} version={state.version} onClose={() => setOpen(false)} />}
  </>
  if (updated) return <span className="app-update-done" role="status">
    {t('updated', { version: updated })}
    <IconButton type="button" variant="ghost" size="sm" aria-label={t('dismiss')} onClick={dismiss}><Icon name="close" size={12} /></IconButton>
  </span>
  return null
}

export function AppUpdateDialog({ state, version, onClose }: { state: AppUpdateState; version: string; onClose: () => void }) {
  const t = useT(appUpdateMessages)
  const [going, setGoing] = useState(0)
  const [restarting, setRestarting] = useState(false)
  useEffect(() => {
    let live = true
    listRuns().then(runs => { if (live) setGoing(runs.filter(run => GOING.includes(run.status)).length) }).catch(() => {})
    return () => { live = false }
  }, [])
  const restart = () => {
    setRestarting(true)
    void window.agent24.appUpdate.restart().then(ok => { if (!ok) setRestarting(false) }).catch(() => setRestarting(false))
  }
  return <Dialog title={t('title', { version })} closeLabel={t('close')} onClose={onClose}
    actions={<>
      <Button type="button" variant="ghost" disabled={restarting} onClick={onClose}>{t('later')}</Button>
      <Button type="button" variant="primary" disabled={restarting} onClick={restart}>{t(restarting ? 'restarting' : 'restart')}</Button>
    </>}>
    <p>{t('body')}</p>
    {state.notes && <p className="app-update-notes">{state.notes}</p>}
    {going > 0 && <Notice tone="warning">{t('busy', { n: going })}</Notice>}
  </Dialog>
}

/** 设置 → 关于里的一行。 */
export function AppUpdateRow() {
  const t = useT(appUpdateMessages)
  const state = useAppUpdate()
  const [open, setOpen] = useState(false)
  if (!state?.supported) return null
  const busy = state.phase === 'checking' || state.phase === 'downloading'
  const line = state.phase === 'ready' ? t('readyRow', { version: state.version ?? '' })
    : state.phase === 'downloading' ? t('downloading', { version: state.version ?? '' })
      : state.phase === 'checking' ? t('checking')
        : state.error ? t(`error.${state.error}`) : t('hint')
  return <div>
    <div><b>{t('row')}</b><small role="status">{line}</small></div>
    {state.phase === 'ready'
      ? <button type="button" className="about-link" onClick={() => setOpen(true)}>{t('restart')}</button>
      : <button type="button" className="about-link" disabled={busy} onClick={() => { void window.agent24.appUpdate.check() }}>{t('check')}</button>}
    {open && state.version && <AppUpdateDialog state={state} version={state.version} onClose={() => setOpen(false)} />}
  </div>
}
