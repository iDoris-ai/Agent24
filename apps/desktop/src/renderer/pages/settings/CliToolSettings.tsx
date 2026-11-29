import { useEffect, useState } from 'react'
import type { CliInstallResult, CliToolStatus } from '../../../shared/ipc-types'
import { cliToolMessages } from '../../../shared/cli-tool.i18n'
import { useT } from '../../i18n'
import { Icon } from '../../components/Icon'
import { Badge, Button } from '../../ui'
import { SettingRow, SettingsCard, SettingsGroup, SettingsNotice } from './parts'

type Tone = 'neutral' | 'success' | 'warning' | 'danger'
// The state as a tag: state colour on a neutral ground.
const STATE_TONE: Record<CliToolStatus['state'], Tone> = {
  missing: 'warning', outdated: 'warning', current: 'success', newer: 'neutral', unknown: 'warning', unavailable: 'neutral',
}

export function CliToolSettings() {
  const t = useT(cliToolMessages)
  const [status, setStatus] = useState<CliToolStatus | null>(null)
  const [result, setResult] = useState<CliInstallResult | null>(null)
  const [busy, setBusy] = useState(false)
  async function refresh() {
    try { setStatus(await window.agent24.cliToolStatus()) }
    catch { setStatus({ state: 'unavailable', path: null, version: null, bundledVersion: null, paths: [] }) }
  }
  useEffect(() => {
    void refresh()
    const timer = setInterval(() => { void refresh() }, 30_000)
    window.addEventListener('focus', refresh)
    return () => { clearInterval(timer); window.removeEventListener('focus', refresh) }
  }, [])
  async function install(userOnly = false) {
    setBusy(true)
    setResult(null)
    try { setResult(await (userOnly ? window.agent24.repairUserCli() : window.agent24.installCliTool())) }
    catch { setResult({ state: 'failed' }) }
    finally { await refresh(); setBusy(false) }
  }
  const repairShown = status?.paths.some((item) => item.path.endsWith('/.agent24/bin/agent24') && item.state === 'outdated') ?? false
  return <SettingsGroup title={t('title')} titleId="cli-tool-title">
    <SettingsCard>
      <SettingRow title={<span className="set-num">{t('bundled')}: {status?.bundledVersion ?? '—'}</span>}
        control={<>
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => { void refresh() }}><Icon name="refresh" size={14} />{t('refresh')}</Button>
          <Button type="button" size="sm" variant={repairShown ? 'secondary' : 'primary'} disabled={busy || !status || status.state === 'unavailable'} onClick={() => { void install() }}>
            {t(busy ? 'busy' : 'install')}
          </Button>
        </>} />
      {status && !status.paths.some((item) => item.path === status.path) && (
        <SettingRow title={<code>{status.path ?? t('absent')}</code>}
          hint={<>{t('path')} · {status.version ?? t('unknownVersion')}</>}
          control={<span role="status"><Badge tone={STATE_TONE[status.state]}>{t(status.state, { version: status.version ?? '?' })}</Badge></span>} />
      )}
      {status?.paths.map((item) => (
        <div key={item.path} className="set-row-group">
          <SettingRow title={<code>{item.path}</code>}
            hint={<><span className="set-mono">{item.version ?? t('unknownVersion')}</span> · <span>{t(`link.${item.link}`)}</span></>}
            control={<Badge tone={STATE_TONE[item.state]}>{t(item.state, { version: item.version ?? t('unknownVersion') })}</Badge>} />
          {item.path.endsWith('/.agent24/bin/agent24') && item.state === 'outdated' && (
            <SettingsNotice tone="warning" role="alert"
              action={<Button type="button" size="sm" variant="primary" disabled={busy} onClick={() => { void install(true) }}>{t('repairUser')}</Button>}>
              <p>{t('userWarning', { version: item.version ?? t('unknownVersion') })}</p>
            </SettingsNotice>
          )}
        </div>
      ))}
    </SettingsCard>
    {result && <SettingsNotice role="status" tone={result.state === 'installed' ? 'success' : result.state === 'cancelled' ? 'info' : 'danger'}>
      <p>{t(result.state)}</p>
      {result.state === 'installed' && result.backup && <p>{t('backup', { path: result.backup })}</p>}
    </SettingsNotice>}
  </SettingsGroup>
}
