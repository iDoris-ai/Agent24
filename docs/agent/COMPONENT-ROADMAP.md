# Agent24 结构组件路线图（Component × Milestone）

> 立于 2026-10-03。本文回答：**每个核心结构组件现在到哪了、下一步做什么、在哪个里程碑完成、彼此怎么依赖。**
> 2026-11-12 回写了 §0 与下文点名组件的现状句（核对 sha `bb03081e8`）。§2 的里程碑顺序与 §3 的波次仍是 2026-10-03 的裁决，这次不改。
> - 架构现状（各层是什么、状态标记 ✅ / 🟡 / 📐 的含义）见 [`../ARCHITECTURE-LAYERS.md`](../ARCHITECTURE-LAYERS.md)。
> - 执行状态以 [`tasks.md`](tasks.md) 为准；各里程碑的详细定义在各自的计划文档（文中逐条链接）。
> - **编号原则**：里程碑的**权威编号**沿用各计划文档（记忆的 P0–P5、Open Design 的 OD-M11 / F11.*、ADR-032 的 P3–P5、iDoris 的 ID-*、通信的 COMM-*、部署的 DEP-*、SPEC-002/B4 等）。本文另有的 K-* / W-* / A-* / O-* / W3-0 只是**组件视图别名**（便于按组件阅读），每个别名都写明它对应的源编号；**依赖关系一律以源编号表达**，别名不单独作为排序节点。跨组件的排期以 §3 的「波次」表达，**以 2026-10-03 jason 裁决为准**，其中列出的个别开放项仍待拍板。
> - 与 iDoris-Components（internal-AI）仓库的规划对齐情况见 §4。

---

## 0. 2026-11-12 核对

核对日 **2026-11-12**。核对 sha：`bb03081e8`（`git rev-parse --short origin/main`；全长 `bb03081e860e55f81466aee2e3e84da5e0d52073`）。下表只记代码里已经成立的事实。与 §1–§2 里 2026-10-03 的「现状」冲突时，以本表为准。

| 组件 | 现状 | 证据 |
|---|---|---|
| AgentEar | 附着模块登记进 `GET /api/v1/components`（`form=attach`，`provides` 留空）。协议区间失配为 `incompatible`。D2/D2a 仍不适用。宿主侧 attach 在 `agent24-attach` | #1572；登记逻辑 `rust/apps/agent24d/src/component_routes.rs:427-430`；crate 拆出 #1793、#1794 |
| iDoris | 常驻组件，锁 schema 2、契约 `idoris-http`、版本 v0.4.0。`IDORIS_URL` 存在时 `ModelRouter::from_env` 只挂 iDoris 网关，否则仍是 oMLX 与 Ollama。`ContractMismatch` 映射为 `incompatible`。托管实现在 `agent24-idoris` | 锁 `rust/crates/agent24-idoris/idoris.lock.json:3-23`；`router.rs:358-364`；`component_routes.rs:159-166`（#1605）；托管下沉 #1790 |
| Hyphae / comm | 锁 schema 2、版本 v0.30.1，契约 `hyphae-cli` 1.0。启动握手与 `hyphae health` 探测在 main。桌面有通信页。`stop_grace_ms` 已接入 Hyphae | 锁 `rust/crates/agent24-comm/hyphae.lock.json:25-71`（#1582）；握手与 health #1574；`comm_routes.rs:596`；页面 `apps/desktop/src/renderer/pages/comm/Communication.tsx` |
| Knowledge | 远端子集：已配置 binding 探测 `/system/capabilities`，映射到 D3/D5。宿主在 `agent24-knowledge` | #1571；`component_routes.rs:808-819`；宿主下沉 #1792；登记表 `docs/capabilities/REGISTRY.md` |
| Documents | D9 清单是 `component.json`，编译进 agent24d。`/components` 用它的 provides。免锁 | #1570；`rust/apps/agent24-documents/component.json`；`component_routes.rs:600`；`documents_catalog.rs:5` |
| Open Design | 2026-12-29 OD-4b 起由内核按锁安装与托管（install / ensure / 租约），桌面只发请求、显示页面；桌面自托管代码已删除（原 `SidecarManager` 托管与上报见 #1580、#1584） | COMPONENT-SPEC-v1 乙.5；`locks/open-design.lock.json`；`apps/desktop/src/main/design-service.ts` |
| 领域 OS | 文件清单 `files.json` 与逐文件哈希在加载前校验，哈希不对即拒绝。五类拒绝原因。macOS 验签可 `trust-team`。os-sdk 0.2.0 握手前对磁盘清单自检 | #1614、#1730（tag `agent24-os-sdk-v0.2.0`）、#1756、#1780；`integrity.rs:92-110`；`agent24-os-sdk/src/module.rs:132-147`；`package_integrity.rs:103` |
| MCP | 来自 `~/.agent24/mcp.json`，无锁。每个 server 一条组件，能力 id `mcp-<server>`，D5 只用 installed / starting / ready / failed / stopped | #1575；`docs/capabilities/REGISTRY.md`「MCP」节；`rust/apps/agent24d/src/mcp.rs:284`；`component_routes.rs:844` |

**下一步**（jason 2026-11-12 拍板顺序）：

