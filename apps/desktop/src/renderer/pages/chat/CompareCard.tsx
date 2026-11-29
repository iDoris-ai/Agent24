// L6-S05: the summary of a comparison, a line per change; a click opens the
// comparison view on the documents page at that change. The lines are the
// module's facts written by the App (doc-compare.ts), not the model's.

import { useContext } from 'react'
import { CapabilitiesContext } from '../../capabilities/types'
import { openCompare } from '../documents/doc-focus'
import type { CompareCardData } from './doc-compare'
import { Icon } from '../../components/Icon'
import { Button } from '../../ui'

export function CompareCard({ card }: { card: CompareCardData }) {
  const { open } = useContext(CapabilitiesContext)
  const go = (focusId?: string) => { openCompare({ left: card.left, right: card.right, ...(focusId ? { focusId } : {}) }); open('documents', 'other') }
  return (
    <div role="group" aria-label="文档对比" className="chat-card">
      <div className="chat-card-title"><Icon name="copy" />文档对比</div>
      <div className="chat-card-actions">
        {card.lines.map((l) => (
          <Button type="button" key={l.id} size="sm" variant="ghost" className="chat-card-wrap" onClick={() => go(l.id)}>{l.text}</Button>
        ))}
        <Button type="button" size="sm" onClick={() => go()}>打开对比视图</Button>
      </div>
    </div>
  )
}
