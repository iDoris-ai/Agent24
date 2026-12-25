// 方舟 Ark 专页：能力中心「知识」组的入口。卡片本体见 ArkCard，
// 外观复用 ModulesManager 的 PageHeader / ToolGroup 与 tools.css 的 tl-* 类。

import { useT } from '../../i18n'
import { capabilitiesMessages } from '../../capabilities/capabilities.i18n'
import { PageHeader } from '../../ui'
import { ToolGroup } from '../toolParts'
import { ArkCard } from './ArkCard'

export default function ArkPage() {
  const c = useT(capabilitiesMessages)
  return (
    <div className="content tl-page">
      <PageHeader title={c('ark.name')} subtitle={c('ark.description')} />
      <ToolGroup title={c('ark.name')}>
        <ArkCard />
      </ToolGroup>
    </div>
  )
}
