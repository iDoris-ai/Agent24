# 从 cloud 仓库移交的电子员工材料（待 Agent24 处理）

2026-12-17 移入。**状态：原样搬来，Agent24 这边还没有人看过、整理过，也没有任何代码引用它。**

## 为什么在这里

这些文件原来在私有仓库 iDoris-ai/cloud（快照 `30a41f2`）。作者 Jason 于 2026-12-17 决定：cloud 仓库只做 Pilothouse Cloud 的职能仓库（管理网页和账号服务），电子员工相关的任务契约、样例和草图属于 Agent24，先整体放进这一个目录，之后由 Agent24 统一处理。

搬的时候没有改内容，只是三个目录一起换了位置，相互之间的相对位置不变。

## 里面有什么

| 目录 | 内容 | 文件数 |
| --- | --- | ---: |
| `contracts/task/` | 任务单 v0.1（`estaff.task/0.1`）：JSON Schema、状态机说明、8 份正例、18 份反例、校验脚本 `validate.py` | 30 |
| `samples/w1/` | W1 走查用的合成样例：两个合成组织的品牌资料、一份海报需求、禁止披露测试词、8 份走查脚本、指标口径 | 15 |
| `sketches/w1/` | 三页静态线框草图（岗位卡、我的任务、审批），数据来自上面的 8 份正例 | 6 |

全部是合成数据（标识带 SYN），不含真实公司、人员、联系方式或报价。

## 怎么验证搬过来没坏

需要本机 Python 3、jsonschema 和 PyYAML。在仓库根目录运行：

```sh
python3 docs/handoff/cloud-e-staff/contracts/task/validate.py
```

搬入时的结果：schema 自检通过，正例 8/8 通过，反例 18/18 均只命中预期约束。

草图直接双击 `sketches/w1/*.html` 打开，纯静态，无外链、无构建。

## 已知的断链

这些文件里提到的下列文档**没有**搬到这里。它们是设计和规划讨论，按作者的决定移到了私有的研究仓库，不在本仓库：

- `docs/W1-PLAN.md`、`docs/w1/FIELD-CARRY.md`、`docs/w1/ID-MAP.md`
- `docs/E-STAFF.md`、`docs/products/Agent24.md`

文件里写的「在仓库根目录运行 `python3 contracts/task/validate.py`」是原仓库的路径，现在以上一节的命令为准。

## 留给 Agent24 决定的事

1. 任务单契约要不要成为 Agent24（或组织后台 Agent24 O）的正式契约；要的话放到哪里（例如 `protocol/` 或 `docs/specs/`），版本号怎么接。
2. `validate.py` 要不要进 CI。
3. 样例和草图是保留、改写还是删除。
4. 处理完后删掉这个 `handoff` 目录。

这些都还没有决定。在决定之前，这里的内容只是设计口径，真实服务行为未验证。
