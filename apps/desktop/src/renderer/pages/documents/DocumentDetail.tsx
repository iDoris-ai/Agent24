// One document's details and the text the OS read from its current revision
// (ADR-DOC-02 §3, §4): a page of blocks at a time, never all at once. The
// text is the user's document: it is shown, never logged. Above it, one
// page as the OS renders it, so the text can be checked against the page.

import { Fragment, useContext, useEffect, useRef, useState } from 'react'
import type { DocumentsComponents as components } from '@agent24/api-client'
import { describeError } from './importStore'
import { useT } from '../../i18n'
import { documentsMessages } from './Documents.i18n'
import { CapabilitiesContext } from '../../capabilities/types'
import { askAboutDocument } from '../chat/doc-context'
import { compose, convert, pagesOk, convertedPdf } from './compose'
import { askWithProxy, checkDocument, readAllCheckBlocks, type CheckReport, type Source } from './doc-check'
import { paragraphsOf, translateParagraphs, type TargetLang } from './doc-translate'
import DocxTools from './DocxTools'
import PdfToWord from './PdfToWord'
import DocumentVersions from './DocumentVersions'
import type { DocFocus } from './doc-focus'
import { extractFields, type ExtractCardData, type ExtractFailure } from './doc-extract'
import { ExtractCard } from '../chat/ExtractCard'
import DocumentCompare, { type CompareSource } from './DocumentCompare'
import { Button, MenuButton, type MenuSection } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolLoading, ToolNotice } from '../toolParts'
import './documents.css'

const OFFICE_TYPE = new Set([
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation',
])
const isOffice = (media: string): boolean => OFFICE_TYPE.has(media)
const DOCX_TYPE = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'

type Detail = components['schemas']['DocumentDetail']
type Block = components['schemas']['DocumentsTextBlock']

/** Asked for so a page reads sharply on a 2x screen; the OS lowers it until
 * the PNG fits in 1 MiB (§4) and answers with the scale it used. */
const PAGE_SCALE = 2

const SHORT_FORMAT: Record<string, string> = {
  'application/pdf': 'PDF',
  'image/png': 'PNG',
  'image/jpeg': 'JPEG',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document': 'DOCX',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet': 'XLSX',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation': 'PPTX',
}
/** A format as people name it (PDF, PNG, DOCX); anything else stays its media type. */
export function shortFormat(media: string): string {
  return SHORT_FORMAT[media] ?? media
}

/** A size in bytes, as people read it. */
export function readableSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

