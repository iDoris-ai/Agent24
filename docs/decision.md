# 决策记录（Decision Log）

索引：[架构总入口](architecture/README.md)・[ADR 索引](adr/README.md)

> 本文档记录 Agent24 框架设计中所有关键决策的论证过程、备选方案、决策依据。
> 格式参考 ADR (Architecture Decision Records)，按时间倒序追加，已采纳的决策不删除（仅在被推翻时标注 Superseded）。
> 维护者：jhfnetboy + Claude Code | 起始日期：2026-04-27

---

## ADR-001：从 xiaoheishu/desktop 借鉴而非从零开发

**日期**：2026-04-27
**状态**：⛔ 废弃（从未实现通用抽取。原：✅ 采纳。`vendor/xiaoheishu` 的 gitlink 仍在（`git ls-files -s vendor/xiaoheishu` 为 160000），`README.md:277` 仍把它当参考引入的子模块，但没有任何代码按本 ADR 抽出通用部分，`apps/` 里零引用，desktop 是独立实现。2026-11-04 订正）

### 背景

需要一个跨平台（mac/win）的 Electron 桌面应用承载 Agent24 能力。备选方案：
- A. 从零设计 Electron 应用
- B. 从 xiaoheishu/desktop 借鉴
- C. fork 某个开源 desktop agent 框架（如 Open Interpreter desktop）

### 论证

**已勘察 xiaoheishu/desktop（`/Users/jason/Dev/mycelium/blog/submodules/xiaoheishu/desktop`）**：
- Electron 30 + Vite + React 18 + TypeScript（成熟主流栈）
- `node-llama-cpp` 已集成本地 LLM，含模型自动下载、HF endpoint 检测、硬件推荐
- `better-sqlite3` 本地存储
- 干净的 IPC 模块化架构（`electron/ipc/{posts,publish}.ts`）
- 安全的 `localfile://` protocol handler
- Playwright 浏览器自动化（虽然是 xiaohongshu 专用，但架构通用）

放弃 A 的理由：上述技术决策都已经验证过，重做没意义。
放弃 C 的理由：第三方 desktop agent 框架（如 Letta Desktop、AnythingLLM）的核心都是封闭的 chat UI，扩展困难；xiaoheishu 的代码量小、可读性高、无第三方依赖陷阱。

### 决策

**B**。把 xiaoheishu 作为 git submodule 引入 `vendor/xiaoheishu`，提取通用部分到 Agent24 主目录，xiaoheishu 自有功能（小红书发布等）后续抽离为独立 npm 包。

---

## ADR-002：从"裁剪"改为"模块化适配层"

**日期**：2026-04-27
**状态**：✅ 采纳（已修正初版方案）

### 背景

最初我（Claude）的设计方案是"裁掉 xiaoheishu 的特定场景代码（小红书发布）"。用户立刻反对：

> "我有一点疑问，就是第一为什么要裁掉原来的一些呃能力。…… 我希望这个 desktop 是一个融合的 desktop 不应该去裁掉原来的能力。换句话说，或者它是一个模块加载的方式。…… 这样的话，我们的框架就跟能力是解耦的，跟 AI 模型也是解耦的，框架只做的核心的迭代。"

### 论证

"裁剪"假设了"我们要做一个新应用"。但用户的真实诉求是"做一个壳，让能力按需加载"——这本质上是平台思维 vs 应用思维。

**裁剪方案的问题**：
- 一旦裁掉，xiaoheishu 后续的更新就再也合不回来
- 框架和场景紧耦合，每加一个新场景（公众号、Twitter）都要改框架本体
- 没法支持"用户自己开发模块"

**模块化方案的优势**：
- 框架只做内核演进（Electron 壳、IPC、AI Layer、Memory Layer）
- 能力变成可插拔的 npm 包，按需 install/uninstall
- xiaoheishu 完成自身调试后，自家功能也成为模块（`@auraaihq/publish-xiaohongshu`），其他人能直接复用

### 决策

**模块化适配层**：内核 + 三层模块（Base/Community/Personal），所有能力都是可插拔模块。

---

## ADR-003：模块按"服务对象"分三层（Base/Community/Personal）

**日期**：2026-04-27
**状态**：✅ 采纳

### 背景

需要给模块分类，备选维度：
- A. 按功能分：发布 / 抓取 / 处理 / 通信 / 身份 ……
- B. 按服务对象分：基础设施 / 社区 / 个人
- C. 按运行时状态分：内核内嵌 / 后台守护 / 按需触发

### 论证

**功能分类（A）的缺点**：
- 维度太多且会膨胀，分到第二第三层就糊
- 一个功能（如"发布"）可能既服务个人也服务社区，归类困难

**服务对象分类（B）的优势**：
- 对应 Mycelium Protocol 的"个人 / 社区 / 城市"三层服务对象（详见 `Brood/protocol/MISSION.md`）
- 清晰映射到我们的产品定位："为个人服务，以社区为协作单位"
- 用户决策路径直观："我要装这个模块吗？" → "它服务于谁？"

**运行时状态分类（C）**：作为正交维度，每个模块自己声明（如 `runtime: "daemon" | "lazy" | "embedded"`），不作为分类轴。

### 决策

主分类用 B，每个模块用前缀编码：
- 基础模块：`module-*`（identity, wallet, comm, storage, shared-memory）
- 社区模块：直接命名（cos72, myshop, mytask, myvote）
- 个人模块：按子类前缀（publish-*, scrape-*, idoris-*）

---

## ADR-004：cos72 包含 myshop / mytask / myvote 三个核心子模块

**日期**：2026-04-27
**状态**：✅ 采纳（用户明确指定）

### 背景

我最初提议社区层包含"cos72 + governance + team-comm"三个模块。用户修正：

> "cos72 它包含三个基础模块……第一个是 myshop 是做积分兑换的，第二个是 mytask 是完成任务获得积分的。第三是 myvote 是投票的。"

### 论证

**用户的分法符合"完整闭环"**：
- mytask（创造价值，得积分）
- myshop（消费积分，换价值）
- myvote（治理决策，影响规则）

这三个模块构成最小可运转的"社区经济+治理"闭环，缺一不可。比起抽象的"governance"更具体落地。

### 决策

社区模块层包含 4 个：cos72（伞包，依赖 myshop/mytask/myvote）+ communication（复用 base 层的 agent-speaker）+ shared-memory。后续按需扩展。

---

## ADR-005：iDoris-SDK 不收纳 publishers，每个 publisher 独立 npm 包

**日期**：2026-04-27
**状态**：⛔ 废弃（原：✅ 采纳。本仓从未实现，`publish-*` 零命中；方向已被 ADR-026 的内核/模块边界取代。2026-11-04 订正）

### 背景

用户设想："小黑书完成调试后打包为 npm 包到 iDoris-SDK（是这个思路吧）。"

我反对了这个收纳思路。

### 论证

**iDoris-SDK 已有特定职责**：是微信桥接 SDK（前 `MushroomDAO/Agent-WeChat-SDK`），定位是"把任意 Agent 接入个人微信号"。

**混进去的问题**：
1. 职责混淆——"内容发布到各平台" ≠ "微信桥接"
2. 文档/版本/issue 全乱
3. 消费方困惑——只想用微信能力的开发者被迫面对一堆 publisher 包

**正确做法**：每个发布平台独立 npm 包，统一在 `@auraaihq/*` scope 下，命名 `@auraaihq/publish-{platform}`。

### 决策

- iDoris-SDK 保持原职责（微信桥接）
- xiaoheishu 中的 xiaohongshu publisher 抽离为 `@auraaihq/publish-xiaohongshu`
- 所有发布器统一前缀 `publish-`，所有抓取器 `scrape-`

---

## ADR-006：npm scope 用 `@auraaihq`

**日期**：2026-04-27
**状态**：⚠️ 部分被替代（范围收缩。原：✅ 采纳。本仓自有包名已是 `@agent24/*`（private，`packages/*/package.json:2`），但 `@auraaihq` scope 仍在用，例如 `@auraaihq/boxlite-client`（ADR-026 §6 标「继续」）和 `packages/node-daemon/src/module-discovery.ts:26` 的 scope 常量。没有单独的取代者。2026-11-04 订正）

### 备选

- `@auraai`：和组织名贴近，发音简短
- `@a24`：超短，跟 Agent24 一致
- `@auraaihq`：和 GitHub 组织 `AuraAIHQ` 一致，npm 上已注册

### 论证

- `@auraai` 在 npm 上没注册，临时改去注册可能与 GitHub 组织名脱节
- `@a24` 太晦涩，外部新用户看不懂
- `@auraaihq` 已在 https://www.npmjs.com/settings/auraaihq/packages 注册

### 决策

**`@auraaihq`**。所有包名 `@auraaihq/{name}`。

---

## ADR-007：混合 Monorepo 策略（pnpm workspace + 按"未来可拆"边界组织目录）

**日期**：2026-04-27
**状态**：✅ 采纳

### 备选

- A. 纯 monorepo：所有包在一个仓库，CI 统一
- B. 纯 multi-repo：每个包一个仓库
- C. 混合：单 repo 但目录结构按可拆分边界组织

### 论证

**纯 monorepo 问题**：
- 想要拆出去时（某个 publisher 由社区独立维护），改造成本高
- issue tracker 容易拥堵

**纯 multi-repo 问题**：
- 早期跨包 PR 协调成本极高
- 几十个包的 release 全手动协调，痛
- 内核迭代快时，每次都要发多个 repo 的版本

**混合方案 C 的关键性质**：
| 性质 | 实现 |
|------|------|
| 包名稳定 | `@auraaihq/publish-blog` 不论在 mono 还是拆出去都是这个名字 |
| 每子目录是完整包 | 自带 package.json + 版本号 + tests |
| workspace 协议 | 内部依赖 `"workspace:*"`，发布时自动转版本号 |
| CI 仅构建变更子树 | 用 turbo/nx/changesets |
| 拆分工具成熟 | `git filter-repo --path X --to-subdirectory-filter -` 一行命令出独立 repo |

### 决策

**混合 monorepo**。仓库 `AuraAIHQ/auraai-packages`，目录按"高耦合内核 / 低耦合扩展"分：
- `packages/`：内核 + AI 适配 + memory + base modules（紧耦合）
- `publishers/`、`scrapers/`、`idoris/`：扩展模块（低耦合，未来易拆）

**何时拆**：当某子目录满足「独立 maintainer 团队 / release cycle 严重不一致 / License 必须不同 / 拥堵到拖累 mono」中的任一条件。**半年内不拆**，先验证 mono 够不够用。

---

## ADR-008：模型包不存权重，只放 metadata

**日期**：2026-04-27
**状态**：⛔ 废弃（原：✅ 采纳。本仓从未实现，没有 `@auraaihq/models-*`；模型选型已归 iDoris，见 ADR-036。2026-11-04 订正）

### 背景

`@auraaihq/models-vision` 这种包要不要把模型权重一起发到 npm？

### 数据

| 模型 | FP16 | Q4 量化 |
|------|------|---------|
| LLaVA-1.5-7B | ~14 GB | ~4 GB |
| Qwen2-VL-7B | ~16 GB | ~4.5 GB |
| MiniCPM-V-2.6 | ~8 GB | ~2.5 GB |
| Whisper-large-v3 | ~3 GB | ~1.5 GB |

### 论证

**npm 限制**：单文件 >100MB 困难，要走 LFS-like 方案，复杂度高
**包大小**：放权重 → 几 GB；不放 → 几 KB
**更新成本**：放权重 → 改一个字段要重传几 GB；不放 → 几行 metadata 改完即发
**离线场景**：不放权重时第一次需要联网下载，下载后永久离线（不是真问题）
**xiaoheishu 现有做法**：`electron/ai.ts` 已经实现了"按需下载到 userData"的完整流程，可直接复用

### 决策

**不存权重**。`@auraaihq/models-*` 包只有：
- 模型 ID
- HuggingFace URL（含镜像 fallback）
- 文件大小、SHA256
- 硬件需求（最小内存、推荐 GPU）
- 推荐量化等级

权重通过 `node-llama-cpp` + HF API 运行时下载到用户 `~/Library/Application Support/{App}/models/`。

---

## ADR-009：SkillBank 与 Evolver 是互补的两个独立包，不合并

**日期**：2026-04-27
**状态**：⛔ 废弃（原：✅ 采纳。本仓从未实现；技能方向由 [ADR-040](adr/ADR-040-skill-contract-v1.md) 重新定义。2026-11-04 订正）

### 背景

用户问："skill-bank 和 evolver 这俩是啥关系，是不同风格的还是互补的？"

### 论证

它们解决"自进化循环"中的不同两半：

| 维度 | SkillBank（SkillRL）| Evolver（SkillClaw）|
|------|---------------------|---------------------|
| 类比 | 图书馆 | 编辑部 |
| 路径 | hot path（每任务）| cold path（周期性）|
| 输入 | 当前任务 context | 历史 ATIF 轨迹 |
| 输出 | 检索出的 top-K skills | 新/refined SKILL.md |
| 优化 | 检索准确率 + 延迟 | skill 质量 + 覆盖率 |

**为什么必须分开**：
1. 关注点分离——检索算法和生产算法独立演化
2. 频次差几个数量级——一个每秒，一个每天
3. 故障隔离——Evolver 挂掉不影响 agent 用现有 skills
4. 可独立替换——换检索引擎不影响 evolver

合并的话内部还是这两个子系统，对外 API 还是分两组，徒增包间依赖。

### 决策

**两个独立包**：`@auraaihq/skill-bank` + `@auraaihq/evolver`，evolver 输出写入 SkillBank 的 storage，agent 检索时读 SkillBank。

---

## ADR-010：先做参考实现 + 渐进提取，不一开始就定接口

**日期**：2026-04-27
**状态**：✅ 采纳

### 背景

用户说："我希望整个结构先讨论，确认清楚，然后再去更新我们的里程碑啊相关的。"

### 论证

接口规格的成熟度依赖于至少 2-3 个真实模块的实现经验。过早冻结接口 = 后期大量 breaking change。

**正确路径**：
1. 内核裸跑（M0-M1 早期）
2. 从 xiaoheishu 提取 1-2 个模块作为参考实现（M1）
3. 总结共性，定 v0.1 接口规格（M1 末）
4. 再加 3-5 个模块（M2），可能需要小调整
5. v1.0 接口规格冻结（M3+）

### 决策

M0 阶段**不写接口**，先：
- 决策记录（本文档）
- 结构图 + 模块清单（PLAN.md）
- 仓库与 npm scope 初始化
- 跟 xiaoheishu 提取的边界划分

接口设计延迟到 M1 中后期。

---

## ADR-011：跨切关注点初步规划

**日期**：2026-04-27
**状态**：✅ 采纳（M1+ 细化）

### 决策清单

| 维度 | 起步策略（M1）| 长期目标（M3+）|
|------|-------------|--------------|
| 模块发现 | 仅内置 npm 包 | + Git URL + IPFS hash |
| 模块信任 | 仅核数字签名校验 | + AirAccount 签发 + 沙箱 |
| 模块权限 | 加载时静态声明 | 首次启用时动态授权 UI |
| 模块配置 | YAML/JSON | UI 自动从 schema 生成表单 |
| 模块状态 | Memory Layer 隔离命名空间 | + 加密 + 跨设备同步 |
| 模块版本 | semver | + 自动更新 + rollback |
| 模块通信 | 事件总线（不直接调用）| + actor model |

---

## ADR-012：iDoris-SDK 不合并进 @auraaihq/sdk

**日期**：2026-04-27
**状态**：⛔ 被替代（原：✅ 采纳。取代者：ADR-013，它改为把 iDoris-SDK 合并进 auraai-packages；而 ADR-013 本身已因 ADR-026 §6 废弃。2026-11-04 订正）

### 背景

用户问："iDoris-SDK 要不要把它纳入到我的 Agent24 这个 SDK 里边呢？换句话说，我们只要 1 个 SDK 就行。"

### 论证

iDoris-SDK 与 `@auraaihq/sdk` 是两个不同维度的"SDK"，受众和职责都不同：

| 维度 | iDoris-SDK | @auraaihq/sdk |
|------|------------|---------------|
| 受众 | 任何想把 Agent 接入微信的人 | 开发 Agent24 模块的人 |
| 职责 | WeChat 协议适配（iLink ↔ Agent 接口）| 框架开发者 API（types/hooks）|
| 依赖 | wechat-agent-bridge（第三方）| 应零运行时依赖 |
| 场景 | 可独立运行（Mac mini 24/7）| 必须在 desktop 框架内 |
| Release | 跟随腾讯 iLink 协议（外驱）| 跟随我们框架（内驱）|
| 现有消费 | simple-agent 已用 `@agent-wechat/core` | 暂无 |

### 合并的代价

1. 破坏 simple-agent 等现有消费方——它们被迫依赖整个 desktop 框架
2. 绑定第三方依赖——`@auraaihq/sdk` 被迫依赖 wechat-agent-bridge，污染所有 module 开发者的依赖树
3. 限制 iDoris-SDK 复用范围——本来能服务整个 AuraAI 生态（甚至外部），合并后仅服务 desktop

### 类比

`axios`（HTTP 协议库）vs `@tanstack/react-query`（React 集成层）——不合并。
- axios 任何 JS 环境都能用
- react-query 仅 React 应用用

### 决策

**不合并**。iDoris-SDK 保持独立。在 Agent24 中的集成路径：

```
iDoris-SDK (@agent-wechat/core)        ← 协议层 SDK，独立存在
    ↓ 被使用 by
@auraaihq/module-wechat                ← 适配模块（"消费者"）
    ↓ 实现
@auraaihq/sdk 的 Module 接口            ← 框架 SDK
```

这样 iDoris-SDK 服务多受众（simple-agent + 我们 + 任何 third party），`@auraaihq/sdk` 保持纯净。

---

## ADR-013：iDoris-SDK 合并进 auraai-packages monorepo（M2 执行）