1. **ADR-038-C9 `requires` 授权**（ADR-038 D7）：已接线（A #1825、B #1830、C #1833、D #1831）。内核能力经解析器进入授予；开发态微信桥用组件令牌。方案 `docs/tracking/2026-11-12/C9-REQUIRES-AUTHZ-PLAN.md`。
2. **ADR-040 技能加载器 v1**：ADR 已接受为设计约束，加载器、版本表、评测跑器仍是零代码（`docs/adr/ADR-040-skill-contract-v1.md:5`）。排在 ADR-038-C9 之后。

**多平台锁**（另计，不插进上面的顺序）：Hyphae 的 `assets` 只有 `darwin-arm64` 与 `linux-x64`（`hyphae.lock.json:2-22`，v0.30.1）。iDoris 的 `assets` 只有 `darwin-arm64`（`idoris.lock.json:11-23`，v0.4.0）。

---

## 1. 组件一览

| # | 结构组件 | 主要 crate / 位置 | 现状一句话 |
|---|---|---|---|
| C1 | 内核与运行时 | `agent24-core` / `store` / `agent` / `protocol` / `agent24d` | ✅ 稳定；run、审批、审计、调度、领域 OS 挂载都在默认路径上 |
| C2 | 模型网关与路由 | `agent24-models`（`ModelRouter`） | 🟡 路由机制已实现。有 `IDORIS_URL` 时 `from_env` 只挂 iDoris，否则 oMLX / Ollama（`router.rs:358-364`，2026-11-12，`bb03081e8`）。主对话仍传 `TaskProfile::default()`（`routes.rs:592`）。详见 §0 |
| C3 | 记忆 | `agent24-memory`、`ab/m1-memory` 分支 | 🟡 main 上 agent loop 只用 D1（KV + CanonicalSession）；M1 在分支上已完成大半 |
| C4 | Workspace（文件系统工作区） | `agent24-workspace` / `store` / `os-cwd` | 🟡 仅 Unix、无对外路由、Open Design 未绑定 |
| C5 | 权限、能力与法律 | `agent24-policy`、`agent24d/capabilities`、`docs/laws/` | 审批 ✅、Guardian ✅（可选）；capability 🟡；法律三部 |
| C6 | 领域 OS 生态 | `os-proto` / `os-fd` / `os-packages` / `os-sdk`；Sin90、Cos72 外仓 | ✅ ME-3 / ME-4 已交付；S1-9 文件级完整性已落地（#1614–#1780，2026-11-12，`bb03081e8`）。进程内模块缝仍无生产实例。详见 §0 |
| C7 | 第三方工具集成 | Desktop `CreativeServeWeb`、`agent24 acp`、`SidecarManager`、`agent24-mcp` | Open Design 打包模式由 `SidecarManager` 托管（#1580、#1584）；按需下载仍在桌面。MCP 已进 `/api/v1/components`（#1575）。2026-11-12，`bb03081e8`。详见 §0 |
| C8 | 通信（Hyphae） | `agent24-comm` | ✅ 锁 v0.30.1（#1582）与契约握手（#1574）在 main；桌面有通信页（`pages/comm/Communication.tsx`）。2026-11-12，`bb03081e8`。详见 §0 |
| C9 | 语音（AgentEar） | 附着模块（A3），`agent24-attach` | ✅ 已登记进 `/api/v1/components`（#1572，2026-11-12，`bb03081e8`）。非流式单轮仍是产品范围。详见 §0 |
| C10 | 桌面、CLI 与发布 | `apps/desktop`、`agent24-cli`、`docs/Deployment/` | ✅ v0.5.1：CLI macOS + Linux，Desktop 仅 Linux；macOS 签名包被 Apple 账号阻塞 |
| C11 | 组织化 | ADR-030、SPEC-ORG-SPACE | F8 ✅；F9 社区子集随 C3 P3；F9 其余与 F10 等第二个真实用户；F11 随 C3 P1（2026-10-03 裁决） |
| C12 | Web3 身份与结算（AAStar） | — | 📐 Agent24 代码中**尚无接线**，只在生态规划中 |

---

## 2. 逐组件路线

每个组件：**现状 → 里程碑（按顺序）→ 依赖**。「📐 → X」表示该能力今天只有设计，计划在里程碑 X 完成。

### C1 内核与运行时

- **现状**：run 生命周期、取消、fail-closed 审批、哈希链审计、调度、领域 OS 挂载 ✅。OpenAPI 仍为手写权威（events schema 已由 Rust 导出）。
- **里程碑**
  1. **K-1 记忆接线**：agent loop 改用 `SessionLog`，并在 run 前召回注入。由 C3 的 M1/P0 交付（已在 `ab/m1-memory` 完成 T03–T07），合回 main 后 ✅。
  2. **K-2 审计字段约束**：`append_audit` 目前接受任意 JSON，需要加字段白名单 / 黑名单，防止 prompt 等敏感内容被永久写进哈希链（来源：internal-AI 代码审计 R13）。📐 → 波次 A。
  3. **K-3 = SPEC-002/B4**：OpenAPI 改为由 Rust 类型生成，CI 零漂移（[SPEC-002](../specs/SPEC-002-protocol.md)）。📐 → 波次 B，无依赖，可随时插入。
  4. **K-4 ML Worker（⊂ C3 P2）**：Python worker 服务端（[docs/specs/TASKS.md](../specs/TASKS.md) D4b，等真实消费者）作为 P2 的一部分交付：K-4a worker 服务端 → P2 向量召回接线 → K-4b 首个消费者验收。📐 → 随 C3 P2。
- **依赖**：K-1 ← C3 P0；K-4 不单独排序，属于 C3 P2。