export default function DocumentDetail({ documentId, onClose, onAdded, onTitle, focus = null }: {
  documentId: string
  /** The title once read, for a path shown above the details. */
  onTitle?: (title: string) => void
  /** F3: open at this page, its block highlighted (a source clicked in a card). */
  focus?: DocFocus | null
  onClose: () => void
  /** A new document was made here (split, conversion): the list reads itself again. */
  onAdded?: () => void
}) {
  const t = useT(documentsMessages)
  const { open } = useContext(CapabilitiesContext)
  // D2: split out some pages as a new document.
  const [splitting, setSplitting] = useState<string | null>(null)
  const [splitNote, setSplitNote] = useState<{ ok: boolean; text: string } | null>(null)
  const [splitBusy, setSplitBusy] = useState(false)
  const split = async (head: Detail, pages: string) => {
    if (!pagesOk(pages)) { setSplitNote({ ok: false, text: t('split.invalid') }); return }
    setSplitBusy(true)
    setSplitNote({ ok: true, text: t('compose.working') })
    const title = t('split.title', { title: head.title ?? '', pages }).slice(0, 500)
    const out = await compose(api, [{ documentId: head.document_id, pages }], title)
    setSplitBusy(false)
    setSplitNote(out.ok ? { ok: true, text: t('compose.done') } : { ok: false, text: t('compose.failed', { error: out.message }) })
    if (out.ok) {
      setSplitting(null)
      onAdded?.()
    }
  }
  // F3: 「抽取字段…」, the second way in: field names typed, comma-separated.
  const [extracting, setExtracting] = useState<string | null>(null)
  const [extractBusy, setExtractBusy] = useState(false)
  const [extracted, setExtracted] = useState<ExtractCardData | ExtractFailure | null>(null)
  const runExtract = async (id: string, typed: string) => {
    const names = [...new Set(typed.split(/[,，、;；\n]+/).map((n) => n.trim()).filter(Boolean))].slice(0, 20)
    if (names.length === 0) return
    // PR-Daemon #2020: a result for a document no longer open is dropped,
    // and does not keep the one now open busy (the reset below clears it).
    const gen = generation.current
    setExtractBusy(true)
    setExtracted(null)
    const out = await extractFields(api, id, names).catch((e: unknown) => ({ error: e instanceof Error ? e.message : String(e) }))
    if (gen !== generation.current) return
    setExtractBusy(false)
    setExtracted(out)
  }
  const api = window.agent24.documents
  // D1: an Office document is stored as-is, and read as its PDF (`prepare`);
  // 「更多 › 转换为 PDF」 makes a PDF of its own.
  const [convertBusy, setConvertBusy] = useState(false)
  const [convertNote, setConvertNote] = useState<{ ok: boolean; text: string } | null>(null)
  const [needEngine, setNeedEngine] = useState(false)
  const [downloadText, setDownloadText] = useState<string | null>(null)
  const runConvert = async (id: string) => {
    const gen = generation.current
    setConvertBusy(true)
    setConvertNote({ ok: true, text: t('compose.working') })
    const out = await convert(api, id)
    if (out.ok) onAdded?.()
    if (gen !== generation.current) return
    setConvertBusy(false)
    if (out.ok) {
      setConvertNote({ ok: true, text: t('compose.done') })
      // The converter is there after all: the preview that waited for it is made.
      if (needEngine && !body && detail) void prepare(gen, detail)
      else setNeedEngine(false)
      return
    }
    if (out.engineMissing && out.engine !== 'pdf2docx') {
      setConvertNote(null)
      setNeedEngine(true)
      return
    }
    setConvertNote({ ok: false, text: t('compose.failed', { error: out.message }) })
  }
  // A download started elsewhere (another opening of this page) is shown
  // here too, and keeps 「转换为 PDF」 off until it ends.
  useEffect(() => {
    const show = (s: { state: string; received?: number; total?: number }) => {
      if (s.state !== 'installing') return
      const received = s.received ?? 0
      setDownloadText(s.total === undefined
        ? `${(received / (1024 * 1024)).toFixed(1)} MB`
        : t('office.downloading', { percent: Math.floor((received / s.total) * 100) }))
    }
    void api.officeEngineStatus?.().then(show, () => {})
    return api.onOfficeEngineChanged?.((s) => {
      if (s.state === 'installing') show(s)
      else setDownloadText(null)
    })
  }, [api])
  const [detail, setDetail] = useState<Detail | null>(null)
  // Pages and text are read from `body` (the PDF an Office document is previewed as).
  const [body, setBody] = useState<Detail | null>(null)
  const [preparing, setPreparing] = useState(false)
  const [prepareError, setPrepareError] = useState<string | null>(null)
  const [localFocus, setLocalFocus] = useState<DocFocus | null>(null)
  const [blocks, setBlocks] = useState<Block[]>([])
  // The pages read so far that were not fully parsed: a page cut short is
  // read on from its middle, so the same page can come back (§3.1).
  const [unparsed, setUnparsed] = useState<ReadonlySet<number>>(new Set())
  const [more, setMore] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // Each document opened starts a new generation; a reply for an earlier
  // one (or after closing) is dropped.
  const generation = useRef(0)
  const heading = useRef<HTMLDivElement>(null)
  // The page shown: its number, its PNG as a data URL, and the last page once
  // a later one was found missing. Each render asked for supersedes the one
  // before, apart from the text's reads.
  const [pageNo, setPageNo] = useState(1)
  const [image, setImage] = useState<string | null>(null)
  const [lastPage, setLastPage] = useState<number | null>(null)
  const [rendering, setRendering] = useState(false)
  const [imageError, setImageError] = useState<string | null>(null)
  const shown = useRef(0)
  const [checking, setChecking] = useState(false)
  const [checkDone, setCheckDone] = useState(0)
  const [checkTotal, setCheckTotal] = useState(0)
  const [checkError, setCheckError] = useState<string | null>(null)
  const [report, setReport] = useState<CheckReport | null>(null)
  const [highlight, setHighlight] = useState<string | null>(null)
  const [lang, setLang] = useState<TargetLang>('en')
  const [translating, setTranslating] = useState(false)
  const [trDone, setTrDone] = useState(0)
  const [trTotal, setTrTotal] = useState(0)
  const [trNote, setTrNote] = useState<{ ok: boolean; text: string; file?: string } | null>(null)
  const [trNeedEngine, setTrNeedEngine] = useState(false)
  // Two versions of a Word document compared: shown beside its tools, not in the narrow versions card.
  const [versionCompare, setVersionCompare] = useState<[CompareSource, CompareSource] | null>(null)

  /** Renders page `n` of the head revision and shows it if it is still wanted. */
  const show = async (head: Detail, n: number) => {
    const ask = ++shown.current
    setRendering(true)
    const res = await api.request({
      op: 'renderPage',
      documentId: head.document_id,
      revision: head.head.revision,
      page: n,
      scale: PAGE_SCALE,
    })
    if (ask !== shown.current) return
    setRendering(false)
    if (res.ok) {
      setPageNo(n)
      setImage(`data:image/png;base64,${res.data.png}`)
      setImageError(null)
      return
    }
    // A page past the revision's last is 404 `not_found` (§4): the one shown
    // is the last. The page count is not known before that.
    if (n > 1 && res.status === 404 && res.error.code === 'not_found') {
      setLastPage(n - 1)
      setImageError(null)
      return
    }
    setImageError(describeError(res))
  }

  /** The next page of the head revision's text, appended. */
  const read = async (gen: number, head: Detail, cursor?: string) => {
    setLoading(true)
    const res = await api.request({
      op: 'readText',
      documentId: head.document_id,
      revision: head.head.revision,
      ...(cursor === undefined ? {} : { cursor }),
    })
    if (gen !== generation.current) return
    setLoading(false)
    if (!res.ok) {
      setError(describeError(res))
      return
    }
    setError(null)
    setBlocks((prev) => (cursor === undefined ? res.data.blocks : [...prev, ...res.data.blocks]))
    const pages = (res.data.unparsed_regions ?? []).flatMap((r) => (r.page === undefined ? [] : [r.page]))
    if (pages.length > 0) setUnparsed((prev) => new Set([...prev, ...pages]))
    setMore(res.data.next_cursor)
  }

  const jumpTo = (head: Detail, source: Source) => {
    if (source.page !== undefined) void show(head, source.page)
    setHighlight(source.block_id)
    requestAnimationFrame(() => {
      document.getElementById(`blk-${source.block_id}`)?.scrollIntoView({ behavior: 'smooth', block: 'center' })
    })
  }

  const runCheck = async (head: Detail) => {
    if (checking) return
    const gen = generation.current
    setChecking(true)
    setCheckDone(0)
    setCheckTotal(0)
    setCheckError(null)
    setReport(null)
    try {
      const collected: Block[] = []
      const unparsedPages = new Set<number>()
      let cursor: string | undefined
      for (let i = 0; i < 50; i++) {
        const res = await api.request({
          op: 'readText',
          documentId: head.document_id,
          revision: head.head.revision,
          ...(cursor === undefined ? {} : { cursor }),
        })
        if (gen !== generation.current) return
        if (!res.ok) throw new Error(describeError(res))
        collected.push(...res.data.blocks)
        for (const r of res.data.unparsed_regions ?? []) {
          if (r.page !== undefined) unparsedPages.add(r.page)
        }
        setBlocks([...collected])
        setUnparsed(new Set(unparsedPages))
        setMore(res.data.next_cursor)
        if (!res.data.next_cursor) break
        cursor = res.data.next_cursor
      }
      const proxy = window.agent24.backendProxy
      if (!proxy) throw new Error('backend unavailable')
      const result = await checkDocument({
        ask: (prompt) => askWithProxy(proxy, prompt),
        onProgress: (done, total) => {
          if (gen !== generation.current) return
          setCheckDone(done)
          setCheckTotal(total)
        },
      }, detail?.title ?? '', collected.map((b) => ({ block_id: b.block_id, page: b.page, text: b.text })))
      if (gen !== generation.current) return
      setReport(result)
    } catch (e) {
      if (gen !== generation.current) return
      setCheckError(e instanceof Error ? e.message : String(e))
    } finally {
      if (gen === generation.current) setChecking(false)
    }
  }

  const runTranslate = async (head: Detail, target: TargetLang) => {
    if (translating || checking) return
    const gen = generation.current
    setTranslating(true)
    setTrDone(0)
    setTrTotal(0)
    setTrNote(null)
    setTrNeedEngine(false)
    try {
      const collected = await readAllCheckBlocks((req) => api.request(req), head.document_id, head.head.revision)
      if (gen !== generation.current) return
      const paras = paragraphsOf(collected)
      if (paras.length === 0) {
        setTrNote({ ok: false, text: t('translate.empty') })
        return
      }
      const proxy = window.agent24.backendProxy
      if (!proxy) throw new Error('backend unavailable')
      const translated = await translateParagraphs({
        ask: (prompt) => askWithProxy(proxy, prompt),
        onProgress: (done, total) => {
          if (gen !== generation.current) return
          setTrDone(done)
          setTrTotal(total)
        },
      }, paras, target)
      if (gen !== generation.current) return
      const out = await api.exportTranslation({ title: detail?.title ?? '', paragraphs: translated, lang: target })
      if (gen !== generation.current) return
      if (!out.ok) {
        if (out.code === 'engine_unavailable') {
          setTrNeedEngine(true)
          return
        }
        setTrNote({ ok: false, text: t('translate.failed', { error: out.message ?? out.code ?? '' }) })
        return
      }
      setTrNote({ ok: true, text: t('translate.done', { name: out.docxName ?? '' }), file: out.docxName })
    } catch (e) {
      if (gen !== generation.current) return
      setTrNote({ ok: false, text: t('translate.failed', { error: e instanceof Error ? e.message : String(e) }) })
    } finally {
      if (gen === generation.current) setTranslating(false)
    }
  }

  const prepare = async (gen: number, head: Detail) => {
    setNeedEngine(false)
    setPrepareError(null)
    setPreparing(true)
    try {
      let out: Awaited<ReturnType<typeof convertedPdf>>
      try {
        out = await convertedPdf(api, head.document_id, head.title ?? '')
      } catch (e: unknown) {
        out = { ok: false, message: e instanceof Error ? e.message : String(e) }
      }
      if (out.ok && out.made) onAdded?.()
      if (gen !== generation.current) return
      if (out.ok && out.documentId) {
        const res = await api.request({ op: 'get', documentId: out.documentId })
        if (gen !== generation.current) return
        if (res.ok) {
          setBody(res.data)
          void read(gen, res.data)
          void show(res.data, 1)
        } else {
          setPrepareError(describeError(res))
        }
      } else if (out.ok) {
        setPrepareError('no document')
      } else if (out.engineMissing && out.engine !== 'pdf2docx') {
        setNeedEngine(true)
      } else {
        setPrepareError(out.message)
      }
    } finally {
      if (gen === generation.current) setPreparing(false)
    }
  }

  const downloadEngine = async (follow?: () => Promise<void>) => {
    const gen = generation.current
    setNeedEngine(false)
    setConvertNote(null)
    setDownloadText('')
    const stop = api.onOfficeEngineChanged((s) => {
      if (s.state !== 'installing') return
      const received = s.received ?? 0
      setDownloadText(s.total === undefined
        ? `${(received / (1024 * 1024)).toFixed(1)} MB`
        : t('office.downloading', { percent: Math.floor((received / s.total) * 100) }))
    })
    try {
      const status = await api.installOfficeEngine()
      if (gen !== generation.current) return
      setDownloadText(null)
      if (status.state === 'ready') {
        if (follow) await follow()
        else if (body === null && detail && isOffice(detail.head.media_type)) void prepare(generation.current, detail)
        return
      }
      // Nothing came of it: the button stays, to try again.
      if (!follow) setNeedEngine(true)
      setConvertNote({ ok: false, text: t('office.downloadFailed', { error: status.error ?? status.state }) })
    } catch (error) {
      if (gen !== generation.current) return
      setDownloadText(null)
      if (!follow) setNeedEngine(true)
      setConvertNote({ ok: false, text: t('office.downloadFailed', { error: error instanceof Error ? error.message : String(error) }) })
    } finally {
      stop()
    }
  }

  /** Everything read or made of the version shown. */
  const clearShown = () => {
    setBody(null)
    setPreparing(false)
    setPrepareError(null)
    setLocalFocus(null)
    setBlocks([])
    setUnparsed(new Set())
    setMore(null)
    setError(null)
    setPageNo(1)
    setImage(null)
    setLastPage(null)
    setRendering(false)
    setImageError(null)
    setConvertBusy(false)
    setConvertNote(null)
    setNeedEngine(false)
    setChecking(false)
    setCheckDone(0)
    setCheckTotal(0)
    setCheckError(null)
    setReport(null)
    setHighlight(null)
    setExtracted(null)
    setExtractBusy(false)
    setTranslating(false)
    setTrDone(0)
    setTrTotal(0)
    setTrNote(null)
    setTrNeedEngine(false)
  }
  // The document open now, for a reply about the one open before.
  const openId = useRef(documentId)
  openId.current = documentId
  /** A version was restored: the new current one is shown, and read, in its place. */
  const changed = async (head: Detail) => {
    onAdded?.()
    const res = await api.request({ op: 'get', documentId: head.document_id })
    if (!res.ok || openId.current !== head.document_id || res.data.head.revision === head.head.revision) return
    const gen = ++generation.current
    shown.current++
    clearShown()
    setDetail(res.data)
    void prepare(gen, res.data)
  }

  useEffect(() => {
    const gen = ++generation.current
    setDetail(null)
    clearShown()
    setDownloadText(null)
    setExtracting(null)
    setVersionCompare(null)
    onTitle?.('')
    setLang('en')
    heading.current?.focus()
    void api.request({ op: 'get', documentId }).then((res) => {
      if (gen !== generation.current) return
      if (!res.ok) {
        setError(describeError(res))
        return
      }
      setDetail(res.data)
      onTitle?.(res.data.title ?? '')
      if (!isOffice(res.data.head.media_type)) {
        setBody(res.data)
        void read(gen, res.data)
        void show(res.data, 1)
      } else {
        void prepare(gen, res.data)
      }
    })
    return () => {
      generation.current++
      shown.current++
    }
    // `read` and `show` check their refs; only the document matters.
  }, [api, documentId])
  useEffect(() => {
    setLocalFocus(null)
  }, [focus])
  // F3: the focused block once its text is read, reading on until it is there.
  const focused = useRef<DocFocus | null>(null)
  useEffect(() => {
    const target = localFocus ?? focus
    if (!target || !target.blockId || !body || body.document_id !== target.documentId || focused.current === target || loading || checking) return
    // A page that failed to read stops it here: the page is shown, the error said (#2019 ②).
    if (!blocks.some((b) => b.block_id === target.blockId) && more && !error) {
      void read(generation.current, body, more)
      return
    }
    focused.current = target
    jumpTo(body, { block_id: target.blockId, page: target.page, quote: '' })
  })

  const office = detail ? isOffice(detail.head.media_type) : false
  const isPdf = detail?.head.media_type === 'application/pdf'
  const isDocx = detail?.head.media_type === DOCX_TYPE
  const canTranslate = body !== null && blocks.length > 0
  const translateOff = translating || checking || convertBusy || downloadText !== null
  const toggleExtract = () => { setExtracting(extracting === null ? '' : null); setExtracted(null) }
  const toggleSplit = () => { setSplitting(splitting === null ? '' : null); setSplitNote(null) }
  const translateTo = (target: TargetLang) => {
    if (!body) return
    setLang(target)
    void runTranslate(body, target)
  }
  // 「更多」: extract (a Word document has it in the header), split (PDF), convert (Office), translate.
  const menu: MenuSection[] = detail ? [
    { items: [
      ...(office ? [{ label: t('office.convert'), onSelect: () => void runConvert(detail.document_id), disabled: convertBusy || downloadText !== null }] : []),
      ...(!office ? [{ label: t('extract.button'), onSelect: toggleExtract }] : []),
      ...(isPdf ? [{ label: t('split.button'), onSelect: toggleSplit }] : []),
    ] },
    { label: t('translate.lang'), items: canTranslate ? [
      { label: t('translate.button'), onSelect: () => translateTo('en'), disabled: translateOff },
      { label: t('translate.buttonZh'), onSelect: () => translateTo('zh'), disabled: translateOff },
    ] : [] },
  ] : []
  const hasMenu = menu.some((section) => section.items.length > 0)
  const showCheck = detail !== null && (checking || checkError !== null || report !== null)
  const showTranslate = detail !== null && (translating || trNote !== null || trNeedEngine)

  const checkCard = showCheck && detail && (
    <div className="tl-card tl-card--pad doc-card">
      <div className="tl-card-title">{t('check.button')}</div>
      {checking && (
        <ToolLoading>
          {checkTotal === 0
            ? t('check.reading')
            : checkDone >= checkTotal - 1
              ? t('check.summing')
              : t('check.progress', { done: String(checkDone + 1), total: String(checkTotal - 1) })}
        </ToolLoading>
      )}
      {checkError && <ToolNotice tone="danger" role="alert">{checkError}</ToolNotice>}
      {report && body && <CheckResult report={report} t={t} onJump={(src) => jumpTo(body, src)} />}
    </div>
  )
  const translateCard = showTranslate && detail && (
    <div className="tl-card tl-card--pad doc-card">
      <div className="tl-card-title">{t('translate.title')}</div>
      {translating && (
        <ToolLoading>
          {trTotal === 0
            ? t('translate.reading')
            : trDone >= trTotal
              ? t('translate.exporting')
              : t('translate.progress', { done: String(trDone + 1), total: String(trTotal) })}
        </ToolLoading>
      )}
      {trNote && (
        <ToolNotice tone={trNote.ok ? 'success' : 'danger'} role={trNote.ok ? 'status' : 'alert'}
          action={trNote.file && api.revealDownload ? (
            <Button type="button" variant="ghost" size="sm" onClick={() => { void api.revealDownload?.(trNote.file ?? '') }}>
              {t('translate.reveal')}
            </Button>
          ) : undefined}>
          {trNote.text}
        </ToolNotice>
      )}
      {!office && convertNote && (
        <ToolNotice tone={convertNote.ok ? 'info' : 'danger'} role={convertNote.ok ? 'status' : 'alert'}>{convertNote.text}</ToolNotice>
      )}
      {trNeedEngine && (
        <div className="doc-inline">
          <p className="tl-hint">{t('office.needEngine')}</p>
          <Button type="button" size="sm" disabled={downloadText !== null} onClick={() => { if (body) void downloadEngine(() => runTranslate(body, lang)) }}>
            <Icon name="download" size={14} />{t('office.download')}
          </Button>
        </div>
      )}
      {downloadText && !office ? <ToolLoading>{downloadText}</ToolLoading> : null}
    </div>
  )

  return (
    <section aria-label={t('detail.label')} className="doc-detail">
      <header className="doc-head">
        <div className="doc-head-main">
          <div role="heading" aria-level={2} tabIndex={-1} ref={heading} className="doc-title">
            {detail?.title ?? ''}
          </div>
          {detail && (
            <p className="doc-meta">
              {t('detail.meta', {
                format: shortFormat(detail.head.media_type),
                size: readableSize(detail.head.size),
                revision: detail.head.revision,
                importedAt: new Date(detail.created_at).toLocaleString(),
              })}
            </p>
          )}
        </div>
        <div className="doc-actions">
          {body && detail && (
            <Button type="button" variant="primary" className="doc-ask" onClick={() => {
              // F1: a new conversation about this document, its text sent with each turn.
              askAboutDocument({
                id: detail.document_id,
                title: detail.title ?? '',
                revision: detail.head.revision,
                ...(office ? { readAs: { id: body.document_id, revision: body.head.revision } } : {}),
              })
              open('assistant', 'other')
            }}>
              <Icon name="chat" size={14} />{t('detail.ask')}
            </Button>
          )}
          {body && blocks.length > 0 && (
            <Button type="button" disabled={checking} onClick={() => void runCheck(body)}>
              {t('check.button')}
            </Button>
          )}
          {detail && office && (
            <Button type="button" onClick={toggleExtract}>
              {t('extract.button')}
            </Button>
          )}
          {hasMenu && <MenuButton label={t('detail.more')} sections={menu} />}
          <Button type="button" variant="ghost" onClick={onClose}>
            {t('detail.close')}
          </Button>
        </div>
      </header>
      {detail && splitting !== null && (
        <div className="tl-card tl-card--pad doc-tool-form">
          <input aria-label={t('split.pages')} placeholder={t('split.pages')} value={splitting} className="doc-split-input"
            onChange={(e) => setSplitting(e.target.value.replace(/\s+/g, ''))} />
          <Button type="button" disabled={splitBusy || splitting === ''} onClick={() => void split(detail, splitting)}>
            {t('split.go')}
          </Button>
          <Button type="button" variant="ghost" disabled={splitBusy} onClick={() => setSplitting(null)}>{t('split.cancel')}</Button>
        </div>
      )}
      {detail && extracting !== null && (
        <div className="tl-card tl-card--pad doc-tool-form">
          <input aria-label={t('extract.fields')} placeholder={t('extract.fields')} value={extracting} className="doc-extract-input"
            onChange={(e) => setExtracting(e.target.value)} />
          <Button type="button" disabled={extractBusy || extracting.trim() === ''} onClick={() => void runExtract(detail.document_id, extracting)}>
            {t('extract.go')}
          </Button>
        </div>
      )}
      {extractBusy && <ToolLoading>{t('extract.working')}</ToolLoading>}
      {extracted && ('error' in extracted
        ? <div title={extracted.detail}><ToolNotice tone="danger" role="alert">{t('extract.failed', { error: extracted.error })}</ToolNotice></div>
        : <ExtractCard card={extracted} onSource={body && extracted.documentId === body.document_id ? (s) => setLocalFocus({ documentId: extracted.documentId, page: s.page, blockId: s.block_id }) : undefined} />)}
      {splitNote && <ToolNotice tone={splitNote.ok ? 'info' : 'danger'} role={splitNote.ok ? 'status' : 'alert'}>{splitNote.text}</ToolNotice>}
      {detail && office && body === null && preparing && <ToolLoading>{t('office.preparing')}</ToolLoading>}
      {detail && office && body === null && prepareError && (
        <ToolNotice tone="danger" role="alert" action={(
          <Button type="button" size="sm" onClick={() => void prepare(generation.current, detail)}>
            {t('office.retry')}
          </Button>
        )}>
          {t('office.prepareFailed', { error: prepareError })}
        </ToolNotice>
      )}
      {detail && office && needEngine && (
        <ToolNotice tone="info" action={(
          <Button type="button" size="sm" disabled={downloadText !== null} onClick={() => void downloadEngine()}>
            <Icon name="download" size={14} />{t('office.download')}
          </Button>
        )}>
          {t('office.needEngine')}
        </ToolNotice>
      )}
      {detail && office && downloadText ? <ToolLoading>{downloadText}</ToolLoading> : null}
      {detail && office && convertNote && (
        <ToolNotice tone={convertNote.ok ? 'info' : 'danger'} role={convertNote.ok ? 'status' : 'alert'}>{convertNote.text}</ToolNotice>
      )}
      {detail && (isDocx || body) && (
        <div className="doc-body">
          <div className="doc-main">
            {isDocx && (
              <>
                <DocxTools key={detail.document_id} api={api} documentId={detail.document_id} title={detail.title ?? ''} onAdded={onAdded} />
                {versionCompare && (
                  <DocumentCompare api={api} onClose={() => setVersionCompare(null)} left={versionCompare[0]} right={versionCompare[1]} />
                )}
              </>
            )}
            {body && (
              <>
                <figure className="doc-preview">
                  <div className="doc-pager">
                    <Button type="button" variant="ghost" size="sm" onClick={() => void show(body, pageNo - 1)} disabled={rendering || pageNo <= 1}>
                      {t('detail.prevPage')}
                    </Button>
                    <span className="doc-pager-label">{t('detail.pageShown', { page: pageNo })}</span>
                    <Button type="button" variant="ghost" size="sm" onClick={() => void show(body, pageNo + 1)} disabled={rendering || lastPage === pageNo}>
                      {t('detail.nextPage')}
                    </Button>
                  </div>
                  {imageError && <ToolNotice tone="danger" role="status">{imageError}</ToolNotice>}
                  {image && <img src={image} alt={t('detail.pageImage', { page: pageNo })} className="doc-page-img" />}
                </figure>
                {unparsed.size > 0 && <ToolNotice tone="warning" role="note">{t('detail.partial', { count: unparsed.size })}</ToolNotice>}
                {error && <ToolNotice tone="danger" role="alert">{error}</ToolNotice>}
                {!loading && !error && blocks.length === 0 && !more && unparsed.size === 0 && (
                  <p className="tl-empty">{t('detail.noText')}</p>
                )}
                <div className="doc-text">
                  {blocks.map((b, i) => (
                    <Fragment key={b.block_id}>
                      {b.page !== undefined && b.page !== blocks[i - 1]?.page && (
                        <div className="doc-page-sep">{t('detail.page', { page: b.page })}</div>
                      )}
                      <p id={`blk-${b.block_id}`} className={highlight === b.block_id ? 'doc-block doc-block--hit' : 'doc-block'}>
                        {b.text}
                      </p>
                    </Fragment>
                  ))}
                </div>
                {more && (
                  <div className="doc-more">
                    <Button type="button" variant="ghost" size="sm" onClick={() => void read(generation.current, body, more)} disabled={loading}>
                      {t('detail.loadMore')}
                    </Button>
                  </div>
                )}
              </>
            )}
            {!body && error && <ToolNotice tone="danger" role="alert">{error}</ToolNotice>}
          </div>
          <div className="doc-side">{checkCard}{translateCard}{isPdf && (
            <div className="tl-card tl-card--pad doc-card">
              <div className="tl-card-title">{t('word.title')}</div>
              <PdfToWord key={detail.document_id} api={api} documentId={detail.document_id} title={detail.title ?? ''} onAdded={onAdded} />
            </div>
          )}{isDocx && (
            <DocumentVersions key={`v${detail.document_id}`} api={api} documentId={detail.document_id} title={detail.title ?? ''}
              onChanged={() => void changed(detail)}
              onCompare={(left, right) => setVersionCompare([left, right])} />
          )}</div>
        </div>
      )}
      {!detail && error && <ToolNotice tone="danger" role="alert">{error}</ToolNotice>}
    </section>
  )
}

