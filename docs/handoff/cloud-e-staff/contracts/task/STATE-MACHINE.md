# Cloud 任务单 v0.1 状态机

批准只对当前版本和用途有效。退回产生新版本。拒绝和撤销都结束任务。
本契约只覆盖 LINE 周末招生海报。任务服务是逻辑职责，归属仓库和 Bot 运行位置未定。
下文是设计规则。真实渠道、身份鉴别、审批、调度、图像工具和结算均未验证。

## 状态迁移

起点表示尚未建单。活动态包括 `awaiting_input`、`drafting`、`awaiting_approval`。
任务服务按顺序追加 `audit[]`，同时更新快照。每行都写带时区的 `at`、`event`、已认证的 `actor`、目标状态 `to`、`version` 和说明 `note`。
上一行的 `to` 是本行起点。时间不得倒退。最后一行的 `to` 必须等于 `state`。

| 从 | 事件 | 到 | 谁能触发 | 前置条件 | 必须写的审计项或同步字段 |
| --- | --- | --- | --- | --- | --- |
| 起点 | received | awaiting_input | 任务服务 | 渠道已验签、去重，核对商户、品牌和渠道规格，缺日期 | 核对结果、分工、版本 1，`missing_facts` 含 event_date |
| awaiting_input | requested_date | awaiting_input | Mint 岗位模块 | 日期仍缺，允许在原会话追问 | 追问内容 |
| awaiting_input | date_provided | drafting | 渠道桥接代店主提交 | 同一绑定和任务，店主补齐日期 | 日期来源，填 `event_date`，清空缺项 |
| drafting | handed_off | drafting | Mint 岗位模块 | 仅 assistant，本版已成稿，尚未交接 | 交接内容，接收人见 `handoff.assistant_to` |
| drafting | submitted | awaiting_approval | 设计师或岗位模块 | 本版就绪，assistant 已交接 | 送审人、本版号、交付内容和调用明细 |
| awaiting_approval | reminded | awaiting_approval | 岗位模块 | 仅 staff，本版仍待审 | 催办对象和时间 |
| awaiting_approval | returned | drafting | 指定审批人 | 操作针对当前待审版 | 原版号、退回意见，快照版本和返工数各加一 |
| awaiting_approval | approved | approved | 指定审批人 | 版本和用途匹配，复核资料与预算通过 | `actor`、`version`、`purpose` 构成唯一批准记录 |
| 起点或活动态 | rejected | rejected | 任务服务 | 准入或复核失败 | 拒绝依据和顶层 `reason_code`，保留已发生的费用 |
| 活动态 | revoked | revoked | 任务服务 | 成员或岗位撤权、渠道解绑、管理员取消 | 顶层 `revocation_source`、交接情况、`follow_up_stopped: true` 和在途标记 |

```mermaid
stateDiagram-v2
    [*] --> awaiting_input : received
    [*] --> rejected : rejected
    awaiting_input --> awaiting_input : requested_date
    awaiting_input --> drafting : date_provided
    drafting --> drafting : handed_off
    drafting --> awaiting_approval : submitted
    awaiting_approval --> awaiting_approval : reminded
    awaiting_approval --> drafting : returned
    awaiting_approval --> approved : approved
    awaiting_input --> rejected : rejected
    drafting --> rejected : rejected
    awaiting_approval --> rejected : rejected
    awaiting_input --> revoked : revoked
    drafting --> revoked : revoked
    awaiting_approval --> revoked : revoked
    approved --> [*]
    rejected --> [*]
    revoked --> [*]
```

## 推进和审批

- **assistant** 由 `handoff.assistant_to` 指定的设计师推进。Mint 追问日期、出稿，每版交接一次。设计师接稿后送审，退回后由设计师组织修改。模块不自行催办。
- **staff** 由 `handoff.staff_owner` 持续跟进，必须等于 `role.executor`。模块送审、催办、处理退回并再次送审。审批权始终归 `approver.publish`。
- **版本** 从 1 开始。`returned.version` 记录被退回的版本。退回立即使旧稿失去送审资格，清空当前稿内容，保留历史审计和调用。新版本等于 `rework_count + 1`。同版的 `variants` 表示文案候选数。
- **成稿** 需有本版已完成的本机调用、当前品牌版本引用、中泰文案和待核项。素材和工具获准后才能出图。`poster_draft` 的 `layout_ref` 指向版面图，引用须含原照片。无图像能力时显式写 `copy_only` 和 `not_available`，不附版面图。`pending` 不能送审。
- **复核** 送审和批准当日均不得晚于 `reviewed_until`，按曼谷日期计算。服务端还需复核资料未撤回、无冲突。拒绝时停止调用和外发，不切换服务重试。
- **授权** 审批记录中的版本和用途必须等于 `deliverable.version` 和 `deliverable.purpose`。用途区分 LINE 招生和店内招生。审批不触发外发。模型调用、对外发送、发布和训练分别授权，待审时不得发送或发布交付物。