### C2 模型网关与路由

- **现状**（2026-11-12，`bb03081e8`）：`ModelRouter` 按 `TaskProfile`（`Privacy × Complexity` → `Tier`）选 provider，`LocalOnly` 对远端 fail-closed ✅。主对话仍传 `TaskProfile::default()`（`rust/apps/agent24d/src/routes.rs:592`）🟡。`from_env`：有 `IDORIS_URL` 时只挂 iDoris 网关，否则构造 oMLX / Ollama（`rust/crates/agent24-models/src/router.rs:358-364`）。iDoris 组件锁与契约见 §0。Agent24 内**没有出境脱敏代码**（已定由 iDoris 出口网关负责）。
- **里程碑**（ID-* 见 [iDoris-integration-and-entry-router.md](../iDoris-integration-and-entry-router.md)，其建议顺序为 ID-1 → ID-2；P3–P5 见 [decision.md ADR-032](../decision.md)，冻结顺序为 P3 → P4 → P5）
  1. **ID-1 任务画像生成**（无技术依赖；但整组 ID-* 仍受源计划的「P4 门后、需用户批准开工」约束，波次 A 以门开启为条件）：由入口路由（先规则版，再 Semantic Router 级小模型）为每个 run 生成 `TaskProfile`，替换主路径上的 `TaskProfile::default()`。📐 → 波次 A。需拍板：画像在 Agent24 侧生成，还是交给 iDoris 网关兜底（internal-AI docs/11 里程碑 1.2 的同一决断点）。
  2. **ADR-032 P3 — 推理回调流式**（`_a24/model/stream`，目标首字 ≤ 3s）。📐 → 波次 A / B。
  3. **ID-2 = ADR-032 P4 — iDoris provider 接线**：`IDORIS_URL`，拆成 `idoris-local`（强制 `local_only`）与 `idoris-any`；iDoris 回报实际落点。按 ADR-032 顺序排在 P3 之后；若要先做 P4，需在 ADR-032 记录「执行顺序重排、不改编号」。**对接前先核对跨仓字段**（该提案已知与 iDoris 现状有出入）。📐 → 波次 B。
  4. **出境脱敏**：在 iDoris 出口网关实现（不在 Agent24 内实现）。顺序：**先冻结隐私法律 L-PRV（C5 A-3，波次 A）→ ID-2 / 脱敏实现 → 变异验收通过 → 才在默认路径启用**。📐 → 波次 B。
  5. **ID-3**（`X-iDoris-*` 头与 `LocalOnly` 贯穿主对话路径）、**ID-5**（经 iDoris 的危险动作复用 fail-closed 审批门）：依赖 ID-2。📐 → 波次 B。
  6. **ID-4 跨平台推理后端**（Win / Linux 用 vLLM / llama.cpp / Ollama，依赖 ID-2）；它是 Windows 上更多推理后端的增强，**不是** v0.6 Windows 发布门槛（部署研究认为 Ollama 在 Windows 的代码路径已可用、主要缺实机验证）。📐 → 波次 B / C。**ID-6** 动态硬件推荐（依赖 ID-4）：低优先级、未排期。
- **依赖**：ID-3 / ID-4 / ID-5 ← ID-2；ID-6 ← ID-4；ID-2 排在 ADR-032 P3 之后；默认路径启用脱敏 ← C5 A-3；C9 的流式体验 ← ADR-032 P3；C3 的 P2（本地向量 / 抽取）← 本地模型可用。

### C3 记忆

- **现状**：main 上 agent loop 只用 D1 的 `KvStore` + `CanonicalSession`（有损摘要折叠）；M-D 高层库（EventLog、断言账本、检索、巩固等）已实现并有测试，但 main 上未接入。**M1 在 `ab/m1-memory` 分支已合入 T01–T07、T07a、T09**（PR #636–#652）；分支台账未同步，以提交历史为准。
- **里程碑**（定义见 `ab/m1-memory` 分支的 `docs/agent/M1-PLAN-v2.md` 与 `docs/research/MEMORY-STRATEGY.md`；拍板记录见 `ab/m1-memory` 分支的 `docs/research/MEMORY-STRATEGY.md` §7；两份文档里的 `[B]`（Mac mini 执行）标记已被 2026-10-03 裁决取代，Agent24 全部在笔记本做）
  1. **P0 = M1 收尾**：T07.1（召回注入改为带标注的数据块）、T08（召回评测基线）、T10（记忆 REST + 总开关 + 来源展示）、T11（桌面「记忆」页）。然后**先把 main（含 M10 的 633 个提交）合进 `ab/m1-memory` 并重跑全部 gate，再以 merge 方式落 main**，吸取 M10「分支漂太久」的教训。📐 → 波次 A。
  2. **P1 个人记忆可控（M1.5）**：先出 ADR「原文生命周期内不丢 vs 用户清除权」；回执事件、双时态与用户 supersede、程序性偏好、导出、purge、无痕会话。📐 → 波次 B。
  3. **P2 本地智能**：向量召回 + RRF **已接入（向量召回 VR-1…VR-5，尚未进 main）**；本地 LLM 候选抽取（进待确认区）、中文评测集 ≥100 例仍未做；**包含 K-4（ML Worker 服务端与首个消费者）**。📐 → 波次 B / C（依赖 C2 本地模型可用）。
  4. **P3 共享空间**：先做社区（Cos72），`team / prj / com` SpaceId、按操作判定、`policy_epoch`、显式 publish / grant。📐 → 波次 C。与 C6 O-3（Cos72 M4）**协同设计**。授权模型归 C11：**P3 触发并交付 F9 的社区子集**（spaces + grants + 交集判定 + 审计事件，契约由 C11 定义），并与 C6 O-2b（scoped memory 回调）同批交付；F9 的其余部分（groups、企业场景）与 F10 仍等第二个真实用户；F11 按 C11 的 P0 / P1 决策门处理。
  5. **P4 企业治理** / **P5 高级记忆**（时态图、巩固 / 反思、**AgentEar 语音摄入**）。📐 → 远期。
