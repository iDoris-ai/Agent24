import { useEffect, useState } from 'react'
import { useT } from '../../i18n'
import { settingsMessages } from '../Settings.i18n'
import { SettingsGroup } from './parts'
import { AppUpdateRow } from '../../components/AppUpdate'
import { Wordmark } from '../../components/Brand'
import appIcon from '../../assets/brand/agent24-icon.svg'
import idorisIdle from '../../assets/brand/idoris-idle.svg'

const REPO = 'https://github.com/iDoris-ai/Agent24'
// Placeholder until jason gives iDoris's own wording (VI README「还没定的事」).
// It is a name, so it is not translated.
const IDORIS_SLOGAN = 'AI Native'

// VI V1.0 p.17. Left: Agent24 itself. Right: the one place the pixel girl
// appears, as iDoris's character. No primary action, so no gold button.
export function AboutTab() {
  const t = useT(settingsMessages)
  const [version, setVersion] = useState('')
  useEffect(() => {
    let live = true
    void window.agent24.getAppVersion().then((v) => { if (live) setVersion(v) })
    return () => { live = false }
  }, [])
  const open = (url: string) => () => { void window.agent24.openExternal(url) }
  return (
    <div className="about-grid">
      <SettingsGroup title={t('about.app')}>
        <section className="about-card about-rows">
          <div className="about-id">
            <img src={appIcon} alt="" />
            <div>
              <Wordmark className="about-wordmark" />
              <small>{t('about.version', { version: version || '…' })}</small>
            </div>
          </div>
          <AppUpdateRow />
          <div>
            <div><b>{t('about.license')}</b><small>Apache-2.0</small></div>
            <button type="button" className="about-link" aria-label={t('about.viewLicense')} onClick={open(`${REPO}/blob/main/LICENSE`)}>{t('about.view')}</button>
          </div>
          <div>
            <div><b>{t('about.source')}</b><small>github.com/iDoris-ai/Agent24</small></div>
            <button type="button" className="about-link" aria-label={t('about.openSource')} onClick={open(REPO)}>{t('about.open')}</button>
          </div>
        </section>
      </SettingsGroup>
      <SettingsGroup title={t('about.from')}>
        <section className="about-card about-idoris">
          <img className="about-mascot" src={idorisIdle} alt="" />
          <div>
            <b>iDoris</b>
            <p className="about-slogan">{IDORIS_SLOGAN}</p>
            <p>{t('about.fromBody')}</p>
            <button type="button" className="about-link" onClick={open('https://idoris.ai')}>idoris.ai</button>
          </div>
        </section>
      </SettingsGroup>
    </div>
  )
}
