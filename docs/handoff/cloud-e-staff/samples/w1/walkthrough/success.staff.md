# 走查：成功结果 × staff 委托模式

场景：同上，但 delegation_mode = staff，由模块自己跟进、催办，Mali 批准后结束。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 att_SYN_01 + 「做个周末招生海报」 | 消息进入 bnd_SYN_A，按 provider_event_key 去重 | （任务未建） | 模拟 |
| 2 | 模块 svc_mint_SYN | LINE | 追问 event_date | missing_facts 清空，收到日期回复 | awaiting_input → drafting | 模拟 |
| 3 | 模块 svc_mint_SYN | 任务服务（未定归属） | delegation_mode = staff，handoff.staff_owner = svc_mint_SYN | 创建 task_id，组织身份由服务端从 bnd_SYN_A 推导 | drafting | 未覆盖 |
| 4 | 模块 svc_mint_SYN | Agent24 | knowledge_version = brand_SYN_A@v3 | 采用 v3 资料 | drafting | 未覆盖 |
| 5 | 模块 svc_mint_SYN | Agent24 → iDoris（本机） | 生成 poster_draft，langs [zh, th]，variants 3 | 请求号独立、重试复用、回执 loopback，记录号入 model_calls | drafting | 实测（模拟网关） |
| 6 | 模块 svc_mint_SYN | 定时跟进（设计） | 催办 Mali | 提醒记录进 audit；定时负载能力未实现 | awaiting_approval | 未覆盖 |
| 7 | Mali usr_SYN_mali | Agent24 审批视图 | 批准指定版本 | 状态 approved；批准绑定版本与用途 | awaiting_approval → approved | 未覆盖 |
| 8 | 模块 svc_mint_SYN | 重放同一条 LINE 消息 | 同一 idempotency_key | 幂等：无新任务、无新计量 | approved（不变） | 未覆盖 |
