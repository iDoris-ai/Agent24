// 文档列表：搜索（标题和正文）、格式筛选、按时间或名称分组。
// 勾选、打开、删除归页面管；这里只管怎么排、怎么找。

import { useEffect, useMemo, useRef, useState } from 'react'
import { Icon } from '../../components/Icon'
import { useLocale, useT } from '../../i18n'
import { Button, IconButton, SegmentedTabs } from '../../ui'
import { shortFormat } from './DocumentDetail'
import { DOC_KINDS, bodySearchable, byDate, byName, convertedFrom, kindOf, searchBodies, titleMatches, type BodyHit, type Doc, type DocGroup, type DocKind } from './doc-list'
import { documentsMessages } from './Documents.i18n'

type Arrange = 'date' | 'name'
const ARRANGE_KEY = 'agent24.documents.arrange'
export const BODY_DELAY_MS = 350
const TAGS: Record<string, string> = { zh: 'zh-CN', th: 'th-TH', en: 'en' }

const savedArrange = (): Arrange => {
  try { return globalThis.localStorage?.getItem(ARRANGE_KEY) === 'name' ? 'name' : 'date' } catch { return 'date' }
}

interface BodySearch { query: string; hits: ReadonlyMap<string, BodyHit>; done: number; failed: number; finished: boolean }
const NO_BODY: BodySearch = { query: '', hits: new Map(), done: 0, failed: 0, finished: true }

