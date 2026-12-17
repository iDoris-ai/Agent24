# 走查：已撤销结果 × staff 委托模式

场景：staff 路径下渠道解绑（bnd_SYN_A 解除），任务撤销，模块停止催办。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 + 原话 | 任务创建，delegation_mode = staff | drafting | 模拟 |
| 2 | 模块 svc_mint_SYN | Agent24 → iDoris（本机） | 生成草稿的模型调用 | loopback 回执，记录号入 model_calls | drafting | 实测（模拟网关） |
| 3 | 管理员 | 企业控制台（未开发） | 解绑 bnd_SYN_A | 渠道解绑触发撤销，state = revoked | revoked | 未覆盖 |
| 4 | 模块 | 定时跟进 | 停止催办 | 定时停止；在途调用标记「是否可能已执行」 | revoked | 未覆盖 |
| 5 | 模块 | 任务服务 | 查交接记录 | staff_owner 的跟进历史可查 | revoked | 未覆盖 |
| 6 | 任意重放 | LINE（已解绑） | 同一 provider_event_key | 重放事件被拒，不产生新任务或计量 | revoked | 未覆盖 |
