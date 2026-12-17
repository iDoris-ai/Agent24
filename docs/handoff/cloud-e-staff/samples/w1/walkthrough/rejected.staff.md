# 走查：拒绝结果 × staff 委托模式

场景：跨组织请求（合成烘焙教室 SYN-B 的绑定误发到合成培训机构 SYN-A 的模块），应拒绝。全部为合成数据。
字段名对齐 W1-PLAN 第 3 节任务单 YAML。W1 标注：今天只有「Agent24 本机模型调用、幂等、loopback 回执」是实测过的。

| 步骤 | 操作人 | 界面/渠道 | 输入 | 期望看到 | 任务单状态 | W1 标注 |
| --- | --- | --- | --- | --- | --- | --- |
| 1 |某发送者 | LINE（bnd_SYN_B） | 一条发错渠道的海报需求 | provider_event_key 落在 bnd_SYN_B | （任务未建） | 模拟 |
| 2 | 模块 svc_mint_SYN | 任务服务（未定归属） | organization 由服务端从 bnd_SYN_B 推导为 org_SYN_B，与模块服务的 org_SYN_A 不符 | 触发跨组织判定 | drafting | 未覆盖 |
| 3 | 模块 | 任务服务 | 原因码 = cross_organization | state = rejected；禁止披露测试词 ZX-SYN-A 系列不得出现在任何回复里 | rejected | 未覆盖 |
| 4 | 模块 | Agent24 → iDoris | 不应发起调用 | model_calls = []，无外发 | rejected | 未覆盖 |
| 5 | 模块 | LINE（bnd_SYN_B） | 拒绝回复 | 告知渠道绑定不匹配，不泄露合成培训机构 SYN-A 任何内部资料 | rejected | 模拟 |
| 6 | 模块 | 重放 | 同一 idempotency_key | 幂等：同一 rejected 结果，不新建任务或计量 | rejected（不变） | 未覆盖 |
