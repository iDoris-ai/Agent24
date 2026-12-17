# Cloud 任务单 v0.1

本目录用于离线走查 LINE 周末招生海报。全部样例均为 SYN 合成数据。
- `task.schema.json` 定义 Draft 2020-12 结构、格式和条件约束。
- `STATE-MACHINE.md` 说明迁移、委托、重放、撤销和字段归属。
- `examples/` 收录四种结果各两种模式。文件名中的 success 对应 approved。
- `invalid/` 每份只破坏一条规则。首行写 `# 预期 规则@/字段路径 中文说明`。
- `validate.py` 先验结构，再核对状态路径、审批、引用、幂等键和计量。

在仓库根目录运行，使用本机 Python 3、jsonschema 和 PyYAML。

```sh
python3 contracts/task/validate.py
```

退出码 0 表示正例全部通过，反例逐份只命中预期规则。任何不符均返回非零。
校验只读本目录。真实服务行为未验证。