- **依赖**：C1 K-1 ← P0；C6 O-3（Cos72 M4）← P0（roadmap 明写「依赖 M1 全部完成」）；P1 ← P0；P2 ← P1（K-4 ⊂ P2）；P3 ← P2（MEMORY-STRATEGY 的顺序 P0 → P1 → P2 → P3，未批准并行）；P3 是组合里程碑：冻结 C11 F9 社区契约 → 共享空间核心与 C6 O-2b 并行实现 → P3 联合验收（F9 社区子集、O-2b ⊂ C3 P3）；C9 语音摄入 ← P1 的事件 schema。

### C4 Workspace（文件系统工作区）

> 本节的 workspace 指 L2 的**文件系统工作区**。仓库里另有两个同名概念：Cos72 的「社区 Workspace 底座」（C6，roadmap M4）和 SPEC-ORG-SPACE 的「作用域 Workspace」（C11，F10）。三者不是一回事，见 W-N 的命名任务。

- **现状**：受信构造只有 `orchestrator_scratch`（写回 external、串行、TTL 24h / 最长 7 天）；描述符钉住根、`fs_*` 路径约束、`shell_exec` 只钉 cwd（不是 OS 沙箱）🟡。仅 Unix；对外没有任何 workspace 路由；Open Design 的 run 不绑定 workspace。
- **里程碑**
  1. **W-1 = OD-M11 F11.0a / F11.3（产品面 + 绑定）**：scratch 的创建 / 恢复、host lease、续期 / 释放、cwd resolve 路由；Open Design 的 run 改为 workspace-bound。📐 → ⏸️ 暂停（Open Design 线，原排波次 A）（[PLAN-OD-NEXT](PLAN-OD-NEXT.md)）。
  2. **W-2 = OD-M12 F12.2 / F12.4**：workspace 管理界面与 CLI；Windows 上的 workspace 权限实现（当前 `UnsupportedPlatform`）。📐 → ⏸️ 暂停（Open Design 线，原排波次 B）。Windows 部分是 Windows 上 **workspace-bound run** 的前置，**不是** v0.6 Windows 发布门槛（初版 Windows 走 legacy 路径）。
  3. **W-3 第三方嵌入通用化（= TPI-W 中与 workspace 相关的部分）**：把「一个工具项目 ↔ 一个 workspace」的附着模型从 Open Design 专用（`creative_attachment_id`）泛化为 `tool_attachment`，并写进接入 Playbook：任何第三方工具都通过「一个 workspace + 一个限定该 workspace 的令牌」接入。📐 → ⏸️ 暂停（Open Design 线，原排波次 B）。
  4. **W-4 OpenCreator 适配**（= OC-1 的设计内容、OC-2 的实现内容，不是 OC 的外部前置）：大媒体文件（视频、音频）的存放、配额与 TTL；外部服务的出境策略；可能需要新的 workspace 种类。📐 → ⏸️ 暂停（Open Design 线，原排波次 C）。
  5. **W-5 写回与新种类**：`writeback_policy` 除 `external` 外的取值、写回审批、源码 checkout 类 workspace、并发策略（先 ADR = OD-M12 F12.3，再实现）。📐 → ⏸️ 暂停（Open Design 线，原排波次 C）。
  6. **W-N 命名收敛**：给三个「Workspace」定不同的名字（例如 文件系统工作区 / 社区工作台 / 记忆作用域），在 ADR 与代码注释中统一。📐 → 随 W-3 一起做。
- **依赖**（以源编号表达）：OD-M11 内部为 **F11.0a + F11.0 → F11.1 / F11.2 / F11.3**——W-1（F11.0a、F11.3）与 C5 A-1（F11.0、F11.1、F11.2）只是同一里程碑按组件的归属标签，互相交织，不能整体排先后；TPI-W ← F11.0a–F11.3；W-3 ⊂ TPI-W；W-4 由 OC-1 设计、OC-2 实现；Windows 上的 workspace-bound run ← W-2（F12.4），但它不是 C10 Windows 发布链的前置。

### C5 权限、能力与法律