**日期**：2026-04-27
**状态**：✅ 采纳（修正 ADR-012 的回答范围）；⛔ 2026-11-04 订正：废弃（方向被 ADR-026 §6 放弃，ADR-016P 的消费方案收缩）

### 背景

ADR-012 答的是"iDoris-SDK 合并进 `@auraaihq/sdk` 单个包"——这个不行（不同受众、不同依赖）。

但用户后续问的是另一个问题："iDoris-SDK 合并进 `@auraaihq` scope（即 auraai-packages monorepo）"。这两件事不一样。

### 论证

合并到 monorepo 与合并到单个 SDK 包的区别：

| 维度 | 合并进单个 SDK 包（ADR-012 拒绝）| 合并进 monorepo（本 ADR 接受）|
|------|------------------------------|---------------------------|
| 包名 | 强制改名 `@auraaihq/sdk` | 改为 `@auraaihq/wechat-bridge`（独立包）|
| 受众 | 被迫只服务 desktop 模块开发者 | 仍可服务任何 Agent 作者 |
| 依赖 | 污染 SDK 依赖树 | 隔离在自己包里 |
| 与 ADR-007 兼容 | ❌ | ✅（混合 monorepo 设计就支持低耦合包并存）|

合并到 monorepo 实际是 ADR-007 的应用场景——`communication/` 子目录正好对应"低耦合、未来易拆"的扩展模块。

### 决策

**M2 阶段执行**：
- iDoris-SDK 代码迁入 `auraai-packages/communication/wechat-bridge/`
- npm 包改名 `@agent-wechat/core` → `@auraaihq/wechat-bridge`
- 老包 deprecate（保留发布历史，README 指向新包）
- simple-agent 同步升级依赖
- AuraAIHQ/iDoris-SDK 仓库归档（README 指向新位置）

**为什么 M2**：M2 时机做 module-wechat 集成，连同协议层一起搬干净，避免来回改。

---

## ADR-014：Agent24 在 M3 后被 @auraaihq/skills-* + skill-bank + evolver 替代

**日期**：2026-04-27
**状态**：⛔ 被替代（事实取代；原：✅ 采纳（M3 执行）。本仓就是 Agent24 主产品，正文里的 `skills/`、`hooks/`、`install.sh` 都不存在。取代者：ADR-026 Rust Core 与 ADR-037。2026-11-04 订正）

### 背景

用户指出：Agent24 实质是 4 个 SKILL.md + agent-config.yaml + install.sh + 2 个 hook，没有独立运行时。一旦 `@auraaihq/skill-bank` + `@auraaihq/evolver` + `@auraaihq/skills-*` 包落地，Agent24 作为独立 repo 就成了冗余。

### 拆解

| Agent24 当前内容 | M3 后位置 |
|----------------|----------|
| `skills/evolve/SKILL.md` | `@auraaihq/skills-evolve` |
| `skills/evaluate/SKILL.md` | `@auraaihq/skills-evaluate` |
| `skills/setup/SKILL.md` | `@auraaihq/skills-setup` |
| `skills/org-sync/SKILL.md` | `@auraaihq/skills-org-sync` |
| `agent-config.yaml` | `@auraaihq/skills-evolve` 默认 config |
| `install.sh` | `@auraaihq/cli install <skill>` |
| `hooks/*.sh` | 各 skill 包自带 |

### Agent24 与 skill-bank/evolver 的关系（修正）

不是"替代"是"承接"：
- `@auraaihq/skills-*` = 静态内容（初始 skill markdown）
- `@auraaihq/skill-bank` = 运行时存储+检索容器
- `@auraaihq/evolver` = 进化引擎，扫 archive 写新 skill 到 skill-bank

Agent24 是 skill-bank 的**初始种子内容**，evolver 是后续填充器。

### 时间表

| 阶段 | Agent24 状态 |
|------|------------|
| 当前 ~ M2 | **保留**——唯一可用的实现 |
| M3（skill-bank + evolver 落地）| **迁移**——4 个 skill 拆为 npm 包 |
| M3 末 | **Deprecated**——`AuraAIHQ/Agent24` 仓库 archive 为只读，README 显眼标注 deprecated 状态，引导到新 npm 包<br>之后名字空出来给 Agent24 改名（见 ADR-015）|

### 为什么不现在做

- skill-bank 和 evolver 当前是 placeholder（M3 才实现）
- Agent24 是今天唯一能跑的东西，提前迁移会留下一个 M2-M3 的空窗期
- M3 落地时一起改，避免双轨

### 决策

M3 执行迁移。在那之前 Agent24 保持现状。

---

## ADR-015：M3 后 Agent24 改名为 Agent24

**日期**：2026-04-27
**状态**：⛔ 被替代（事实取代；原：✅ 采纳（M3 末执行，依赖 ADR-014 完成）。依赖的 ADR-014 没有发生。取代者：ADR-037。2026-11-04 订正）

### 背景

ADR-014 决定 M3 时 Agent24（旧）的内容迁出到 npm 包，老仓库归档。这空出了 "Agent24" 这个名字。

用户提议："Agent24 改回 Agent24，这样'Desktop' 后缀去掉。它本来就是一个壳，未来发移动端也合理（mobile + desktop）。"

### 论证

**支持**：
- "Agent24" 这个名字暗示了"仅桌面端"，限制了未来发展方向
- 框架本质是 Electron 跨平台壳，加 Capacitor 或 Tauri 就能上 mobile（iOS/Android）
- 与定位"个人 24 小时在线 Agent"匹配——agent 在哪都能用，不限于 desktop
- 老 Agent24 归档后名字空出来，刚好用上
- 减少品牌认知割裂（一个产品两个名字）

**潜在问题**：
- GitHub repo rename 会有一段重定向期，破坏外部 PR / star 关注（但 GitHub 自动 301 重定向，影响可控）
- 现有文档/链接需要更新

### 时间表

| 阶段 | 状态 |
|------|------|
| 当前 ~ M3 中 | `Agent24` 仓库还在用（Skills），`Agent24` 同时存在 |
| M3 末 ADR-014 完成时 | 旧 `AuraAIHQ/Agent24` 归档（README 指向 npm 包）|
| M3 末紧接着执行 | `AuraAIHQ/Agent24` rename → `AuraAIHQ/Agent24` |
| M4+ | 应用产品名去掉 "Desktop"，为 mobile 端开口 |

### 决策

执行 ADR-015。在 ADR-014 完成后立即做 repo rename。

### 长期路径（M5+ 推测）

Agent24 应用形态可能演化为：
- Desktop：Electron（mac/win/linux）—— 现在的形态
- Mobile：Tauri 2.0 mobile / Capacitor + 同一份 React 代码—— 未来路径
- Web：纯 PWA（最简，但本地能力受限）

不强制要求 M5 实现 mobile，但**架构设计（M0-M3）就要避免 desktop-only 的耦合**——例如不要假设永远有 `node-llama-cpp` 等只在 Node 环境的依赖。

---

## ADR-016：模块安全与权限模型

**日期**：2026-04-27
**状态**：⚠️ 实现路线已被替换（原：✅ 采纳（M1 设计模块加载器时落地）。Node 模块加载器已从 desktop 删除（#1371），`worker_thread` 与 keytar 零命中；现行实现路线是 [ADR-K1-01](adr/ADR-K1-01-module-tool-contract.md)、[ADR-K1-03](adr/ADR-K1-03-enable-authorization-trust-revocation.md) 与 [ADR-038](adr/ADR-038-component-contract-v1.md)。这三份没有正式取代本 ADR，权限分级的原则部分仍可引用。2026-11-04 订正）

### 背景

之前的 ADR-011 笼统说"模块发现 / 信任 / 权限"，没具体方案。但模块加载器是 M1 的核心交付，没有清晰的安全模型就实现不了。

### 决策（分阶段）

**M1 起步版**：
- **沙箱**：每个模块跑在独立 Node `worker_thread`（不跨进程，性能/隔离折中）
- **权限**：模块在 manifest 中声明所需权限（`fs:read`、`fs:write`、`net`、`ai`、`memory:read`、`memory:write`、`module:invoke:<id>`），加载器据此构造受限的 ModuleContext
- **签名**：跳过——M1 只支持内置模块和明示信任的 npm 包
- **凭据**：所有 API key / token 经 keytar 存系统 keychain，模块申请时由内核解密注入

**M3 增强版**：
- **沙箱**：升级到独立子进程（child_process.fork），可单独崩溃恢复
- **签名**：新模块发布时强制 sigstore 签名，加载时验证
- **AirAccount 信任根**：用户可设置"只信任此 AirAccount 签发的模块"

**M5 企业版**：
- 完全 VM 沙箱（webcontainer 风格）+ 流量审计 + 权限运行时审批 UI

### 论证

不一开始上完整方案的原因：模块作者是稀缺资源，过度安全限制会劝退开发者；M1 阶段先让生态长起来。沙箱和签名按"加密圈+模块成熟度"渐进强化。

---

## ADR-017：数据隐私与轨迹共享（Privacy & Trajectory Sharing）

**日期**：2026-04-27
**状态**：✅ 采纳

### 背景

iDoris 定位"隐私优先"，evolver 又依赖跨用户轨迹做进化。这两个目标必须显式协调。

### 决策

**默认全本地**：
- 所有 ATIF 轨迹、memory、archive 默认**仅本地存储**（加密 SQLite）
- 跨设备同步默认关闭，开启后用 NIP-44 端到端加密
- evolver 默认仅在本机轨迹上运行（个人 SkillBank）

**Skill 共享是 Opt-in**：
- 用户必须显式开启"contribute to community SkillBank"
- 开启时也只发送**已 evolver 蒸馏过的 skill**（SKILL.md），不发原始轨迹
- 蒸馏过程在本地完成，敏感信息（API key、个人数据）按规则脱敏
- 默认匿名（pubkey 不绑定真实身份），可选公开署名

**iDoris 数据流**：
- iDoris 调用产生的中间数据**不离开设备**
- 用户可设置"敏感任务路由"：某些任务类型强制使用 iDoris（不调云端）

### 论证

privacy-first 必须是"安全默认值"，不能默认 share-on（用户不知情下被采集）。SkillClaw 论文中的"集体进化"是 opt-in 加 federated 蒸馏，照搬这个模式。

---

## ADR-018：移动端技术路径选 Tauri 2.0（M5+）

**日期**：2026-04-27
**状态**：⛔ Superseded by ADR-027（2026-08-12）——移动端从"单选 Tauri"改为 shell-agnostic 双壳示例；Tauri 作为其中一条路径保留，下方 M0-M4 的 Tauri-friendly 约束仍有效

### 备选

ADR-015 提到将来要做 mobile，需要在三种路径间选：
- **A. Capacitor + Electron 共代码**：复用现有 Electron 工程，加 Capacitor 包装
- **B. Tauri 2.0**：原生跨平台（含 mobile），Rust 后端 + Web 前端
- **C. React Native 重写**：mobile 优先，desktop 用 RN-Windows/macOS

### 论证

| 维度 | Capacitor | Tauri 2.0 | RN |
|------|-----------|-----------|-----|
| 现有 Electron 代码复用 | 高 | 中（前端 React 可全留）| 低（重写）|
| 包大小 | 60-100MB | 8-15MB | 15-30MB |
| Mobile 性能 | 中 | 高（Rust 后端）| 高（原生 bridge）|
| Node 生态依赖 | ✅ 全支持 | ❌ 不支持 node-llama-cpp 等 | ❌ |
| AI/llama.cpp 在 mobile | 受限 | 需 Rust 重写桥接 | 需原生重写 |
| 学习曲线 | 低 | 中（Rust）| 高 |
| 长期维护 | Capacitor 团队 | Tauri 团队（活跃）| Meta（活跃）|

### 决策

**Tauri 2.0**。理由：
- Tauri 2.0 已支持 mobile (iOS + Android)
- 包大小决定性优势——desktop agent 不能臃肿
- Rust 后端与 iDoris 未来可能的 Rust 绑定路径一致
- 前端 React 代码可全部复用

### 影响 M0-M4 的设计约束

为了 M5 能顺利切换：
- ❌ **避免** Electron-only API（如 `BrowserWindow.webContents` 直接调用）
- ❌ **避免** Node 原生依赖（除非有 Rust 替代品）
- ✅ **使用**：HTTP/IPC 抽象层、独立进程通信、可移植的存储 API
- ✅ AI Layer 设计上预留"Rust binding via Tauri command"接口

M0-M4 仍用 Electron 实现（开发速度快），但模块接口设计要 Tauri-friendly。

---

## 整合后的生态简化

ADR-013 + ADR-014 落地后，活跃仓库从 7 个降到 3-4 个：

```
活跃:
  AuraAIHQ/Agent24      ← Electron 应用
  AuraAIHQ/auraai-packages      ← 单一 monorepo 装：
                                  - 内核 / SDK / CLI
                                  - skills-* (从 Agent24 迁入)
                                  - skill-bank / evolver
                                  - communication/wechat-bridge (从 iDoris-SDK 迁入)
                                  - publishers/* / scrapers/* / idoris/*
  AuraAIHQ/iDoris               ← AI 模型代码（独立技术栈）
  AuraAIHQ/agent-speaker        ← Nostr 通信（独立 Go 项目，不进 npm 体系）

Deprecated（archive 只读，README 引导到新位置）:
  AuraAIHQ/Agent24              ← M3 末 deprecated（之后名字让给 Agent24 rename）
  AuraAIHQ/iDoris-SDK           ← M2 末 deprecated（content 已迁入 monorepo）
```

---

## 附：开放问题（Open Issues，待 M2-M3 决策）

下面这些是已识别但暂未决策的设计点，列出来防止遗漏。每条会在合适的里程碑上升为 ADR。

| # | 问题 | 何时决策 |
|---|------|--------|
| OI-1 | 模块意图冲突（两个 publisher 都想接管 "send tweet"）→ 用户优先 / 显式声明 / dispatcher 投票？ | M1（dispatcher 设计时）|
| OI-2 | 模块版本冲突（A 依赖 `core@^1.0`，B 依赖 `core@^2.0`）解决策略 | M1 |
| OI-3 | API 调用配额（Claude / OpenAI 月度上限）UI 展示 + 警告 + 自动降级到 iDoris/Local | M2 |
| OI-4 | 首次启动 onboarding 流程（默认装哪些模块？引导用户做什么？）| M2 末 |
| OI-5 | 模块更新/回滚机制（auto-update / 通知后手动 / staged rollout）| M2 |
| OI-6 | 模块市场经济模型（如有）：纯免费？付费模块？打赏？| M4+ |
| OI-7 | 多账号支持（同一台机器多个用户身份）| M3+ |
| OI-8 | i18n（UI 中英双语）| M3 末 |
| OI-9 | 自动化测试体系（unit / module integration / e2e）| M1 |
| OI-10 | telemetry / 错误上报（opt-in，匿名化，告警关键 bug）| M2 |
| OI-11 | 模型能力路由表（vision 任务用 LLaVA，长文本用 Claude，本地隐私用 iDoris）| M2 |
| OI-12 | 备份与恢复（用户 memory + config 整体备份/迁移到新设备）| M3 |

---

## ADR-019：LLM Gateway 模式（能力模块不直接调用 LLM API）

**日期**：2026-05-09
**状态**：✅ 采纳

### 背景

M2 开始引入能力模块，每个模块都需要调用 LLM。备选方案：
- A. 每个模块直接调用 LLM API（Ollama/OpenAI/Claude）
- B. 统一 LLM Gateway，模块只调 `llm.chat()` 接口

### 论证

**直接调用（A）的问题**：
- Token 用量分散，无法统计哪个模块消耗了多少资源
- 每个模块各自实现错误处理、重试、超时，代码重复
- 切换底层模型需要改所有模块
- 无法在不改模块的前提下增加配额限制、响应缓存、审计日志
- 模块作者需要知道 Ollama API 细节，耦合底层

**Gateway 模式（B）的优势**：
- 统一统计：按模块维度追踪 token 消耗，M3 可持久化到 SQLite
- 可替换性：底层从 Ollama 切换到 OpenAI 兼容接口只改 Gateway，模块零感知
- 权限控制：Gateway 可为不同模块设置不同配额（防止单个模块耗尽资源）
- 缓存：相同 prompt 命中缓存，减少 Ollama 调用延迟（M3 实现）
- 审计日志：所有 LLM 调用统一记录，满足 ADR-017 隐私追踪需求
- 能力模块接口稳定：`llm.chat(req)` 签名不变，底层实现可独立演进

### 决策

**B**。所有能力模块只知道 `CapabilityContext.llm.chat()` 接口，不直接依赖 Ollama / OpenAI / Claude SDK。LLM Gateway 作为 `src/backend/llm-gateway.ts` 实现，M2 底层对接 Ollama，M3 扩展为可配置（通过 `LLM_BACKEND` 环境变量选择 Ollama / OpenAI 兼容 / Claude API）。

---

## ADR-020：后端 Daemon 技术选型（TypeScript + Node http，localhost:8765）

**日期**：2026-05-09
**状态**：⛔ 已取代（ADR-020 → ADR-023 → ADR-026；自 ADR-037 起标注。Node daemon 只作契约测试参考实现）

### 背景

能力模块需要一个进程内 HTTP 服务，提供 REST 接口给 Electron renderer（通过 IPC proxy）和未来的 CLI 消费者。备选框架：
- A. Python + FastAPI（跨语言 daemon）
- B. Node.js + Express（老牌框架）
- C. Node.js + Fastify（高性能 TypeScript 友好框架）
- D. Node.js 内置 `http` 模块（零依赖，M2 过渡方案）

### 论证

**Python FastAPI（A）的问题**：
- 语言上下文切换：团队主栈是 TypeScript，Python 会引入两套工具链（pip/poetry vs pnpm）
- 打包体积：macOS 打包需带 Python runtime，增加 50-80MB
- IPC 类型安全：跨语言时 TypeScript 类型无法端到端贯通

