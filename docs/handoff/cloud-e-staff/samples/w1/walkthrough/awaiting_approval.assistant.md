# 走查：待审批结果 × assistant 委托模式

场景：草稿已生成并交设计师，等待 Mali 批准；期间只读、无发布。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 + 「做个周末招生海报」+ 日期回复 | missing_facts 已清空 | awaiting_input → drafting | 模拟 |
| 2 | 模块 | Agent24 → iDoris（本机） | poster_draft 双语文案 | 请求号独立、loopback 回执、记录号入 model_calls | drafting | 实测（模拟网关） |
| 3 | 设计师 usr_SYN_designer | Agent24 | 接管 handoff.assistant_to | 产出带版本号的草稿（如 v1） | drafting | 未覆盖 |
| 4 | 模块 | 任务服务 | 提交审批 | state = awaiting_approval | awaiting_approval | 未覆盖 |
| 5 | Mali usr_SYN_mali | Agent24 审批视图 | 查看版本号、所用模型、费用、引用 | 只读可见，无发布或发送记录 | awaiting_approval | 未覆盖 |
| 6 | Mali | Agent24 | 退回修改 | 版本递增到 v2，返工计数 +1，audit 留记录 | awaiting_approval | 未覆盖 |
| 7 | 模块 | LINE | 催促店主确认最终版 | 无自动发布 | awaiting_approval | 模拟 |