- **现状**：fail-closed 审批 ✅；Guardian ✅（默认关闭）；模块侧能力句柄 ✅；外部客户端 capability：令牌基础设施 🟡，路由级资源授权 📐，产品路径仍是 legacy 全权 bearer；Desktop 通用 `backendProxy` 未做高权限接口隔离。法律：上下文、记忆、审批三部。
- **里程碑**
  1. **A-1 = OD-M11 F11.0 / F11.1 / F11.2**：路由级资源授权与高权限接口隔离、Desktop 自有 capability daemon（无孤儿）、broker / handoff / 吊销。📐 → ⏸️ 暂停（Open Design 线，原排波次 A）。
  2. **A-2 = TPI-W W.2**：`CreativeRuntime` 等 Creative 专名泛化为按工具区分的 audience（如 `ToolRuntime{tool}`）。📐 → ⏸️ 暂停（Open Design 线，原排波次 B）。
  3. **A-3 隐私法律 L-PRV**（法律先于实现冻结，配变异测试；来源：internal-AI docs/06、docs/10），分两类约束：
     - **A-3a LLM 负载**：发往远端模型的内容必经 iDoris 出口网关脱敏、`LocalOnly` 贯穿主路径。是 C2 脱敏在默认路径启用的上线门。
     - **A-3b 非 LLM 出站**：邮件、IM、`http_fetch`、MCP / 第三方工具的直接出网等不经 LLM 网关的出站，按 docs/10 由**各消费方进程**自带启动断言（egress guard）。Agent24 自身的出站工具需要实现它；第三方工具把它作为 TPI-W 的接入验收门（W.4 清单 + harness 断言）。
     同时补 `docs/laws/EDITIONS.md`（SPEC-EDITIONS 的下一步）。📐 → A-3a / A-3b 的法律冻结在波次 A；A-3b 的 Agent24 侧实现在波次 B；TPI-W 验收门随 Open Design 线暂停。
  4. **A-4 记忆授权演进**：`Authorizer` 在 P1 细化操作类型，P3 加 module principal / delegation / `policy_epoch`（随 C3）。
  5. **A-5 ADR-032 P5**：gate 闭集执行动作扩展（排除 `builtin`）、proposal → 宿主确认 UI → 回执留档（随 C9）。
  6. **A-6 ME-6 模块签名**（sigstore keyless + 信任策略；签名只回答「谁写的」，不提供隔离）。📐 → 远期，需拍板。
- **依赖**：A-1 / W-1 的内部顺序见 C4；C7 OC-1 ← A-2（TPI-W W.2）；C2 默认路径脱敏 ← A-3；A-4 随 C3 P1 / P3；A-5（= ADR-032 P5 = C9 A3 P3）← ADR-032 P4。

### C6 领域 OS 生态

- **现状**（2026-11-12，`bb03081e8`）：进程外模块协议、包管理、监管、SDK、调度 / 推理 / 记忆 / 审批回调 ✅（ME-3、ME-4）。S1-9 文件级完整性已落地：`files.json`、哈希不对即拒绝、五类拒绝原因、macOS 可 `trust-team`、os-sdk 0.2.0 握手前清单自检（#1614–#1780，详见 §0）。Sin90、Cos72 的对齐发布在外仓。进程内模块缝 🟡（无生产实例）。
- **里程碑**（[PLAN-ME4](PLAN-ME4-OS-CAPABILITIES.md)「不在本轮」、[roadmap.md](roadmap.md) M4 / M5）
  1. **O-1 ME-4 收尾债**：Codex 补审债（ME4-CODEX-DEBT）、FU-104（Node 参考模块补 scheduler / model / approval 演示）。📐 → 波次 A。
  2. **O-2a 模块受众与挂载策略**：manifest 加 `audience` 字段，解决「哪些模块互为替代」今天说不出来的问题（PLAN-OOP §七 的角色场景 OS 决策）。📐 → 波次 B。
  3. **O-2b `_a24/memory/scoped/*`**：领域 OS（如 Cos72）读写共享空间记忆的回调。依赖 C3 M1 personal-space 收口与 C11 F9（[SPEC-ME3](../specs/SPEC-ME3-OUT-OF-PROCESS.md) 已把 scoped / shared-space 语义推迟到 F8c / F9）。**与 C3 P3、F9 社区子集同批交付**（波次 C），因为 P3「对接 Cos72」需要它。**`Policy` 回调**：未排期，出现稳定消费者再启动。
  4. **O-3 Cos72 Workspace 底座（roadmap M4）**：`CosEntity` 双向图、统一查询面、事件落底座、`workspace.search/get/link` 工具。依赖 C3 P0。📐 → 波次 C。internal-AI 规划把 4seas 定位为 Cos72 的一个实例，O-3 / O-4 是它的前置。
  5. **O-4 Cos72 三件套（roadmap M5）**：myshop、myvote、渠道接入（复用微信 / Nostr），含 Skill 分发 SD-1…4。📐 → 波次 C 之后。
  6. **O-5 签名** = C5 A-6。
- **依赖**：O-3 ← C3 P0（与 C3 P3 协同设计）；O-4 ← O-3、C8 COMM-7（渠道）；O-2b ⊂ C3 P3（在 F9 社区契约冻结后实现）。

### C7 第三方工具集成

- **现状**（2026-11-12，`bb03081e8`）：Open Design 打包模式由 `SidecarManager` 托管（#1580、#1584；`open-design-sidecar.ts`），状态由桌面上报。按需下载仍在桌面（`open-design-component.ts`）。checkout 模式仍可走 `CreativeServeWeb`。MCP 已接入 `/api/v1/components`（#1575，详见 §0）。目标形态里的 workspace 绑定与路由级授权仍在暂停的 OD-M11。M10 已完成（[落地指南](../design/OPEN-DESIGN-M10-MAIN-LANDING-GUIDE.md)保留为历史审计记录）。
- **里程碑**（定义见 [PLAN-OD-NEXT](PLAN-OD-NEXT.md)）
  1. **OD-M11 产品路径生效** → ⏸️ 暂停（Open Design 线，原排波次 A）。
  2. **TPI-W 第三方工具接入 Workflow**（Playbook、去 Creative 专名、harness 模板、评估清单）→ ⏸️ 暂停（Open Design 线，原排波次 B）；**OD-M12 收尾**并行。
  3. **OC OpenCreator**：OC-0 调研（可提前，只做调研不写代码）→ OC-1 边界 ADR（先裁决：OpenCreator 自带 Codex 执行引擎，与「Agent24 是唯一 AI 控制面」重叠）→ OC-2 接入 → OC-3 E2E 落地。→ ⏸️ 暂停（Open Design 线，原排波次 B / C）。
  4. **其它候选**：MediaBot 等外部工具接入时同样走 TPI-W；LLM 负载按 C5 A-3a 经 iDoris，非 LLM 出网（如 Open Design 默认云端生图、视频下载）按 A-3b 由该工具进程自带启动断言，并作为 TPI-W 验收项。