**Express（B）vs Fastify（C）的对比**：
- Fastify 性能比 Express 快约 35%（官方 benchmark）
- Fastify 原生支持 JSON Schema 路由验证，与 TypeScript 配合更好
- Fastify 插件系统与 CapabilityModule 注册模式天然契合

**内置 http（D）的取舍**：
- 零额外 npm 依赖，不增加 package.json 复杂度，M2 PR review 最简洁
- 功能完全够 M2 需求（路由 + JSON 解析）
- 注释标注"生产版本替换为 Fastify"，M3 升级时接口不变

**端口选择**：
- 8765：不与 3000（React dev）、5173（Vite）、8080（常见代理）、11434（Ollama）冲突
- localhost 绑定：仅本机访问，不暴露公网

**进程管理**：Electron main 通过 `child_process.fork()` 启动，共享 Node 运行时（比 spawn 省 50-100ms 启动时间），MessageChannel 可用于进程间快速通信（M3 扩展）。

### 决策

**D（M2）→ C（M3）**。M2 用 Node.js 内置 `http` 模块实现零依赖服务器，端口 8765，TypeScript 类型完整。M3 在不改变路由接口的前提下替换为 Fastify，获得验证、插件、更好的错误处理。Electron main 通过 BackendManager（`src/main/backend-manager.ts`）管理进程生命周期。

---

## ADR-021：一站式安装 — Zero-CLI Onboarding

**日期**：2026-05-09
**状态**：⛔ 废弃（原：✅ 采纳（M2 实现 Onboarding Wizard，M3 完善 Ollama 捆绑）。`ollama-manager`、`hardware-detect`、`onboarding/` 在全部 git 历史里从未出现；硬件探测归 ADR-036，模型归 iDoris。2026-11-04 订正）

### 背景

用户要求："面向小白的框架。安装之后打开做一个简单的配置，比如说下载对应的模型，不要让它去运行任何命令。"

核心约束：**用户全程不触碰终端**。

### 备选方案

- **A. 仅安装 Electron App，文档说明手动装 Ollama**：最简，但有命令行操作，违背约束
- **B. App 内引导用户去 Ollama 官网手动下载**：次优，减少命令行但有跳转摩擦
- **C. App 启动时自动检测 + 下载安装 Ollama + 拉取模型**：完全无 CLI，用户体验最佳
- **D. 把 Ollama 二进制捆绑进安装包**：最自包含，但 macOS .dmg 体积 +150-200MB

### 论证

**Ollama 下载策略**（C vs D）：
| 维度 | C（运行时下载）| D（捆绑安装包）|
|------|---------------|----------------|
| 安装包大小 | < 200MB | ~350MB+ |
| 离线首次使用 | ❌ 需联网 | ✅ |
| Ollama 版本更新 | 自动（下载最新）| 需重新打包 App |
| 实现复杂度 | 中 | 低 |
| 竞品做法（Jan.ai）| 运行时检测 | — |

M2 采用 C：检测 Ollama → 未装则下载安装包（GitHub releases API）→ 静默安装 → 拉取推荐模型。

**硬件检测 → 模型推荐逻辑**：
| RAM | 推荐模型 | 量化 |
|-----|----------|------|
| < 8GB | 提示"配置偏低，将使用云端 API 模式" | — |
| 8-16GB | llama3:8b / qwen2.5:7b | Q4_K_M |
| 16-32GB | llama3:13b / qwen2.5:14b | Q4_K_M |
| > 32GB | llama3:70b / qwen2.5:32b | Q4_K_M |

GPU 检测（Metal/CUDA 可用时）可升一档模型。

**Onboarding Wizard 流程**（首次启动）：
```
Step 1: 欢迎页 — 说明 Agent24 是什么
Step 2: 环境检测 — 检测 RAM/GPU/已有 Ollama（自动，2-3秒）
Step 3: 推荐方案 — 展示推荐模型及理由，可手动选其他
Step 4: 安装进度 — Ollama 下载/安装 + 模型拉取（进度条）
Step 5: 就绪 — 首次对话界面
```

如果用户已有 Ollama（检测到 localhost:11434 响应），跳过 Step 4 的 Ollama 安装部分，只拉取模型。

### 决策

**实现路径**：
- `src/main/ollama-manager.ts`：检测 → 下载安装 → 启动/停止 Ollama 进程
- `src/renderer/onboarding/`：5 步 Wizard UI（React）
- `src/main/hardware-detect.ts`：RAM + GPU 检测（Node `os.totalmem()` + systeminformation 包）
- Wizard 完成状态持久化到 `userData/onboarding-complete.json`，已完成则直接进主界面

**打包策略**：Ollama 二进制**不**捆绑进 .dmg，运行时下载（M3 重新评估是否捆绑）。
**更新**：Ollama 由 App 管理，不依赖用户系统已有的 Ollama，避免版本冲突。

---

## ADR-022：LLM 运行时默认 MLX，UI 可切换

**日期**：2026-05-09
**状态**：✅ 采纳，已收窄（ADR-037：「默认 MLX」只在 Apple Silicon 上成立；其他平台的默认运行时由 iDoris 按档位选择，见 ADR-036。实际实现是 oMLX 的 HTTP 服务，不是 `mlx-lm`）

### 背景

用户明确要求："不一定 Ollama，默认我想用 oMLX，但是用户可以切换为 Ollama 或者其他类似工具，在界面配置即可。"

ADR-019 的 LLM Gateway 设计假设底层是 Ollama，需要修正。

### 备选 LLM 运行时（Apple Silicon Mac 场景）

| 运行时 | 特点 | 适合场景 |
|--------|------|----------|
| **MLX**（默认）| Apple 官方 ML 框架，Metal GPU 原生，Apple Silicon 最优 | 日常对话、本地隐私 |
| **Ollama** | 最流行，生态最广，API 兼容 OpenAI | 跨平台、丰富模型库 |
| **Rapid-MLX** | 号称比 Ollama 快 4.2×，专注极致性能 | 高频调用、延迟敏感 |
| **LM Studio** | 图形化，开箱即用，有 REST API | 不熟命令行的用户 |
| **远程 API** | Claude / OpenAI / DeepSeek | 本地算力不足时 |

### 论证

**MLX 作为默认**：
- Apple Silicon Mac 用户（M1/M2/M3/M4）占本框架目标用户大多数
- MLX 由 Apple 维护，Metal GPU 加速原生，统一内存利用率最高
- MLX 是 Python 库，天然与 Python 后端（ADR-023）集成
- Rapid-MLX 作为 MLX 的性能加强版值得关注（benchmark 验证后可切换）

**可切换的必要性**：
- 不同用户硬件不同（非 Apple Silicon 无法用 MLX）
- 不同任务偏好不同模型生态
- 避免供应商锁定

**LLM Gateway 抽象层（ADR-019）的价值在此体现**：所有能力模块只调 `llm.chat()`，底层运行时通过配置切换，模块代码零改动。

### 决策

- **默认**：MLX（`mlx-lm` 库）
- **可切换**：Ollama / Rapid-MLX / LM Studio API / 远程 OpenAI-compatible API
- **切换入口**：设置页 → LLM 运行时配置（下拉选择 + 地址/端口/API Key 输入）
- **Gateway 适配层**：每个运行时实现同一 `LLMAdapter` 接口（`chat(messages) → AsyncGenerator`）

---

## ADR-023：后端语言从 Node.js 切换到 Python FastAPI（M3 执行）

**日期**：2026-05-09
**状态**：⛔ Superseded by [ADR-026](ADR-026-rust-core-polyglot.md)（2026-07-23：后端内核改为 Rust，Python 降级为 ML Worker）

### 背景

ADR-020 选择了 Node.js + 内置 http（M2 过渡）。但 ADR-022 确定 MLX 为默认运行时后，Python 成为后端的自然选择。

用户提供的参考文档明确推荐：**Python 3.11+ + FastAPI + uvicorn**。

### 论证

**为什么 Python**：
| 能力需求 | Node.js | Python |
|----------|---------|--------|
| MLX 集成 | ❌ 需跨进程调用 | ✅ 原生 `import mlx` |
| ComfyUI / SD 集成 | 仅 HTTP 调用 | ✅ 原生调用 + HTTP |
| LangChain / LlamaIndex | 有 JS 版但不完整 | ✅ 最成熟生态 |
| Playwright 自动化 | ✅ 同等 | ✅ 同等 |
| asyncio 工作流引擎 | 需要额外设计 | ✅ 原生 asyncio.Queue |
| FastAPI（类型、文档、异步）| — | ✅ 生产成熟 |

**M2 Node.js 实现的价值**：
- 证明了 Electron main → 后端 daemon → LLM Gateway 的架构可行性
- IPC 接口、健康检查、进程管理逻辑可直接复用
- M2 作为骨架，M3 替换后端语言，前端和 IPC 接口不变

### 决策

| 阶段 | 后端实现 |
|------|---------|
| M2（当前）| Node.js 内置 http，零依赖，验证架构 |
| M3 | Python 3.11 + FastAPI + uvicorn，端口保持 8765 |
| M4+ | 同一 Python 进程内集成 MLX / ComfyUI / Playwright |

**接口约定**：M3 Python 后端实现与 M2 完全相同的 REST 接口（`/health`、`/api/llm/chat`、`/api/llm/usage`、能力模块路由），Electron 侧 BackendManager 无需改动。

---

## ADR-024：工作流引擎 — asyncio.Queue + Step 模式

**日期**：2026-05-09
**状态**：⚠️ 部分被替代（原：✅ 采纳。ADR-026 已写「ADR-024 部分 Superseded」（`ADR-026-rust-core-polyglot.md:8`）；`agent24-workflow` crate 不存在，OpenAPI 无 `/api/v1/workflow/run`。取代者：ADR-026。2026-11-04 订正）

### 背景

后台需要支持多步骤异步工作流（如"生成文案 → 生成图片 → 合成视频 → 发布"），需要选择任务调度方案。

### 备选

- **A. Prefect / Temporal**：企业级，功能完整，但重——需要独立服务
- **B. Celery + Redis**：成熟，但需要 Redis，增加部署依赖
- **C. Python asyncio.Queue + Step**：轻量，无外部依赖，适合单机场景

### 论证

本框架定位是"个人/小团队私有化生产力中台"，单机运行，无需分布式调度：
- Prefect/Temporal 引入了协调服务，违背"零命令行"原则
- asyncio.Queue 是标准库，零依赖，与 FastAPI 天然集成
- 每个 Step 实现为 `async def step(ctx) -> StepResult`，可调用任意能力（MLX / ComfyUI / Playwright / 外部 API）
- 进度通过 WebSocket 实时推送给前端

### 核心 API 端点（同文档规范）

```
POST /api/v1/chat              — 多轮对话（调 LLM Gateway）
POST /api/v1/workflow/run      — 启动工作流（返回 task_id）
GET  /api/v1/task/{id}         — 任务状态查询（进度、日志、结果）
WS   /ws/task/{id}             — 实时进度推送（WebSocket）
POST /api/v1/files/upload      — 媒体文件上传
GET  /api/v1/files/{id}        — 结果文件下载
```

所有路径加版本号 `/api/v1/...`，预留升级空间。

### 内置工作流模板（初期硬编码）

- `short-video`：文案生成 → 图生视频 → 字幕合成 → 导出
- `social-publish`：内容生成 → 审核 → 多平台发布
- `research-digest`：网页抓取 → 提炼摘要 → 邮件/推送

### 决策

**asyncio.Queue + Step + WebSocket 推送**。SQLite 持久化任务记录（`aiosqlite` 库），无需外部数据库。

---

## ADR-025：内存管理 — 串行 LLM 推理 + 模型热切换限制

**日期**：2026-05-09
**状态**：✅ 采纳

### 背景

64GB 统一内存虽大，但同时运行 LLM + ComfyUI + Playwright 可能吃紧。需要显式的并发控制策略。

### 数据参考（64GB Mac）

| 场景 | 内存占用 |
|------|---------|
| 70B Q4 LLM | ~40GB |
| 34B Q4 LLM | ~20GB |
| 13B Q4 LLM | ~8GB |
| ComfyUI + SD XL | ~8-12GB |
| macOS + Electron + 后台 | ~6-8GB |

同时跑 34B LLM + ComfyUI + 系统 = ~36GB，勉强可行但有风险。

### 决策

1. **LLM 推理串行**：任务队列中同一时刻最多 1 个 LLM 推理，后续请求排队等待
2. **能力模块并发**：非 LLM 步骤（Playwright 抓取、文件处理）可并发
3. **模型卸载策略**：Ollama 模式下换模型时自动卸载旧模型；MLX 模式下显式 `del model; gc.collect()` 释放
4. **内存警告**：后台监控系统内存，低于阈值（默认 6GB）时暂停新任务入队并推送告警到前端

---

## ADR-027：移动端 shell-agnostic 双壳（Tauri + Expo/React Native）

**日期**：2026-08-12
**状态**：⚠️ 部分取代（supersedes ADR-018；其中「移动瘦壳经 HTTP/WS 直连 daemon」及其遗留项被 ADR-037 决策 6 取代，移动端只做遥控、经 Hyphae 连接；双壳技术选型留待遥控设计时再定）

### 背景

ADR-026 把内核收敛为 shell-agnostic 的 Rust daemon + HTTP/WS 协议边界。移动端因此不再是"用哪个框架把 app 重写一遍"的单选题——任何前端都能作瘦壳、经协议远程消费 daemon，而 daemon 与模型可不在端上（如跑在用户的 Mac）。

### 重新审视 ADR-018 的三条理由

ADR-018 当年选 Tauri，核心理由是 Rust-on-device 一致性、包体积、避免 node 原生依赖。**在瘦壳模型下这三条大半失效**：端上不再跑 Rust 内核或本地模型，只是一个协议客户端；包体积与 node 依赖对一个"只发 HTTP/WS 的薄客户端"不再是决定性约束。

### 决策

移动端（iOS / Android）采用 **shell-agnostic 策略**：官方各提供一个瘦壳示例——**Tauri 2.0**（承接 ADR-018）与 **Expo / React Native**——二者都只经 HTTP/WS 协议接入 daemon，供社区 follow。**不再钦定单一框架**；桌面仍以 Electron 为参考壳（不变）。

### 影响

- ADR-018 标 Superseded（其 M0-M4 的"Tauri-friendly、避免 Electron-only API / node 原生依赖"约束仍有效，且对两种瘦壳都友好）。
- ROADMAP 的"Tauri 2.0 mobile 端"改为"移动瘦壳示例（Tauri + Expo/RN）"。

### 遗留（代码侧 follow-up）

"daemon 跑在端外、移动端远程消费"要成为真支持能力，`agent24d` 需要一条 bind-address 配置路径（现 `server.rs` 硬编码 `127.0.0.1`）+ 远程认证/配对（现为本机 stdout token）。浏览器内的 Web 壳还需处理 daemon 有意的 Origin/CSRF 拒绝（原生壳无此问题）。

---

## ADR-028：记忆架构 — 可进化 / 可替换 / 可组合的分层模型（M-D 重做）

**日期**：2026-08-21
**状态**：✅ 已接受（修订后；2026-11-04 订正）。以文末「Codex 复审收口」段为正文：三份权威 + 可重建投影 + 单 crate + 强制 owner + 双区间时相，均有代码与 #116/#117 spike 证据。原「决策」段（四层、拆 4 个 crate）已被收口段推翻，视为**被取代**。Condenser 拆分、投影 generation、向量/oMLX、`memory rebuild` 对外语义仍不冻结，列为开放问题；ArtifactStore、Consolidator 底座保留，目前不在产品路径。（原状态：🟡 暂定 / 需 spike（2026-08-21 经 Codex 对抗式复审后从"采纳 85%"下调——见文末「Codex 复审收口」；保留本地优先+无强制外部服务的约束，但**不冻结**当前层边界、两列"双时相"、全局文件权威、crate 拆分））。实现分期见 `docs/specs/SPEC-MEMORY.md`

### 背景

现状 `agent24-memory`（M-D/D1）只有两层：L0 `KvStore`（命名空间 JSON KV）+ `CanonicalSession`（单一 `Summarizer`/`CompactionPolicy` 压缩）。README 画的 "L0→L3 + SkillBank + 自进化" 尚是愿景。为把 Agent24 做成**通用 agent 底座**，需要一套记忆方案，其**首要属性是可进化 / 可替换 / 可组合**：即便未来出现新记忆范式，也能**加一层或换某一层的实现，而不动其余层**。

调研了业界最先进方案（对源码逐条核实，报告见研究目录）：mem0（两阶段 LLM 写 + 可插拔后端）、letta/MemGPT（core/recall/archival 自编辑 block）、cognee（ECL 任务管线）、graphiti（双时相知识图）、basic-memory（markdown 真源 + SQLite 索引）、codex（Rust rollout-trace + AGENTS.md）、cline（Memory Bank 约定）、aider（排序压缩 repo-map）、OpenHands（事件流 + 可插拔 Condenser）、Claude Code（一文件一事实 + 索引）。**收敛结论**：记忆 = 4 类角色（工作/情景/语义/程序）；分水岭是"写策略"（显式编辑 / LLM 抽取对照 / 自动压缩，最好三者组合）；本地优先系统靠 文件+SQL，"聪明召回"才要向量/图。

### 决策

**四层记忆模型，每层一个 trait 缝、独立可换、独立可发**（"可组合"=facade 组合各层；"可替换"=每层 trait 后换实现；"可进化"=可新增层或策略而不动其余）：

