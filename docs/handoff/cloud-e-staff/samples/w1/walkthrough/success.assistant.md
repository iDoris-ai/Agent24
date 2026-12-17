# 走查：成功结果 × assistant 委托模式

场景：合成培训机构 SYN-A 店主在 LINE 发活动照片和「做个周末招生海报」，日期补齐后，任务交给现有设计师推进，Mali 批准指定版本。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 att_SYN_01 + 「做个周末招生海报」 | 消息进入 bnd_SYN_A，按 provider_event_key 去重 | （任务未建） | 模拟 |
| 2 | Bot svc_mint_SYN | LINE | 追问 event_date | 收到店主回复「12 月 19 号周六下午两点到四点」 | awaiting_input → drafting | 模拟 |
| 3 | 岗位模块 | 任务服务（未定归属） | idempotency_key = line:bnd_SYN_A:whevt_SYN_01HXYZ | 创建 task_id，organization 由服务端从 binding 推导为 org_SYN_A | drafting | 未覆盖 |
| 4 | 岗位模块 | Agent24 | knowledge_version = brand_SYN_A@v3，reviewed_until 2027-01-31 有效 | 命中 v3 资料，v2 已撤回不被采用 | drafting | 未覆盖 |
| 5 | 岗位模块 | Agent24 → iDoris（本机） | deliverable.type = poster_draft，langs [zh, th] | 每次调用独立请求号，重试复用；回执为 loopback；记录号进 model_calls | drafting | 实测（模拟网关） |
| 6 | 设计师 usr_SYN_designer | Agent24 | handoff.assistant_to = usr_SYN_designer | 设计师接管，产出 3 版中泰文案草稿 | drafting | 未覆盖 |
| 7 | Mali usr_SYN_mali | Agent24 审批视图 | approver.publish = usr_SYN_mali，scope = 指定版本+指定用途 | 批准只对该版本生效；可见版本号、模型、费用、引用 | awaiting_approval → approved | 未覆盖 |
| 8 | 岗位模块 | 重放同一条 LINE 消息 | 同一 idempotency_key | 不产生新 task_id、新模型调用或新计量 | approved（不变） | 未覆盖 |