- **依赖**：OD-M11 内部 F11.0a + F11.0 → F11.1 / F11.2 / F11.3；F11.5 ← F11.0a…F11.4（F11.4 与 F11.1–F11.3 的先后由 PLAN-OD-NEXT 决定，本文不推导）；TPI-W ← F11.0a–F11.3；OC-0 无前置（纯调研可提前）；OC-1 ← TPI-W（含 W.2 / W-3），并在 OC-1 中产出 W-4 设计；OC-2 实现 W-4；OC-3 ← OC-2。

### C8 通信（Hyphae）

- **现状**（2026-11-12，`bb03081e8`）：`agent24-comm` 的身份、联系人、relay、导入、daemon 监管、send / history / outbox、状态探针 ✅（COMM-1a…4b），F4b 冻结 COMM-5a ✅。锁已是 schema 2 的 v0.30.1（#1582），契约握手与 `hyphae health` 在 main（#1574）。桌面通信页在 `apps/desktop/src/renderer/pages/comm/Communication.tsx`。平台键只有 `darwin-arm64` 与 `linux-x64`，见 §0。
- **里程碑**（[COMM-HYPHAE](../design/COMM-HYPHAE.md) §8）
  1. **COMM-5b** 结构约束测试（依赖 allowlist 等）→ 波次 A。
  2. **COMM-6** UI：身份 / 联系人 / relay / daemon 状态 / 导入向导 → 波次 A。
  3. **COMM-7** UI：收件历史 / outbox / 重试 + 双仓联调 → 波次 A / B。
  4. **T01-E 收口**（[HYPHAE-CLI-INTEGRATION](../design/HYPHAE-CLI-INTEGRATION.md)）：冻结当前 F4b 白名单入站 gated-run 路径、不再扩展。→ 波次 B。
  5. **收口后的入站高层授权与持久化**（待立项，责任仓 Agent24）：入站触发 run、request / run 持久化、能力授权（与 C5 对齐），是四仓联调验收（UI / T21 / T22）的前置。← T01-E。→ 波次 B / C。
  6. **可发布性**（[COMM-HYPHAE](../design/COMM-HYPHAE.md) §9 的 G3 / R4，已在 [Deployment/TASKS.md](../Deployment/TASKS.md) 立项）：**DEP-C8** 把 `hyphae.lock.json` 升级到含 daemon 锁的版本（Hyphae #104 之后）→ **DEP-C9** 发布包加入 `hyphae` 二进制并做干净机器验收。→ 波次 A / B。
  7. **COMM-FRIENDS 好友机制**（设计稿 [COMM-FRIENDS](../design/COMM-FRIENDS.md)，已拍板 2026-11-02，§8 六条全按推荐）：申请 / 同意 / 删除 / 屏蔽 + 陌生人消息分流 + 地址发现（链接、二维码）；分片 CF-1…CF-7（CF-5 拆 a/b，共 8 片）与 Hyphae HY-F1…F3，分片表与依赖见该文 §10。不依赖 ADR-041 落地。→ 排在 ADR-038 C1–C3 之后，波次随 C3 完成时再定。
- **依赖**：收口后的入站授权 ← T01-E、C5；DEP-C9 ← DEP-C8；O-4 渠道接入 ← COMM-7；COMM-FRIENDS CF-* ← #1535（已合）。

### C9 语音（AgentEar）

- **现状**（2026-11-12，`bb03081e8`）：A3 附着模块已登记进 `/api/v1/components`（#1572；`agent24-attach`，#1794）。产品范围仍是非流式、单轮。D2/D2a 不适用。
- **里程碑**（[ADR-032](../decision.md)、[A3 设计 §12](../design/A3-ATTACHED-MODULE.md)）
  1. **A3 P4 流式（= ADR-032 P3）**：`_a24/model/stream`，见 C2。→ 波次 A / B。
  2. **A3 P3 交互闭环（= ADR-032 P5）**：proposal → 宿主确认 UI → gate 可执行集合 → 回执留档；回复文本展示。→ 波次 B，串行在 ADR-032 P4（= C2 ID-2）之后（与 C5 A-5 同一件事）。
     > 编号提示：A3 设计文档的 P3 / P4 与 ADR-032 的 P3 / P4 / P5 名同义异——A3 P3 = ADR-032 P5（提案闭环），A3 P4 = ADR-032 P3（流式）。
  3. **多轮**：授予 `_a24/memory/private/*` 或宿主会话回调（依赖 C3 P1）。→ 波次 C。
  4. **语音摄入记忆** = C3 P5。