type TFn = ReturnType<typeof useT<keyof typeof documentsMessages.en>>

function SourceLinks({ sources, onJump, t }: { sources: Source[]; onJump: (s: Source) => void; t: TFn }) {
  return (
    <span className="doc-check-sources">
      {sources.map((s, i) => (
        <Button key={`${s.block_id}-${i}`} type="button" variant="ghost" size="sm" onClick={() => onJump(s)}>
          {s.page !== undefined ? t('check.page', { page: s.page }) : t('check.source')}
        </Button>
      ))}
    </span>
  )
}

function CheckResult({ report, t, onJump }: { report: CheckReport; t: TFn; onJump: (s: Source) => void }) {
  const section = (title: string, note: string | null, rows: Array<{ text: string; sources: Source[] }>) => {
    if (!rows.length) return null
    return (
      <div className="doc-check-section">
        <div className="doc-check-label">
          {title}{note ? ` · ${note}` : ''}
        </div>
        {rows.map((row, i) => (
          <div key={i} className="doc-check-row">
            <span className="doc-check-text">{row.text}</span>
            <SourceLinks sources={row.sources} onJump={onJump} t={t} />
          </div>
        ))}
      </div>
    )
  }
  return (
    <div className="doc-check">
      {section(t('check.summary'), null, report.summary)}
      {section(t('check.parties'), null, report.items.filter((i) => i.kind === 'party').map((i) => ({ text: i.text, sources: [i.source] })))}
      {section(t('check.deadlines'), null, report.items.filter((i) => i.kind === 'deadline').map((i) => ({ text: i.text, sources: [i.source] })))}
      {section(t('check.amounts'), null, report.items.filter((i) => i.kind === 'amount').map((i) => ({ text: i.text, sources: [i.source] })))}
      {section(t('check.conditions'), null, report.items.filter((i) => i.kind === 'condition').map((i) => ({ text: i.text, sources: [i.source] })))}
      {section(t('check.conflicts'), null, report.conflicts)}
      {report.missing.length > 0 && (
        <div className="doc-check-section">
          <div className="doc-check-label">
            {t('check.missing')} · {t('check.missingNote')}
          </div>
          {report.missing.map((m) => (
            <div key={m} className="doc-check-row doc-check-missing">{m}</div>
          ))}
        </div>
      )}
      {report.cut && <p className="tl-hint">{t('check.cut')}</p>}
    </div>
  )
}
