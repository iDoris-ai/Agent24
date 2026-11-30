// F3「抽取结果」卡: each field, its value as the document writes it, and the
// pages it was read from; a click opens the page with the block highlighted.
// A field the extractor did not find says so; nothing is filled in for it.

import { useContext } from 'react'
import { CapabilitiesContext } from '../../capabilities/types'
import type { ExtractCardData } from '../documents/doc-extract'
import type { Source } from '../documents/doc-check'
import { focusDocument } from '../documents/doc-focus'
import { Icon } from '../../components/Icon'
import { Button } from '../../ui'

/** `onAnswer`: not an extraction after all; the model answers the same words. */
export function ExtractCard({ card, onAnswer, onSource }: { card: ExtractCardData; onAnswer?: () => void; onSource?: (s: Source) => void }) {
  const { open } = useContext(CapabilitiesContext)
  return (
    <div role="group" aria-label="抽取结果" className="chat-card">
      <div className="chat-card-title"><Icon name="doc" />抽取结果 · 《{card.title}》{card.converted ? '（按转换出的 PDF）' : ''}</div>
      <table className="extract-card-table">
        <thead>
          <tr><th>字段</th><th>值 · 出处</th></tr>
        </thead>
        <tbody>
          {card.rows.map((r) => (
            <tr key={r.name}>
              <td className="extract-card-name">{r.name}</td>
              <td>
                {r.found.length === 0 && <span className="extract-card-muted">文档里没找到</span>}
                {r.found.length > 1 && <div className="extract-card-muted">文档里有 {r.found.length} 种写法，未替你选：</div>}
                {r.found.map((f, i) => (
                  <div key={i} className="extract-card-value">
                    {f.value}
                    {f.sources.map((s, j) => (
                      <Button type="button" key={`${s.block_id}-${j}`} size="sm" variant="ghost" title={s.quote}
                        onClick={() => { if (onSource) onSource(s); else { focusDocument({ documentId: card.documentId, page: s.page, blockId: s.block_id }); open('documents', 'other') } }}>
                        {s.page !== undefined ? `${card.converted ? '转换后' : ''}第 ${s.page} 页` : '原文'}
                      </Button>
                    ))}
                  </div>
                ))}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {onAnswer && (
        <div className="chat-card-actions"><Button type="button" size="sm" variant="ghost" onClick={onAnswer}>不是要抽取？让助手回答</Button></div>
      )}
    </div>
  )
}
