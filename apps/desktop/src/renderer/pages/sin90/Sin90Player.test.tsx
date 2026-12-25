// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BackendProxyRequest } from '../../../shared/ipc-types'
import { setLocale } from '../../i18n'
import { Sin90Player } from './Sin90Player'
import type { PlayerState } from './player'

let player: PlayerState
const calls: string[] = []
const grant = vi.fn<() => Promise<{ dir: string | null } | null | { code: string }>>()

function empty(): PlayerState {
  return { state: 'stopped', mode: 'sequential', dir: null, track: null, error: null }
}

beforeEach(() => {
  setLocale('zh')
  player = empty()
  calls.length = 0
  grant.mockReset()
  grant.mockImplementation(async () => {
    calls.push('grant')
    return { dir: '/Music' }
  })
  Object.defineProperty(window, 'agent24', {
    configurable: true,
    value: {
      modulesGrantReadDir: grant,
      backendProxy: async (req: BackendProxyRequest) => {
        calls.push(`${req.method} ${req.path}${req.body !== undefined ? ` ${JSON.stringify(req.body)}` : ''}`)
        if (req.method === 'GET' && req.path === '/api/v1/sin90/player') return { ok: true, status: 200, data: player }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/library') {
          player = { ...player, dir: '/Music', error: null }
          return { ok: true, status: 200, data: player }
        }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/play') {
          player = { ...player, state: 'playing', track: { index: 2, total: 42, name: 'song.mp3' }, error: null }
          return { ok: true, status: 200, data: player }
        }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/pause') {
          player = { ...player, state: 'paused' }
          return { ok: true, status: 200, data: player }
        }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/mode') {
          const mode = (req.body as { mode?: PlayerState['mode'] }).mode ?? player.mode
          player = { ...player, mode }
          return { ok: true, status: 200, data: player }
        }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/next') return { ok: true, status: 200, data: player }
        if (req.method === 'GET' && req.path === '/api/v1/sin90/player/tracks') {
          return { ok: true, status: 200, data: { tracks: player.dir ? [{ index: 0, name: 'one.mp3' }, { index: 1, name: 'two.mp3' }] : [] } }
        }
        if (req.method === 'POST' && req.path === '/api/v1/sin90/player/play-track') {
          const index = (req.body as { index: number }).index
          player = { ...player, state: 'playing', track: { index, total: 2, name: index === 0 ? 'one.mp3' : 'two.mp3' }, error: null }
          return { ok: true, status: 200, data: player }
        }
        throw new Error(`${req.method} ${req.path}`)
      },
    },
  })
})

afterEach(() => {
  cleanup()
  setLocale('en')
  vi.useRealTimers()
})

describe('Sin90 player', () => {
  it('picks a folder, grants it, scans, then plays when dir is empty', async () => {
    render(<Sin90Player />)
    await screen.findByRole('button', { name: '播放' })
    calls.length = 0
    fireEvent.click(screen.getByRole('button', { name: '播放' }))
    await waitFor(() => expect(calls.at(-1)).toBe('POST /api/v1/sin90/player/play'))
    expect(calls).toEqual([
      'GET /api/v1/sin90/player',
      'grant',
      'GET /api/v1/sin90/player',
      'POST /api/v1/sin90/player/library {"dir":"/Music"}',
      'POST /api/v1/sin90/player/play',
    ])
    expect(await screen.findByText('3/42 · song.mp3')).toBeInTheDocument()
  })

  it('does nothing else when the folder dialog is cancelled', async () => {
    grant.mockImplementation(async () => {
      calls.push('grant')
      return null
    })
    render(<Sin90Player />)
    await screen.findByRole('button', { name: '播放' })
    calls.length = 0
    fireEvent.click(screen.getByRole('button', { name: '播放' }))
    await waitFor(() => expect(grant).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(screen.getByRole('button', { name: '播放' })).toBeEnabled())
    expect(calls).toEqual(['GET /api/v1/sin90/player', 'grant'])
  })

  it('cycles the mode and shows index + 1', async () => {
    player = { state: 'playing', mode: 'sequential', dir: '/Music', track: { index: 2, total: 42, name: 'song.mp3' }, error: null }
    render(<Sin90Player />)
    expect(await screen.findByText('3/42 · song.mp3')).toBeInTheDocument()
    const mode = () => screen.getByRole('button', { name: /循环$/ })
    expect(mode()).toHaveTextContent('顺序')
    expect(mode()).toHaveAttribute('title', '顺序循环')
    fireEvent.click(mode())
    await waitFor(() => expect(mode()).toHaveTextContent('随机'))
    expect(mode()).toHaveAttribute('title', '随机循环')
    fireEvent.click(mode())
    await waitFor(() => expect(mode()).toHaveTextContent('单曲'))
    expect(mode()).toHaveAttribute('title', '单曲循环')
    fireEvent.click(mode())
    await waitFor(() => expect(mode()).toHaveTextContent('顺序'))
    expect(calls.filter((line) => line.startsWith('POST /api/v1/sin90/player/mode'))).toEqual([
      'POST /api/v1/sin90/player/mode {"mode":"shuffle"}',
      'POST /api/v1/sin90/player/mode {"mode":"repeat_one"}',
      'POST /api/v1/sin90/player/mode {"mode":"sequential"}',
    ])
  })

  it('changes the folder from the menu with the same steps', async () => {
    player = { ...empty(), dir: '/Old' }
    render(<Sin90Player />)
    await screen.findByRole('button', { name: '播放' })
    calls.length = 0
    fireEvent.click(screen.getByRole('button', { name: '…' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: '换目录' }))
    await waitFor(() => expect(calls.at(-1)).toBe('POST /api/v1/sin90/player/play'))
    expect(calls[0]).toBe('grant')
    expect(calls).toContain('POST /api/v1/sin90/player/library {"dir":"/Music"}')
  })

  it('offers search first, then change folder', async () => {
    render(<Sin90Player />)
    await screen.findByRole('button', { name: '播放' })
    fireEvent.click(screen.getByRole('button', { name: '…' }))
    expect((await screen.findAllByRole('menuitem')).map((item) => item.textContent)).toEqual(['搜索歌曲', '换目录'])
  })

  it('plays a searched song and closes the panel', async () => {
    player = { state: 'playing', mode: 'sequential', dir: '/Music', track: { index: 0, total: 2, name: 'one.mp3' }, error: null }
    render(<Sin90Player />)
    await screen.findByText('1/2 · one.mp3')
    fireEvent.click(screen.getByRole('button', { name: '…' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: '搜索歌曲' }))
    expect(await screen.findByRole('option', { name: 'one' })).toHaveAttribute('aria-current', 'true')
    fireEvent.click(screen.getByRole('option', { name: 'two' }))
    expect(screen.queryByRole('searchbox')).toBeNull()
    await waitFor(() => expect(calls).toContain('POST /api/v1/sin90/player/play-track {"index":1}'))
    expect(await screen.findByText('2/2 · two.mp3')).toBeInTheDocument()
  })

  it('says what went wrong', async () => {
    player = { ...empty(), dir: '/Music', error: 'no_tracks' }
    render(<Sin90Player />)
    expect(await screen.findByText('目录里没有 mp3')).toBeInTheDocument()
  })

  it('refreshes while the page is mounted', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
    render(<Sin90Player />)
    await waitFor(() => expect(calls.filter((line) => line.startsWith('GET'))).toHaveLength(1))
    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(calls.filter((line) => line.startsWith('GET'))).toHaveLength(2)
  })
})
