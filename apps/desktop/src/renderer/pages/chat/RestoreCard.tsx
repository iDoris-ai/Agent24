// L6-F5: 「回到上一个版本」: the version the App found, restored only when the
// user clicks; the model is not asked.

import type { RestoreCardData } from './doc-version'
import { Icon } from '../../components/Icon'
import { Button } from '../../ui'

export function RestoreCard({ card, onRestore }: { card: RestoreCardData; onRestore?: () => void }) {
  return (
    <div role="group" aria-label="恢复版本" className="chat-card">
      <div className="chat-card-title"><Icon name="refresh" />恢复版本</div>
      {onRestore && <div className="chat-card-actions"><Button type="button" size="sm" onClick={onRestore}>恢复第 {card.from} 版</Button></div>}
    </div>
  )
}
