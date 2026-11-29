// L6-F2: several documents answer to the name a delete turn gave. Each is
// listed as the library has it (title, import time, pages), never by id; the
// one picked is deleted through the usual approval card.

import { Icon } from '../../components/Icon'
import { Button } from '../../ui'
import type { DeleteCandidate } from './delete-target'

export function DeleteChoice({ candidates, onPick }: { candidates: DeleteCandidate[]; onPick?: (c: DeleteCandidate, n: number) => void }) {
  return (
    <div role="group" aria-label="选择要删除的文档" className="chat-card">
      <div className="chat-card-title"><Icon name="trash" />选择要删除的文档</div>
      <div className="chat-card-rows">
        {candidates.map((c, i) => (
          <div key={c.id} className="chat-card-row">
            <span className="chat-card-row-main">
              <span className="chat-card-row-title">{i + 1}. 《{c.title}》</span>
              <span className="chat-card-row-desc">导入于 {c.importedAt}{c.pages !== null ? ` · 共 ${c.pages} 页` : ''}</span>
            </span>
            {onPick && <Button type="button" size="sm" variant="danger" onClick={() => onPick(c, i + 1)}>删除这一份</Button>}
          </div>
        ))}
      </div>
    </div>
  )
}