## 幂等、计量与撤销

1. 渠道桥接验签后提供首条消息的 `channel`、`binding_id`、`platform_event_id`。任务服务按此顺序用英文冒号拼接幂等键。例为 `line:bnd_SYN_A:whevt_SYN_01HXYZ`。不用桥接内部的 `event_id`。
2. 任务服务原子登记键和 `task_id`。同键同内容重投，复核权限后返回原任务和当前状态。包括已批准和已拒绝的任务。不得重复追加事件、触发调用或计量。同键不同内容拒绝。补日期等后续消息按自己的平台事件号去重，关联原任务，保留首条消息的键。
3. 每次逻辑调用独占一条 `model_calls[]`。重试复用 `request_id`，只增加 `attempt`。返工新开请求。非空 `idoris_record_id` 不得重复。仅允许 `local_only`。每条 `served_by` 必须是 `loopback`，不得把远端代理当作本机。
4. 在途行仅记录已知本机路由的请求。记录号可空，用量和费用均为 `null`，来源为 `pending`。完成后必须有记录号和回执。至少有一条完成回执时 `attested` 才为 `loopback`，否则为 `null`。样例中的网关回执及在途路由信息均为合成，实际可用字段未验证。
5. `budget.spent` 只累加已确认的模型费，每个请求计一次。THB 金额最多两位小数。主机租约和软件许可不计入。预计超额在调用前拒绝，未知费用不作零费用结算。
6. 撤销时停止跟进，撤回任务的工具和模型权限，保留交接记录。逐条标记在途调用的 `may_have_executed`。不能排除执行时写 `true`，确认未执行才写 `false`。迟到回执仅供对账。
7. **撤销优先于普通去重返回。** 保留原键的撤销记录。撤销后拒绝原事件重放、补充消息、旧审批和定时回调。不恢复任务、不新建任务、不追加状态事件、不重复计量。解绑后不得向原渠道披露任务内容。

## 字段归属

任务单是服务端快照。客户端只能提交业务请求。表中“是”表示必须由可信服务生成或推导。客户端伪造服务字段时拒绝写入。渠道桥接和聊天进程没有管理员权限。

| 顶层字段 | 谁写 | 仅服务端推导 | 客户端传入时如何处理 |
| --- | --- | --- | --- |
| schema_version | 任务服务 | 是 | 检查兼容性，服务写固定值 |
| task_id | 任务服务 | 是 | 续办只作查找条件，校验归属 |
| idempotency_key | 任务服务 | 是 | 从已验签信封重算 |
| organization | 任务服务 | 是 | 按绑定推导，跨组织拒绝 |
| project | 任务服务 | 是 | 仅作选择意向，核对组织和成员权限 |
| role | 任务服务 | 是 | 校验岗位授权，解析执行身份 |
| delegation_mode | 任务服务 | 否 | 接受获准的委托选择，不据此扩大权限 |
| source | 渠道桥接 | 部分 | 只接收照片和文字，信封标识取自已验签事件 |
| knowledge_version | 任务服务 | 是 | 从本组织已核准资料解析，拒绝失效引用 |
| deliverable | 岗位模块、任务服务 | 部分 | 模块提交内容和用途，服务核对引用并管理版本与返工数 |
| event_date | 渠道桥接、任务服务 | 否 | 接受经身份核对的日期答复 |
| missing_facts | 任务服务 | 是 | 按已确认的事实重算 |
| processing_location | 任务服务、模型网关 | 是 | 策略给出限制，网关回执提供证明，拒绝越权远程请求 |
| budget | 任务服务、模型网关 | 是 | 额度和资金来源取自组织策略，付款方取自凭证绑定，实耗按回执汇总 |
| approver | 任务服务 | 是 | 从组织审批规则选定，不接受自封审批人 |
| handoff | 任务服务 | 是 | 校验接手人资格，按模式只写一个责任方 |
| state | 任务服务 | 是 | 只受理事件，按迁移表推进 |
| reason_code | 任务服务 | 是 | 由失败的策略检查生成，仅拒绝时写 |
| revocation_source | 任务服务 | 是 | 验证撤权、解绑或管理员取消事件，仅撤销时写 |
| model_calls | 岗位模块、模型网关、任务服务 | 是 | 执行端分配请求号，网关提供回执，服务核对去重，拒收客户端账单 |
| audit | 任务服务、审批人 | 部分 | 审批人提交版本、用途或退回意见，服务核验身份、加时间并追加，拒绝整段覆写 |