- **依赖**：ADR-032 冻结顺序 **P3（流式，= A3 P4）→ P4（= C2 ID-2）→ P5（提案闭环，= A3 P3 = C5 A-5）**，三者串行，P4、P5 都在波次 B 时也须按此先后；多轮 ← C3 P1。

### C10 桌面、CLI 与发布

- **现状**：v0.5.1 ✅：CLI 覆盖 macOS + Linux；Desktop 只发布 Linux，macOS dmg 等 DEP-B（v0.5.2）。DEP-A 全部完成。
- **里程碑**（`docs/Deployment/`）
  1. **DEP-B v0.5.2 签名**（macOS dmg、CLI / 模块签名公证）：**BLOCKED**（Apple 账号申请中）。
  2. **DEP-C Windows（v0.6）**：签名方式拍板（DEP-C1）、移植实现（DEP-C2，前置为 DEP-A7 设计冻结与 sidecar-host / ProcessKit 边界）、发布（DEP-C3）。初版 Windows 走 legacy 文件权限与现有 Ollama 路径；Windows 上的 workspace-bound run（C4 W-2 / F12.4）与更多推理后端（C2 ID-4）是发布后的增强。→ 波次 B / C。
  3. **DEP-C0 自动更新**；**DEP-C4 / C5 / C6** 远程访问与移动端（MVP = PWA 遥控）。→ 波次 C。
  4. Desktop 本身的结构改造（自有 capability daemon、托管器）由 C7 OD-M11 承担。
- **依赖**（以 [Deployment/TASKS.md](../Deployment/TASKS.md) 为准）：DEP-C2 ← DEP-A7、sidecar-host / ProcessKit 边界；DEP-C3 ← DEP-C1、DEP-C2。

### C11 组织化

- **现状**：ADR-030 F8（所有权 = (组织, 空间)）✅。
- **里程碑**：F9（grants + groups + 交集判定 + 审计事件）→ F10（持久化作用域 Workspace）；**F11**（`asserted_by` + 冲突断言）按 [SPEC-ORG-SPACE](../specs/SPEC-ORG-SPACE.md) 应与 F2（记忆接进 agent loop）一起做；M1 已在分支上完成 F2 对应工作（T03 / T04）但没有带上 F11，**属于对规范的偏离**。**已裁决（jason 2026-10-03）**：选 (b)，F11 移入 C3 P1，作为对 SPEC-ORG-SPACE「F11 随 F2」的已记录偏离；P0 收尾不补 `asserted_by`。**F9 的社区子集由 C3 P3 触发（波次 C）**；其余部分等第二个真实用户，不排期（[roadmap.md](roadmap.md) M3）。
- **不能等的前置**（[SPEC-ORG-SPACE](../specs/SPEC-ORG-SPACE.md) §9）：① 共享空间的不可变 ID（随 C3 P3 定）；② 组织 / 空间是否跨库或跨地区（随 C3 P4 定）；③ agent loop 自身记忆归属迁到 personal space（= C3 P0 的 M1-T02 / T05，已在 `ab/m1-memory` 完成，合回 main 后生效）。

### C12 Web3 身份与结算（AAStar）

- **现状**：📐 Agent24 代码中**没有任何 AirAccount / SuperPaymaster 接线**；生态文档（Brood `INTERFACES.md`）列为「规划中、可选」。
- **里程碑**：**W3-0 接口 ADR**：明确 agent 身份（AirAccount）与 gasless 执行（SuperPaymaster）在 Agent24 中的落点（很可能是一个领域 OS 或能力），以及与 C5 授权、C11 组织身份的关系。📐 → 未排期，待拍板。在此之前，对外文档不应把 Web3 写成已上线能力。

---

## 3. 跨组件波次（2026-10-03 jason 裁决后）

> **裁决（2026-10-03）**：主干 = **C3 P0（M1 收尾并合回 main）**；**C7 Open Design 线在 M10 告一阶段**，OD-M11（含 C4 W-1、C5 A-1）/ OD-M12 / TPI-W / OC 全部移入下表「暂停」行，不与 M1 并行，恢复时从 OD-M11 起步（F11.4 托管器届时再定）。并行线 = C8 COMM（笔记本）。波次 A 其余条目照常，但**不得挤占 M1 的评审与合并节奏**。F11 放入 C3 P1（2026-10-03 裁决）。仍待拍板：ID-1 何时开工（C2）。


