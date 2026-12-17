# 走查：拒绝结果 × assistant 委托模式

场景：任务引用已撤回的 brand_SYN_A@v2（或跨组织请求、超预算等任一拒绝条件），应拒绝且不自动换服务重试。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 店主 usr_SYN_shop_owner | LINE | 照片 + 「做个周末招生海报」 | 消息进入 bnd_SYN_A | （任务未建） | 模拟 |
| 2 | 模块 | 任务服务（未定归属） | knowledge_version 指向 brand_SYN_A@v2（已撤回） | 检出 v2 的 status = withdrawn | drafting | 未覆盖 |
| 3 | 模块 | 任务服务 | 拒绝原因码 = knowledge_withdrawn | state = rejected，带原因码；audit 记录原因 | rejected | 未覆盖 |
| 4 | 模块 | Agent24 → iDoris | 不应发起任何调用 | model_calls = []，无外发记录 | rejected | 未覆盖 |
| 5 | 模块 | LINE | 回复店主 | 明确告知资料版本已撤回，请走新版本流程；不自动换其他服务重试 | rejected | 模拟 |
| 6 | 模块 | 重放同一条消息 | 同一 idempotency_key | 幂等重放返回同一 rejected 任务，不新建任务 | rejected（不变） | 未覆盖 |