export default function DocumentList({ api, docs, open, picked, onPick, onOpen, onDelete, more, moreFailed, loadingMore, onMore }: {
  api: Window['agent24']['documents']
  docs: readonly Doc[]
  open: string | null
  picked: readonly string[]
  onPick: (id: string, on: boolean) => void
  /** `hit` 是正文里的命中处，打开后跳过去。 */
  onOpen: (doc: Doc, hit: BodyHit | undefined, from: HTMLButtonElement) => void
  onDelete: (doc: Doc) => void
  /** 还有没取的页。筛选、搜索、按名称排都要全部，会自己往下取。 */
  more: boolean
  /** 上一次取下一页没成，不再自己取。 */
  moreFailed: boolean
  loadingMore: boolean
  onMore: () => void
}) {
  const t = useT(documentsMessages)
  const locale = useLocale()
  const tag = TAGS[locale] ?? 'en'
  const [query, setQuery] = useState('')
  const [kind, setKind] = useState<DocKind | 'all' | 'converted'>('all')
  const [arrange, setArrange] = useState<Arrange>(savedArrange)
  // 手动开合过的组；没动过的按默认（时间组展开，同名组收起）
  const [toggled, setToggled] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [body, setBody] = useState<BodySearch>(NO_BODY)
  const input = useRef<HTMLInputElement>(null)
  const trimmed = query.trim()
  const searching = trimmed !== ''
  const loadingAll = more && !moreFailed

  useEffect(() => {
    if (loadingAll && !loadingMore && (searching || kind !== 'all' || arrange === 'name')) onMore()
  }, [loadingAll, loadingMore, searching, kind, arrange, onMore])

  // 停顿一下再搜正文；一个字太泛，只搜标题
  useEffect(() => {
    if ([...trimmed].length < 2 || loadingAll) { setBody(NO_BODY); return }
    let live = true
    setBody({ ...NO_BODY, query: trimmed, finished: false })
    const timer = setTimeout(() => {
      void searchBodies(api, docs, trimmed, () => live, (id, hit, failed) => setBody((b) => ({
        ...b, done: b.done + 1, failed: b.failed + (failed ? 1 : 0), hits: hit ? new Map(b.hits).set(id, hit) : b.hits,
      }))).then(() => { if (live) setBody((b) => ({ ...b, finished: true })) })
    }, BODY_DELAY_MS)
    return () => { live = false; clearTimeout(timer) }
  }, [api, docs, trimmed, loadingAll])
  const hits = body.query === trimmed ? body.hits : NO_BODY.hits

  const matched = useMemo(
    () => searching ? docs.filter((d) => titleMatches(d.title, trimmed) || hits.has(d.document_id)) : docs,
    [docs, searching, trimmed, hits])
  // David 11-30：自动转出来的 PDF 默认不列，在「自动转换」里看。
  // 表格和演示文稿自己的正文搜不了，只能靠它的 PDF 搜到，所以搜到时列出来。
  const converted = useMemo(() => convertedFrom(docs, more), [docs, more])
  const found = useMemo(() => matched.filter((d) => {
    const original = converted.get(d.document_id)
    return original === undefined || (hits.has(d.document_id) && original !== null && !bodySearchable(original))
  }), [matched, converted, hits])
  const counts = useMemo(() => {
    const n = new Map<DocKind, number>()
    for (const d of found) n.set(kindOf(d.media_type), (n.get(kindOf(d.media_type)) ?? 0) + 1)
    return n
  }, [found])
  const kinds = DOC_KINDS.filter((k) => docs.some((d) => !converted.has(d.document_id) && kindOf(d.media_type) === k))
  // 删掉最后一份后，那个格式就没有了
  const shownKind = kind === 'converted' ? (converted.size > 0 ? kind : 'all') : kind !== 'all' && kinds.includes(kind) ? kind : 'all'
  const shown = shownKind === 'all' ? found : shownKind === 'converted' ? matched.filter((d) => converted.has(d.document_id)) : found.filter((d) => kindOf(d.media_type) === shownKind)
  const now = new Date()
  const groups = arrange === 'name' ? byName(shown, tag) : byDate(shown, now)

  const choose = (next: Arrange) => {
    setArrange(next)
    try { globalThis.localStorage?.setItem(ARRANGE_KEY, next) } catch { /* 不记也能用 */ }
  }
  const groupLabel = (key: string): string => {
    if (arrange === 'name') return key
    if (key === 'today' || key === 'yesterday' || key === 'week') return t(`group.${key}`)
    const [y, m] = key.split('-').map(Number)
    const sameYear = y === now.getFullYear()
    // 中文的 long 是「十一月」，用数字
    const month = locale === 'zh' ? 'numeric' : 'long'
    return new Date(y!, m! - 1, 1).toLocaleDateString(tag, sameYear ? { month } : { year: 'numeric', month })
  }
  const time = (d: Doc, inDay: boolean): string => {
    const at = new Date(d.created_at)
    return inDay
      ? at.toLocaleTimeString(tag, { hour: '2-digit', minute: '2-digit', hour12: false })
      : at.toLocaleString(tag, { ...(at.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }), month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false })
  }
  const status = !searching ? ''
    : loadingAll || (body.query === trimmed && !body.finished) ? t('search.working', { count: shown.length })
    : body.query === trimmed && body.failed > 0 ? t('search.partly', { count: shown.length, failed: body.failed })
    : t('search.found', { count: shown.length })

  const row = (d: Doc, inDay: boolean, nested: boolean) => {
    const hit = hits.get(d.document_id)
    return (
      <tr key={d.document_id} className={`${open === d.document_id ? 'is-open' : ''}${nested ? ' is-nested' : ''}`.trim() || undefined}>
        <td className="docs-col-pick">
          <input type="checkbox" aria-label={t(d.media_type === 'application/pdf' ? 'merge.select' : 'compare.select', { title: d.title })}
            checked={picked.includes(d.document_id)} onChange={(e) => onPick(d.document_id, e.target.checked)} />
        </td>
        <td>
          <span className="docs-title-cell">
            <Icon name={d.media_type.startsWith('image/') ? 'image' : 'file'} size={14} />
            <span className="docs-title-text">
              <button type="button" className="tl-title-button" onClick={(e) => onOpen(d, hit, e.currentTarget)} aria-pressed={open === d.document_id}>
                {d.title}
              </button>
              {hit && <span className="docs-hit">{hit.page ? t('search.hitPage', { page: hit.page, text: hit.snippet }) : t('search.hit', { text: hit.snippet })}</span>}
            </span>
          </span>
        </td>
        <td className="docs-col-format">{shortFormat(d.media_type)}</td>
        <td className="docs-col-time" title={new Date(d.created_at).toLocaleString(tag)}>{time(d, inDay)}</td>
        <td className="docs-col-act">
          <IconButton type="button" variant="ghost" size="sm" aria-label={t('delete.label', { title: d.title })} onClick={() => onDelete(d)}>
            <Icon name="trash" size={14} />
          </IconButton>
        </td>
      </tr>
    )
  }
  const section = (g: DocGroup) => {
    // 按名称：只有一份的不成组
    if (arrange === 'name' && g.docs.length === 1) return <tbody key={`n:${g.key}`}>{row(g.docs[0]!, false, false)}</tbody>
    const id = `${arrange}:${g.key}`
    const expanded = searching || (toggled.get(id) ?? arrange === 'date')
    const inDay = arrange === 'date' && (g.key === 'today' || g.key === 'yesterday')
    const latest = g.docs[0]!
    return (
      <tbody key={id}>
        <tr className={`docs-group docs-group--${arrange}`}>
          <th colSpan={arrange === 'name' ? 2 : 5} scope="rowgroup">
            <button type="button" className="docs-group-toggle" aria-expanded={expanded} disabled={searching}
              onClick={() => setToggled((m) => new Map(m).set(id, !expanded))}>
              <Icon name={expanded ? 'chevronDown' : 'chevronRight'} size={14} />
              {arrange === 'name' && <Icon name="folder" size={14} />}
              <span className="docs-group-name">{groupLabel(g.key)}</span><span className="docs-group-count">{g.docs.length}</span>
            </button>
          </th>
          {arrange === 'name' && <>
            <td className="docs-col-format">{[...new Set(g.docs.map((d) => shortFormat(d.media_type)))].join(' ')}</td>
            <td className="docs-col-time" colSpan={2}>{time(latest, false)}</td>
          </>}
        </tr>
        {expanded && g.docs.map((d) => row(d, inDay, arrange === 'name'))}
      </tbody>
    )
  }

  return <>
    <div className="docs-tools">
      <div className="docs-search">
        <Icon name="search" size={14} />
        <input ref={input} type="text" role="searchbox" aria-label={t('search.label')} placeholder={t('search.placeholder')} value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Escape' && !e.nativeEvent.isComposing && query) { e.preventDefault(); e.stopPropagation(); setQuery('') }
          }} />
        {query && <button type="button" aria-label={t('search.clear')} title={t('search.clear')} onClick={() => { setQuery(''); input.current?.focus() }}><Icon name="close" size={12} /></button>}
      </div>
      <SegmentedTabs label={t('arrange.label')} value={arrange} onChange={(v) => choose(v as Arrange)}
        tabs={[{ value: 'date', label: t('arrange.date') }, { value: 'name', label: t('arrange.name') }]} />
    </div>
    {(kinds.length > 1 || converted.size > 0) && (
      <div className="docs-kinds" role="group" aria-label={t('kind.label')}>
        {(['all', ...kinds, ...(converted.size > 0 ? ['converted'] as const : [])] as const).map((k) => (
          <button key={k} type="button" className="docs-kind" aria-pressed={shownKind === k} onClick={() => setKind(k)}>
            {t(`kind.${k}`)}{!more && <span className="docs-kind-count">{k === 'all' ? found.length : k === 'converted' ? matched.filter((d) => converted.has(d.document_id)).length : counts.get(k) ?? 0}</span>}
          </button>
        ))}
      </div>
    )}
    {searching && <p className="docs-search-status" role="status">{status}</p>}
    <div className="tl-card docs-table-card">
      {docs.length === 0 ? (
        <div className="ui-empty"><Icon name="doc" size={24} /><p>{t('list.empty')}</p></div>
      ) : shown.length === 0 ? (
        <div className="ui-empty"><Icon name="search" size={24} /><p>{t('search.none')}</p></div>
      ) : (
        <table className="docs-table">
          <thead>
            <tr>
              <th className="docs-col-pick" />
              <th>{t('list.title')}</th>
              <th className="docs-col-format">{t('list.format')}</th>
              <th className="docs-col-time">{t('list.importedAt')}</th>
              <th className="docs-col-act" />
            </tr>
          </thead>
          {groups.map(section)}
        </table>
      )}
      {more && (
        <div className="docs-more">
          <Button type="button" variant="ghost" size="sm" onClick={onMore} disabled={loadingMore}>{t('list.loadMore')}</Button>
        </div>
      )}
    </div>
  </>
}
