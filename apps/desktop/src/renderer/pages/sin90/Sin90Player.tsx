import { useCallback, useEffect, useRef, useState } from 'react'
import { Button, MenuButton } from '../../ui'
import { Icon } from '../../components/Icon'
import { useT } from '../../i18n'
import { sin90Messages } from './Sin90.i18n'
import { PlayerSearch } from './PlayerSearch'
import {
  cycleMode, readPlayer, skipTrack, togglePlay, trackLabel, chooseDirectoryAndPlay, playTrack,
  type PlayerClient, type PlayerError, type PlayerMode, type PlayerState,
} from './player'

const POLL_MS = 3_000

function client(): PlayerClient {
  return {
    proxy: (req) => window.agent24.backendProxy(req),
    grantDirectory: () => window.agent24.modulesGrantReadDir('sin90'),
  }
}

export function Sin90Player() {
  const t = useT(sin90Messages)
  const [player, setPlayer] = useState<PlayerState | null>(null)
  const [busy, setBusy] = useState(false)
  const [searching, setSearching] = useState(false)
  const alive = useRef(true)
  const busyRef = useRef(false)

  const apply = useCallback((next: PlayerState | null) => {
    if (alive.current && next) setPlayer(next)
  }, [])

  const refresh = useCallback(async () => {
    if (busyRef.current) return
    apply(await readPlayer(client()))
  }, [apply])

  useEffect(() => {
    alive.current = true
    void refresh()
    const timer = setInterval(() => { void refresh() }, POLL_MS)
    return () => {
      alive.current = false
      clearInterval(timer)
    }
  }, [refresh])

  const run = (work: () => Promise<PlayerState | null>) => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy(true)
    void work().then(apply).finally(() => {
      busyRef.current = false
      if (alive.current) setBusy(false)
    })
  }

  const mode: PlayerMode = player?.mode ?? 'sequential'
  const playing = player?.state === 'playing'
  const error: PlayerError | null = player?.error ?? null
  const modeName = mode === 'shuffle' ? t('player.mode.shuffle') : mode === 'repeat_one' ? t('player.mode.repeatOne') : t('player.mode.sequential')
  const modeShort = mode === 'shuffle' ? t('player.modeShort.shuffle') : mode === 'repeat_one' ? t('player.modeShort.repeatOne') : t('player.modeShort.sequential')

  return (
    <div className="sin90-player">
      <Button type="button" size="sm" variant="ghost" disabled={busy} aria-label={playing ? t('player.pause') : t('player.play')} onClick={() => run(() => togglePlay(client()))}>
        <Icon name={playing ? 'pause' : 'play'} size={14} />
      </Button>
      <Button type="button" size="sm" variant="ghost" disabled={busy} aria-label={t('player.next')} onClick={() => run(() => skipTrack(client()))}><Icon name="next" size={14} /></Button>
      <Button type="button" size="sm" variant="ghost" disabled={busy} aria-label={modeName} title={modeName} onClick={() => run(() => cycleMode(client(), mode))}>{modeShort}</Button>
      <MenuButton label={t('player.more')} variant="ghost" size="sm" sections={[{ items: [
        { label: t('player.search'), onSelect: () => setSearching(true) },
        { label: t('player.changeDir'), disabled: busy, onSelect: () => run(() => chooseDirectoryAndPlay(client())) },
      ] }]}>…</MenuButton>
      {searching && (
        <PlayerSearch client={client()} hasFolder={Boolean(player?.dir)} currentIndex={player?.track?.index ?? null}
          onClose={() => setSearching(false)}
          onPick={(index) => { setSearching(false); run(() => playTrack(client(), index)) }} />
      )}
      {playing && player?.track && <span className="sin90-player-track" title={player.track.name}>{trackLabel(player.track)}</span>}
      {error === 'dir_unreadable' && <span className="sin90-player-error">{t('player.error.dir_unreadable')}</span>}
      {error === 'no_tracks' && <span className="sin90-player-error">{t('player.error.no_tracks')}</span>}
      {error === 'audio_unavailable' && <span className="sin90-player-error">{t('player.error.audio_unavailable')}</span>}
      {error === 'decode_failed' && <span className="sin90-player-error">{t('player.error.decode_failed')}</span>}
      {error === 'setup_failed' && <span className="sin90-player-error">{t('player.error.setup_failed')}</span>}
    </div>
  )
}
