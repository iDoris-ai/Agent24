import { useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { Button, TextArea, TextField } from '../../ui'
import { Icon } from '../../components/Icon'
import { CapabilitiesContext } from '../../capabilities/types'
import { ToolGroup, ToolNotice } from '../toolParts'
import { useT } from '../../i18n'
import { notifySkillsChanged } from '../chat/session-skill'
import { skillBarMessages } from './SkillBar.i18n'
import { buildSkillInstall, type SkillDraftError } from './draft'
import { getSkillList } from './skill-list'
import {
  parseComponents,
  parseSkillDetail,
  parseSkillList,
  skillBarRows,
  type ActivationStep,
  type SkillBarRow,
} from './model'

type Proxy = Window['agent24']['backendProxy']

/** Throws when the list itself cannot be read: that is not "no skills". */
async function loadRows(proxy: Proxy): Promise<SkillBarRow[]> {
  const listRes = await getSkillList(proxy)
  if (!listRes.ok) throw new Error('skill list unavailable')
  const list = parseSkillList(listRes.data)
  const details = new Map<string, NonNullable<ReturnType<typeof parseSkillDetail>>>()
  for (const skillId of [...new Set(list.map((item) => item.skill_id))]) {
    const res = await proxy({ method: 'GET', path: `/api/v1/skills/${encodeURIComponent(skillId)}` })
    if (!res.ok) continue
    const detail = parseSkillDetail(res.data)
    if (detail) details.set(skillId, detail)
  }
  const componentsRes = await proxy({ method: 'GET', path: '/api/v1/components' })
  const components = componentsRes.ok ? parseComponents(componentsRes.data) : []
  return skillBarRows(list, details, components)
}

/** Skills on the capabilities page. Activate and roll back go through main. */
export default function SkillBar() {
  const t = useT(skillBarMessages)
  const headingId = useId()
  const [rows, setRows] = useState<SkillBarRow[] | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [loadFailed, setLoadFailed] = useState(false)
  const [result, setResult] = useState<{ skillId: string; text: string; ok: boolean; openAssistant?: boolean } | null>(null)
  const [draftId, setDraftId] = useState('')
  const [instructions, setInstructions] = useState('')
  const [markdownFile, setMarkdownFile] = useState<File | null>(null)
  const [evalFile, setEvalFile] = useState<File | null>(null)
  const [fieldError, setFieldError] = useState<SkillDraftError | null>(null)
  const [installing, setInstalling] = useState(false)
  const { open } = useContext(CapabilitiesContext)

  // Rows older than the daemon's pointer would submit a stale pair: while the
  // last refresh failed, every action stays off.
  const [stale, setStale] = useState(false)
  const staleRef = useRef(false)

  const reload = useCallback((): Promise<boolean> => {
    const proxy = window.agent24?.backendProxy
    if (!proxy) {
      setRows([])
      return Promise.resolve(true)
    }
    return loadRows(proxy).then(
      (next) => { staleRef.current = false; setStale(false); setLoadFailed(false); setRows(next); return true },
      () => { staleRef.current = true; setStale(true); setLoadFailed(true); setRows((prev) => prev ?? []); return false },
    )
  }, [])

  useEffect(() => {
    void reload()
    const again = () => { if (staleRef.current) void reload() }
    window.addEventListener('focus', again)
    return () => window.removeEventListener('focus', again)
  }, [reload])

  const originLabel = (origin: string) => origin === 'user' ? t('origin.user') : origin === 'imported' ? t('origin.imported') : origin

  const describe = (skillId: string, res: { ok: boolean; status: number; data?: unknown }, done: 'result.activated' | 'result.rolledBack') => {
    const data = res.data as { result?: unknown; unchanged?: unknown; error?: { code?: unknown } } | null
    if (res.ok) {
      const unchanged = data?.unchanged === true || data?.result === 'unchanged'
      return { skillId, ok: true, openAssistant: done === 'result.activated', text: t(unchanged ? 'result.unchanged' : done) }
    }
    const code = typeof data?.error?.code === 'string' ? data.error.code : res.status === 499 ? 'cancelled' : `http_${res.status}`
    const key = `err.${code}` as Parameters<typeof t>[0]
    const known = [
      'err.skill_activation_mixed', 'err.skill_pointer_conflict', 'err.skill_eval_empty', 'err.skill_origin_mismatch',
      'err.skill_revision_not_found', 'err.skill_activation_not_found', 'err.cancelled',
    ].includes(key)
    if (code === 'cancelled') return { skillId, ok: false, text: t('err.cancelled') }
    return { skillId, ok: false, text: t('result.failed', { code, message: known ? t(key) : t('err.generic') }) }
  }

  const run = (row: SkillBarRow, call: Promise<{ ok: boolean; status: number; data?: unknown }>, done: 'result.activated' | 'result.rolledBack') => {
    setBusy(row.skillId + row.origin)
    setResult(null)
    void call.then(
      (res) => setResult(describe(row.skillId, res, done)),
      () => setResult(describe(row.skillId, { ok: false, status: 0 }, done)),
    ).then(() => reload()).finally(() => { setBusy(null); notifySkillsChanged() })
  }

  const activate = (row: SkillBarRow, step: ActivationStep) => {
    if (busy) return
    const call = window.agent24?.skillsActivate
    if (!call) return
    run(row, call({ skillId: row.skillId, bodyRevisionId: step.bodyRevisionId, evalsRevisionId: step.evalsRevisionId }), 'result.activated')
  }

  const fieldMessage = (which: 'id' | 'instructions'): string | undefined => {
    if (which === 'id' && fieldError === 'id') return t('create.err.id')
    if (which === 'id' && fieldError === 'reserved') return t('create.err.reserved')
    if (which === 'instructions' && fieldError === 'instructions') return t('create.err.instructions')
    if (which === 'instructions' && fieldError === 'too_large') return t('create.err.too_large')
    return undefined
  }

  const install = async (fromFiles: boolean) => {
    if (installing || busy) return
    setFieldError(null)
    setResult(null)
    setInstalling(true)
    const name = fromFiles ? 'SKILL.md' : draftId.trim()
    try {
      let body
      if (fromFiles) {
        if (!markdownFile) return
        if ([markdownFile, evalFile].some(f => f && f.size > 32 * 1024)) {
          setResult({ skillId: name, ok: false, text: t('create.err.too_large') })
          return
        }
        body = { markdown: await markdownFile.text(), evals: evalFile
          ? [{ name: `evals/${evalFile.name}`, content: await evalFile.text() }] : [] }
      } else {
        const draft = buildSkillInstall({ id: draftId, instructions })
        if (!draft.ok) { setFieldError(draft.error); return }
        body = { markdown: draft.markdown, evals: draft.evals }
      }
      const proxy = window.agent24?.backendProxy
      if (!proxy) {
        setResult({ skillId: name, ok: false, text: t('create.err.unavailable') })
        return
      }
      const res = await proxy({ method: 'POST', path: '/api/v1/skills', body })
      const data = res.data as { skill_id?: string; error?: { code?: string } } | null
      if (!res.ok) {
        setResult({ skillId: name, ok: false, text: t('create.err.daemon', { code: data?.error?.code ?? `http_${res.status}` }) })
        return
      }
      if (!fromFiles) { setDraftId(''); setInstructions('') }
      setResult({ skillId: data?.skill_id ?? name, ok: true, text: t(fromFiles && !evalFile ? 'import.noEvals' : 'create.installed') })
      await reload()
      notifySkillsChanged()
    } catch {
      setResult({ skillId: name, ok: false, text: t(fromFiles ? 'import.error' : 'create.err.unavailable') })
    } finally {
      setInstalling(false)
    }
  }

  const rollback = (row: SkillBarRow) => {
    if (!row.rollbackActivationId || busy) return
    const call = window.agent24?.skillsRollback
    if (!call) return
    run(row, call({ skillId: row.skillId, rollbackActivationId: row.rollbackActivationId }), 'result.rolledBack')
  }

  // P3-C: one row card per skill instead of the eight-column table. The table
  // semantics stay (role table/row/cell, the column names as hidden headers);
  // each value carries its column name in the description line.
  const field = (label: string, value: ReactNode, hint?: string) => (
    <span role="cell" className="skill-field"><span className="skill-field-label" title={hint}>{label}</span> {value}</span>
  )

  return (
    <ToolGroup className="skill-bar" title={t('section.title')} titleId={headingId}>
      <details>
        <summary>{t('create.title')}</summary>
        <form className="skill-create" aria-label={t('create.title')} onSubmit={(event) => { event.preventDefault(); void install(false) }}>
          <TextField label={t('create.id')} hint={t('create.idHint')} error={fieldMessage('id')} value={draftId} autoComplete="off" onChange={(event) => setDraftId(event.target.value)} />
          <TextArea label={t('create.instructions')} error={fieldMessage('instructions')} value={instructions} rows={4} onChange={(event) => setInstructions(event.target.value)} />
          <Button type="submit" size="sm" disabled={installing || busy !== null}>{t('create.install')}</Button>
        </form>
      </details>
      <details>
        <summary>{t('import.title')}</summary>
        <form className="skill-create" onSubmit={(event) => { event.preventDefault(); void install(true) }}>
          <label>{t('import.markdown')} <input type="file" accept=".md" onChange={e => setMarkdownFile(e.target.files?.[0] ?? null)} /></label>
          <label>{t('import.evals')} <input type="file" accept=".jsonl" onChange={e => setEvalFile(e.target.files?.[0] ?? null)} /></label>
          <Button type="submit" size="sm" disabled={!markdownFile || installing || busy !== null}>{t('import.title')}</Button>
        </form>
      </details>
      {loadFailed && <ToolNotice tone="danger" role="alert">{t('section.loadFailed')}</ToolNotice>}
      {result && (
        <ToolNotice
          tone={result.ok ? 'success' : 'danger'}
          role="status"
          action={result.openAssistant ? (
            <Button type="button" size="sm" onClick={() => open('assistant', 'other')}>{t('create.openAssistant')}</Button>
          ) : undefined}
        >
          {result.skillId}: {result.text}
        </ToolNotice>
      )}
      {rows === null || (loadFailed && rows.length === 0) ? null : rows.length === 0 ? <p className="tl-hint">{t('section.empty')}</p> : (
        <div className="tl-card skill-table" role="table" aria-labelledby={headingId}>
          <div role="rowgroup" className="tl-sr">
            <div role="row">
              <span role="columnheader">{t('col.name')}</span>
              <span role="columnheader">{t('col.version')}</span>
              <span role="columnheader">{t('col.origin')}</span>
              <span role="columnheader" title={t('col.depsHint')}>{t('col.deps')}</span>
              <span role="columnheader">{t('col.mode')}</span>
              <span role="columnheader">{t('col.consistency')}</span>
              <span role="columnheader">{t('col.evals')}</span>
              <span role="columnheader">{t('col.digest')}</span>
              <span role="columnheader"></span>
            </div>
          </div>
          <div role="rowgroup">
            {rows.map((row) => {
              const bad = row.requiresUnreadable || row.requires.some((dep) => dep.issue !== null)
              const key = `${row.skillId}:${row.origin}`
              return (
                <div role="row" key={key} className={`tl-row skill-row${bad ? ' skill-row-bad' : ''}`} aria-label={`${row.skillId} ${originLabel(row.origin)}`}>
                  <span className="tl-row-icon"><Icon name="spark" /></span>
                  <div className="tl-row-main">
                    <div className="tl-row-title">
                      <span role="cell">{row.skillId}</span>
                      <span role="cell" className="tag">{row.semver}</span>
                      <span role="cell" className="tag">{originLabel(row.origin)}</span>
                    </div>
                    <div className="tl-row-desc skill-fields">
                      {field(t('col.deps'), row.requiresUnreadable ? <span className="skill-dep-bad">{t('deps.unreadable')}</span>
                        : row.requires.length === 0 ? t('deps.none') : row.requires.map((dep, index) => (
                          <span key={dep.id}>
                            {index > 0 ? ', ' : null}
                            <span className={dep.issue ? 'skill-dep-bad' : undefined}>{dep.id}</span>
                            {dep.issue && <span className="skill-dep-bad"> ({t(dep.issue === 'missing' ? 'dep.missing' : 'dep.ambiguous')})</span>}
                          </span>
                        )), t('col.depsHint'))}
                      {field(t('col.mode'), <span>{t('mode.manual')}</span>)}
                      {field(t('col.consistency'), <span className="tl-num">{row.consistency ? `${row.consistency.consistent}/${row.consistency.total}` : '—'}</span>)}
                      {field(t('col.evals'), <span>{t(row.evals === 'changed' ? 'evals.changed' : row.evals === 'same' ? 'evals.same' : 'evals.none')}</span>)}
                      {field(t('col.digest'), <span className="tl-mono">{row.digest8}</span>)}
                    </div>
                  </div>
                  <div role="cell" className="tl-row-side skill-actions">
                    {row.activations.length === 0 ? (
                      <Button type="button" size="sm" disabled>{t('action.activate')}</Button>
                    ) : row.activations.map((step) => (
                      <Button
                        key={step.side}
                        type="button"
                        size="sm"
                        disabled={busy !== null || stale}
                        onClick={() => activate(row, step)}
                      >
                        {t(step.side === 'body' ? 'action.activateBody' : step.side === 'evals' ? 'action.activateEvals' : 'action.activate')}
                      </Button>
                    ))}
                    {row.rollbackActivationId && (
                      <Button type="button" size="sm" variant="ghost" disabled={busy !== null || stale} onClick={() => rollback(row)}>
                        {t('action.rollback')}
                      </Button>
                    )}
                  </div>
                </div>
              )
            })}
          </div>
        </div>
      )}
    </ToolGroup>
  )
}
