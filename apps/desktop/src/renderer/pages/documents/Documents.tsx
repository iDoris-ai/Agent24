// The Documents page (#705, ADR-DOC-01 D3/D5): import a PDF, JPEG or PNG and
// see the documents the Documenting OS holds. Everything goes through
// `window.agent24.documents`, by operation; never `backendProxy`.

import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react'
import type { components } from '@agent24/api-client'
import { canCancel, canRetry, cancelImport, describeError, getImportState, nudge, retryImport, startImport, subscribeImport } from './importStore'
import ComparePickup from './ComparePickup'
import { InColumn } from '../../components/Columns'
import DocumentCompare from './DocumentCompare'
import DocumentDetail, { shortFormat } from './DocumentDetail'
import RecentlyDeleted from './RecentlyDeleted'
import { compose } from './compose'
import { clearDocFocus, pendingDocFocus, subscribeDocFocus } from './doc-focus'
import type { TargetLang } from './doc-translate'
import { getLocale, useT } from '../../i18n'
import { documentsMessages } from './Documents.i18n'
import { capabilitiesMessages } from '../../capabilities/capabilities.i18n'
import type { DocAgentAccess, DocumentsModuleStatus } from '../../../shared/ipc-types'
import { Button, Dialog, IconButton, Switch } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolGroup, ToolNotice, ToolProgress } from '../toolParts'
import './documents.css'

const DOCX_TYPE = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'
type Doc = components['schemas']['Document']

const STATUS_LABELS: Record<string, 'status.queued' | 'status.running' | 'status.cancelling' | 'status.succeeded' | 'status.failed' | 'status.cancelled' | 'status.interrupted'> = {
  queued: 'status.queued',
  running: 'status.running',
  cancelling: 'status.cancelling',
  succeeded: 'status.succeeded',
  failed: 'status.failed',
  cancelled: 'status.cancelled',
  interrupted: 'status.interrupted',
}
const STORAGE_UNAVAILABLE = 'storage-unavailable'
const moduleDisabled = (res: { ok: boolean; error?: { code?: string } }): boolean =>
  !res.ok && res.error?.code === 'module_disabled'
/** The daemon has no documents route at all: the module is not
 * installed (it ships outside the installer, ADR-DOC-01 D6). That is a state,
 * not a failure; any other 404 (a document that is gone) stays an error. */
const moduleNotInstalled = (res: { ok: boolean; status?: number; error?: { code?: string } }): boolean =>
  !res.ok && res.status === 404 && res.error?.code === 'not_found'

function accessUntilDate(until: string | null): string {
  if (!until) return ''
  const d = new Date(until)
  if (Number.isNaN(d.getTime())) return until
  const locale = getLocale()
  const tag = locale === 'zh' ? 'zh-CN' : locale === 'th' ? 'th-TH' : 'en'
  return d.toLocaleDateString(tag, { year: 'numeric', month: 'short', day: 'numeric' })
}

