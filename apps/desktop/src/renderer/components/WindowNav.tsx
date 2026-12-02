import type { ReactNode } from 'react'
import { Icon } from './Icon'
import { useT } from '../i18n'
import { appMessages } from '../App.i18n'
import type { NavTarget } from '../nav/useNavigation'

export function WindowNav({ children, back, forward, mac }: {
  children?: ReactNode
  back: NavTarget
  forward: NavTarget
  mac: boolean
}): JSX.Element {
  const t = useT(appMessages)
  const backKey = mac ? '⌘[' : 'Alt+←'
  const forwardKey = mac ? '⌘]' : 'Alt+→'
  const titleOf = (way: 'back' | 'forward', nav: NavTarget, key: string) => {
    if (nav.blocked) return t('history.blocked', { name: nav.label })
    if (nav.place) return t(way === 'back' ? 'history.backTo' : 'history.forwardTo', { name: nav.label, key })
    return t('history.none', { name: t(way === 'back' ? 'history.back' : 'history.forward'), key })
  }
  return (
    <div className="window-nav">
      {children}
      <button className="tool-btn" aria-label={t('history.back')} title={titleOf('back', back, backKey)}
        disabled={!back.place || back.blocked} onClick={back.go}><Icon name="back" /></button>
      <button className="tool-btn" aria-label={t('history.forward')} title={titleOf('forward', forward, forwardKey)}
        disabled={!forward.place || forward.blocked} onClick={forward.go}><Icon name="chevronRight" /></button>
    </div>
  )
}
