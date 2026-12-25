import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { useT } from '../../i18n'
import { sin90Messages } from './Sin90.i18n'
import { filterTracks, listTracks, type PlayerClient, type PlayerTrackItem } from './player'

// 播放器「搜索歌曲」面板：打开时取一次歌曲表，输入即过滤，一首一行只显示歌名。
// 点一首就播放并关面板；Esc 或点到面板外关闭；上下键选、回车播放。
export const SEARCH_LIMIT = 50

function songName(name: string): string {
  return name.replace(/\.mp3$/i, '')
}

export function PlayerSearch({ client, hasFolder, currentIndex, onPick, onClose }: {
  client: PlayerClient
  hasFolder: boolean
  currentIndex: number | null
  onPick: (index: number) => void
  onClose: () => void
}) {
  const t = useT(sin90Messages)
  const root = useRef<HTMLDivElement>(null)
  const [tracks, setTracks] = useState<PlayerTrackItem[] | null | 'loading'>(hasFolder ? 'loading' : [])
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const closeRef = useRef(onClose)
  closeRef.current = onClose

  useEffect(() => {
    if (!hasFolder) return
    let alive = true
    void listTracks(client).then((list) => { if (alive) setTracks(list) })
    return () => { alive = false }
  }, []) // 只在打开时取一次

  useEffect(() => {
    // 没有输入框时把焦点放在面板上，Esc 才能关
    if (!hasFolder) root.current?.focus()
    const away = (event: MouseEvent) => { if (!root.current?.contains(event.target as Node)) closeRef.current() }
    document.addEventListener('mousedown', away)
    return () => document.removeEventListener('mousedown', away)
  }, [])

  const list = Array.isArray(tracks) ? filterTracks(tracks, query, SEARCH_LIMIT + 1) : []
  const more = list.length > SEARCH_LIMIT
  const shown = more ? list.slice(0, SEARCH_LIMIT) : list
  const at = Math.min(active, Math.max(shown.length - 1, 0))

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); onClose() }
    else if (event.key === 'ArrowDown' && shown.length > 0) { event.preventDefault(); setActive((at + 1) % shown.length) }
    else if (event.key === 'ArrowUp' && shown.length > 0) { event.preventDefault(); setActive((at - 1 + shown.length) % shown.length) }
    else if (event.key === 'Enter' && shown[at]) { event.preventDefault(); onPick(shown[at].index) }
  }

  let body
  if (!hasFolder) body = <p className="sin90-player-search-line">{t('player.search.noFolder')}</p>
  else if (tracks === 'loading') body = <p className="sin90-player-search-line">{t('player.search.loading')}</p>
  else if (tracks === null) body = <p className="sin90-player-search-line sin90-player-search-error">{t('player.search.error')}</p>
  else if (tracks.length === 0) body = <p className="sin90-player-search-line">{t('player.error.no_tracks')}</p>
  else if (shown.length === 0) body = <p className="sin90-player-search-line">{t('player.search.noMatch')}</p>
  else {
    body = (
      <>
        <div className="sin90-player-search-list" role="listbox" aria-label={t('player.search')}>
          {shown.map((track, i) => {
            const current = track.index === currentIndex
            const cls = ['sin90-player-search-item', current ? 'sin90-player-search-current' : '', i === at ? 'sin90-player-search-active' : ''].filter(Boolean).join(' ')
            return (
              <button key={track.index} type="button" role="option" className={cls} aria-selected={i === at} aria-current={current ? 'true' : undefined}
                title={songName(track.name)} onMouseEnter={() => setActive(i)} onClick={() => onPick(track.index)}>
                {songName(track.name)}
              </button>
            )
          })}
        </div>
        {more && <p className="sin90-player-search-line">{t('player.search.more', { count: SEARCH_LIMIT })}</p>}
      </>
    )
  }

  return (
    <div ref={root} className="sin90-player-search" tabIndex={-1} onKeyDown={onKeyDown}>
      {hasFolder && (
        <input type="search" autoFocus aria-label={t('player.search')} placeholder={t('player.search.placeholder')} value={query}
          onChange={(event) => { setQuery(event.target.value); setActive(0) }} />
      )}
      {body}
    </div>
  )
}