export default function DocumentsPage() {
  const t = useT(documentsMessages)
  const api = window.agent24.documents
  const imp = useSyncExternalStore(subscribeImport, getImportState)
  const [docs, setDocs] = useState<Doc[]>([])
  // The next page's cursor, with the generation of the list it continues.
  const [more, setMore] = useState<{ gen: number; cursor: string } | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [listError, setListError] = useState<string | null>(null)
  const [unavailable, setUnavailable] = useState<string | null>(null)
  // The user turned the module off (503 `module_disabled`, or os.json says
  // so): said as a state, with where to turn it on. Requests are numbered as
  // they are sent, and only the newest one heard from decides, so a slow
  // capabilities reply cannot undo what a later list said, or the reverse.
  const [off, setOff] = useState(false)
  const sent = useRef(0)
  const heard = useRef(0)
  const offFrom = useCallback((stamp: number, value: boolean) => {
    if (stamp < heard.current) return
    heard.current = stamp
    setOff(value)
  }, [])
  // Each endpoint reports on its own; the notice is shown while either says
  // "no route", and never hides another endpoint's real error.
  const [capsMissing, setCapsMissing] = useState(false)
  const [listMissing, setListMissing] = useState(false)
  const notInstalled = capsMissing || listMissing
  // T1-1/T1-2: with no documents route, what is on disk says which note to
  // show: installed (the daemon mounts it once restarted, §9 Q2), installable
  // from the Modules page, or neither (a build without the module).
  const [moduleStatus, setModuleStatus] = useState<DocumentsModuleStatus | null>(null)
  /** Turned off while the daemon runs. The kernel mounts the 503
   * `module_disabled` route only at start-up, so until the next restart a
   * module stopped by Disable answers 503 `module_stopping`, the same as one
   * that crashed; os.json, read by main, tells the two apart. */
  const turnedOff = useCallback(
    async (res: { ok: boolean; status?: number; error?: { code?: string } }): Promise<boolean> => {
      if (moduleDisabled(res)) return true
      if (res.ok || res.status !== 503) return false
      const status = await api.moduleStatus?.().catch(() => null)
      return status?.turnedOff === true
    },
    [api],
  )
  useEffect(() => {
    if (!notInstalled) return
    let live = true
    api.moduleStatus?.()
      .then((s) => { if (live) setModuleStatus(s) })
      .catch(() => {})
    return () => { live = false }
  }, [api, notInstalled])
  const [agentAccess, setAgentAccess] = useState<DocAgentAccess | null>(null)
  const [agentAccessBusy, setAgentAccessBusy] = useState(false)
  const [agentAccessNote, setAgentAccessNote] = useState<string | null>(null)
  useEffect(() => {
    const fn = api.agentAccess
    if (!fn) return
    let live = true
    void fn('state').then((s) => { if (live) setAgentAccess(s) }).catch(() => {})
    return () => { live = false }
  }, [api])
  const [open, setOpen] = useState<string | null>(null)
  // The open document's title, for the path above it (read by the details).
  const [openTitle, setOpenTitle] = useState('')
  // F3: a source clicked in the conversation opens its document at that block.
  const docFocus = useSyncExternalStore(subscribeDocFocus, pendingDocFocus)
  const [focus, setFocus] = useState(docFocus)
  useEffect(() => {
    if (!docFocus) return
    clearDocFocus()
    setFocus(docFocus)
    setOpen(docFocus.documentId)
  }, [docFocus])
  // D3: the document opened to be checked straight away (an Office one's PDF).
  const [autoCheck, setAutoCheck] = useState<string | null>(null)
  // D4: the PDF opened to be translated straight away, and into which language.
  const [autoTranslate, setAutoTranslate] = useState<{ id: string; lang: TargetLang } | null>(null)
  // The title that opened the details, given focus back when they close;
  // the page's title if a reload has since taken its row away (a document
  // from a later page is not on the new first one).
  const opener = useRef<HTMLButtonElement | null>(null)
  const pageTitle = useRef<HTMLHeadingElement>(null)
  // Each reload starts a new generation; a reply from an older one (or from
  // an unmounted page) is dropped, so pages never mix or repeat.
  const generation = useRef(0)

  /** The first page, replacing what is shown. */
  const reload = useCallback(async () => {
    const gen = ++generation.current
    setLoadingMore(false)
    setMore(null) // no paging until the new first page is here
    const stamp = ++sent.current
    const res = await api.request({ op: 'list' })
    if (gen !== generation.current) return
    if (moduleNotInstalled(res)) {
      setListMissing(true)
      setListError(null)
      return
    }
    setListMissing(false)
    if (!res.ok) {
      // Turned off: said once, as the notice, not as a raw error here; the
      // module may have been turned off after capabilities answered.
      const isOff = await turnedOff(res)
      if (gen !== generation.current) return
      setListError(isOff ? null : describeError(res))
      if (isOff) offFrom(stamp, true)
      return
    }
    offFrom(stamp, false) // serving again (turned back on, daemon restarted)
    setListError(null)
    setDocs(res.data.documents)
    setMore(res.data.next_cursor ? { gen, cursor: res.data.next_cursor } : null)
  }, [api, turnedOff, offFrom])

  /** The next page, appended; one at a time, and only to its own list. */
  const loadMore = async () => {
    const gen = generation.current
    if (!more || more.gen !== gen || loadingMore) return
    setLoadingMore(true)
    const res = await api.request({ op: 'list', cursor: more.cursor })
    if (gen !== generation.current) return
    setLoadingMore(false)
    if (!res.ok) {
      setListError(describeError(res))
      return
    }
    setDocs((prev) => [...prev, ...res.data.documents])
    setMore(res.data.next_cursor ? { gen, cursor: res.data.next_cursor } : null)
  }

  useEffect(() => {
    let live = true
    const stamp = ++sent.current
    void api.request({ op: 'capabilities' }).then(async (res) => {
      if (!live) return
      const isOff = await turnedOff(res)
      if (!live) return
      setCapsMissing(moduleNotInstalled(res))
      offFrom(stamp, isOff)
      if (moduleNotInstalled(res) || isOff) setUnavailable(null)
      else if (!res.ok) setUnavailable(describeError(res))
      else setUnavailable(res.data.storage.state === 'ready' ? null : STORAGE_UNAVAILABLE)
    })
    return () => {
      live = false
      generation.current++ // drop replies still in flight
    }
  }, [api, turnedOff, offFrom])

  // The OS's events are hints (ADR-DOC-02 §7): a job event reads that job
  // now, a new document reloads the list (an import from anywhere).
  useEffect(
    () =>
      api.onEvent((e) => {
        if (e.kind === 'job.finished' || e.kind === 'job.progress') nudge(e.payload.job_id)
        else if (e.kind === 'document.imported') void reload()
      }),
    [api, reload],
  )

  // On mount and after each successful import (even one finished while the
  // page was away).
  useEffect(() => {
    void reload()
  }, [reload, imp.imported])

  const { importing, progress, job, error } = imp
  // D2: PDFs ticked for merging, in the order ticked, and how the last split or merge went.
  const [picked, setPicked] = useState<string[]>([])
  const [composing, setComposing] = useState<{ working: boolean; message: string | null; ok: boolean }>({ working: false, message: null, ok: true })
  // L6-S05: any two ticked documents of one kind (Word, or PDF/image) can be compared.
  const [comparing, setComparing] = useState<[Doc, Doc] | null>(null)
  const pickedDocs = picked.map((id) => docs.find((d) => d.document_id === id)).filter((d) => d !== undefined)
  const pickedPdfs = pickedDocs.filter((d) => d.media_type === 'application/pdf')
  const isWord = (d: Doc) => d.media_type === DOCX_TYPE
  const canCompare = pickedDocs.length === 2 && isWord(pickedDocs[0]!) === isWord(pickedDocs[1]!)
  const merge = async () => {
    const chosen = pickedPdfs
    setComposing({ working: true, message: null, ok: true })
    const title = t('merge.title', { names: chosen.map((d) => d.title).join(' + ') }).slice(0, 500)
    const out = await compose(api, chosen.map((d) => ({ documentId: d.document_id })), title)
    setComposing({ working: false, ok: out.ok, message: out.ok ? t('compose.done') : t('compose.failed', { error: out.message }) })
    if (out.ok) { setPicked([]); void reload() }
  }
  // L6-F2: delete one document (soft: 「最近删除」 below restores it for 7 days).
  const [trashVersion, setTrashVersion] = useState(0)
  const [deleteNote, setDeleteNote] = useState<string | null>(null)
  // Asked in a dialog first: 「删除」 deletes; 「取消」, Esc, the close button or a click outside do nothing.
  const [asking, setAsking] = useState<Doc | null>(null)
  const remove = async (d: Doc) => {
    const res = await api.request({ op: 'delete', documentId: d.document_id }).catch(() => null)
    if (!res || !res.ok) {
      setDeleteNote(t('delete.failed', { title: d.title, error: res ? describeError(res) : '' }))
      return
    }
    setDeleteNote(null)
    if (open === d.document_id) setOpen(null)
    setPicked((p) => p.filter((x) => x !== d.document_id))
    setTrashVersion((v) => v + 1)
    void reload()
  }
  const toggleAgentAccess = () => {
    const fn = api.agentAccess
    if (!fn || agentAccessBusy) return
    setAgentAccessBusy(true)
    const turningOff = agentAccess?.enabled === true
    setAgentAccessNote(null)
    void fn(turningOff ? 'disable' : 'enable')
      .then((s) => {
        setAgentAccess(s)
        if (s.ok === false) setAgentAccessNote(t(turningOff ? 'agentAccess.offFailed' : 'agentAccess.onFailed', { code: s.code ?? '' }))
      })
      .catch(() => {})
      .finally(() => setAgentAccessBusy(false))
  }
  const uploading = importing && !job && progress && progress.total > 0
  const showImport = Boolean(uploading || job || canCancel(imp) || canRetry(imp))
  // The details are a page of their own: the list stays mounted, only hidden, so its
  // scroll, ticks, import and merge state are all there when 「文档」 or 「关闭」 brings it back.
  const scroller = useRef<HTMLDivElement>(null)
  const listScroll = useRef(0)
  const refocus = useRef(false)
  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    el.scrollTop = open ? 0 : listScroll.current
    if (!open && refocus.current) {
      refocus.current = false
      ;(opener.current?.isConnected ? opener.current : pageTitle.current)?.focus()
    }
  }, [open])
  const closeDetail = () => {
    setAutoTranslate(null)
    setFocus(null)
    setOpen(null)
    refocus.current = true
  }
  const jobActive = job !== null && job !== undefined && ['queued', 'running', 'cancelling'].includes(job.status)
  return (
    <div className="content tl-page docs-page" ref={scroller} onScroll={(e) => { if (!open) listScroll.current = e.currentTarget.scrollTop }}>
      {/* The header and the list hide while a document is open; a comparison a
          conversation asked for (ComparePickup) sits outside them, so it shows
          over the details too. */}
      <header className="ui-page-header" hidden={open !== null}>
        <div>
          <h1 tabIndex={-1} ref={pageTitle}>{t('title')}</h1>
          <p>{t('subtitle')}</p>
        </div>
        <div className="ui-page-header-actions">
          <Button type="button" variant="primary" className="docs-import" onClick={() => void startImport(api)} disabled={importing || notInstalled}>
            <Icon name="upload" size={14} />{t('import.button')}
          </Button>
        </div>
      </header>
      <ComparePickup api={api} />
      <div className="docs-view" hidden={open !== null}>
      {notInstalled && (
        moduleStatus?.installed ? (
          <ToolNotice tone="warning" role="status">
            <div className="docs-notice-title">{t('restart.title')}</div>
            {moduleStatus.externalDaemon ? (
              <>
                <div>{t('restart.guide')}</div>
                <code className="tl-mono">{t('restart.command')}</code>
              </>
            ) : (
              <div>{t('restart.tray')}</div>
            )}
          </ToolNotice>
        ) : moduleStatus?.bundled ? (
          <ToolNotice tone="warning" role="status">
            <div className="docs-notice-title">{t('notInstalled.title')}</div>
            <div>{t('notInstalled.modules')}</div>
          </ToolNotice>
        ) : (
          <ToolNotice tone="warning" role="status">
            <div className="docs-notice-title">{t('notInstalled.title')}</div>
            <div>{t('notInstalled.guide')}</div>
            <code className="tl-mono">{t('notInstalled.command')}</code>
          </ToolNotice>
        )
      )}
      {(off || unavailable) && (
        <ToolNotice tone="danger" role="alert">
          {off ? t('disabled.notice') : unavailable === STORAGE_UNAVAILABLE ? t('storage.unavailable') : unavailable}
        </ToolNotice>
      )}
      {Boolean(api.agentAccess) && (
        <div className="tl-card">
          <div className="tl-row">
            <div className="tl-row-main">
              <div className="tl-row-title">{t('agentAccess.off')}</div>
              {agentAccess?.enabled && <div className="tl-row-desc">{t('agentAccess.on', { date: accessUntilDate(agentAccess.until) })}</div>}
              {agentAccessNote && <div role="alert" className="tl-row-desc tl-bad">{agentAccessNote}</div>}
            </div>
            <Switch checked={agentAccess?.enabled === true} onChange={toggleAgentAccess} label={t('agentAccess.off')} disabled={agentAccessBusy} />
          </div>
        </div>
      )}
      {showImport && (
        <div className="tl-card tl-card--pad docs-import-card">
          <div className="docs-import-row">
            <Icon name={job?.error ? 'error' : job?.status === 'succeeded' ? 'checkCircle' : 'upload'} />
            <div className="tl-row-main">
              {uploading && <span role="status" className="docs-import-status">{t('import.uploading', { percent: Math.floor((progress.sent / progress.total) * 100) })}</span>}
              {job && (
                <span role="status" className={`docs-import-status${job.error ? ' tl-bad' : ''}`}>
                  {job.error
                    ? t('status.error', { status: STATUS_LABELS[job.status] ? t(STATUS_LABELS[job.status]) : job.status, error: job.error.message })
                    : STATUS_LABELS[job.status] ? t(STATUS_LABELS[job.status]) : job.status}
                </span>
              )}
            </div>
            <div className="tl-row-side">
              {canCancel(imp) && (
                <Button type="button" variant="ghost" size="sm" onClick={() => void cancelImport(api)} disabled={imp.acting}>
                  {t('import.cancel')}
                </Button>
              )}
              {canRetry(imp) && (
                <Button type="button" variant="ghost" size="sm" onClick={() => void retryImport(api)} disabled={imp.acting}>
                  {t('import.retry')}
                </Button>
              )}
            </div>
          </div>
          {uploading ? <ToolProgress ratio={progress.sent / progress.total} /> : jobActive ? <ToolProgress ratio={null} /> : null}
        </div>
      )}
      {(error || listError) && (
        <ToolNotice tone="danger" role="alert">
          {error ?? listError}
        </ToolNotice>
      )}
      {comparing && (
        <DocumentCompare api={api} onClose={() => setComparing(null)}
          left={{ documentId: comparing[0].document_id, label: comparing[0].title }}
          right={{ documentId: comparing[1].document_id, label: comparing[1].title }} />
      )}
      <ToolGroup title={t('list.heading')} titleId="docs-list-title" description={t('list.kinds')} labelled={false}
        actions={(pickedPdfs.length >= 2 || canCompare || composing.working || composing.message) ? (
          <div className="docs-list-actions">
            {(composing.working || composing.message) && (
              <span role={composing.ok ? 'status' : 'alert'} className={composing.ok ? 'tl-hint' : 'tl-hint tl-bad'}>{composing.working ? t('compose.working') : composing.message}</span>
            )}
            {pickedPdfs.length >= 2 && (
              <Button type="button" size="sm" onClick={() => void merge()} disabled={composing.working}>
                {t('merge.button', { count: pickedPdfs.length })}
              </Button>
            )}
            {canCompare && (
              <Button type="button" size="sm" onClick={() => setComparing([pickedDocs[0]!, pickedDocs[1]!])}>{t('compare.button')}</Button>
            )}
          </div>
        ) : undefined}>
        <div className="tl-card docs-table-card">
          {docs.length === 0 ? (
            <div className="ui-empty"><Icon name="doc" size={24} /><p>{t('list.empty')}</p></div>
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
              <tbody>
                {docs.map((d) => (
                  <tr key={d.document_id} className={open === d.document_id ? 'is-open' : undefined}>
                    <td className="docs-col-pick">
                      <input type="checkbox" aria-label={t(d.media_type === 'application/pdf' ? 'merge.select' : 'compare.select', { title: d.title })}
                        checked={picked.includes(d.document_id)}
                        onChange={(e) => setPicked((p) => e.target.checked ? [...p, d.document_id] : p.filter((x) => x !== d.document_id))} />
                    </td>
                    <td>
                      <span className="docs-title-cell">
                        <Icon name={d.media_type.startsWith('image/') ? 'image' : 'file'} size={14} />
                        <button type="button" className="tl-title-button" onClick={(e) => { opener.current = e.currentTarget; setAutoTranslate(null); setFocus(null); setOpen(d.document_id) }} aria-pressed={open === d.document_id}>
                          {d.title}
                        </button>
                      </span>
                    </td>
                    <td className="docs-col-format">{shortFormat(d.media_type)}</td>
                    <td className="docs-col-time">{new Date(d.created_at).toLocaleString()}</td>
                    <td className="docs-col-act">
                      <IconButton type="button" variant="ghost" size="sm" aria-label={t('delete.label', { title: d.title })} onClick={() => setAsking(d)}>
                        <Icon name="trash" size={14} />
                      </IconButton>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {more && (
            <div className="docs-more">
              <Button type="button" variant="ghost" size="sm" onClick={() => void loadMore()} disabled={loadingMore}>
                {t('list.loadMore')}
              </Button>
            </div>
          )}
        </div>
      </ToolGroup>
      {deleteNote && <ToolNotice tone="danger" role="alert">{deleteNote}</ToolNotice>}
      <RecentlyDeleted version={trashVersion} onRestored={() => void reload()} />
      </div>
      {open && (
        <div className="docs-view docs-detail-view">
          <InColumn side="top"><DetailCrumb title={openTitle} t={t} onBack={closeDetail} /></InColumn>
          <DocumentDetail
            documentId={open}
            focus={focus?.documentId === open ? focus : null}
            autoCheck={autoCheck === open}
            onAdded={() => void reload()}
            autoTranslate={autoTranslate?.id === open ? autoTranslate.lang : null}
            onOpen={(id, check) => { setAutoCheck(check ? id : null); setAutoTranslate(null); setOpen(id) }}
            onTranslate={(id, lang) => { setAutoCheck(null); setAutoTranslate({ id, lang }); setOpen(id) }}
            onTitle={setOpenTitle}
            onClose={closeDetail}
          />
        </div>
      )}
      {asking && <DeleteDialog title={asking.title} t={t} onCancel={() => setAsking(null)} onConfirm={() => { const d = asking; setAsking(null); void remove(d) }} />}
    </div>
  )
}

/** The path of the details, in the topbar title's place (inside the page when there is
 *  no shell): 「文档」 goes back to the list. */
function DetailCrumb({ title, t, onBack }: { title: string; t: ReturnType<typeof useT<keyof typeof documentsMessages.en>>; onBack: () => void }) {
  const c = useT(capabilitiesMessages)
  return (
    <nav className="capability-breadcrumb docs-crumb" aria-label={c('breadcrumb')}>
      <button type="button" onClick={onBack}>{t('title')}</button><span aria-hidden="true">›</span>
      <span aria-current="page">{title}</span>
    </nav>
  )
}

/** The question before a delete (docs-del): the red outlined 「删除」 is not focused first. */
function DeleteDialog({ title, t, onCancel, onConfirm }: { title: string; t: ReturnType<typeof useT<keyof typeof documentsMessages.en>>; onCancel: () => void; onConfirm: () => void }) {
  const [back] = useState(() => document.activeElement)
  useEffect(() => () => {
    if (back instanceof HTMLElement && back.isConnected) back.focus()
  }, [back])
  return (
    <Dialog title={t('delete.title', { title })} closeLabel={t('detail.close')} onClose={onCancel}
      actions={<>
        <Button type="button" variant="ghost" onClick={onCancel}>{t('delete.cancel')}</Button>
        <Button type="button" variant="danger" onClick={onConfirm}>{t('delete.button')}</Button>
      </>}>
      <p>{t('delete.body')}</p>
    </Dialog>
  )
}
