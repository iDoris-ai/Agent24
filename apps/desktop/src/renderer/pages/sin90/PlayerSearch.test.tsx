// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { setLocale } from '../../i18n'
import { PlayerSearch } from './PlayerSearch'
import type { PlayerClient } from './player'

function clientWith(data: unknown, fail = false): PlayerClient {
  return {
    proxy: vi.fn(async () => {
      if (fail) throw new Error('down')
      return { ok: true, data }
    }),
    grantDirectory: async () => null,
  }
}

const songs = { tracks: [{ index: 0, name: 'Alpha.mp3' }, { index: 1, name: 'beta song.MP3' }, { index: 2, name: 'Gamma.mp3' }] }

beforeEach(() => { setLocale('zh') })
afterEach(() => { cleanup(); setLocale('en') })

describe('PlayerSearch', () => {
  it('lists songs one per line without .mp3, filters, and highlights the current one', async () => {
    const client = clientWith(songs)
    render(<PlayerSearch client={client} hasFolder currentIndex={2} onPick={() => {}} onClose={() => {}} />)
    expect(screen.getByText('正在读取歌曲…')).toBeInTheDocument()
    expect(await screen.findByRole('option', { name: 'Alpha' })).toBeInTheDocument()
    expect(screen.getAllByRole('option')).toHaveLength(3)
    expect(screen.getByRole('option', { name: 'Gamma' })).toHaveAttribute('aria-current', 'true')
    expect(screen.getByRole('searchbox')).toHaveFocus()
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'BETA' } })
    expect(screen.getAllByRole('option').map((o) => o.textContent)).toEqual(['beta song'])
    expect(client.proxy).toHaveBeenCalledTimes(1)
  })

  it('picks a song by click and by arrow + Enter', async () => {
    const onPick = vi.fn()
    render(<PlayerSearch client={clientWith(songs)} hasFolder currentIndex={null} onPick={onPick} onClose={() => {}} />)
    fireEvent.click(await screen.findByRole('option', { name: 'beta song' }))
    expect(onPick).toHaveBeenLastCalledWith(1)
    fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'ArrowDown' })
    fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'ArrowDown' })
    fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'Enter' })
    expect(onPick).toHaveBeenLastCalledWith(2)
  })

  it('closes on Esc and on a click outside', async () => {
    const onClose = vi.fn()
    render(<div><button type="button">outside</button><PlayerSearch client={clientWith(songs)} hasFolder currentIndex={null} onPick={() => {}} onClose={onClose} /></div>)
    await screen.findByRole('option', { name: 'Alpha' })
    fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'Escape' })
    expect(onClose).toHaveBeenCalledTimes(1)
    fireEvent.mouseDown(screen.getByRole('option', { name: 'Alpha' }))
    expect(onClose).toHaveBeenCalledTimes(1)
    fireEvent.mouseDown(screen.getByRole('button', { name: 'outside' }))
    expect(onClose).toHaveBeenCalledTimes(2)
  })

  it('says there is no folder and does not fetch', () => {
    const client = clientWith(songs)
    const onClose = vi.fn()
    const { container } = render(<PlayerSearch client={client} hasFolder={false} currentIndex={null} onPick={() => {}} onClose={onClose} />)
    expect(screen.getByText('还没选音乐目录，先用「换目录」选一个')).toBeInTheDocument()
    expect(screen.queryByRole('option')).toBeNull()
    expect(screen.queryByRole('searchbox')).toBeNull()
    expect(client.proxy).not.toHaveBeenCalled()
    fireEvent.keyDown(container.firstChild as Element, { key: 'Escape' })
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('shows one error line when the list cannot be read', async () => {
    render(<PlayerSearch client={clientWith(null, true)} hasFolder currentIndex={null} onPick={() => {}} onClose={() => {}} />)
    expect(await screen.findByText('读不到歌曲列表')).toBeInTheDocument()
    expect(screen.queryByRole('option')).toBeNull()
  })

  it('caps the list at 50 with a note', async () => {
    const many = { tracks: Array.from({ length: 60 }, (_, i) => ({ index: i, name: `song ${i}.mp3` })) }
    render(<PlayerSearch client={clientWith(many)} hasFolder currentIndex={null} onPick={() => {}} onClose={() => {}} />)
    expect(await screen.findByText('仅显示前 50 首，继续输入缩小范围')).toBeInTheDocument()
    expect(screen.getAllByRole('option')).toHaveLength(50)
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'song 5' } })
    expect(screen.getAllByRole('option')).toHaveLength(11)
    expect(screen.queryByText('仅显示前 50 首，继续输入缩小范围')).toBeNull()
  })
})
