# 走查：待审批结果 × staff 委托模式

场景：模块自己生成草稿并持续催办 Mali，退回后版本递增。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 + 原话 + 日期回复 | 任务创建，delegation_mode = staff | drafting | 模拟 |
| 2 | 模块 svc_mint_SYN | Agent24 → iDoris（本机） | 生成 poster_draft，variants 3 | loopback 回执，记录号入 model_calls，预算内（budget.cap 20 THB） | drafting | 实测（模拟网关） |
| 3 | 模块 | 任务服务 | 提交审批 | state = awaiting_approval；可见版本、模型、费用、引用 | awaiting_approval | 未覆盖 |
| 4 | 模块 | 定时跟进（设计） | 催办 usr_SYN_mali | 催办记录进 audit；定时负载能力未实现 | awaiting_approval | 未覆盖 |
| 5 | Mali usr_SYN_mali | Agent24 | 退回并批注 | 处理退回：版本 v1 → v2，返工计数 +1 | awaiting_approval | 未覆盖 |
| 6 | 模块 | Agent24 → iDoris（本机） | 按退回意见重新生成 | 新请求号，重试沿用幂等键 | awaiting_approval | 实测（模拟网关） |
| 7 | 模块 | LINE | 同步店主当前进度 | 无发布或发送记录 | awaiting_approval | 模拟 |
