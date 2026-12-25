import { describe, expect, it, vi } from 'vitest'
import type { PlayerClient, PlayerProxyResponse, PlayerState } from './player'
import { filterTracks, listTracks, playTrack, type PlayerTrackItem } from './player'

function clientWith(proxy: PlayerClient['proxy']): PlayerClient {
  return { proxy, grantDirectory: vi.fn() }
}

function ok(data: unknown): PlayerProxyResponse {
  return { ok: true, data }
}

function snapshot(overrides: Partial<PlayerState> = {}): PlayerState {
  return { state: 'playing', mode: 'sequential', dir: '/Music', track: { index: 0, total: 2, name: 'a.mp3' }, error: null, ...overrides }
}

describe('listTracks', () => {
  it('returns the track list in order', async () => {
    const proxy = vi.fn(async () => ok({ tracks: [{ index: 0, name: 'a.mp3' }, { index: 1, name: 'b.mp3' }] }))
    const tracks = await listTracks(clientWith(proxy))
    expect(proxy).toHaveBeenCalledWith({ method: 'GET', path: '/api/v1/sin90/player/tracks' })
    expect(tracks).toEqual([{ index: 0, name: 'a.mp3' }, { index: 1, name: 'b.mp3' }])
  })

  it('returns [] for an empty list (no folder or no songs)', async () => {
    const tracks = await listTracks(clientWith(async () => ok({ tracks: [] })))
    expect(tracks).toEqual([])
  })

  it('returns null when any item has a bad shape', async () => {
    const bad: unknown[] = [
      { tracks: [{ index: '0', name: 'a.mp3' }] },
      { tracks: [{ index: 0 }] },
      { tracks: [{ name: 'a.mp3' }] },
      { tracks: [null] },
      { tracks: 'nope' },
      { tracks: [{ index: 0, name: 42 }] },
      null,
      'nope',
    ]
    for (const data of bad) {
      expect(await listTracks(clientWith(async () => ok(data)))).toBeNull()
    }
  })

  it('returns null when the proxy throws', async () => {
    const tracks = await listTracks(clientWith(async () => { throw new Error('down') }))
    expect(tracks).toBeNull()
  })
})

describe('playTrack', () => {
  it('posts the index and returns the player snapshot', async () => {
    const proxy = vi.fn(async () => ok(snapshot({ track: { index: 3, total: 9, name: 'd.mp3' } })))
    const state = await playTrack(clientWith(proxy), 3)
    expect(proxy).toHaveBeenCalledWith({ method: 'POST', path: '/api/v1/sin90/player/play-track', body: { index: 3 } })
    expect(state?.track).toEqual({ index: 3, total: 9, name: 'd.mp3' })
    expect(state?.state).toBe('playing')
  })

  it('maps a known player error envelope to a failed snapshot', async () => {
    const state = await playTrack(clientWith(async () => ok({ error: { code: 'no_tracks', message: 'empty' } })), 0)
    expect(state).toEqual({ state: 'stopped', mode: 'sequential', dir: null, track: null, error: 'no_tracks' })
  })

  it('returns null for an error code the desktop does not know (e.g. no_library)', async () => {
    const state = await playTrack(clientWith(async () => ok({ error: { code: 'no_library', message: 'no folder' } })), 0)
    expect(state).toBeNull()
  })

  it('returns null for an unparseable response or a proxy failure', async () => {
    expect(await playTrack(clientWith(async () => ok({ nope: 1 })), 0)).toBeNull()
    expect(await playTrack(clientWith(async () => { throw new Error('down') }), 0)).toBeNull()
  })
})

describe('filterTracks', () => {
  const tracks: PlayerTrackItem[] = [
    { index: 0, name: 'Alpha.mp3' },
    { index: 1, name: 'beta.MP3' },
    { index: 2, name: 'Gamma.mp3' },
    { index: 3, name: 'alphabet.mp3' },
  ]

  it('matches case-insensitively and keeps the input order', () => {
    expect(filterTracks(tracks, 'ALPHA').map((t) => t.index)).toEqual([0, 3])
    expect(filterTracks(tracks, 'amm').map((t) => t.index)).toEqual([2])
  })

  it('ignores the .mp3 extension when matching', () => {
    expect(filterTracks(tracks, 'beta').map((t) => t.index)).toEqual([1])
    expect(filterTracks([{ index: 0, name: 'a.mp3' }], 'a.mp3')).toEqual([])
  })

  it('returns all tracks for an empty or blank query', () => {
    expect(filterTracks(tracks, '')).toEqual(tracks)
    expect(filterTracks(tracks, '   ')).toEqual(tracks)
  })

  it('caps the result at limit (default 50)', () => {
    const many = Array.from({ length: 60 }, (_, i) => ({ index: i, name: `song${i}.mp3` }))
    expect(filterTracks(many, 'song')).toHaveLength(50)
    expect(filterTracks(many, 'song', 5).map((t) => t.index)).toEqual([0, 1, 2, 3, 4])
    expect(filterTracks(tracks, 'a', 1).map((t) => t.index)).toEqual([0])
  })
})