- **L0 KvStore**（已有）：命名空间 JSON substrate。
- **L1 Working/Core**：小、常驻上下文、结构化、agent+人可编辑的 block（persona/偏好/当前焦点）。trait `CoreMemory`（append/replace/apply_patch）。借鉴 letta / cline / Claude Code。
- **L2 Episodic**：append-only 事件/轮次流 + **可插拔 `Condenser`** 建上下文（策略 recent/summarize/mask/forget）。**泛化现有 `Summarizer`**。复用内核 runs/events 脊柱。借鉴 OpenHands / codex。
- **L3 Semantic**：可检索事实/实体，带**双时相**有效性（`valid_at/invalid_at`，更新=失效非删除）。trait `MemoryWriter`（抽取→对照 ADD/UPDATE/DELETE）+ `Retriever`（SQLite FTS + 可选本地向量 + 排序预算）。借鉴 mem0 / graphiti / aider。
- **L4 Procedural/知识**：触发式指令/技能（SkillBank）。**markdown 权威** + file-watched 索引。trait `KnowledgeSource`。借鉴 codex AGENTS.md / Claude Code CLAUDE.md / OpenHands microagent。

**跨层原则**：① **文件即真源、SQLite 即可重建索引**（basic-memory）——记忆人可审 + 可重建；② 作用域键（user/agent/session/run）一等公民（mem0）；③ 嵌入走**可插拔 `Embedder`，默认本地 oMLX，零云依赖**；④ 双时相只用 SQLite 两列，**不引入 Neo4j/向量服务硬依赖**。

**crate 拆分**：`agent24-memory` 拆为 `memory-core / memory-episodic / memory-semantic / memory-knowledge`，一个 `MemoryStore` facade 组合；每层 trait 后可换、可测。

### 显式否决

- ❌ 强制图数据库（Neo4j）或外部向量服务——违反本地优先；双时相/关系用 SQLite 表达。
- ❌ 一次性把 L1–L4 全建——按消费者分期（M-D.1 先做 Condenser）。
- ❌ 把三级模型路由塞进记忆层——路由归模型侧（agent24-models），与记忆解耦。

### 置信度（诚实标注）

方向置信 ~85%：4 角色分类与"可插拔层"由多仓收敛证据强支撑，且贴合我们 Rust/本地优先/事件溯源约束；**精确的层边界与分期 ~80%，会在实现中随 trait 缝微调**——这正是选 trait 缝的原因。要再抬高需一个 spike：本地嵌入/向量那半（oMLX embedding + SQLite 向量）、以及 `Condenser` trait 对真实 agent loop 的验证。

### Codex 复审收口（2026-08-21，中立裁定）

Codex 对抗式复审（读了全部 9 仓库 checked-out 源码，`CODEX-REVIEW.md`，118 处引用）。我作为中立裁判逐条判定，**大部分成立、已采纳**，据此把状态下调为「暂定/需 spike」，修订方向如下：

- **[采纳·关键] 重构为"权威 + 投影"而非"层门面"**：三个**持久权威**——`EventLog`（不可变事件，因果 ID/来源/保留级）、`ArtifactStore`（用户/agent 可编辑 markdown + 知识，CAS 版本/来源/ACL/git 审计）、`AssertionLedger`（不可变语义断言，链证据，**双时相**）——加**可重建投影**（prompt 视图/摘要/FTS/嵌入/图索引，各带 generation/checkpoint）。"工作/情景/语义/程序"降为**产品词汇/视图**，不是硬 crate 边界。
- **[采纳·关键] "双时相"我原来写错了**：`valid_at/invalid_at` 只是 valid-time 单轴。真双时相要 **valid-time + recorded-time 两个区间**（"周三我以为的" vs "周三实际为真的"是两根轴）。Graphiti 的 `created_at`+`expired_at`+`valid_at`+`invalid_at`+`reference_time` 为证。改为双区间断言版本 + as-of 语义。
- **[采纳·关键] 权威按数据产品分，不全局**：原"文件即真源、SQLite 即索引"与 L1(KV)/L3(Fact 表) 自相矛盾。改为：EventLog 权威于情景；AssertionLedger 权威于语义；markdown 只权威于用户创作的 core/知识；FTS/向量表是可弃投影。明确 `memory rebuild` 能/不能恢复什么。
- **[采纳·关键] 补安全/授权/同意模型**：`Scope` 现在只是过滤元数据、可空=无主记忆——不行。强制非空 owner/tenant、不可变 origin/trust 标签、读/写/删/admin 分权、project/personal/public 可见性、显式 vs 自动写的同意、PII/secret 分类、注入隔离、审计。**并修 ADR-029 的洞**：领域模块经 `KernelCtx` 拿的是**能力受限的 filtered handle，不是 ambient `MemoryStore`**（否则 Sin90 DB 物理隔离被架空）。
- **[采纳·高] Condenser 拆开**：现在把 durable retention / 预算选择 / 变换 / 渲染 / **删除策略** 混在一起,且 `forget` 不能和 context-view 策略互换、condenser **绝不删原始事件**。拆 `EventStore/ContextSelector/ContextTransformer/ContextRenderer/RetentionPolicy`；投影返回**带 source event IDs + 理由/分数 + 安全标签 + 预算**的 typed fragments（对齐 codex compaction checkpoint、OpenHands condensation = view delta 非删除）。
- **[采纳·高] Fact 补来源/信念质量**：加断言/证据模型、置信、抽取器/模型版本、观察时刻、说话人、模态("A 说" vs "为真")、矛盾集、派生血缘。**断言与证据分开存**；巩固产出"首选信念"而不抹掉竞争断言。
- **[采纳·高] 自动写策略要 candidate→validate→approve→commit**：**追加断言而非 mutate**；持久化 writer 版本+决策 trace；默认只对**可信用户话语 + 显式 remember 指令**自动写，其余等评测达标（防"恶意网页变成永久偏好/指令"）。
- **[采纳·高] 先别拆 crate**：先在**一个 crate** 里定 capability trait（EventStore/ArtifactStore/AssertionStore/ContextProjector/ProjectionJob），出现真实依赖/发布边界再拆——"一层一 trait"不等于可进化。（仍满足"可拆解"：先模块、后 crate。）
- **[采纳·高] 崩溃一致性/并发契约**：事件 ID 做幂等键、投影 checkpoint、事务化 outbox、人/agent 编辑用 CAS 版本、确定性 replay/rebuild 测试。
- **[采纳·中高] L4 是安全边界**：可执行 procedure（权限/签名/发布者/版本）与只读知识分开；触发文本是注入面。接 ADR-016 的签名 + AirAccount 信任根。
- **[采纳·中高] 本地嵌入=可复现索引**：`Embedding{model_id,revision,dims,normalized,vector}` + 投影 generation + 双索引迁移 + 可续重嵌 + FTS 兜底；oMLX 是一个 adapter,不是架构默认（等 spike 过）。
- **[采纳·中] 补生命周期/用户权利 + 评测契约**：保留/过期/配额/安全擦除/"忘掉我"/备份导出；"invalid≠deleted"。M-D.3b 前先建可回放语料（显式召回/纠正/矛盾/迟到事实/多用户隔离/投毒源/删除/重启重建）。
- **[修正] 研究报告的事实错误**（`RESEARCH-REPORT.md` 已知需订正，Codex C 节 12 条）：OpenHands 这个 checkout 是 **Agent Canvas UI**、不含后端 condenser（我的策略清单来自先验知识、非此 checkout 可证）；letta-code 用 **git-backed MemFS + apply-patch commit**，非经典 MemGPT core/recall/archival；mem0 现为 **V3 单抽取批处理**、非两阶段 enum；codex 有真实 **`codex-rs/ext/memories` Rust 记忆子系统**（我漏了，Rust→Rust 直接可借）；"四层"应为"L0 substrate + 四角色/五层"。

**未全盘照收（裁判保留）**：完整 ACL/PII 分类/投毒隔离的重型治理**分期**做（接 ADR-016 P4），M-D 先落"强制 owner + 能力受限 handle + delete≠invalidate"这三条硬的；"权威+投影"重构**采纳为修订方向**，但产品仍用"工作/情景/语义/程序"词汇（用户心智），二者不冲突。

**下一步**：M-D.1 改为**评测/恢复 spike**（两个投影器 over 现有事件流 + 崩溃/重放测试 + 语料），而非只重命名 trait；spike 过再冻结公开 trait 与是否拆 crate。SPEC-MEMORY 按本收口重写。

---

## ADR-029：Agent24 内核 ↔ 领域 OS（Sin90 / Cos72…）边界 + DomainModule 挂载缝

**日期**：2026-08-21
**状态**：✅ 采纳（边界原则）；`DomainModule` 挂载缝为实现工作项（收口 #103/#104 推迟的"真正的模块挂载 seam" + Sin90KernelCtx）。2026-11-04 补注：`DomainModule` 挂载缝已实现（`agent24-domain` 的 `DomainModule` trait、`agent24d/src/domain.rs` 的 `Build::InProcess`），不再是工作项

### 背景

Sin90 是 Agent24 **默认搭载**的 Personal-OS，但它应可**关闭 / 清除 / 替换**成别的领域 OS（如 Cos72 社区成员 OS、BusinessOS）。需要明确 **Agent24 硬基础** 与 **领域 OS** 之间的边界线画在哪。

### 现状：边界已清的四维（今天就成立，代码为证）

1. **crate 依赖单向**：内核 crate（core/agent/store/scheduler/models）**零依赖 sin90**（Cargo 图强制核实）；`agent24-sin90-store` 只反向用内核 util（ulid/now_iso8601）。
2. **数据隔离**：Sin90 有**独立 `sin90.db`**，物理隔离于内核 `agent24.db`。
3. **事件**：Sin90 经**通用 `EventBody::Module{module,kind,payload}`** 信封发事件，内核不认识其语义、只转发。
4. **API**：只经 `/api/v1/sin90/*` REST/WS 触达；外壳（Pet0…）走协议消费，不进程内耦合。

### 现状：唯一未清的一维 = 挂载/替换缝

**边界线在 `agent24d`（组合根）**：它是全仓唯一"按名字认识 Sin90"的地方——`AppState.sin90: Option<Sin90Store>`（具体字段）+ `build_router` 硬编码 `/api/v1/sin90/*` → `crate::sin90::*`（编译进二进制）。没有 `DomainModule` trait / 注册表，所以"清掉 Sin90 换 Cos72"今天需要改 `agent24d` 源码重编。

### 决策

边界线**明确画在 `agent24d`**：内核（所有 `agent24-*` 内核 crate + agent24d 的通用部分）**领域无关**；领域 OS（Sin90/Cos72）活在自己的实现 + 自己的 DB + 自己的路由命名空间 + 自己的 event `module` 名。换 OS 必须是**配置 + 安装脚本驱动的一次性动作，不改内核源码、不重编 agent24d**。

#### 1. 领域 OS 是一个「可安装包」，不只是 crate + 配置

一个领域 OS = **清单 + 实现 + 安装生命周期 + 独立目录**，四件套：

- **清单 `domain-os.yml`**：`name` / `version` / 路由命名空间(`/api/v1/<name>/*`) / event `module` 名 / **资源要求**(需要哪些本地模型、哪些 API/密钥、哪些依赖) / **请求的内核能力**(model 路由 / scheduler / policy——经 `KernelCtx`) / UI 入口(给外壳)。
- **实现**（二选一，同一清单统一描述）：
  - **进程内 Rust crate**（第一方，如 Sin90/Cos72）：实现 **`DomainModule` trait**——`name() / open_store()+migrations / routes() / event_module()`，经 **`KernelCtx` trait** 单向用内核能力。
  - **进程外 Capability Provider**（第三方/多语言，ADR-026 §3）：经协议/MCP 暴露同一套契约，`agent24d` 只代理，**装新 OS 不需重编内核**。
- **安装脚本 / 生命周期钩子**：`install`(校验+按需下载模型、检查 API/密钥/依赖、建独立目录、跑迁移) · `activate` · `deactivate` · `uninstall`(保留或清除独立目录)。
- **独立数据目录 `~/.agent24/os/<name>/`**：装该 OS 的 DB + 资产，于是 `uninstall` = 干净地删这个目录。

#### 2. 配置驱动的激活 + 干净的一次性换装

- 配置里 `active_domain_os: sin90`（默认）。`agent24d` 启动：从注册表解析激活的 OS → 跑其 `install` 校验(模型/依赖到位否) → 经 `DomainModule` 缝挂载路由/store/事件。缺资源就**明确报缺什么**，不半死不活。
- 换装是一条清晰的一次性流水（CLI）：`agent24 os install cos72`（校验+建目录+下模型）→ `agent24 os activate cos72`（翻配置 + 重启）→ 可选 `agent24 os uninstall sin90`（清 `~/.agent24/os/sin90/`）。Sin90 的数据目录不清就**可回退**。

#### 3. 诚实的进程模型取舍（Rust 编译期现实）

- **第一方进程内 OS**（我们自己写的 Sin90/Cos72）：都编进 `agent24d`，配置在启动时**选激活哪一个**——目标 OS 已编入就能**免重编换装**。
- **全新第三方 OS**（未编入）：走**进程外 Provider**路线（ADR-026 的 Node Host/MCP/容器/远程），**完全不动 agent24d**。
- 两条路由同一清单 + 同一 `DomainModule`/Provider 契约描述，对上层一致。

于是三种玩法都成立且都是**干净、一次性、可回退**的动作：**用默认 Sin90** / **基于 Sin90 定制** / **`os install cos72 && os activate cos72` 清掉 Sin90 换 Cos72**。取代今天 `AppState.sin90` 具体字段 + 硬编码 `/sin90/*` 路由。

