# 走查：已撤销结果 × assistant 委托模式

场景：任务进行中管理员取消任务（或成员被撤权、渠道解绑），撤销后重放被拒。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 + 「做个周末招生海报」+ 日期 | 任务创建，交设计师 | drafting | 模拟 |
| 2 | 模块 | Agent24 → iDoris（本机） | 第一次模型调用 | loopback 回执，记录号入 model_calls | drafting | 实测（模拟网关） |
| 3 | 管理员 | 企业控制台（未开发） | 取消 task_id | state = revoked；在途调用标记「是否可能已执行」 | revoked | 未覆盖 |
| 4 | 模块 | 定时/催办 | 停止跟进 | 定时停止；附着模块拿不到定时能力 | revoked | 未覆盖 |
| 5 | 模块 | 任务服务 | 查询交接记录 | handoff 与 audit 可查 | revoked | 未覆盖 |
| 6 | 店主 | LINE 重发同一条消息 | 同一 idempotency_key | 重放被拒，返回 revoked，不新建任务 | revoked | 未覆盖 |
