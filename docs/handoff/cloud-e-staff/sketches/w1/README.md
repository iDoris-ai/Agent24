# W1 线框草图：岗位卡、我的任务、审批

打开：双击 `role-card.html`、`my-tasks.html` 或 `approval.html`。纯静态，无外链、无构建，三页共用 `data.js` 和 `sketch.css`。
数据：`data.js` 的 `W1_TASKS` 来自 `contracts/task/examples/*.yaml` 的 8 个样例，逐字段一致。`W1_ROLE` 是样例里没有字段的岗位说明文字，来源见文件注释。全部为合成数据。
模拟：我的任务的筛选、岗位卡的委托模式切换、审批页的「批准」「退回」「重置模拟」只改页面显示，不写任何数据，刷新即恢复。
用途：对字段和流程，不是视觉设计稿。小字是任务单字段路径，「今天缺失」对应 `docs/W1-PLAN.md` 第 2 节。