> **修订记录（2026-09-10）**：本节「诚实的进程模型取舍」里"第一方进程内 OS（我们自己写的
> Sin90/Cos72）都编进 `agent24d`"这一支已被推翻，改为**进程外模块**（T11，
> [#342](https://github.com/iDoris-ai/Agent24/pull/342)，2026-09-22 合并）——Sin90 与
> Cos72 均不再编译进内核二进制，而是各自独立仓库的进程外二进制，经 ADR-031 定义的进程外
> 协议（manifest + 握手 + 回调 socket + 受约束代理）挂载。原文保留不改，仅在此追加
> 记录；详见 ADR-031、`docs/specs/SPEC-ME3-OUT-OF-PROCESS.md`、
> `docs/agent/PLAN-ME4-OS-CAPABILITIES.md`。

> **F3 裁决记录（jason，2026-10-07；M2 收口）**：继续使用 `/api/v1/<name>`，保留模块名保留段名单及其双向集合测试，F3 关闭。迁移到 `/api/v1/os/<name>` 会与内核现有 `/os/{name}` 路由冲突，并要求已发布模块 manifest、SDK、调度回调路径和桌面端协同迁移；现有保留段检查已把冲突后果从 daemon panic 降为该模块被拒绝。代价是内核新增顶层路由段会占用同名模块名，因此新路由优先挂在已有段下，新增顶层段须在 PR 说明理由。

### 与记忆（ADR-028）的关系

记忆层保持**领域 OS 无关**：内核提供通用记忆（L0–L4），领域 OS **用但不拥有**它；领域态（Sin90 的 direction/proposal…）留在领域 OS 自己的 DB。换 OS 不动内核记忆。

---

## ADR-030：记忆的所有权维度 = (组织, 空间)；组织为一等实体

**日期**：2026-08-23
**状态**：✅ 采纳（不变量）。F8 已实现所有权维度（PR #140）；其余为后续工作项。
**详细设计**：[`docs/specs/SPEC-ORG-SPACE.md`](specs/SPEC-ORG-SPACE.md)

### 背景

ADR-029 画清了内核 ↔ 领域 OS 的边界，但没定义**记忆归谁**。F1（#139）把领域 OS 的记忆分区键定为 `derive(用户, 模块)` —— **那是个人产品的形状**：它让一条记忆的所有者，是当时恰好登录的那个人。

一旦有两个人，真正的所有者是他们共同关联的**容器**（Team Shared / Finance Private / Customer A），人是它的**访问者**。F1 把容器和访问者压成了同一维。

**这一维写进了存储 key，事后改不动** —— 这是本 ADR 存在的唯一理由。

### 决策：只记不变量，不记表结构

以下八条是**改起来贵**的决定。grant 表的列、workspace 的持久化形态、密级级数、group 是否嵌套 —— 全部**不在本 ADR 内**，留给 F9 被真实需求定形。在没有第二个用户时把那些固化成决定，就是把猜测写成契约。

#### 1. 所有权维度 = **(org, space)**，二者的不可变 ID 进 key

一条记忆属于**某个组织里的某个空间**，不属于某个人。个人部署 = **org of 1**，不是另一套架构、不带特例代码。

#### 2. **变得勤的东西，永不进 key**

这是本 ADR 的脊椎，也是 F1 教训的一般化。按变更频率分层：

| 概念 | 在 key 里 | 多久变 |
|---|---|---|
| Org / Space（**仅不可变 ID**） | ✅ | 几乎不变 |
| Member（我默认在哪个 org 做事） | ❌ | 很少 |
| **Group（部门 / 团队）** | ❌ | **经常** |
| Grant | ❌ | **经常** |
| Workspace（此刻作用域） | ❌ | **每天** |

**推论：部门是一个 Group，不是 key 的一层。** 组织重组是企业里最频繁的结构变更；把 `finance` 编进 owner key，等于每次重组重写全部记忆行。部门**可以**拥有一个隔离空间 —— 进 key 的是那个空间的不可变 ID，不是部门标识。

#### 3. **Space 的 ID 不可变、生成、永不复用**

`display_name` 随便改，不进 key。**第一个 shared space 建立之前必须定死** —— F8 的 `partition_key` 把整个 space 字符串编进 owner key，用名字做 ID 就等于「改名 = 弃数据」。

#### 4. **组织是一等实体，其 id 生成而非派生**

`mem_orgs` + `mem_org_members`，按**成员关系**解析。曾评估过 `org_id = "u:" || user`（零迁移），**否决**：一个身份是用户函数的组织，不是「有一个成员的组织」，而是「披着组织名字的用户」—— 它在获得第二个成员的当天就必须换 id，而那个 id 已经编进了每一把 owner key。

#### 5. **成员资格 ≠ 访问权**

- **Member** 只回答「我默认在哪个 org 做事」。**一人一个 home org。**
- **Grant** 回答「我能碰什么」，**可以指向非成员**。

跨组织协作因此是一条 grant，**不是第二个成员身份** —— 后者会让该用户的 org 解析不出来，进而对他的每一个模块扣留记忆（F8 因此显式拒绝这个状态）。

**没有「org 全员」这种授权主体** —— 它会让本条按构造为假（加入即得权限）。要全员就建一个 group 显式加人。

#### 6. **两个主体的交集**：用户 ∩ 模块

一次交互式访问有**谁在问**（user）和**什么在执行**（module）两个主体，有效权限取**交集**：

> 模块不能超出用户的授权；用户也不能借模块去够模块没被授权的东西。

没有这条，装一个第三方模块本身就是一条越权路径。**「交互式」是准确措辞** —— 定时任务 / 服务账号没有「谁在问」，本模型表达不了（见 SPEC §8）。

#### 7. **作用域 ≠ 权限**

权限说「我可以碰什么」，作用域说「此刻什么在里面」，**两者都要允许**。顾问对两个客户都有合法权限；做 A 时 B 不出现，是作用域的事，不是每天改授权。

#### 8. **不做 deny 规则；执行点在句柄发放**

只做并集。有 deny 就有优先级，有优先级就有「为什么我看不到」查不清的那天。

判定发生在**内核决定把哪些空间的句柄交给这个 (user, module)** 的时候，不是每次查询 —— F8 的形状本来如此（句柄绑死一个分区，没有参数能换）。

### 不能等第二个用户的三件事

其余都能等真实需求。这三件一旦有数据，就重演 F1 的错误：

1. **shared / personal space 的不可变 ID**（决策 3）—— 第一个 shared space 之前。
2. **org/space 是否可能跨物理数据库或地区** —— 今天明确是单 SQLite 文件；数据驻留后补要搬迁全部 owner-keyed 数据。写入多地区数据之前。
3. **agent loop 自己那份记忆的归属**（今天用裸 user id，游离在模型外）—— 它与空间模型产生任何交互之前。

### 明确不做（完整清单见 SPEC §8）

不是沙箱 · 不加密隔离 · 不做行/字段级权限 · 不做配额（F7 仍欠）· **表达不了**：外部系统凭据、服务账号与定时任务主体、委托与破窗、子公司/控股结构、数据驻留与法务封存、空间 stewardship、嵌套 group。

**凭据是相对「组织 Agent」这个目标最大的缺口。** ADR-016 定过「API key 经 keychain 存、内核注入」，那解决的是**存**，没解决**谁能用哪个凭据在哪个空间做什么** —— 后者形状与 Grant 一致，应作为一种受管资源接进同一套授权，本期不做。

### 与既有 ADR 的关系

- **ADR-028（记忆分层）**：不变。本 ADR 定的是那些层里的行**归谁**。
- **ADR-029（内核 ↔ 领域 OS 边界）**：不变。每个领域 OS 拿到的仍是一个能力受限句柄 —— 只是那个句柄现在绑定的是**一个空间**，而不是「用户+模块」。
- **ADR-016（模块权限）**：manifest 声明权限的模型继续有效，本 ADR 是它在**记忆**这一维上的细化：模块声明的 `memory:read/write` 将来要落到「对哪些空间」。

### 后续顺序

**F8b**（判定接缝，行为零变化）→ **F8c**（agent loop 记忆进 personal space，硬门槛 3）→ **F9**（grants / groups，**等第二个真实用户**）→ **F10**（持久化 workspace）。与 M-E 台账（F2/F3/F4/F6/F7）的交错见 `SPEC-ME-FOLLOWUPS.md`。

---

## ADR-031：ME-3 进程外模块的协议 —— 按「缝」分别裁决，不按「大家都用什么」裁决

**日期**：2026-09-02
**状态**：✅ 采纳（裁决 FU-14，解除 ME-3 的开工前置）
**详细设计**：[`docs/specs/SPEC-ME3-OUT-OF-PROCESS.md`](specs/SPEC-ME3-OUT-OF-PROCESS.md)

### 背景

FU-14 把「自定义协议 vs ACP」列为 ME-3 的开工前置。起因是两份互不相干的 vendor 研读同时撞上 ACP：Berd 用它连 `goose serve`（`berd.md` §9），Macro 的 `agent_runtime_protocol` 是「携带 ACP 消息、不解释其载荷」的外层信封（`macro.md` §5）。两个独立团队在同一年选了同一个边界协议，这是一个值得认真对待的收敛信号。

`berd.md` 当时把话说得很准：**「这条是建议，不是结论」**，因为 ACP 的能力覆盖度、与我们审批门和 `ScopedMemory` 的契合度都没验证过。本 ADR 先补上那次验证，再裁决。

### 先补验证：ACP 到底定义了什么（**按版本记，2026-09-02 核**）

**v1（stable，本裁决主要依据）**：

- **传输/编码**：JSON-RPC 2.0。
- **客户端 → agent**：`initialize`（版本与能力协商）、`authenticate`、`session/new`、`session/prompt`、`session/load`、`session/cancel`。
- **agent → 客户端**（反向调用真实存在）：`session/request_permission`（**为工具调用请求用户授权**）、`session/update`、`fs/read_text_file`、`fs/write_text_file`、`terminal/create|output|kill`、`elicitation/create`。
- **扩展机制**：`_` 前缀保留给自定义方法（如 `_zed.dev/workspace/buffers`），所有类型都带 `_meta`，扩展能力应通过能力对象里的 `_meta` 广告出来。
- **记忆/存储**：**截至所核版本，规范未定义通用的作用域记忆/存储 RPC**；`session/load` 是会话恢复，不等价于 Agent24 的 memory。
  > 措辞刻意收窄：能证实的是「schema 里没有」，不是「规范声明它 out of scope」。初稿写成「明确不在其范围内」，比证据强了一格。

**v2（draft，整体需显式版本协商后启用）**：`authenticate` → `auth/login`；`session/load` 取消，由 `session/resume` 承担；**整个 v1 客户端执行面被移除**（`fs/*`、`terminal/*` 全删，v2 的终端只剩展示语义）。

> v2 这条对本裁决**不是中性的**：让 ACP 看起来「形状吻合」的，正是那组反向调用（模块回调宿主要资源）。而它在 v2 里被整个删掉了。把缝 B 押在这组词汇上，等于押一个正在消失的面。

### 关键判断：这里有两条缝，不是一条

把「要不要用 ACP」当成一个问题，是这次差点犯的错误。Agent24 有两条不同的进程边界：

| | **缝 A：壳 ↔ agent 运行时** | **缝 B：内核 ↔ 领域 OS（ME-3）** |
|---|---|---|
| 对象模型 | 会话、提示、工具调用 | 模块、路由、清单、作用域记忆 |
| 谁主动 | 壳发起提示，运行时回调要权限/读文件 | 内核转发 HTTP，模块回调要记忆/事件/审批 |
| ACP 覆盖 | **基本吻合** | **不覆盖** |

ACP 的对象模型是**会话与提示**。ME-3 要过线的是 `DomainModule`/`KernelCtx` 那组东西：清单（`route_namespace`、`event_module`、`data_dir`、`kernel_capabilities`）、模块贡献的 HTTP 路由、`open_store`、以及 `Capability::{Events, Models, Scheduler, Policy, Memory}`。这些在 ACP 里**一个都没有**——记忆更是明确不在其范围内。

### 决策

**1. 缝 B（ME-3）不采用 ACP 作为模块协议。**

采用它意味着 `initialize` 之后的**全部**语义都落在 `_agent24/*` 扩展里。

**公平地说，那并非「只买到信封」**——采用一个成熟外部协议还会买到：framing 与生命周期、取消与进度、版本协商、现成 SDK、错误模型，以及一致性测试。这些是真收益，而我们自造的那条通道**恰恰要自己补齐 framing、取消、超时语义**（见设计文档 §3）。

但它们抵不过两件事：其一，**语义错位**——缝 B 的主语是可安装模块、HTTP 命名空间、模块私有存储、内核能力句柄，不是 agent session/prompt/tool call；把它们塞进扩展等于用别人的骨架长自己的器官。其二，**互操作买不到**——一个通用 ACP 客户端挂载不了它读不懂的 Agent24 领域 OS，而互操作正是 `berd.md` 推荐它的核心理由。加上 v2 删掉了反向执行面，这笔账不划算。

**2. 缝 B 用一条窄的、专用的 JSON-RPC 回调通道**，形状照抄已经付过学费的 `DomainModule`/`KernelCtx`，而不是照抄任何外部协议的对象模型。入站方向根本不需要协议：内核已有 axum，把 `/api/v1/<ns>/*` 反向代理给子进程的监听端口即可。**只有出站（模块 → 内核）方向需要定义**，因为记忆的所有权与分区是内核强制的（ADR-030）。

**3. 但在不花钱的地方对齐 ACP 的约定**：JSON-RPC 2.0；`initialize` 式的能力协商；`_` 前缀 + `_meta` 的扩展惯例。这不是为了兼容，是为了**将来在缝 A 上采用 ACP 时不必再叠一套栈**。

**4. 缝 A 不在本 ADR 内裁决。** ACP 在那里是强候选（`session/request_permission` 与我们的审批门是同一个东西），但 Agent24 今天的 `agent24d ↔ 桌面壳` 走自定义 HTTP+WS，替换它是独立的一次立项。本 ADR 只负责**不把缝 B 的选择做成缝 A 的障碍**。

**5. MCP 同理不采用为模块协议。** 它的对象模型是 tools/resources/prompts——比 ACP 更接近「能力」，但同样不涉及路由贡献、作用域记忆和模块生命周期。三条具体的：tools/resources 表达不了任意 REST/WS 路由与 HTTP 状态/头/流式语义；模块要回调内核记忆时，合理的 MCP 角色反而是「模块作 client、内核作 server」，不是「领域 OS 作 server」；而若用一个通用 `http_request` tool 把全部路由包起来，互操作同样没有，只是把 HTTP 再包一层。

SPEC-MD-ME §5 的 ME-3 行写的是「经 MCP/协议」，那是立项时的猜测，本 ADR 改正它：**MCP 是领域 OS 可以对外暴露的一个面，不是内核挂载它的那条缝。**

### 代价与后果

- 我们要自己维护一个协议。范围被刻意压到最小：**只有出站回调**，入站是纯反向代理。
- 第三方要写 Agent24 领域 OS，得实现这条通道——但它只有几个方法，且与进程内 trait 一一对应，SDK 是薄的。
- 若将来缝 A 采用 ACP，两条缝会是**同一种线格式、不同的词汇表**。这是有意的：词汇表本来就该不同。

### 未验证 / 留给设计文档

- ACP 的 `session/request_permission` 与我们审批门的**字段级**契合度（本 ADR 只核到语义层）；该方法在 v2 中的形态也未核。
- 反向代理下审批的归因与**因果绑定**：设计文档 §6 已判定「相关性句柄不等于门」，绑定动作与 payload 摘要是必需的。
- 这些在 `SPEC-ME3-OUT-OF-PROCESS.md` 里作为公开问题记着，不在本 ADR 内假装已解决。

### 一句必须留下的边界

本 ADR 只裁决**协议选型**。它**不**声称进程外模块是被隔离的——模块与内核同 UID、无沙箱，设计文档 §0 有完整的威胁模型。选型不提供安全性。

---

## ADR-032：AgentEar（语音）与 iDoris（模型网关）接入 Agent24 —— 已接受

**状态**：已接受（2026-09-26 拍板 D1–D4；P0–P2 已于 2026-09-27 交付，#526–#534，v0.4.0 一并发布）。完整规划与证据见 [`docs/design/INTEGRATION-AGENTEAR-IDORIS.md`](design/INTEGRATION-AGENTEAR-IDORIS.md)；§7 待拍板项已由 §8 D1–D4 收口（见下文）；P2 的前置 [`A3-ATTACHED-MODULE.md`](design/A3-ATTACHED-MODULE.md) 经对抗评审后冻结并已实现（A3-1~A3-4）。P3–P5（流式、iDoris provider 接线、gate 闭集执行提案）未做，排在 v0.5.0 之后。

**背景**：jason 的目标是 Agent24 当协调者，一端接 iDoris（本地 2B/7B/27B 千问 + 外部 API 的混合大脑），另一端接 AgentEar（本机语音耳朵和嘴巴）；两个仓库保持独立，只通过通用接口配合。

**提议的决策**
1. **AgentEar 以 A3 附着式模块接入**（设计见 [`docs/design/A3-ATTACHED-MODULE.md`](design/A3-ATTACHED-MODULE.md)；原提议的 A1「内核拉起的 OOP 模块」因 D4 被取代）：AgentEar 由用户自行启动，用注册 token 连上 Agent24 的附着 socket，握手后拿到与 A1 相同的 offer set；反向命令在同一条连接上下发。同时保留独立运行模式。热键、麦克风、会话状态机、打断、TTS 播放都留在 AgentEar，不搬走。Agent24 的角色是**能力提供方 + 执行方**（推理、事件、审批、私有记忆、提案执行），**不做逐轮中继**。
2. **iDoris 以 `agent24-models` 的 OpenAI-compat provider 接入**，不做成 OOP 模块。拆成两个逻辑 provider：`idoris-local`（Local 层，强制 `X-iDoris-Privacy: local_only`）和 `idoris-any`（Remote 层）。iDoris 需要回报实际落点，用来关闭 ME4-S2 R13 的缺口（回环端点背后可能转发到外部）。
3. **隐私分四层**：音频和原始转写不出本机 → manifest 的 `model_access` 决定 Privacy → 调 iDoris 时强制带 local_only 头 → iDoris 在没有本地候选时 fail-closed。
4. **分阶段**：P0 拍板 ADR-0008 §5 的六问 → P1 AgentEar 直连 iDoris（零代码）→ P2 AgentEar 以 A3 附着（非流式、单轮；前置是 A3 设计冻结）→ P3 推理回调流式（排在 v0.5.0 之后，目标首字 ≤3s）→ P4 接入 iDoris provider → P5 gate 闭集执行提案。

**已知缺口**
- 推理回调和反向代理都不支持流式：非流式首字 4.86s，直连流式 2.80s。
- `IDORIS_URL` 没有接线。
- REST `/api/v1/chat` 固定走 `Privacy::Any`。
- gate 的可执行动作还是空集。

**2026-09-26 jason 拍板**（设计文档 §8）：
- P2 可以先上非流式；
- LAN/Tailscale 算远程；
- AgentEar 保留自带的小模型以便独立运行，需要更强能力时接 iDoris，全部可配置；
- TCC 权限留在 AgentEar。

因为最后一条，AgentEar 的推荐接入方式从 A1「内核拉起」改为 **A3「附着式模块」**：AgentEar 自己启动，连上 Agent24 后拿到同一套 offer set。Agent24 需要为附着生命周期单独做一份设计（P2 的前置）。P0 加一个 TCC 实测 spike。

**原「仍待拍板」五项的收口**（2026-09-27，按设计文档 §8 D1–D4）：
1. P2 是否允许先上非流式 → **已决（D1）**：可以。
2. LAN/Tailscale 节点算不算「本地」→ **已决（D2）**：算远程。
3. 独立模式下是否保留自带小模型边车 → **已决（D3）**：保留，推理路径三档可配置。
4. TCC 权限归属 → **已决（D4）**：留在 AgentEar；因此改走 A3，A1 的 TCC spike 不再阻塞 P2。
5. AgentEar 开机自启与「由 Agent24 拉起」的冲突 → **A3 下不存在**：Agent24 不拉起 AgentEar，自启只由 AgentEar 自己的 LaunchAgent 负责；双实例由 AgentEar 单实例锁 + A3「每模块同时最多一代」（第二条连接 `busy`）两道防住。

**ADR-0008 §5 六问的答复**（jason，2026-09-27）：
| # | 问题 | 答复 |
|---|---|---|
| 1 | 事件通道 | A3 下经 SDK 回调 `_a24/events/emit`（`kind: agentear.event`，payload 为 `agentear.event/1`）；不走 stdout JSONL / 本地 HTTP / WS |
| 2 | 热键归属 | AgentEar |
| 3 | 麦克风与播放归属 | AgentEar（打断依赖其进程内播放状态） |
| 4 | 模型、音色、`commands.json` 的配置归属 | AgentEar 自管，是唯一真相；Agent24 只读展示 |
| 5 | TCC | AgentEar（同 D4） |
| 6 | 回执留档 | Agent24（P3 设计） |

**B5 已决**（jason，2026-09-27）：AgentEar 与 Agent24 断连后，若独立模式推理走本机边车则自动回到独立模式，否则停止监听并提示；设置可改。任何情况下不得把附着时受 `local_only` 约束的请求改发远端。

**仍开放**：见 A3 设计 §11（Q1 桌面端是否显示回复文本、Q2 配对 UX、Q3 第二条连接策略、Q4 P2 是否持久化 transcript）。

---

## ADR-033：`agent24-decide` 位于 L3，D0-1 只定契约、不接入任何调用点

**日期**：2026-10-07
**状态**：✅ 采纳（D0-1，见 [`docs/agent/PLAN-DECIDE.md`](agent/PLAN-DECIDE.md) D0-1 行；方案见 [`docs/research/DECISION-MODELS.md`](research/DECISION-MODELS.md) §7.3）。2026-11-04 补注：D0-3 起 agent24d 已接入该 crate（`agent24d/src/decide_routes.rs:14`，`/api/v1/decide/profile`），正文「agent24d 不感知这个 crate」已过期

### 背景

M1 真机验收反复暴露规则式意图判断（`retain.rs` 的 `explicit_remember`）的天花板：中文口语穷举不完，一修再修（#680）。`DECISION-MODELS.md` §7 的结论是「规则兜底 + 决策模型判断」的分层架构，`PLAN-DECIDE.md` 把它拆成 D0–D4。本 ADR 只记录 D0-1 这一片——新增 `agent24-decide` crate 本身——落在架构里的什么位置，以及它刻意不做什么。

### 决策

1. **分层位置：L3 内核能力服务**，与 `agent24-models` / `agent24-tools` / `agent24-policy` 同级。理由：它和这些 crate 一样是「被 L4/L5 调用的无状态能力」，不持有 run 生命周期（L4 的职责），不做权威持久化（L2 的职责），也不是契约层的纯类型（L0 已经有 `agent24-protocol` / `agent24-domain`，`agent24-decide` 的类型不是内核↔领域 OS 的边界契约，不该塞进 L0）。`docs/ARCHITECTURE-LAYERS.md` 的 L3 表与依赖表已各加一行，状态标 🟡（代码与测试在 main 上，但未接入任何产品路径）。
2. **依赖最小化**：只依赖 `serde` / `serde_json`（workspace 既有）+ `async-trait` / `thiserror`（照搬 `agent24-models` 等 crate 已经在用的同一做法，不引入新的依赖范式）。不依赖 `agent24-protocol`、`agent24-domain`、`agent24-models` 或任何其它内部 crate——D0-1 的契约是独立的，这样 D1 接线时才有自由在 `agent24-agent`、`agent24d` 或两者之间决定挂载点，而不被过早的依赖方向绑住。
3. **D0-1 不接入任何现有调用点**（`PLAN-DECIDE.md` §4 的硬约束）：`agent24d` 不感知这个 crate；`retain.rs` 等现有规则判断的行为零变化。`DecisionService` 目前只有 `RuleBackend` 一个实现，Encoder/Deep/LlmSimulation 后端是 D0-5 评测过关之后才接入的 D1+ 工作。
4. **A 类判断永不进入**：本 crate 的类型系统不提供任何「决策结果可以放宽权限」的路径——`Outcome` 只有 `Decided` / `Abstain` / `Unavailable` 三态，没有能越过审批门、WriteGate、Authorizer 等不变量的出口。调用方要用决策服务的输出收紧动作（执行/反问/交人），而不是绕过既有的确定性代码。
5. **不静默降级**：`DecisionService::decide` 的级联规则是——规则命中立即返回 `Decided`（短路，不下探）；某层 `NoConclusion` 就下探到下一层，但可以留下一个非最终的 `floor`（`BackendOutcome::NoConclusion { floor }`，空表示这层确实什么都没给出，`RuleBackend` 未命中时就是这种情况）；某层 `Unavailable` 就立即停止级联，返回 `Outcome::Unavailable` 并带上**上一个真正留下过非空 `floor` 的层的结论**（没有就是空），绝不跳过失败层去问更深的后端，也绝不替失败层编造一个结果。单测 `unavailable_layer_stops_the_cascade_without_downgrading`（没有 floor 可带，确认不降级）/ `unavailable_layer_carries_the_last_floor_forward`（有非空 floor，确认原样带上）/ `an_empty_floor_carries_forward_as_empty_not_as_a_fabricated_answer` 锁定这三种情形。
   > 2026-10-07 评审修正（#688 R2/R4 M3）：本条原先的措辞和 `unavailable_layer_carries_forward_the_rule_layers_conclusion` 这个测试名，描述的是一条当时并不存在的路径——`floor_answers` 只在 `NoConclusion` 分支被置空，`Decided` 一律直接返回，所以"携带结论"从未被走到，测试也没断言 `answers`。按 `PLAN-DECIDE.md` §0 的要求把这条路径真正接通（`BackendOutcome::NoConclusion` 改为携带 `floor: Vec<Answer>`），而不是删掉这段描述。
6. **`llm_simulation` 标记由 `DecisionService` 强制，不只是构造函数**：`Answer::new` 接收 `BackendKind`，当传入的后端是 `LlmSimulation` 时无条件把 `calibrated` 覆盖为 `false`——但这个参数是 `evaluate()` 实现自己选的，不保证等于该后端 `DecisionBackend::kind()` 的真实值。**真正的强制点在 `DecisionService::decide`**：每个后端返回的 `Answer`，都会在 `evaluate()` 返回后立刻用该后端自己的 `kind()` 重新盖章（`Answer::normalized_for`），不信任后端在构造 `Answer` 时自报的 `BackendKind`。单测 `decide_normalizes_calibrated_by_the_backends_real_kind_not_its_self_report` 锁定：一个 `kind()` 返回 `LlmSimulation`、但 `evaluate()` 用 `BackendKind::Encoder` 构造答案的假后端，经 `decide()` 后 `calibrated()` 仍必须为 `false`。
   > 2026-10-07 评审修正（#688 R2/R4 M1）：本条原先说"不是靠调用方自觉遵守的约定"，但 `Answer::new` 的 `backend` 参数恰恰是自由参数，`service.rs` 原先从不拿它对 `backend.kind()` 做核对——评审用独立探针 crate 实跑出反例（后端自报 `kind()=LlmSimulation`，`evaluate()` 里传 `BackendKind::Encoder`，得到 `calibrated=true`）。现在改为由 service 统一归一化，上面这句话才成立。
7. **没有全局默认阈值，反序列化走同一条校验**：`ThresholdBands` 不实现 `Default`，也没有零参数构造函数；`execute_at` / `escalate_below` 必须按决策点显式传入并校验（范围、次序），`docs/agent/PLAN-DECIDE.md` §0 明确禁止「全局 0.5 默认」。`Deserialize` 同样经过 `ThresholdBands::new` 校验（`#[serde(try_from = "RawThresholdBands")]`），不是一个绕过校验的平行通路。
   > 2026-10-07 评审修正（#688 R4 M2）：本条原先遗漏了反序列化这条路径——`#[derive(Deserialize)]` 会直接填充私有字段，完全跳过 `new()` 的范围/次序校验；评审实跑出次序颠倒的 JSON（`execute_at=0.2, escalate_below=0.9`）反序列化成功，且因为 `action_for` 先判断 `p >= execute_at`，结果是整个概率区间都变成 `Execute`——方向正好是「放宽」，与 lib.rs 的硬约束相反。

### 代价与后果

- 现在没有任何代码路径消费 `agent24-decide`——这是有意的：D0-1 的验收是「契约能表达 D0-4/D0-5 需要的所有场景」，不是「立刻提升记住意图的准确率」。D1 才接线。
- 因为不依赖 `agent24-protocol`，`DecisionRequest`/`Decision` 暂时不是 wire 类型；D1 接入 REST（如果需要）时要么在 `agent24d` 里补一层映射，要么回来给这些类型加 `agent24-protocol` 依赖——留给 D1 决定，不在本 ADR 内假装已解决。

---

## ADR-034：`agent24-decide` 的决策日志契约由 `agent24d` 实现，不是 `agent24-store`

**日期**：2026-10-07
**状态**：✅ 采纳（D0-2，见 [`docs/agent/PLAN-DECIDE.md`](agent/PLAN-DECIDE.md) D0-2 行）

### 背景

D0-2 要求"在 `agent24-decide` 里定义写入/追加/导出/删除的 trait（不让 decide crate 依赖 store）；store 侧实现，或在 agent24d 组合"——即把哪一侧实现 `agent24_decide::log::DecisionLog` trait 留给本 PR 决定。

### 论证

`docs/ARCHITECTURE-LAYERS.md` §1.1 记录的是一条已经在代码里成立的事实，不是一条可协商的风格建议："依赖方向一律向下，没有向上依赖"——`agent24-store` 是 L2，`agent24-decide` 是 L3；表里每一行 L3 crate（`policy`、`scheduler`、`agent`…）都依赖 `store`，没有一行反过来。如果让 `agent24-store` 实现 `DecisionLog`，`agent24-store` 就要 `use agent24_decide::...`，这是本仓库依赖图里第一条"低层依赖高层"的边，且没有对应的架构收益——ADR-033 #2 已经把 `agent24-decide` 设计成零内部依赖，目的就是让 D1 自由选择接线点；如果 D0-2 反过来把 `agent24-store` 焊到 `agent24-decide` 上，等于提前替 D1 做了这个选择，且选的是一个打破既有依赖方向的选项。

另一个选项——把 `agent24-store` 的持久化方法改成直接消费 `agent24-decide` 的富类型（`Answer`、`Decision`）——在实现上也不通：`Answer` 字段私有、无 `Deserialize`（ADR-033 的设计：这个类型"目前不从进程外接受"），`agent24-store` 没有办法把一行 JSON 文本读回一个 `Answer`。这进一步说明两个 crate 的类型本来就不该互相知道对方的存在。

`agent24d`（L5）已经是 `agent24-store` 与多个 L3 crate 的组合根（`agent`、`comm`、`mcp`、`memory`、`models`、`policy`、`scheduler`、`tools`、`workspace`——见 §1.1 的依赖表）。给这张表加一行 `decide`，让 `agent24d` 实现 `DecisionLog`（把 `agent24-decide` 的 DTO 翻译成 `agent24-store` 的 plain 字段，反向翻译导出结果），是把"两个互不知道对方的 L3/L2 crate 需要被接到一起"这件事放在它本就该发生的地方。

### 决策

1. `agent24-decide::log::DecisionLog` 的具体实现（真正写库的那个 struct）属于 `agent24d`，不是 `agent24-store`，也不是 `agent24-decide` 本身。D0-2 **不新增这个实现**——跟 D0-1 的 `RuleBackend` 一样，trait 本身先有形状，真正的消费者是 D1（记住意图 + 召回门控接上决策服务那天）。
2. `agent24-store` 新增的 `decision_log.rs` 只用自己的 plain DTO（`NewDecisionLogEntry`/`DecisionLogRow`/…），每个 JSON 形状的字段都是"已经序列化好的字符串"，`agent24-store` 从不解析或构造 `agent24-decide` 的任何类型。`agent24-decide` 新增的 `log.rs` 同理不引入 `agent24-store` 依赖。两个 crate 对"决策日志"这件事各有一份独立的类型定义——这是故意的重复，不是疏漏：合并它们需要其中一个依赖另一个，而方向在今天的架构下无论哪边都不成立。
3. `agent24 decide export`/`delete`（CLI）**不经过** `DecisionLog` trait，也不经过 daemon 的 REST 层——直接用 `agent24-store::Store::open` 打开 `~/.agent24/agent24.db`，和 `agent24 os install`/`uninstall` 不走 daemon 的理由相同（见 `agent24-cli/src/main.rs` 里 `os_local`/`cmd_decide` 各自的文档注释）：决策日志是"用户随时能查看、导出、删除自己的本地数据"这件隐私功能（§2.3），不应该依赖一个可能没在跑的进程。SQLite WAL 模式本来就允许多个进程并发读写同一个文件，`Store::open` 的连接参数已经按这个前提配置（`busy_timeout`、`journal_mode = WAL`），这不是新引入的并发风险。
4. 因此 D0-2 交付的不是一个端到端可用的日志管线，而是三块独立但彼此吻合的契约：`agent24-decide::log`（D1 写入时用的形状）、`agent24-store::decision_log`（SQLite 持久化）、CLI 的直接读写（维护工具）。D1 接线时要做的翻译工作——把真实 `DecisionService::decide()` 的结果变成一个 `LogEntry`，调用某个实现了 `DecisionLog` 的 `agent24d` 内部类型——此刻还没有人写，留给 D1。

### 代价与后果

- 两套 DTO（`agent24-decide::log::LogEntry` 与 `agent24-store::decision_log::NewDecisionLogEntry`）字段基本对应但类型不同（例如 `FinalAction` 枚举 vs 裸 `String`），D1 接线时需要写一层显式映射；这层映射目前不存在，也没有测试覆盖，因为没有调用方。
- CLI 直接打开 `agent24.db`，意味着将来如果决策日志需要经过某种访问控制（例如多用户、远程 attach），现在的直接文件访问路径要重新考虑——D0-2 的隐私模型是单用户单机，这个前提目前成立，但不是永久保证。

---

## ADR-035：iDoris Admin session token 由可信 launcher 通过匿名 inherited FD/HANDLE 一次性交付

**日期**：2026-10-08
**状态**：⚠️ 部分取代（2026-11-17 订正；初标 2026-11-12，S0-8。原文：✅ 采纳（jason 明确拍板；追踪 issue：Agent24 #765））

**部分取代（2026-11-17）**。S0-8 的两份正文里，只有 [ADR-046](adr/ADR-046-idoris-managed-host.md) 取代本篇的节。[ADR-KB-02](knowledge/ADR-KB-02-HOST-AUTHORITY.md) 记的是知识库登录态和短期凭据 C，不取代本篇任何一节。

被 ADR-046 取代的节（现行见该篇 D3、D6；IL-13 #1472，S2-2 #1790）：

- 决策 1 的后半：第二条匿名管道交给 Agent24 Electron main 的专用 inherited FD。
- 决策 3：Electron main 读 65 字节帧，token 只驻留 main 进程内存。
- 决策 4：renderer 只获得零参数 `idorisStatus()`，由 main 里的 Admin HTTP client 访问冻结路由。
- 决策 5 里「写完两条管道后 launcher 丢掉自己的副本」：daemon 在该子进程这一代的内存里保留副本，用于本机 Admin 就绪检查，子进程结构丢弃时一起丢掉；不交给桌面。
- 信任边界里「消费 token 的 Agent24 Electron main」：消费者是 daemon 的 supervisor。

仍有效：决策 1 的前半。daemon 生成一次性 Admin session token，经匿名 stdin 管道交给它拉起的 iDoris（`serve --admin-token-stdin`）；token 不进 argv、环境变量、普通文件、stdout/stderr 或日志。决策 2（Windows 用显式 allowlist 的 inherited HANDLE，禁止继承全部句柄）没有被取代。当前 `supervisor.rs` 只有 stdin 管道，HANDLE 白名单未在该文件落地，见 ADR-046 D3 的 FU。

下面的正文保留 2026-10-08 的原文，供对照。上文列出的条款以 ADR-046 为准。

### 背景

iDoris M4 的 Admin v0 是独立 loopback listener，Bearer session token 只用于本机管理面。Agent24 只消费 iDoris，不拥有/拉起 iDoris，因此不能为了状态卡把 Agent24 改成 iDoris process owner；但 Electron main 又必须拿到同一枚 Admin token，且 renderer 永远不能拿到它。

### 决策

1. **macOS/Linux**：可信 parent launcher 每次启动生成一枚新的 64 位小写 hex Admin session token，通过两条独立的 **anonymous one-shot pipe** 分别交给 iDoris stdin（现有 `serve --admin-token-stdin`）和 Agent24 Electron main 的专用 inherited FD。argv 只允许出现非秘密的 FD 编号选择器；token 本身不得进入 argv/env/普通文件/stdout/stderr/log。
2. **Windows**：保持同一权威模型，改用显式 allowlist 的 inherited HANDLE；不得用“继承全部 handles”的宽泛配置。
3. Electron main 只读一次 65-byte canonical frame（64 hex + `\n`），有界超时，随后立即关闭 FD/HANDLE；token 只驻留 main-process memory。renderer/preload return value、browser storage、generic backend proxy 均不得得到 token。
4. renderer 只获得零参数、固定功能的 `idorisStatus()`；renderer 不能提供 host/URL/path/header/port/token/FD selector。Admin HTTP client 固定 `127.0.0.1` + trusted non-secret port config，只访问冻结的 Admin route；M4 read path 不跟随 redirect、不使用 proxy、5s timeout、响应体 ≤256 KiB、错误只返回有限 typed state。
5. token 为 per-launch session secret；launcher 在两条 pipe 完成写入后立即关闭写端并丢弃（可控内存中尽可能清零）自己的 token 副本；重启/轮换使旧 token 失效，不跨 launch 持久化或复用。

### 信任边界与安全假设

**信任**：token mint/handoff 时的 parent launcher、iDoris Admin listener/auth、消费 token 的 Agent24 Electron main。
**不信任 token**：Electron renderer/web contents、preload 返回值、普通子进程、shell/argv/env diagnostics、文件/日志/crash text、远端或非 loopback host。

安全保证依赖这些假设：launcher 使用 CSPRNG；只把每个 pipe 的读端继承给目标 child，并且只有在同时提供一个合法 selector 时才继承 secret FD；未使用端点立即关闭且默认 non-inheritable/CLOEXEC；Agent24 main 在继续 spawn descendant 前完成读取/关闭；非法/重复 selector 会在继续启动前关闭所有被参数明确声明且可安全识别的 token FD 候选；iDoris Admin 始终 loopback-only 且 bearer fail-closed；renderer IPC 保持 least-privilege、zero-arg、read-only。

### 失陷情形 / 保证边界

- **可信 launcher 在 mint/handoff 前或过程中被攻破**：这是 root-of-trust compromise。攻击者可读/替换 token 或启动恶意 consumer；pipe 无法保护生成 secret 的组件。恢复动作是终止受影响进程、轮换/重启 session、先恢复 launcher 完整性。
- **launcher 在成功 handoff、关闭两条写端并丢弃 token 后才被攻破**：单凭 launcher 自身不应再能恢复已经交付的旧 token，因此不会自动泄露既有 session；但攻击者仍可控制未来 launch，若同时具备读取其它进程内存/FD 的 OS 权限，则落入下面的 OS-level attacker 情形。
- **Electron main 被攻破**：攻击者可读 main memory 里的 token 或滥用 main 已有 Admin 权限。该方案保护 renderer compromise，不声称能保护已失陷的 trusted consumer。
- **iDoris 被攻破**：Admin 权威和模型控制完整性失效，与 secret transport 无关。
- **renderer 被攻破**：按本 ADR，renderer 仍拿不到 token；剩余风险是滥用 main 暴露的窄 IPC，因此 M4 IPC 必须固定、零参数、只读。
- **root/admin/debugger，或同账号下具备 OS 授权的进程检查能力的 attacker**：可能直接读进程内存/handle 或篡改进程，超出本机制保护范围。
- **crash/core dump**：main memory 中仍可能包含 token；禁止显式把 token 放进 error/crash payload，并保持 per-launch 生命周期。
- **FD/HANDLE 误继承**：可能把 token 泄漏给 descendant；用 default non-inheritance/CLOEXEC、显式 allowlist、读后立即 close 和 bearing tests 防御。
- **token 泄漏后的 replay**：仍存活的 session token 可在本机重放；用每次启动随机 token + restart/rotation invalidation 降低窗口。

### 备选与取舍

argv 会暴露给 process listing；env 容易被继承/诊断 dump；0600 普通文件虽然可接受但引入 at-rest、cleanup、backup/indexing 风险；OS keychain 更适合长期 credential；localhost bootstrap endpoint 又需要第二套 bootstrap auth。匿名 inherited pipe/FD/HANDLE 是成熟的 process-launch secret-handoff 模式之一，最匹配“一次启动 session secret”，但本 ADR **不**声称它零风险或是唯一行业标准。

---

## ADR-036：硬件探测与整机内存账归 Agent24（`agent24-hw`），模型选型归 iDoris

**日期**：2026-10-15
**状态**：✅ 采纳（jason 2026-10-14 拍板；设计见 [`docs/design/HW-TIERS-capability-hardware-matrix.md`](design/HW-TIERS-capability-hardware-matrix.md)，#952，Codex 挑战 3 轮通过）

### 背景

硬件探测今天写在 `agent24-decide::hw`，只有决策服务会调用，daemon 开机并不探测；iDoris 另有自己的 `host_facts.rs`（只取总内存 + CPU 型号）和 `idoris-recommender`（LLM 常驻 / 临时准入）。两个进程各自以为整机可用内存归自己，会同时按「整机预算」装模型，合起来超载。同时产品需要「能力 × 硬件」的透明对照与零配置自动匹配（jason 2026-10-14 需求）。

### 决策

1. **硬件探测与整机内存账归 Agent24，新增 crate `agent24-hw`**，daemon 启动时探测并落盘，其他模块读它的结果。`agent24-hw` 不依赖任何其它内部 crate（L3 叶子，与 `comm`/`decide` 同类），iDoris 可直接依赖它。探测范围：内存、芯片、GPU / 独显显存、加速器、**全部内置与外接磁盘**、电池、OS、运行时；字段取不到时逐项按保守规则处理（设计 §3.2）。
2. **模型相关（选型、量化、加载）归 iDoris**：iDoris 在 Agent24 分给它的 `allocated_budget_bytes` 内用 `idoris-recommender` 挑 LLM。`HostFacts.ram_gb` 保持真实物理内存，不得把剩余预算伪装成 RAM 传入（会重复扣系统保留，并扭曲 `min_ram_gb` 硬门槛）。该入参 iDoris 尚未提供，是 HW-3 的前置，由 iDoris 侧实现。iDoris 部署在别的机器时自探，但使用同一个 `agent24-hw`。
3. **档位只用数字 1–6 档**（1 = <8GB、2 = 8、3 = 16、4 = 24、5 = 32–<64、6 = ≥64，GiB 口径），用于展示；准入按扣掉系统保留与 App 开销后的**整数字节预算**计算。跨边界一律传整数字节。
4. **能力声明「能力梯」**：每个能力声明一条从好到差的梯级（硬件需求 + 质量），终止于 `cloud` 或 `unavailable`；第三方 domain OS 在 `domain-os.yml` 以同一 schema 声明，CI 准入。不声明的模块不得合入。
5. **云端补位默认关，且开关必须由 `ModelRouter` 强制执行**，不能只在能力计划里过滤：今天 `Privacy::Any` 的请求在本地失败时会回退 Remote，路由器不知道这个开关。关闭时 `tier_order` 不含 Remote。验收：云端关 + 本地故障 + Remote 可用 → 必须拒绝。
6. **降级自动、升级需确认**：内存不足时调用点临时降一级并透出 `served_rung`；换机或加内存后只推荐升级，下载仍走 `DownloadConsent`。本地模型加载经 agent24d 唯一准入点（lease，原型阶段串行），防并发加载同时越过预算。
7. **`agent24-decide` 的 T0–T3 改读平台档位，其余规则原样保留**：1 档 → T0，2 → T1，3、4 → T2，5、6 → T3；模型目录所在盘 < 2GiB → T0、无加速器或电池 → 最多 T1、未同意下载锁 T0、用户覆盖只能降档、`hardware_tier` 与 `effective_tier` 分开记，全部不变。验收是 `tier.rs` 现有边界测试断言不改仍通过。

### 对既有 ADR 的修订

- **ADR-033 #2（`agent24-decide` 零内部依赖）**：新增唯一一条对 `agent24-hw` 的依赖，替换 decide 自带的 `hw` 模块。`agent24-hw` 本身零内部依赖，所以 decide 的依赖图仍无环、无向上边；D1 自由选择挂载点的前提不变。

### 备选与取舍

- **继续各探各的**：重复代码事小，真正的问题是双重记账。否决。
- **由 iDoris 探测并管理整机内存**：iDoris 不一定与 Agent24 同机部署，且语音、沙箱、磁盘等非 LLM 能力只有 Agent24 关心，整机账不该放在只懂 LLM 的一方。否决。
- **把剩余预算当作 `ram_gb` 传给推荐器**：见决策 2，语义错误。否决。

### 代价与后果

- iDoris 需要新增 `allocated_budget_bytes`（单独 issue，不在本仓库实现）；在它落地前 HW-3 的 LLM 对接用 Agent24 内置静态梯。
- `ModelRouter` 要改一处（云端开关），属于 HW-4。
- 表中体积与内存数字在 HW-5 实测前都是草案。

---

## ADR-037：产品形态与进程模型 —— agent24d 是本体，外壳都是客户端

**日期**：2026-10-26
**状态**：✅ 已接受（决策 1–5；2026-11-04 订正。产品方向由 jason 2026-10-26 拍板；#1249 合入、`CORE-5-MIGRATION-GUARD-DESIGN.md:200` 记为已接受，实施 PR 见 #1292、#1295、#1301、#1364、#1371、#1378、#1428、#1528、#1540）。决策 6（手机遥控）仍待遥控设计，不在本次接受范围；G-API-4（事件流授权）与「桌面默认改走常驻服务」是后续里程碑。原状态「🟡 提议…批准前不派生产实现」已作废
**事实基线**：main `3a433bb0` 只读调查，逐条证据见 [`docs/tracking/2026-10-26/SOURCE-ADR-037-facts.md`](tracking/2026-10-26/SOURCE-ADR-037-facts.md)。这份清单随本 PR 入库。

### 背景

jason 2026-10-26 描述的产品形态是：Agent24 是要下载运行的客户端产品；Mac 先发，后端（模型运行时、框架）适配后再发 Windows 和 Linux；移动端只做交互、控制和基础预览；另有 TUI，用于开发和基础的恢复测试，桌面能做的它都要能做；开发者可以直接调 Agent24 的 HTTP API。所有能力都由 Rust 核心进程 agent24d 提供。

对照代码，分层已经大体如此（ADR-026；`docs/ARCHITECTURE-LAYERS.md`），但进程归属、鉴权和外壳对齐三处与这个形态不符：

1. **daemon 归桌面所有。** `BackendManager` 用 `agent24d serve --port 0` 拉起子进程，桌面退出即 SIGTERM（`apps/desktop/src/main/backend-manager.ts`）。常驻底座其实大多已有：单例锁 `daemon.singleton.lock`、发现文件 `~/.agent24/daemon.json`、桌面复用外部 daemon（`tryReuseExternal`）、macOS LaunchAgent（`agent24 service install`，`rust/apps/agent24-cli/src/service.rs`）。缺的是：产品默认不走常驻；没有 systemd 和 Windows 的对应实现；TUI 连不上已有 daemon 时会自起一个 `--ephemeral` 内存库实例，数据不共享。
2. **只有一个全权 token。** legacy 模式下，`daemon.json` 里的 token 能调全部路由。capability 令牌库（mint、吊销、TTL、代际、22 个 `Operation`）已经实现，但 `server.rs:required_operation` 只区分 models、mint、revoke 三类，资源一律按 `Resource::global()` 处理。宿主令牌只经 `--host-bootstrap-stdio` 交给父进程，这个通道只有 Unix 实现，`daemon.json` 也不含 token。所以**常驻 daemon 目前没有任何路径给第二个客户端发令牌**。REST 没有 Host/Origin 校验，只有 WS `/events` 拒绝带 Origin 的请求。桌面的 `backendProxy` 会替渲染进程把任意路径带上全权 token 转发出去。
3. **TUI 远未对齐。** TUI 只有 Runs、Approvals 和事件流，没有聊天输入。`protocol/openapi.yaml` 共 75 个操作。CLI/TUI 约覆盖 26 个，这是粗计：按路径前缀在 CLI 源码里做子串匹配，可能偏高。kernel router（`build_router_with_modules`）约有 43–49 个处理器，此外还有 comm、attached 和模块路由，没有逐条计数。这些数字只作现状描述，TUI 覆盖 CI 的基线以 TUI-1 实际统计为准。
4. **与既有文档冲突。** ADR-027 让移动瘦壳经 HTTP/WS 直连 daemon；Deployment 文档写的是 PWA 加 tailscale；ADR-022 的默认 oMLX 只适用于 Apple Silicon；`packages/node-daemon` 这个 v1 mock 仍被打进所有平台的安装包。

### 决策

1. **agent24d 是产品本体，外壳都是客户端。** 能力只在 daemon 里实现，以 v1 REST/WS 暴露（OpenAPI 是契约），外壳不得自带能力实现。外壳只能做三类事：展示、操作系统集成（托盘、窗口、通知、文件选择）、拉起 sidecar 界面。现存的例外按计划迁回 daemon 或 iDoris：桌面直接调 oMLX 的 detect/start/warmup/stop IPC（归属依 ADR-036）。`packages/node-daemon` 定位为契约测试用的参考实现，不再进入任何安装包。

2. **每个用户一个常驻 daemon，生命周期不随任何外壳。**
   - 由各平台的用户级服务托管：macOS LaunchAgent（已有）、Linux `systemd --user`、Windows 登录时启动的计划任务。都以当前用户身份运行，不需要管理员权限，不做系统级服务。
   - 桌面端首次运行时，征得同意后安装并启动常驻服务；用户拒绝则退回现在的子进程模式，此时单例锁仍保证同一数据目录只有一个 daemon。
   - 桌面退出默认不停 daemon，日程和后台 run 继续执行；托盘提供「完全退出（停止后台服务）」。
   - 外壳统一按 `daemon.json` 发现并接入。TUI 和 CLI 发现不到 daemon 时，提示并启动常驻实例（`agent24 daemon start` 或 `agent24 service install`），不再默认起 `--ephemeral`。`--ephemeral` 只留给测试和显式的恢复诊断，并在界面上标明「临时实例，数据不保存」。
   - **服务模式的启动与存活**：现在 capability 模式强制要求 `--host-bootstrap-stdio`（`server.rs:validate_auth_startup`），父管道 EOF 后 daemon 关机。新增服务模式：`serve --auth-mode capabilities --enroll-endpoint`。这个模式不需要父管道，存活只受服务管理器和 `POST /shutdown` 控制，宿主权限一律经决策 3 的登记握手获得。这条修订 open-design ADR-005 中「capability daemon 由桌面拉起并绑定父进程」的约束：父进程绑定只在子进程模式下成立。ab/weknora 的 KB-HOST-01 PR-A2（#1184）和 OD-M11 F11.1 让桌面经 stdin 管道拥有 daemon，按本条改为「子进程模式退路」，不作为产品默认。
   - **外壳与 daemon 退出时的生命周期归属**：

     | 对象 | 外壳退出 | daemon 停止或重启 | 依据 |
     |---|---|---|---|
     | Creative / Open Design sidecar（桌面拉起的界面服务） | 随桌面停止（属于外壳） | 断开；桌面重连后重新附着 | `main.ts:will-quit` |
     | 附着模块（AgentEar） | 不受影响 | 断开；按 A3 §5.6 由模块自行重连，期间回到独立模式；不是本机边车时停止监听（ADR-032 B5） | A3-ATTACHED-MODULE、ADR-032 |
     | 进程外领域 OS 与模块进程 | 不受影响（归 daemon 监管） | 随 daemon 排空并停止；重启后按启用状态恢复 | ADR-029/031 |
     | 本地模型加载 lease | 加载者是外壳时随外壳回收 | 全部回收；重启后按需重新准入 | HW-TIERS §准入 |
     | 进行中的 run / 审批 | 不受影响 | 按现有的停机排空与持久审批恢复处理 | SHUT、H3 恢复 |

   - **版本协商与升级**：
     - `GET /health` **新增**两个字段：协议版本和迁移水位。现有 `Health` 只有 `status/version/backend`（`agent24-protocol/src/types.rs`），所以这是 OpenAPI 契约变更，要纳入 G-API-3 的一致性 CI。外壳接入时比对版本：协议不兼容就拒绝接入并提示升级，不做静默降级。`tryReuseExternal` 也要补这项校验，现在它只看 health。
     - 服务二进制由桌面安装器负责更新：替换二进制，排空旧 daemon，再启动新 daemon。
     - **迁移前一致快照，失败整体回滚**。daemon 会自动迁移的库都要覆盖，目前是 `agent24.db` 和 `memory.db`（`server.rs` 的 `open_memory_base`）。步骤：
       1. 持单例锁，停止写入；
       2. 对每个库做 WAL checkpoint（TRUNCATE），然后用 SQLite backup API 一起快照；
       3. 全部库迁移成功后，才写 `daemon.json` 并发布就绪；
       4. 任何一个失败，就关闭全部连接，整体恢复快照（连同删除残留的 `-wal`/`-shm`），然后进入**停靠状态**，不退出：
          - 在数据目录写 `migration_failed` 标记，记录失败版本、迁移号和错误；
          - daemon 继续运行，但只提供 `/health`（`status=migration_failed`，附原因）和只读诊断端点，不开业务路由，也不重试迁移；
          - 进程不以非 0 退出，避免 LaunchAgent 的 `KeepAlive{SuccessfulExit:false}` 每 10 秒拉起一次，反复做整库快照（`agent24-cli/src/service.rs`）；
          - 外壳看到 `migration_failed` 后给出明确提示。
          
          标记只有两种方式清除：安装器换回旧二进制后清除；或者用户执行 `agent24 daemon repair --retry-migration`。后者属于提升级操作，必须走停靠态 daemon 的诊断端点，由 daemon 校验在场证明后才清除标记；不允许 CLI 离线直接改标记，否则同 UID 进程也能做，提升级就没有意义。
          - 停靠态下 `/health.status=migration_failed`，`tryReuseExternal` 和其他外壳都必须把它识别为「不可复用、需要处理」，不能当作健康。Linux 的 systemd 单元（`Restart=on-failure`）按同一语义落地：停靠时进程不退出，不触发重启。启动时如果发现标记仍在，且二进制版本没变，就直接进入停靠状态，不再尝试迁移。
       
       不可回退的迁移（例如 0015–0017）必须先过这道门。

3. **客户端分级与令牌交付：不设共享宿主秘密。** 对恶意的同 UID 本机二进制，没有 OS 隔离就防不住（ADR-031 威胁模型），本文不声称能防。但分权必须挡住两类合作进程：同用户的 Creative sidecar 和第三方插件。所以本文不采用「owner-only 文件里放一枚宿主令牌、谁读到谁是宿主」的方案，open-design ADR-005 已否决过它。客户端分三级：
   - **一方本机外壳**（桌面主进程、TUI、CLI）：经**本机登记握手**拿到**只属于本进程的短期令牌**。
     - **通道**：daemon 开一个 owner-only 的本机登记端点（Unix 用 UDS 0600 并取对端凭据；Windows 用命名管道 DACL 加对端 PID→SID）。子进程模式和服务模式都开这个端点。端点与 `daemon.json` 共用单例锁和 generation 生命周期：daemon 换代时，旧登记全部作废。
     - **身份**：daemon 按对端 PID 解析可执行文件并校验身份。macOS 要求代码签名的 Team ID 和 bundle 与 Agent24 一致；Windows 校验 Authenticode；Linux 用随安装包分发的可信哈希清单（清单本身带签名），只看安装路径的属主不够。
     - **两级权限**（回应「合法 CLI 被同 UID 插件当代理」）：身份校验只证明「这是 Agent24 的程序」，不证明「用户授权了这次操作」。
       - **日常级**：通过身份校验后自动获得，用户无感。覆盖会话、聊天、run 的创建与取消、读事件、读记忆、读设置。
       - **提升级**：包括审批决定、grant 和 override 管理、签发开发者令牌、模块启用与管理、shutdown、改记忆设置。每次（或在一个短窗口内）都要**用户在场证明**，由桌面原生确认框，或系统认证（macOS LocalAuthentication / Touch ID、Windows Hello、Linux polkit）给出。
       - **提升级只认 daemon 收到的在场证明**：要不要提升，由 daemon 校验独立的用户在场证明来决定，不看调用方怎么被拉起，也不看有没有 TTY。TTY 只用来把确认提示显示给用户。插件调用合法的 CLI 时，拿不到用户的在场证明，所以只有日常级；用户在终端里用 TUI 操作时，完成一次在场确认即可做审批。
       - **无桌面或 SSH 场景（headless）的在场证明**：ADR-026 #11 要求 TUI 能在 headless 部署上经 SSH 做运维和审批。这类机器没有桌面确认框、Touch ID 或 polkit 会话，所以只接受两种不靠本机磁盘秘密的证明：
         1. **FIDO2 / WebAuthn 安全密钥**：触碰即构成物理在场，挑战由 daemon 生成，经 SSH 转发或在本机读卡器上完成。
         2. **已配对移动设备**：经决策 6 的独立授权入口确认，确认内容绑定确切的操作和 payload 版本。
         
         安全密钥、配对设备的**首次登记**本身也是提升级操作，同样要在场证明：在有桌面的机器上用桌面确认；在 headless 机器上，只能在本机控制台或已登记的外壳里，用一次性配对码完成，并在审计里留记录。FIDO2 挑战经 SSH 怎么做（CTAP 转发，还是本机读卡器），由实现设计定，`REMOTE-CONTROL-HYPHAE.md` 的「配对」一题一并回答。
         TOTP、口令这类秘密存在本机磁盘上，同 UID 进程能读到并离线伪造，所以**不作为**提升级证明。headless 机器上两者都没配置时，只能用日常级，在 TUI 里明确提示「需要配置安全密钥或配对设备才能审批」。这条写进对 ADR-026 #11 的修订。
       - **边界声明**：
         - 恶意的同 UID 程序仍然可以伪造界面输入，防它需要 OS 隔离，不在本文范围（ADR-031 威胁模型）。本条挡的是合作但不受信的插件和 sidecar 自动提权。
         - **残余风险，如实说明**：能执行一方 CLI 的插件可以拿到日常级，包括读记忆、创建 run，绕开为开发者应用设计的分权令牌。本文接受这条残余，对外宣传开发者 API 时不得声称「第三方只能拿到分权令牌」，要如实写明这个限制。
         - 后续可选的收窄：CLI 的日常令牌按调用来源降级，例如父进程不是登录 shell 或终端时降为只读。这个另行设计。
     - **开发构建首次登记**：无法通过身份校验时，由可信启动者交付一次性登记权，例如开发脚本或已登记外壳拉起子进程时，经匿名管道或继承的 FD/HANDLE 传入（与 ADR-035 同一机制）。登记权绑定具体那一条连接，用一次即失效。如果没有任何可信启动者，就在 daemon 的终端或日志里打印一次性配对码，由用户手动输入。
     - **令牌性质**：带 TTL，按进程续期，进程退出即失效，不落普通文件。
     - **保持不变**：ADR-035 的 iDoris Admin token 仍然只经匿名 FD/HANDLE 交付；`--host-bootstrap-stdio` 保留，作为子进程模式下拉起者的同一级通道。
   - **开发者应用**（第三方本机程序）：只能持有具名、分权、可吊销的令牌。
     - **签发**：在已登记的一方外壳里签发（`agent24 token create --name --scope ...`，或桌面的「开发者令牌」页）。
     - **作用域**：取 `Operation` 子集，可限定到 workspace，默认带 TTL。
     - **存储与可见性**：库里只存 hash；令牌列表、吊销操作、最后使用时间都可见。
     - **高权限作用域**：包括审批决定、grant 管理、shutdown、模块管理，签发时要用户在一方外壳里单独确认。
   - **远程设备**（移动端）：不直连 HTTP，见决策 6。
   - **渲染进程与 sidecar**：不再经 `backendProxy` 借用宿主令牌。主进程按路径白名单转发，或为页面签发只覆盖所需操作的短期令牌。Creative 和第三方插件一律按开发者应用级对待。
   - **开发者 API 对外宣传前必须先过的门（G-API）**：
     - G-API-1：每条路由都在 `required_operation` 里有映射，并能从请求中提取 workspace、session、run 资源，补齐 ARCHITECTURE-LAYERS 标 📐 的「路由级资源授权」。
     - G-API-2：REST 校验 Host 头（防 DNS rebinding），拒绝浏览器 Origin（桌面渲染进程的固定来源除外）。
     - G-API-3：OpenAPI 覆盖全部对外路由，CI 检查代码路由与 OpenAPI 一致。
     - G-API-4：**事件流授权**。WS `/events` 现在向所有连接广播全部事件（`events.rs:client_loop`）。要改成按令牌主体和资源过滤，每次发送前复验，令牌吊销或过期时断开连接；配负向测试：低权限令牌收不到越权事件。
     - G-API-5：令牌治理。只存 hash、强制 TTL、吊销即时生效；按令牌限流和配额；审计按令牌记录，正文脱敏。
   - 监听地址继续写死回环地址，不提供 bind-address 配置。
   - **平台数据目录契约**：外壳和 daemon 共用同一个解析函数，环境变量 `AGENT24_DATA_DIR` 优先。macOS 和 Linux 默认都保持现在的 `~/.agent24`。v0.5.1 已经在 Linux 上发布，改用 XDG 路径要做存量迁移，收益不抵成本，以后如果要改，再单独做一次带迁移的决策。Windows 用 `%LOCALAPPDATA%\Agent24`（与 `design/WINDOWS-PORT.md` 一致）。manifest 里 `~/.agent24/os/<name>/` 一类的路径一律按 `<data_dir>/os/<name>/` 解析。发现文件、登记端点、日志都放在这个目录下。

4. **TUI 的「全功能」定义为能力对齐，视觉类功能给兜底。** OpenAPI 的每个对外操作，必须在 CLI 子命令或 TUI 视图中有入口，或者在豁免表里写明理由。豁免限于纯视觉能力，例如 Open Design 画布、富文件预览，TUI 给出「在桌面或浏览器打开」的链接。CI 增加覆盖检查（覆盖不降，豁免表变化需评审）。TUI 仍是客户端，不是第二个运行时（ADR-026 #11 不变），但不再只是「运维面」：要有聊天输入、日程、记忆、模块、文档、审批这些视图。恢复测试场景下，TUI 在桌面不可用时要能独立拉起并诊断 daemon。

5. **平台顺序：先 Mac，再 Linux，后 Windows；靠可替换部件推进，不分叉核心。**
   - **Mac**（当前）：arm64 先行，签名加公证的流程已经跑通（预发布 `v0.5.1-preview.20261016.2`）。正式版沿用这套流程，CLI 和模块包的签名（DEP-B3）一并补上。Intel 包要不要出另行决定。默认运行时 oMLX。
   - **Linux**：服务化用 systemd `--user`；运行时用 Ollama 或 llama.cpp 后端（目前只有 Ollama）；密钥存储用 Secret Service；`agent24-hw` 补齐 Linux 探测。
   - **Windows**：按 `docs/design/WINDOWS-PORT.md`（v2）用命名管道替代 UDS 和 fd 继承，`os-fd`、`os-cwd`、`workspace` 中的 Unix 路径都要按该文处置表改写；服务化用登录计划任务；凭据文件用 ACL；钥匙串开启 Windows feature；运行时同 Linux。CI 发布矩阵加入 Windows。
   - 默认运行时按平台和硬件档位选择，ADR-022 的「默认 MLX」收窄为「Apple Silicon 上默认 MLX」，选型归 iDoris（ADR-036）。

6. **移动端只做遥控，经 Hyphae 连到用户自己的 daemon。**
   - 范围：聊天收发、审批、run 状态与取消、基础预览（文本和缩略图）。手机上不跑 agent，不读本地记忆库。
   - 传输走 Hyphae（Nostr NIP-44）。手机与 daemon 用 Hyphae 身份配对，daemon 把配对的公钥映射为一组受限作用域，作用域与决策 3 的开发者令牌同一套模型，并可吊销。
   - daemon 不对公网或局域网开放 HTTP。
   - 遥控命令格式另写设计文档 `docs/design/REMOTE-CONTROL-HYPHAE.md`，替代 Deployment 计划中的 `REMOTE-ACCESS.md`（PWA 加 tailscale），批准后才实施。
   - 遥控是**独立的授权入口**，不改变通信层的约束：COMM-HYPHAE §7 规定入站消息默认不触发 run（F4b 冻结，zero-run）。遥控命令只有经过配对设备的独立授权入口才能生效，普通 Hyphae 消息仍然不触发任何动作。
   - 遥控设计文档必须回答以下问题，才算可评审：
     - 配对：本机确认配对，并把配对绑定到目标 daemon 的身份。
     - 授权：权限按设备和资源分别授予。
     - 密钥：设备密钥怎么轮换、怎么吊销。
     - 命令：每条命令有唯一 ID 和有效期，跨重启去重并保证幂等。
     - 离线：离线期间的积压怎么处理，回执语义是什么。
     - 审批：遥控审批绑定到确切的操作和 payload 版本，并原子地检查「仍在 pending 且未过期」；断线超时一律按拒绝处理。
     - 审计：按设备记录。
     - 副本：移动端不持有记忆副本，与记忆 P1 的 purge、无痕设计一致。

### 对既有 ADR 的修订

- **ADR-020**：取代链是 ADR-020 → ADR-023（M3 改 Python）→ ADR-026（Rust，已取代 ADR-023）。ADR-026 头部没有直接点名 ADR-020，本文起把它的状态行标为「已取代」。Node daemon 只作契约测试的参考实现（本文决策 1）。
- **ADR-026 #11**：TUI 的 headless 审批要求在场证明，用安全密钥或配对设备，见决策 3。
- **ADR-022**：「默认 MLX」收窄为 Apple Silicon 上的默认值；其他平台的默认运行时由 iDoris 按档位选择。
- **ADR-026 #11**：TUI 仍不是第二个运行时，但对齐范围从运维面扩大为全部对外能力（决策 4）。
- **ADR-027**：移动瘦壳「经 HTTP/WS 直连 daemon」和其遗留项（bind-address、远程认证）被决策 6 取代；双壳技术选型（Tauri / Expo）留待遥控设计时再定。
- **ADR-035**：2026-11-17 起标为部分取代。交给 Electron main 的条款（决策 1 后半、决策 3、决策 4、决策 5 的双管道丢副本、信任边界里的 Electron main）以 [ADR-046](adr/ADR-046-idoris-managed-host.md) 为准。stdin 交给 iDoris、不落普通文件仍然有效。知识库凭据不在本篇，见 [ADR-KB-02](knowledge/ADR-KB-02-HOST-AUTHORITY.md)，那一篇不改本条。
- **open-design ADR-004、ADR-005**：capability 模型、「不设共享宿主秘密」的结论保持不变。修订两点：一是宿主权限除了父进程管道，新增一条获取通道，即决策 3 的本机登记握手（经身份校验，只属于本进程，有 TTL）；二是 daemon 不再必须由桌面拉起并绑定父进程（决策 2 服务模式）。ADR-004 的「Electron main 是唯一宿主」改为「Electron main 是一方宿主级客户端之一」。
- **SPEC-002 §4**：stdout ready 行每次启动交付 token 的握手，只适用于子进程模式。服务模式改走登记端点，需要同步修订。
- **KB-HOST-01（#1184，ab/weknora）、OD-M11 F11.1**：桌面经 stdin 管道拥有 daemon 降为「子进程模式退路」。
- **Deployment README、TASKS**：移动端条目改为指向决策 6；「v0.5.1 不发 dmg」与 10-05 裁决对齐。

### 备选与取舍

- **各外壳各自带 daemon（维持现状）**：桌面、TUI 和开发者看到的不是同一份记忆和 run，桌面一退出日程就停。否决。
- **系统级服务（root / LocalSystem）**：权限过大，多用户机器上还会跨用户共享数据，与「个人数字主权」相悖。否决。
- **在 owner-only 文件里放共享宿主令牌，一方外壳都去读**：用户无感，实现也最简单，但同用户的 Creative sidecar 和第三方插件同样能读到这个文件，分权等于没做。open-design ADR-005 已经否决过这种做法（Codex 挑战，2026-10-26）。否决，改用经身份校验的登记握手。
- **一方外壳也逐个让用户手动配对**：安全上没有比身份校验更多的收益，却打扰用户。只对无法识别身份的开发构建要求确认。
- **移动端直连 HTTP（ADR-027）、PWA 加 tailscale**：要把 daemon 暴露到回环之外，并新建配对、TLS、Origin 防护整套体系；Hyphae 已有加密身份和 relay。否决。
- **TUI 完全复刻桌面视觉**：成本高、收益低。改为能力对齐加视觉兜底。

### 代价与后果

- 要新增的工作（具体任务进入 2026-10-26 里程碑文档）：
  - 常驻服务化：桌面安装 LaunchAgent、systemd `--user`、Windows 计划任务；
  - 服务模式启动（`--enroll-endpoint`），以及本机登记握手与身份校验（三个平台各一份实现）；
  - 版本协商；迁移前自动备份与失败回滚；
  - 开发者令牌签发、管理和 UI；
  - G-API-1 至 5：路由级授权、Host/Origin 校验、OpenAPI 一致性 CI、事件流授权、令牌治理；
  - 统一的平台数据目录解析；
  - 渲染进程隔离；
  - TUI 视图补齐与覆盖 CI；
  - node-daemon 移出安装包；
  - oMLX 管理迁出桌面；
  - Linux 和 Windows 的运行时、密钥、硬件探测适配；
  - 遥控设计与实现。
- 桌面退出不再停 daemon，用户需要能看到并控制后台服务（托盘与设置页）。
- 开发者 API 在 G-API 三道门通过前不对外宣传；在此之前，开发者只能用一方凭据，并被告知该凭据等同全权。

---

## 决策 2026-10-30-main-chat-knowledge-path：主对话开着知识库时怎么回答

**日期**：2026-10-30（2026-11-21 修订，2026-12-01 再修订）
**状态**：✅ 采纳（A），11-21 的修订已于 12-01 撤回

### 原决策（10-30，R0 三方一致选 A，David 也选 A）
知识库开着并已激活时，主对话的这一轮不走 `/api/v1/chat`（那里没有工具），改走 `/api/v1/runs`，由带 Knowledge 工具（`knowledge_search`、`knowledge_read`）的 agent loop 回答。查不查知识库由模型决定。绑定由 main 的代理注入，renderer 不能自己指定。回答只按证据作答，并在末尾列出出处。

### 修订（11-21 David 定：知识库开着时先检索，再由模型回答）
- **原因**：本地 4bit 模型遇到常识问题倾向于直接回答。「烧开水要多久」在 0.6.72 上 0/3 去检索；加了提示后，0.6.73 上 3/5。
- **改为**：知识库生效的普通一轮（没拼文档内容、不是拆分/合并/填写/改写/翻译这类文档指令、不是「记住…」），App 在 run 上带 `knowledge_query`（用户原话）。daemon 在第一次调模型之前，用它走同一个 `knowledge_search` 工具调用路径查一次，绑定范围、出站判定、超时、记录都不变。有结果才作为这次检索的调用和结果放进上下文；没结果、失败或超时都不加任何内容，照常回答，K2 的连不上提示照常显示。之后模型仍可以自己再检索。
- **数据流向的变化**：以前只有模型决定检索时，问题才发给知识库服务（WeKnora）；现在知识库开着时，每一轮普通提问的原话都会发过去。知识库关着时不发。
- **实现**：PR #1976。

### 再修订（2026-12-01 David 定，撤回 11-21 的「先检索」）
- **原因**：先检索有命中，这个对话就带上了来源受限的资料，之后整段对话不能联网、不能运行命令（出口边界不放宽）。场景盲测里，和知识库无关的任务也因此做不下去。证据裁决 2026-11-30-scene1-d1-kb-egress：三位裁判一致把 C 排第一；因为改对外行为，由 David 12-01 选定 C。
- **改为**：App 不再带 `knowledge_query`，查不查由模型决定。提示改为写明什么时候该查（用户自己的资料、单位文件、要出处），不再声称「系统已先查过」。
- **代价**：本机小模型该查时可能不查；普通提问这一轮没查时，回答下照旧标「没有检索知识库」。同一对话里先查知识库、再联网或跑命令仍做不到。
- **数据流向**：只有模型决定检索时，检索词才发给知识库服务。
- daemon 的 `knowledge_query` 接口保留，App 不再使用。

### 第三次修订（2026-12-02 David 定：先单独判断要不要查）
- **原因**：0.7.158 真机验收，先闲聊一句再问单位制度，本机 4bit 模型 2/2 不查，还编了数字和出处。按真实提示重放：新对话 9/10 查，「你好」之后 7/10，「自我介绍」之后 4/10。证据裁决 2026-12-02-d1-kb-not-searched：R0 三方一致。
- **改为**：App 在普通提问的 run 上带 `knowledge_query` 和 `knowledge_judge`（这句话，有上一句时带上一句）。daemon 先用同一个模型单独问一次「查/不查」（不带历史和工具，关思考），只有答「查」才先检索；答「不查」、读不出、失败或 30 秒没答，都和 12-01 一样由模型在回答时决定。判断走本轮自己的来源规则。12 字以内的追问，检索词带上一句。
- **没检索却写了来源**：回答末尾的「来源 / Sources」一段不显示，「没有检索知识库」的提示照旧。
- **代价**：判断有错（自拟 48 题漏查 2、误查 4）。误查会让这个对话之后不能联网、不能跑命令；漏查时模型仍可能编。
- **提示词不改**（UI-24）：实施时顺手改过提示词措辞，0.7.159 真机上不该查的首句被模型自己查了。对照 60 次：12-01 的措辞误查 1 次，改后的 16 次，改回。
- **数据流向**：判「查」时，这句话（短追问带上一句）发给知识库服务；判断这一步只发给回答用的模型。

---

## 附：决策中我（Claude）犯的错误（用于改进）

| 错误 | 教训 |
|------|------|
| 初版主张"裁剪"xiaoheishu | 应该先理解用户"模块化平台"诉求再设计 |
| 提议把 publishers 收纳进 iDoris-SDK 候选方案前没批驳 | 应该立刻指出职责重叠 |
| 错过用户已注册 `@auraaihq` 的事实，先建议 `@auraai` | 应该先查 npm 状态 |
| 一度想把 skill-bank 和 evolver 合并 | 关注点分离原则不应妥协 |
| ADR-012 答错了问题（把 monorepo 合并和单包合并混为一谈）| 用户复问时才纠正 → ADR-013 |
| 把 Agent24 描述成"认知架构层"等夸大词 | 用户指出后承认它就是 4 个 markdown 文件 → ADR-014 |
| ADR-030 前推荐 `org_id = "u:" || user`（从用户派生），用户追问才改口 | 用"别建没人读的表"去拦一张**有读者**的表（key 派生要它）。对**身份**这类一旦写进 key 就改不动的东西，该问"它是不是一等的"，不是"它现在有没有用" |