| 波次 | 主要内容 | 并行性说明 |
|---|---|---|
| **A（近期）** | **主干：C3 P0**（M1 收尾并合回 main；F11 不随 P0，放 P1）· **并行：C8** COMM-5b / 6（COMM-7 可延至 B）、DEP-C8 Hyphae lock 升级 · C5 A-3a / A-3b 隐私法律冻结 · C2 ID-1 画像（规则版）+ ADR-032 P3 流式（可延至 B）· C1 K-2 审计约束 · C6 O-1 收尾债 · C10 DEP-B（等账号） | M1 与 COMM 都在笔记本（B 机 2026-10-03 起不再编译 Agent24）；其余条目只在不挤占 M1 时插入 |
| **B（中期）** | C3 P1（含 C11 F11 `asserted_by`） · C2 ID-2 iDoris provider + 出境脱敏、ID-3、ID-5、ID-4（B / C）· C5 A-3b Agent24 出站启动断言 · C8 T01-E 收口、DEP-C9 发布包含 hyphae · 收口后的入站授权（B / C）· C9 A3 P4 流式（= ADR-032 P3，A / B）→ A3 P3 提案闭环（= ADR-032 P5，在 P4 之后）· C6 O-2a · C1 K-3（SPEC-002/B4）· C10 Windows（v0.6，可能延至 C） | C3 P1 紧接 P0，是主干的下一站 |
| **C（远期）** | C3 P2 / P3（含 C11 F9 社区子集 + C6 O-2b）+ C6 Cos72 M4 / M5（4seas 实例）· C9 多轮 · C10 自动更新 / 远程 / 移动 · C5 A-6 签名 | Cos72 M4 依赖 C3 P0，并与 P3 同步设计 |
| **暂停（Open Design 线，2026-10-03）** | C7 OD-M11（含 C4 W-1、C5 A-1）→ TPI-W + OD-M12（含 C4 W-2 / W-3、C5 A-2）→ OC-0…OC-3（含 C4 W-4）· C4 W-5 写回（OD-M12 F12.3）· C5 A-3b 的 TPI-W 验收门 | 恢复时按 [PLAN-OD-NEXT](PLAN-OD-NEXT.md) §5 的顺序整体排入；M10 遗留安全缺口见其 §0 |
| 未排期 | C11 F9 其余（groups、团队 / 企业）与 F10（等第二个用户）· Policy 回调 · C12 W3-0 · C3 P4 / P5 · C2 ID-6 | |

**关键依赖链**（一眼看清）

```
OD-M11:  F11.0a + F11.0 ──▶ F11.1 / F11.2 / F11.3；F11.0a…F11.4 ──▶ F11.5
         F11.0a…F11.3 ──▶ TPI-W（含 W-3、W.2）──▶ OC-1（设计 W-4）──▶ OC-2（实现 W-4）──▶ OC-3
                                                      └─ OD-M12 与 TPI-W 并行；OC-0 调研可提前
记忆:    C3 P0（M1 合回 main，交付 K-1）──▶ C3 P1 ──▶ C3 P2（含 K-4）──▶ C3 P3（含 F9 社区子集与 O-2b：先冻结 F9 社区契约）
         C3 P0 ──▶ C6 O-3（Cos72 M4）──▶ O-4（M5，4seas 实例）      （P3 与 O-3 协同设计）
模型:    C2 ID-1 画像（无前置）；ADR-032 P3（流式）──▶ P4 = ID-2 ──▶ P5（= A3 P3 = C5 A-5）；ID-2 ──▶ ID-3 / ID-4 / ID-5；ID-4 ──▶ ID-6
隐私:    C5 A-3 法律冻结 ──▶ ID-2 / 出境脱敏（iDoris）──▶ 变异验收 ──▶ 默认路径启用
Windows: DEP-A7 设计冻结 + sidecar-host / ProcessKit 边界 ──▶ DEP-C2 ──▶ DEP-C3（v0.6，legacy 路径）
         发布后增强：C4 W-2（F12.4，Windows workspace-bound run）、C2 ID-4（更多推理后端）
```

---

## 4. 与 iDoris-Components（internal-AI）规划的对齐

| internal-AI 的规划 / 说法 | 对应本文 | 对齐结论 |
|---|---|---|
| 4seas = Cos72 社区 OS 的一个实例，走 `agent24-os-proto` 契约（docs/06） | C6 O-3 / O-4 | 一致；O-3 依赖 C3 P0 |
| C3 统一模型调度终态归 iDoris，16GB 节点过渡期由 Agent24 `ModelRouter` 承担（docs/03、docs/10） | C2 ID-2 / ID-1 | 一致；画像在哪一侧生成待拍板 |
| 出境脱敏执行者归 iDoris 出口网关（2026-09-07 拍板）；消费方进程与 Router 各自保留出网启动断言（docs/10） | C2 第 4 项、C5 A-3a / A-3b | 一致；Agent24 侧负责 `LocalOnly` 贯穿、隐私法律，以及自身非 LLM 出站的启动断言（A-3b） |
| 新增隐私法律 L-PRV-1/2（docs/06） | C5 A-3 | 采纳，排波次 A（先于脱敏实现冻结） |
| 记忆是 Agent24 的模块，避免与 MemPalace 重复建设（docs/05、BR-19） | C3 | 一致：记忆归 Agent24 C3 |
| 旧组件主文档里的「Guardian 安全门禁」「三级路由」「21.5 万行」 | C2 / C5、§1 | 已在 internal-AI 主文档按代码改写：路由机制在、画像未生成；Guardian 可选。规模口径：2026-10-03 main 的 Rust 源码约 18.7 万行（不含独立测试文件约 16.4 万行）；internal-AI 引用的 64,885 行是 M10 落地前的旧统计 |
| internal-AI 顶层 README 与 web3-aastar 组件文档把 Web3（AAStar）写成已上线支柱 | C12 | **不一致**：Agent24 无接线；internal-AI 的 Agent24 组件文档已改为「规划中」，顶层 README 的生态愿景表述待 internal-AI 维护者确认 |
| AgentEar 声称已集成 TTS | C9 | 需在 AgentEar 仓库核实；Agent24 侧只依赖 `speak` 反向命令 |

---

## 5. 维护规则

- 某个里程碑完成时：同时更新本文对应组件的「现状」、[ARCHITECTURE-LAYERS](../ARCHITECTURE-LAYERS.md) 的状态标记、[tasks.md](tasks.md) 台账，以及 internal-AI 的同步副本。
- 新增结构组件或里程碑时：先在本文登记（沿用该组件已有的编号），再写详细计划文档。
