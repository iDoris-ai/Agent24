# 模块加载标准 v1（五种形态）与逐模块对照表

| 项 | 内容 |
|---|---|
| 状态 | 第三稿（2026-12-28）。**甲部分（核心标准）**作者确认后冻结；**乙、丙部分**是工作表，随改造推进更新，不冻结 |
| 上位 | [ARCHITECTURE-v1.0](ARCHITECTURE-v1.0.md) 第 4–6 节。甲部分冻结后并入 `ARCHITECTURE-v2.0` 第 5 节（形态表与接入规则是规则变化，升主版本） |
| 做法（作者 2026-12-28） | 先定标准，再逐个模块对照；从最简单的模块开始，一个一个改。模块按标准加载不了时，停下来由作者裁决「改标准还是改模块」，裁决记在甲.7 |
| 基线 | `origin/ab/ui` `1eec31820`；只读核对，没有构建和测试 |

路径缩写：`d/` = `rust/apps/agent24d/src/`，`cli/` = `rust/apps/agent24-cli/src/`，`comp/` = `rust/crates/agent24-components/`，`cr/` = `rust/crates/`，`desk/` = `apps/desktop/src/main/`。

**三轮评审结论**

| 轮 | 评审 | 结果 | 处理 |
|---|---|---|---|
| 1 | Codex 对抗评审第一稿 | 10 High / 8 Medium / 4 Low | 第二稿全部采纳 |
| 1 | Opus 架构审计 | c4 偏宽；漏 `runs.rs`、`session.rs:372`、`JUDGE_PROMPT`；5.2 七条与附着、远端、MCP 冲突 | 漏项归入乙；分形态适用表进甲.1 |
| 2 | Codex 复核第二稿 | 10 条里 2 条解决、5 条未解决、3 条改出新问题，另新增 6 条 High；**结论：五种形态可以定** | 第三稿改做法：核心标准只留已被代码证明的规则（甲）；H1、H3、H10 的修正写进甲；其余（H2/H5/H6/H7/H9、N1–N6）原样归到对应模块的卡点（乙），到该模块时再按甲.7 裁决 |

---

# 甲、核心标准（冻结对象）

## 甲.1 五种加载形态

内核只提供下面五种加载形态，不再新增。模块在受信任的清单或锁里声明自己属于哪一种，按该形态的协议适配。对外 `form` 取值为 `resident`、`attach`、`remote`、`mcp`，领域包与常驻服务共用 `resident`；`sidecar`、`cli` 两个取值以及 `ImplKind::InProcessCrate` 没有使用者，删除。

**叫法（作者 2026-12-28，甲.7 J-7）**：形态 2 是「内核代管的独立程序」，说的是谁来下载、启动、关闭它，不是说它一直开着。对人说的时候按启动档位（甲.9）分成两个名字，机制是同一套，内核不按名字区分：

| 名字 | 档位 | 含义 | 现有模块 |
|---|---|---|---|
| 常驻服务 | `start: background` | 内核就绪后自己起来，一直开着 | iDoris、Hyphae |
| 按需服务 | `start: on_demand` | 用到才启动；不用了空闲一段时间自动停，不占内存 | 方舟、Open Design、WeKnora Lite |

下文表格里写「常驻服务」而没有区分的地方，指形态 2 整体。

| # | 形态 | 谁起进程 | 内核做什么 | 模块必须声明 | 内核不做 | 声明载体 |
|---|---|---|---|---|---|---|
| 1 | 领域包 | 内核 | 验包签名与 `files.json`；macOS 上沙箱内按 `spawn` 起进程（其他平台报 `platform_unsupported`）；模块协议握手；转发 `route_namespace`；登记工具、事件、回调；同意卡 | `name`、`version`、`impl_kind`、`spawn`、`route_namespace`、`kernel_capabilities`、`tools`、`provides` | 不按锁下载；不为模块放宽 HTTP 转发时限（甲.6） | `domain-os.yml` |
| 2 | 常驻服务 | 内核 | 按锁下载、校验、解包（发起后轮询，J-14）；下载前先找安装包随带的归档，有且通过同样的校验就不联网（J-18）；`start: background` 而未安装的，内核启动后只从随带归档自动安装再启动，没有随带归档不自动联网（J-18）；独立进程组、清空环境后起进程（`PATH` 最前加内核可执行文件所在目录，J-16；再加锁 `run.env` 声明的固定变量，J-19）；HTTP 就绪判定，锁声明了 `contract` 时就绪即按它核对服务自报的身份与契约版本（J-13）；锁声明了 `run.secret` 时每次启动（含崩溃后重启）经 stdin 交付一次性密钥，并在内核自己发给它的请求上带 `Authorization: Bearer`（J-12）；停止；崩溃后自动重启、清理上次遗留的进程（J-10）；报状态；可下载内容；界面地址投影 | 锁：`assets`、`signing`、`run`；可选 `content`、`content_dir`、`ui`（甲.5） | 不说模块私有协议，不解析模块私有输出；不为某个模块改超时、信号、路径 | 内嵌锁 `locks/<id>.lock.json` |
| 3 | 附着 | 模块自己 | 接受登记与长连接；按清单授权；`host_commands` 反向调用 | `impl_kind: attached_process`、`host_commands`、`provides`、`kernel_capabilities` | 不安装、不启动、不停止 | 登记时提交的 `domain-os.yml`；第一方的期望副本放 `locks/expected/` |
| 4 | 远端服务 | 不起进程 | 按用户给的地址与凭据连接；按能力协议调用 | 能力协议 id（现有 `knowledge/v1`） | 不下载、不启动 | 用户绑定 |
| 5 | MCP server | 内核（stdio）；远程传输不起进程 | 按配置起 stdio 进程（远程传输见乙.1 卡点 M-1）；`tools/list` 生成工具；工具风险按外部处理并走统一审批 | `command`、`args`、`env` | 不下载、不校验 | `~/.agent24/mcp.json` |

带界面的独立程序（今天的 `Form::Sidecar`）归形态 2：方舟与 #2340 的 OD 已跑在同一个 `ResidentComponent` 状态机上，差别是参数；`Sidecar` 独有的「安装由桌面上报」正是要消除的差距。

**ARCHITECTURE 5.2 各条在每种形态上的适用方式**

| 条 | 领域包 | 常驻服务 | 附着 | 远端 | MCP |
|---|---|---|---|---|---|
| 1 有清单 | `domain-os.yml` | 锁的 `provides`/`requires` | 登记的清单 | 远端 `/system/capabilities` | `tools/list` |
| 2 有锁 | 签名 + `files.json`；随包版本由 `locks/` 固定 | 必须 | 不适用，以握手 `manifest_digest` 代替 | 不适用，以协议版本与用户绑定代替 | 不适用，风险一律按外部 |
| 3 不按名字认识 | 适用 | 适用 | 适用 | 适用 | 适用 |
| 4 内核管生命周期 | 全部 | 全部 | 只管登记、授权、状态 | 只管连接与状态 | 管启停，不管安装 |
| 5 工具走审批，名 `<id>.<op>` | 适用 | 适用（若暴露工具） | 适用 | 内置 `knowledge_*` 是登记的例外 | 名 `mcp_<server>_<tool>`，登记的例外 |
| 6 模块间不直接调用 | 适用 | 适用；第 7 条声明的例外除外 | 适用 | 适用 | 适用 |
| 7 模型经内核路由交给 iDoris | 适用 | 自身索引用的模型可声明例外 | 自管内部模型须在清单声明；内核出口政策对附着进程无强制力 | 不适用 | 不适用 |
| 8 操作声明（甲.6） | 经内核 HTTP 代理提供操作时适用 | 同左 | 不适用 | 不适用 | 不适用 |
| 9 HTTP 转发时限（甲.6） | 同上 | 同上 | 不适用 | 不适用 | 不适用 |

## 甲.2 总规则

1. 内核（`agent24d` 及其依赖的 crate）里不得出现针对某个模块的文件、类型或枚举分支、路由、`Operation`、名单；CLI 不得出现针对某个模块的子命令或名单。
2. 模块之间的差异只能来自受信任的清单或锁（甲.3）里的声明，由通用机制读取。
3. 模块适配标准，内核不适配模块。一个模块需要标准里没有的东西，就是「按标准加载不了」。
4. 按标准加载不了的模块，**不得在内核里加特例**。停下来，把卡点写进乙对应模块的「卡点」行，由作者裁决「改标准」还是「改模块」，裁决记入甲.7。改标准就修订甲部分并说明受影响的模块；改模块就由模块方改发布物或启动入口。
5. 已有模块不合规的部分逐项登记在乙，逐个迁移；检查脚本（甲.8）保证不再新增。

## 甲.3 信任根

| 规则 | 内容 |
|---|---|
| 执行来源 | 今天只有一种来源能进执行注册表：随内核编译的内嵌锁（`locks/*.lock.json`，`include_str!`）。领域包走甲.1 形态 1 的包签名，不能带锁 |
| 解析 ≠ 获准 | `ComponentLock::parse` 只做结构校验。执行注册只收由内嵌常量构造的「已验证锁」类型；`ResidentRegistry::new`、批量注册（今 `comp/src/resident.rs:556-574` 直接调 `with_closing`）、安装入口都只接受这个类型 |
| 新增来源 | 要增加内嵌锁以外的来源（例如 App 内封存的锁），宿主的预期签名身份必须来自内核信任根（随内核编译），**不得由待验证的锁自己提供**；验签失败时身份目录只保留预先可信的身份，不读该锁的身份和能力。此项到第一个需要它的模块时按甲.7 增补 |
| 签名 | `signing` 二选一：`{macos_team_id, notarized: true}`（现规则，`comp/src/sign.rs:48-71`，不放宽）或 `{unsigned: "<非空理由>"}` |
| 未签名第三方程序的登记条件 | 只能出现在内嵌锁；必须写理由；每个资产必须有 `sha256` 与 `bytes`；下载地址只许 https、≤5 次跳转、不带凭据；GitHub 地址仍走现有白名单与逐跳校验（`comp/src/download.rs`） |
| 隔离的真实情况 | 常驻服务没有沙箱，权限接近内核；回环地址只说明它报的是本机地址。所以上面的来源限制是常驻服务唯一的安全边界 |
| 领域包开发模式 | 只有本机 CLI `agent24 os install --dev <目录>` 能开（要确认或 `--yes`）；只跳过「Developer ID + Hardened Runtime + 受信任团队」一项，清单、`files.json`、原生格式、沙箱、同意照旧。macOS 上可执行文件必须至少 ad-hoc 签名（`codesign --verify --strict` 通过即可，链接器默认签名就够），完全未签名的安装时即拒 |
| 开发模式的记录 | 记在内核状态目录 `os-dev-packages.json`（名字 → 清单 sha256，0600、本用户所有，读法同信任团队文件），不在包里，包不能自称。挂载、`enable` 重扫、重启复核按名字加摘要匹配才放行；内容一变摘要就不符，要重新 `--dev` 安装 |
| 开发模式的边界 | 身份目录里的任何保留 id（内嵌目录、锁、内核 id）和 App 随包目录（`Contents/Resources`）里的包名都不放行开发模式，按正式包验签（CLI 对随包名直接拒装）；开发包不记签名团队，拿不到第一方豁免；随包安装与领养（`bundled-install`/`adopt`）一律不认开发记录；没有任何 HTTP 接口能写这个记录。正式分发仍必须签名 |

## 甲.4 模块身份目录

身份目录是全部受信任模块 id 的唯一来源，取代手写名单（`BUILTIN_COMPONENT_IDS` 等）。执行注册表只登记有 `run` 的已验证锁，是它的子集。

| 记录 | 来源 | 规则 |
|---|---|---|
| 预留身份 | 内嵌锁；`locks/expected/*`；编译进内核的同仓库清单 | 写明期望的模块 id、来源和可拥有的能力；含未安装、本平台无资产、没有 `run` 的模块 |
| 已验证实例 | 模块正式登记（领域包挂载、附着登记、常驻服务安装） | 来源与能力和预留身份一致 → **认领**该预留身份，更新状态；模块本人登记不算冲突 |
| 冲突实例 | 同上 | id、来源或能力归属与预留身份不符，或同一 id 已被别的实例认领 → 注册阶段拒绝并记日志，不进状态列表 |

**预留给附着模块的身份（J-8）**：`locks/expected/<id>.json` 写 `origin: attach` 时是精简声明——只有 id、来源和可拥有的能力，不锁清单摘要（附着以握手的 `manifest_digest` 代替锁，甲.1）。规则：只有经附着登记的模块能认领这个 id，领域包、常驻/按需服务等其他形态用它一律按「来源不符」拒绝；预留的 `provides` 是**上限不是要求**，模块清单声明的能力须是它的子集（不声明也认领），超出的按冲突拒绝登记；别的模块（含别的附着模块）声明预留给它的能力，按「能力归属不符」拒绝登记。

继续保留：`mcp-*` 前缀保护、内置能力归属、重复能力 id 拒绝（`d/component_manifest.rs:70-77,133-148` 的现有语义）。

## 甲.5 常驻服务的锁字段

沿用 `ComponentLock` schema 2（`comp/src/lock.rs`，`deny_unknown_fields`），iDoris、Hyphae 现有锁原样有效。下表只列方舟（第一个常驻样本）今天真实需要的字段；**Open Design、WeKnora Lite、iDoris、Hyphae 需要的额外字段不预先定，到该模块时按甲.7 增补。**

| 字段 | 规则 |
|---|---|
| `assets.<平台>.files` | **只列普通文件**，父目录由文件路径推导；解包后普通文件集合必须与它完全相等（`comp/src/install.rs:585-596,624-625,735-741,761-763` 的现行为）。符号链接当前不允许 |
| `assets.<平台>.executables` | 非空；`run` 起 `executables[0]` |
| `assets.<平台>.url` | 可选；非 GitHub 来源只许出现在内嵌锁，规则见甲.3 |
| `assets.<平台>.bytes` | 有 `url` 或 `signing.unsigned` 时必填 |
| `signing` | 见甲.3 |
| `run.args` | argv 直接执行，不经 shell。模板变量只有 `{port}`（内核分配的回环端口，可在串内插值）、`{content_files}`（展开为每个已装内容文件的绝对路径，必须独占一个数组元素）、`{data_dir}`（现有）；其他 `{...}` 解析即拒 |
| `run.ready_http_path` | 现有字段。内核轮询 `GET http://127.0.0.1:{port}<path>`，2xx 即就绪，不走代理、不跟跳转、不带鉴权头；轮询间隔与时限是内核常量，不可按模块配置。锁声明了 `contract` 时，2xx 的响应体须是 JSON 对象：`service` 等于锁的 `id`，`contract_version`（`"1.6.0"` 或 `"2.0"`）主版本等于 `contract.major`、次版本不低于 `contract.min_minor`；不符即启动失败，`failed`，reason `service_mismatch`（`service` 缺失或不同）或 `contract_mismatch`（非 JSON、版本缺失、格式不对或不在范围内），结束进程组，**不进入崩溃自动重启**（J-13）。没声明 `contract` 的锁不读响应体 |
| `run.env` | 可选，字符串到字符串的映射：内核起进程时在自己给的变量之后加上这些固定环境变量（J-19）。值可用模板变量 `{port}`、`{data_dir}`（不可用 `{content_files}`，其他 `{...}` 解析即拒），不得含 NUL。名字须是合法环境变量名（字母、数字、`_`，不以数字开头）。**拒绝表**（不分大小写，解析即拒，报错写明哪个名字、为何被拒）：`PATH`、`HOME`、`TMPDIR`、`LANG`（内核自己给）、`NODE_OPTIONS`，以及 `DYLD_` 与 `LD_` 开头的一切名字。上限：至多 32 条，名字与值合计至多 8192 字节。没写 `env` 的锁，子进程环境与原来逐项相同 |
| `run.secret` | 可选，唯一合法取值 `"stdin"`，其他值解析即拒。声明了它的服务：内核每次起进程（含崩溃后自动重启）新生成 32 字节随机数的 64 位小写 hex，子进程 stdin 为管道，写入「密钥 + `\n`」后关闭；密钥只在内核内存里（与端口同存同清），不落盘、不进日志、不进任何状态接口。内核自己发给它的请求（就绪探测除外）带 `Authorization: Bearer <密钥>`，转发时客户端自带的 `Authorization` 被替换。没声明的服务 stdin 为空（立即 EOF），请求头不动（J-12） |
| `run.ready_flag`、`run.ready_reasons` | 可选（J-20）。`ready_flag` 是就绪响应体里一个顶层布尔键的名字，`ready_reasons` 是至多 4 个顶层字符串键的名字（只能和 `ready_flag` 同用）；键名 1–64 个字母、数字、`_`、`-`。进入就绪后内核每 5 秒不带鉴权 `GET ready_http_path`（超时 2 秒），第一次 2xx 的回包也算：`false` → `degraded`，reason 取第一个存在且匹配 `^[a-z0-9_]{1,64}$` 的值，没有则 `not_ready`；`true` → `ready`；取不到或解析不了不改状态。`degraded` 仍在运行，照常可调用，不触发崩溃重启。没写的锁行为不变 |
| `stop_grace_ms` | 现有字段。进程组 TERM → 宽限 → KILL。至多 30000；内核关停时给模块的时限取默认宽限与已登记锁里最大值中较大的一个；环境变量显式设了宽限时以环境变量为准（J-21） |
| 进程环境（不是锁字段） | 清空环境后只给 `PATH`、`HOME`、`TMPDIR`、`LANG`，再加锁的 `run.env`（J-19，不能覆盖这四项）。`PATH` 是内核自己的 `PATH`，最前面加上内核可执行文件所在目录，去重。该目录里有 `agent24`：安装包里两者同在 `Contents/Resources/backend/`；服务模式下内核跑的是 `<数据目录>/bin/agent24d` 副本，`agent24 service install` 每次复制它时把同目录的 `agent24` 一并复制到旁边（内容相同不重写，来源缺失只提示、不让安装失败）；取不到或目录不存在就不加。没有对应的模板变量，锁也不能改（J-16） |
| 随包归档（不是锁字段） | 安装包可以随带锁里资产的归档，放在 `Contents/Resources/components/`，文件名 `<sha256>-<资产 name>`（两者都取自锁；打包脚本 `apps/desktop/scripts/stage-bundled-components.mjs`）。内核从这里找：从应用里运行时按自身位置（`Resources/backend/` 旁边，同领域包随包目录的找法）；服务模式的内核副本（`<数据目录>/bin/agent24d`）旁边没有应用，改由环境变量 `AGENT24_BUNDLED_COMPONENTS` 指明，桌面设置它、`agent24 service install` 把它写进 LaunchAgent（与 `AGENT24_IDORIS_BUNDLE` 同一做法）。**随包不等于免校验**：随带归档走与下载完全相同的缓存、体积上限、sha256、解包与签名核对；锁写了 `bytes` 的，随带归档必须正好这么大（短了长了都不用，GitHub 资产也一样）；不符的不用，在 `component.log` 记一行，显式请求再照常下载，内核自己发起的不下载（J-18）。读随带文件时不跟随符号链接、必须是普通文件且只有一个链接，但**不要求属主是内核用户**（安装包在 `/Applications` 里可能属于别的用户或 root；可信靠的是锁的大小与 sha256）；这一放宽只用于随包目录，缓存和已安装目录照旧要求属主是内核用户。不需要锁字段，对所有按锁资产一律生效 |
| 安装 | `POST /api/v1/components/{id}/install` 立即返回（在装 202 `installing`，含本次发起与已在装；已装好 200 当前状态），安装在内核后台进行；组件行在安装期间为 `installing` 并带 `progress`（`phase`：`downloading`/`unpacking`/`verifying`；用随包归档时没有 `downloading`，依次为 `verifying`（核对随带归档）→ `unpacking` → `verifying`，随带归档不符转为下载时回到 `downloading`；`received_bytes`/`total_bytes` 只在知道时给）；失败为 `failed` 加固定 `reason`（`download_failed`、`hash_mismatch`、`signature_rejected`、`insufficient_space`、`platform_unsupported`、`install_failed`），可再次发起；同一模块同一时间只有一个安装；内核关停时进行中的安装被取消，不留半截，下次可重装（J-14） |
| `content` | 可下载的数据文件：`[{id, file, url, bytes, sha256, default, lang?, name, summary}]`。内核下载、续传、校验、删除 |
| `content_dir` | 单段相对名，默认 `content`。`args` 含 `{content_files}` 而一个已装内容都没有 → `start` 返回 `no_content`；运行中装删内容 → 状态置 `needs_restart` |
| `ui` | `{path}`，可选。组件 ready 时，内核向已登记的第一方外壳与 ProductHost 的组件状态里多给一个 `ui.url`；桥角色（ACP、MCP）与模块令牌拿不到 |
| 包体积上限 | 内核通用机制下载安装的包：压缩不超过 512 MiB、解包不超过 1 GiB（`comp/src/download.rs` `MAX_ARCHIVE_BYTES`、`comp/src/install.rs` `MAX_UNPACKED_BYTES`）；领域包仍为解包 512 MiB（`comp/src/integrity.rs` `MAX_PAYLOAD_BYTES`）（J-9） |

## 甲.6 经内核 HTTP 代理提供操作的模块

**第 8 条**　通过内核 HTTP 代理向外壳提供操作的模块，必须声明操作名称、方法、路径和访问要求。内核依据声明、已验证来源及自身授权策略决定是否允许调用。

**第 9 条**　模块 HTTP 操作适配统一的代理转发时限（首字节 10 秒、总 30 秒，`cr/agent24-os-proto/src/proxy.rs:116-124`），内核不为任何模块放宽。长任务做成「提交 + 查进度」（Sin90 的简报生成自 0.12.1 起按此做）。进程启动、协议握手、长连接和健康检查按各加载形态的协议执行，不受此限。

**操作声明格式**（甲.7 J-11，适用全部领域包）：`domain-os.yml` 可选的 `operations:` 列表，每项：

| 字段 | 规则 |
|---|---|
| `name` | 模块内唯一，`[a-z][a-z0-9_.-]{0,63}` |
| `method` | `GET` \| `POST` \| `PUT` \| `PATCH` \| `DELETE` |
| `path` | 相对 `route_namespace`，以 `/` 开头（含 `{param}` 时 YAML 里要加引号）；`{param}` 恰好匹配一段（非空、不跨 `/`）；同一 `method` 下路径形状不得重复（`{id}` 与 `{key}` 算同一形状）；不得落在 `/_a24` 下 |
| `access` | `read`：日常级，第一方外壳可直接调。`write`：日常级，第一方外壳须有模块委托。`confirm`：提权级，每次调用都要在场确认，确认文案由内核生成（模块名 + `summary` + 方法与路径） |
| `summary` | `confirm` 必填，1–120 字符、无控制字符；其他可选 |
| 条目之间 | 同一 `method` 下，若某个路径能同时匹配两项（段数相同、每段相同或至少一侧是 `{param}`）：两项字面段数不得相等（否则谁生效取决于行序）；字面段更多、更具体的一项，`access` 不得低于它覆盖的 `{param}` 项（`confirm` > `write` > `read`）。原因：内核按解码、折叠后的路径判档，转发的却是原始路径，折叠规则不同的模块可能把 `/files/TMP`、`/files/tmp;x` 交给 `{name}` 路由。字面段不得全由点组成（`.`、`..`、`...`） |

语义：

- 声明了 `operations` 的模块是**关闭式**：表外的 `method + path` 一律 404 `operation_not_declared`（`/_a24/*` 照旧由代理拒绝）。同一请求匹配多项时取字面段最多的一项。
- 桥（ACP、MCP）、组件令牌对模块路由仍一律拒绝，声明不能放宽。ProductHost 全放行。旧令牌模式下表外照样 404，`confirm` 返回 `elevation_unavailable`。
- 没声明 `operations` 的模块：行为不变（整个命名空间日常级，非 GET 写要委托）。
- 声明了 `operations` 的清单必须写 `min_daemon_protocol: 5` 或更高，旧内核会以「内核版本太旧」拒绝。
- 内核代理转发时给模块加请求头 `X-A24-Caller: shell; audience=<product_host|first_party_shell|legacy>; assurance=<everyday|delegated|elevated>[; op=<name>]`；没声明操作表时不带 `op`。客户端发来的 `X-A24-*` 一律剥掉。ProductHost 调 `confirm` 操作时记 `elevated`（宿主权限满足各级）。
- `GET /api/v1/os` 每个模块返回 `operations`（没声明为 `null`）。

```yaml
min_daemon_protocol: 5
operations:
  - { name: notes.list,   method: GET,    path: /notes,      access: read }
  - { name: notes.create, method: POST,   path: /notes,      access: write }
  - { name: notes.purge,  method: DELETE, path: "/notes/{id}", access: confirm, summary: 永久删除一条笔记 }
```

CLI 与桌面**不得新增**写死某个模块操作表的代码（反例：已撤回的 #2354 `cli/os_call.rs:12-36` 的 `OS_CALL_OPS`），应读 `GET /api/v1/os` 的 `operations`。

## 甲.7 裁决记录

模块按标准加载不了时，在此登记。一行一个卡点。

| 编号 | 日期 | 模块 | 卡点（引乙的卡点编号） | 裁决：改标准 / 改模块 | 具体改动（改了甲的哪一节，或模块方改什么） | 影响到的其他模块 |
|---|---|---|---|---|---|---|
| J-1 | 2026-12-28 | 全部模块 | 甲.9 启动时机 | 改标准（已写入甲.9） | 启动时机只设 `on_demand`、`background` 两档，是作者提出的懒加载要求：打开应用只有内核和基础对话，其他用到才加载 | 全部模块 |
| J-2 | 2026-12-28 | Sin90、Hyphae | 丁问题 4 | 按现标准，模块声明档位 | Sin90 提醒与 Hyphae 消息未点开页面也照常工作：两者声明 `start: background` | 乙.6、乙.10 |
| J-3 | 2026-12-28 | 用户 MCP | M-1（丁问题 5） | 按现标准，不改 | 远程 MCP 属形态 5「MCP」的另一种传输，不归形态 4 | 乙.1 |
| J-4 | 2026-12-28 | 方舟 | A-1（丁问题 1） | 改模块侧处理，内核不加认领特例 | 升级时运行时重下一次（约 10 MB），资料包经 `content_dir: library` 原地沿用、不重下。作者：「自己安排」 | 无 |
| J-5 | 2026-12-28 | 知识库 | K-1（丁问题 2） | 待定（按下面的理解写 ADR） | 作者：「lite 版可以」。理解为：轻量的本地知识库能力可算内核职责，完整版 WeKnora 为外部模块。**此为理解，待作者纠正** | 乙.2、乙.7 |
| J-6 | 2026-12-28 | 外部团队签名的模块包 | 丁问题 3 | 按现标准（甲.3），不改 | 外部团队不能声明常驻服务，只能做领域包 | 无 |
| J-7 | 2026-12-28 | 方舟、Open Design、WeKnora Lite | 甲.1 叫法、甲.9 | 改标准（已写入甲.1、甲.9） | 作者：方舟这类「用的时候打开，不用的时候关闭，不应该占内存」。形态 2 对人分两个名字：常驻服务（`background`）与按需服务（`on_demand`）；`on_demand` 增加「空闲 10 分钟自动停」。机制不变，仍是一种形态 | 乙.3、乙.5、乙.7；CS-4c 实现 |
| J-8 | 2026-12-28 | AgentEar | E-1、E-2（乙.4） | 改标准（已写入甲.4、乙.4）。技术决定，由主会话代定并事后告知作者 | ① 附着模块的期望清单用精简声明，不锁清单摘要；② 能力 `speech-out` 预留给 AgentEar；③ 播报契约名 `speech-out.command/1`、耗时事件契约名 `module.timing/1`（字段见乙.4）；④ AgentEar 在内核里的存量 24 处命中一次性登记进检查脚本基线（分类 a，登记存量、非新增），按乙.4 的过渡安排删除；⑤「内部模型例外声明」（E-3）延后，单独成片 | 其他附着模块不能声明 `speech-out`；乙.4 |
| J-A1 | 2026-12-29 | Open Design | O-1 | 改模块 | 模块包里自带 Node，由 node 二进制作 `executables[0]`；不借用桌面程序的运行环境，标准不为此改 | 无 |
| J-A2 | 2026-12-29 | Open Design | 平台 | 改模块侧 | 本轮只出 darwin-arm64；Linux 各版本显示「本平台暂不支持」（通用的 `platform_unsupported`）。作者原话「linux所有版本都写暂不支持」 | 无 |
| J-A3 | 2026-12-29 | iDoris、Hyphae | 切换前提 | 改模块 | 两个模块各出一个能被通用常驻机制加载的新版（单端口 HTTP、`--port`/`--data-dir` 启动、自己保管凭据与完成首次配置、自己迁移旧数据），内核不保留新旧两条路；由主会话直接与两个模块的会话沟通 | 乙.9、乙.10 |
| J-A4 | 2026-12-29 | iDoris | I-3 | 按通用机制 | 内核重启时 iDoris 跟着重启一次（模型重新加载），不做「接管仍在跑的旧进程」 | 乙.9 |
| J-A5 | 2026-12-29 | iDoris | 模型推荐 | 改内核 | iDoris 不可用时不再回退到写死的模型，接口明确报「启动中/不可用」；模型档位与推荐只跟 iDoris 的 recommend 接口走 | 乙.9 |
| J-A6 | 2026-12-29 | Documents | 分工 | —— | 只改内核与外壳、不改模块取值的分片可以不等模块维护者回复先做；生产代码走不到的「草稿免逐次审批」分支删除 | 乙.8 |
| J-A7 | 2026-12-29 | Sin90 | 访问档位 | 按新标准 | 清空数据、恢复备份、导入、导出全部数据为 `confirm`（每次在场确认），其余写入为 `write`（首次授权）。Sin90 0.13.0 已按此声明 84 条（33 read / 47 write / 4 confirm）；0.13.0 启动不了，0.13.1 修复，随包为 0.13.1 | 乙.6 |
| J-A8 | 2026-12-29 | 各模块 | 旧数据迁移 | 改模块 | 各模块新版首次以新数据目录启动时自己迁移旧数据（只复制不删），内核不加认领特例，同 J-4 | 乙.5、乙.9、乙.10 |
| J-A9 | 2026-12-29 | Hyphae | 通信接口 | 技术决定（主会话代定） | `/comm/*` 留在内核作为通信能力的对外接口，形状不变，后端改为按能力协议调 Hyphae 的 HTTP；新消息仍由内核定时拉取 | 乙.10 |
| J-A10 | 2026-12-29 | Hyphae | 锁的临时偏离 | 技术决定（主会话代定） | `locks/hyphae.lock.json` 的 `provides` 由 Agent24 侧加了 `message-in`（偏离 ADR-038 §7.4「原样复制」），等 Hyphae 发布的锁自带后撤掉 | 乙.10 |
| J-A11 | 2026-12-29 | 全部 | 发布平台 | —— | 发布不再包含 Linux 预编译产物，提供自行构建指南 `docs/BUILD-LINUX.md`；CI 仍在 Linux 上编译与测试 | 无 |
| J-9 | 2026-12-29 | 全部常驻服务 | 包体积上限 | 改标准 | 压缩 512 MiB、解包 1 GiB；领域包上限不变 | Open Design 是第一个用到的 |
| J-10 | 2026-12-29 | 全部常驻服务（`background` 与 `on_demand`） | 甲.1 形态 2「内核做什么」 | 改标准（已写入甲.1） | 作者裁决为对所有常驻服务都成立的通用机制，内核不按模块名区分。① **崩溃后自动重启**：进程到 `ready` 之后不是内核让它停而退出，内核按指数退避重启（首次 1 秒，翻倍，最长 60 秒）；连续失败 5 次（崩溃与重启失败都算；平稳运行满 5 分钟后再崩溃从 1 重新计）停止重试、保持 `failed`（reason `crashed_repeatedly`），直到下一次显式 `start`/`ensure`；等待重启期间为 `failed`、reason `restarting`。不重启：内核主动停（手动、空闲 10 分钟、内核关停）；内核关停过程中；没有租约也没有转发中调用的 `on_demand`（下次 `ensure` 再起）。② **清理上次遗留的进程**：起进程后在模块基目录写 `process.json`（pid、进程组、启动时间、可执行文件绝对路径），组结束即删；注册表建立时若记录仍在，且该 pid 存活、启动时间与进程组一致、正在运行的就是记录里那个位于本模块 `releases/` 下的可执行文件，就对其进程组 TERM→锁的宽限→KILL；任一项对不上只删记录、不杀。只按 PID/PGID 操作，不按名字找进程。重启参数为内核统一常量，**不可按模块配置**（锁里的 `health_failures_before_degraded` 管健康采样，不挪作重启上限）。**不做**接管仍在跑的旧进程 | 全部常驻服务；方舟（按需）同样适用 |
| J-11 | 2026-12-29 | 全部领域包 | 甲.6 第 8 条格式留白（乙.6） | 改标准（已写入甲.6） | 新增可选 `operations:`，`access` 三档 `read`/`write`/`confirm`；声明即关闭式（表外 404 `operation_not_declared`）；`confirm` 走现有在场确认（`Operation::ModuleConfirm`）；内核代理注入 `X-A24-Caller`；协议版本提到 5，声明者须 `min_daemon_protocol >= 5` | 没声明的模块不受影响；乙.6 Sin90、乙.8 Documents 按需改清单 |
| J-12 | 2026-12-29 | 全部常驻服务 | 启动密钥（iDoris、Hyphae 新版需要） | 改标准（已写入甲.1、甲.5） | 锁 `run.secret: "stdin"`（唯一取值）。每次启动（含崩溃后重启）内核新生成 64 位小写 hex 密钥，经 stdin 一行交付后关闭 stdin；只存内核内存，不落盘、不进日志与状态接口；内核自己的请求带 `Authorization: Bearer`，就绪探测不带；内核内部经 `ResidentRegistry::endpoint` 取「当前地址 + 当前密钥」，重启后旧密钥作废。不新增模板变量（不做 `{launch_secret}`、`run.env`） | 没声明的方舟、Open Design 不变；iDoris、Hyphae 新版按此 |
| J-13 | 2026-12-29 | 全部常驻服务 | 就绪核对契约 | 改标准（已写入甲.1、甲.5） | 锁声明了 `contract` 时，就绪 2xx 的响应体须报 `service`（= 锁 `id`）与 `contract_version`（主版本 = `major`，次版本 ≥ `min_minor`）；不符即 `failed`，reason `service_mismatch` / `contract_mismatch`，结束进程组，不进崩溃自动重启。只对走通用常驻机制的服务生效；Hyphae、iDoris 今天各自的探针不变 | 没声明 `contract` 的方舟不变；注意没有 `url` 的 GitHub 发布资产按现有校验必须写 `contract`，这类锁都会被核对 |
| J-14 | 2026-12-29 | 全部常驻服务 | 安装接口同步返回（OD 包约 8.7 分钟，CLI 360 秒、桌面 30 秒先超时） | 改标准（已写入甲.1、甲.5） | 安装改为「发起后轮询」：`POST …/install` 立即返回 202 `installing`（已在装同样 202、不再起第二个；已装好返回 200 当前状态，幂等），组件行带 `progress`，失败为 `failed` + 固定 `reason`；CLI `components install` 发起后轮询并显示进度，Ctrl-C 只停止等待；桌面方舟改为轮询组件行。`DAEMON_PROTOCOL_VERSION` 不变（它是内核↔模块协议，不管 HTTP 外壳接口） | 方舟（桌面调用方已改）；Open Design 托管切换时直接按此接 |
| J-15 | 2026-12-29 | 全部常驻服务 | 安装慢：落盘（1.37 万文件逐个 `F_FULLFSYNC` 两次）与解包管道（管道满一次固定睡 10 ms） | 技术决定（不改标准） | 主进程向解包子进程写归档时，管道满就用 `poll` 等到可写再续写（每次最多等 100 ms 以便看取消；子进程 60 秒不读即判失败；子进程退出则写入报错），不再固定睡眠。合成包（13664 文件、291 MB）整次安装 224.5 秒 → 10.1 秒。解包子进程写文件不再逐个同步；主进程设好权限后对全部文件有界并行做普通 `fsync`，再同步各目录，最后对暂存目录做一次全盘落盘（macOS `F_FULLFSYNC`），然后才原子改名为 `releases/<版本>`。保留：版本目录只在全部数据落盘后出现；中途崩溃只留下 `.staging-*`，下次安装开始时在操作锁内清掉；启动前照旧逐文件对照锁复核 | 无 |
| J-16 | 2026-12-29 | 全部常驻服务 | 模块要按名字找 `agent24`（OD 入口），服务模式下 `PATH` 只有系统目录 | 改标准（已写入甲.1、甲.5） | 起进程时 `PATH` 最前加内核可执行文件所在目录，去重；取不到或不存在就不加；不新增模板变量。服务模式下 `service install` 在内核副本旁放一份 CLI 副本 | 方舟、领域包无影响（方舟不查 `PATH`；领域包不走这条路） |
| J-18 | 2026-12-29 | 全部常驻服务 | 随包归档离线安装（iDoris 新版是所有模型调用的必经之路，要求只装一个 DMG、零设置、不联网也能装好；乙.9 I-1） | 改标准（已写入甲.1、甲.5） | ① 内核取资产时先找随包目录里的 `<sha256>-<资产 name>`，有就把它当作下载来源走完全相同的缓存、体积上限、精确大小、sha256 校验，再照常解包与签名核对；锁写了 `bytes` 的随带文件必须正好这么大（GitHub 资产也查）；读随带文件不要求属主是内核用户（甲.5）。不符不用、记日志；显式请求（`install`、外壳或 CLI 发起的 `start`/`ensure`）回退下载（不可达时失败码是 `download_failed`），没有随带文件也下载。不加锁字段。启动时复核安装用的已验证缓存丢了，也先从随包目录补回。**内核自己发起的路径一律不联网**：`start_background` 的安装与启动、崩溃后的自动重启；它们在已验证缓存丢失且没有合格随带归档时失败为 `failed` + `download_failed`（沿用安装的固定码：缺的正是下载会带来的归档，恢复办法也是一次可联网的显式 `start`/`install`；不新加码），`component.log` 记一行说明没下载的原因；崩溃重启遇到这种情况不再重试，直接以 `download_failed` 终止（不计入重启次数，也不落到 `crashed_repeatedly`）。内核对每个组件在一次内核运行里只「开机拉起」一次：拉起过、之后被停成 `stopped` 的，内核后续的启动（再次后台启动、安装后的补启动）不动它，用户的停止算数；崩溃重启不受影响。显式 `install` 与内核启动撞上（内核的启动遇到 `installing` 被拒）时，安装完成后对 `background` 组件补一次启动（同样不联网），不会停在「已安装但没在跑」。② 随包目录：从应用里运行按自身位置找 `Contents/Resources/components`（同领域包）；服务模式内核副本旁没有应用，由桌面设置、`service install` 写进 LaunchAgent 的 `AGENT24_BUNDLED_COMPONENTS` 指明。③ `start: background` 而未安装的，内核就绪后在各自任务里只从随包归档安装再启动，不阻塞内核；没有随包归档保持 `absent`、不自动联网；随带归档不符为 `failed` + 固定 `reason`，显式 `install` 可重试（可联网）。`on_demand` 不自动安装。④ 应用升级：新内核内嵌的锁版本变了，`releases/<新版本>` 不存在即 `absent`，`background` 的按 ③ 从新随包归档装上；旧版本目录留着（不做迁移，预览阶段全新安装）。⑤ `progress.phase` 不加新码：随包时为 `verifying` → `unpacking` → `verifying`。⑥ 打包侧只有通用脚本 `apps/desktop/scripts/stage-bundled-components.mjs`，任何发版流程都还不调用它 | iDoris 新版按此随包；方舟、Open Design 不随包时行为不变 |
| J-19 | 2026-12-29 | 全部常驻服务 | 模块需要固定环境变量（内核 `env_clear` 后只给 `PATH`/`HOME`/`TMPDIR`/`LANG`） | 改标准（已写入甲.1、甲.5） | 锁 `run` 下可选 `env`（字符串映射），值可用 `{port}`、`{data_dir}`；名字须为合法环境变量名；拒绝表 `PATH`、`HOME`、`TMPDIR`、`LANG`、`NODE_OPTIONS`、`DYLD_*`、`LD_*`（不分大小写）；至多 32 条、合计 8192 字节；全部在解析期拒绝并报出名字与原因。没写的锁行为不变。J-12 里「不做 `run.env`」由本条取代（启动密钥仍只走 stdin，不进 `env`） | 现有锁都没写，行为不变 |
| J-20 | 2026-12-30 | 全部常驻服务 | 就绪细分：iDoris 新版没有引擎时仍在服务，只有 2xx 判不出「在跑但没就绪」 | 改标准（已写入甲.5） | 锁 `run` 下可选 `ready_flag`、`ready_reasons`（规则见甲.5）；内核每 5 秒采样（内核常量），`ready` ↔ `degraded` + reason；不影响调用与崩溃重启 | 没写的方舟、Open Design 不变；iDoris 先由 Agent24 侧手加，等其发布的锁自带。已知边界：持续采样只认 2xx 回包；运行期间不重跑契约核对。 |
| J-21 | 2026-12-30 | 全部常驻服务 | 按锁宽限停止：iDoris 收尾要 16 秒，全局 15 秒会被 KILL | 改标准（已写入甲.5） | 锁 `stop_grace_ms` 至多 30000（解析即拒）；关停的模块截止时间用 `max(默认宽限, 已登记锁最大 stop_grace_ms)`；环境变量显式设了宽限时以它为准 | 现有锁都是 15000，行为不变 |

## 甲.8 检查脚本（棘轮）

| 项 | 规则 |
|---|---|
| 模块名来源 | 自动收集：内嵌锁、`locks/expected/*`、`rust/apps/*/domain-os.yml` 的 `name`；迁移完成前**同时读旧位置**（`comp/*.lock.json`、`cr/*/*.lock.json`、`apps/desktop/scripts/sin90-pin.json`、`apps/desktop/src/shared/open-design.pin.json`、`desk/weknora-lite-pin.ts`） |
| 写法变体 | `a-b`、`a_b`、`AB`、`A_B`，另加「去掉分隔符后大小写无关」匹配（覆盖 `AgentEar`、`iDoris`、`WeKnoraLite`） |
| 扫描范围 | `rust/apps/agent24d`、`rust/apps/agent24-cli` 及二者经 `Cargo.toml` `path =` 依赖可达的 crate（读文件，不跑 cargo），排除模块自己的 crate；加 `protocol/openapi.yaml` |
| 命中规则 | 文件或目录名；去掉注释与测试项后的标识符（左边界允许 `_`）；字符串里的路径段；以 `"<id>.` 开头的字面量；整串字面量 |
| 基线 | `scripts/kernel-module-ids.baseline.json`，每条 = 文件 + 规则 + id + 命中处的一段稳定代码 + 分类 + 理由。`--enforce`：基线外的命中失败；**实际命中少于基线也失败**（同片必须删掉对应条目）；新增条目必须写理由 |
| CI | `.github/workflows/ci.yml` 带 `--enforce` |
| 边界 | 只识别已知模块名。没有模块名的专用代码（如 `creative` 令牌、`/comm/*`、`office_pipe`）靠架构评审 |
| 已知问题 | `--update` 在文件改名时会把不相干条目的分类与理由套给新条目，需人工按原条目恢复（#2388 遇到） |

## 甲.9 启动时机（懒加载）

作者 2026-12-28：打开应用后只有内核和最基础的对话；其他模块用到才加载，计划常驻的几个在后台慢慢加载。

| 规则 | 内容 |
|---|---|
| 声明 | 每个模块在清单或锁里声明 `start: on_demand \| background`，缺省 `on_demand`。内核按声明办，不按模块名决定 |
| `on_demand` | 第一次被用到才启动。「用到」= 外壳打开它的界面、对话或工具调用到它、定时任务或入站事件要用它 |
| `on_demand` 用完即停 | 没人在用（外壳没有打开它的界面，没有进行中的调用、下载或任务）持续 10 分钟，内核停掉它的进程；下次用到再启动。时长是内核统一的一个值，不按模块设；`background` 的模块不停 |
| `background` | 内核与基础对话就绪之后、空闲时再启动，不阻塞启动流程 |
| 没有第三档 | 不设「随内核立即启动」。任何模块都不得阻塞内核就绪 |
| 隔离 | 内核就绪、基础对话可用不依赖任何模块启动完成；一个模块启动失败或慢，不影响别的模块 |
| 如实报告 | 模块未启动或正在启动时，状态如实报告（如模型「准备中」）；调用方立即收到明确的「正在启动」（`starting`），不是等到超时 |

| 形态 | 怎样适用 |
|---|---|
| 1 领域包 | 读清单、登记工具可在启动时做；进程按档位起 |
| 2 常驻服务 | 按档位起进程 |
| 3 附着 | 不适用：模块自己起，内核只等它来登记 |
| 4 远端服务 | 不起进程；连接与探测按需 |
| 5 MCP | stdio 进程与远程连接都按需建立；`tools/list` 结果可缓存供对话列工具 |

现状（违反本条）：`d/server/serve.rs` 的启动流程里依次 `await` 了 iDoris 恢复（`d/serve_steps.rs:415-428`，`host.restore().await`）、领域包发现（`d/serve_steps.rs:488` 起的 `discover_packages`，由 `d/server/serve.rs:114` 调用）、Hyphae 自动启动（`d/server/serve.rs:263` 的 `comm_routes::build`，其停止槽在 `d/serve_steps.rs:1286-1296` 预先登记）。这些改成按档位，归到各模块的改造片（MCP 挂载原在此列，2026-12-29 起已不再等待，见乙.1 现状）；通用机制见丙 CS-2（字段）与 CS-4（调度与 `starting` 状态）。

---

# 乙、逐模块对照表（工作表，不冻结）

按改造顺序排，从最简单的开始。前三个写到可以直接派片；其余只列卡点，不设计解法，到该模块时按甲.7 裁决。

## 乙.1 用户 MCP

| 行 | 内容 |
|---|---|
| 形态 | 5 MCP server。建议档位：`on_demand` |
| 今天的专用代码 | 没有按某个 server 名写的分支（`d/mcp.rs`、`cr/agent24-mcp` 按 `mcp.json` 通用发现），这部分合规。功能差距（已核实）：`cr/agent24-mcp` 只有 stdio 子进程一种传输（rmcp 3.17.0，`Cargo.toml` 写 `3.17`，features `client`/`server`/`transport-child-process`/`transport-io`）；只接了 tools，没有 resources、prompts、服务端通知；`protocolVersion` 只记录不比较 |
| 现状（2026-12-29） | 工具定义指纹（#2381）、工具目录缓存与惰性连接（#2385）已合入；重新发现入口（#2389）在审。内核启动不再等 MCP：`d/serve_steps.rs:681-700` 先读存储里的工具目录缓存，再调用不 `await` 的 `crate::mcp::mount`，连接在用到时建立（`agent24_mcp::LazyServer`） |
| 按标准要改什么 | 作者要求支持 2026-07-28 版协议与服务端事件通知。**MCP-1** 调研已完成（`MCP-1-GAP-2026-12-28.md`，勘误见文首）。分片与顺序以 [MCP-DECISIONS-2026-12-28](MCP-DECISIONS-2026-12-28.md) 第⑥节为准：**D①** 对外接口（`agent24 mcp` / `agent24 acp` 两个转接程序）只能看自己发起的运行 + 禁止 SDK 自动重发（安全修复，进行中，`ab/ui-peerscope`）；**D②** rmcp 升级、保持现有行为，取消语义，服务端身份字段；**D③** 连接改按需（甲.9）：冷启动发现入口、工具快照、授权绑定工具定义指纹；**D④** 新版探测 + 旧版回退 + 缓存 + 个别服务手动指定旧版。重构之后再排：调用期间的进度通知、工具列表订阅与动态替换、远程客户端（令牌）、补输入交互。任何通知都不能绕过工具流水线直接执行 |
| `mcp.json` 扩展 | 现在只加 D④ 需要的「手动指定旧版」。远程客户端（重构之后）时每个 server 二选一：`{command, args, env}`（stdio，现状）或 `{url, auth?}`；`auth` 只存钥匙串引用（如 `{"type": "bearer", "keychain": "<条目名>"}`），不落明文。作者裁决只用令牌，不接 OAuth |
| 已知卡点 | **M-1** 已裁决（甲.7 J-3）：远程 MCP 属「MCP」形态的另一种传输 |
| 验收 | D①：两个独立客户端互相看不到对方的运行；返回只带 `requestState` 的 `input_required` 时只发一次业务请求。D②：stdio 现有测试不变；取消后代理及时停止轮询。D③：内核启动不再等待 MCP 挂载；空缓存、过期缓存、慢服务三场景下基础对话立即可用；工具定义指纹变化后旧长期授权与风险覆盖不再生效。D④：纯新版、旧版明确拒绝、忽略 discover、无共同版本、迟到响应五类夹具版本判定正确、不重复执行工具。各片 CS-1 不新增基线 |

## 乙.2 知识库远端

| 行 | 内容 |
|---|---|
| 形态 | 4 远端服务（`knowledge/v1`）。建议档位：`on_demand` |
| 今天的专用代码 | 协议客户端 `cr/agent24-knowledge/src/transport.rs:21-50`（按能力，不按供应商，合规）；运行循环里的「先查知识库」`cr/agent24-agent/src/run_manager/start.rs:169-231`、`execute.rs:1255-1275` 的 `JUDGE_PROMPT`（领域提示词写死在内核）；状态行 `d/component_routes.rs:1228` `knowledge_item`；内置工具 `knowledge_search`/`knowledge_read`（`d/knowledge_tools.rs:31`）；知识库宿主（绑定管理 `d/knowledge_routes*`，约 2.3 万行，见卡点 K-1） |
| 按标准要改什么 | 模块方：无（远端服务实现 `knowledge/v1` 即可接入）。内核：KR-1 把 `JUDGE_PROMPT` 与「先查知识库」的判断改为技能数据，内核按技能 id 取（ARCHITECTURE 5.3 第 3 问）；KR-2 `knowledge_item` 改由身份目录与绑定状态通用生成。外壳：桌面直连 WeKnora（`desk/knowledge-upload.ts:328` 等，审计 R31）属 ARCHITECTURE 第 6 节，不在本线 |
| 已知卡点 | **K-1** 知识库宿主不在 ARCHITECTURE 第 4 节内核六件事里，却是内核最大的子系统之一（`d/knowledge_routes.rs:1-14`、`d/knowledge_tools.rs:1-11`）。是写 ADR 定为内核职责，还是当差距移出，见丁问题 2。K-1 只影响零专用代码的统计口径，不挡 KR-1、KR-2 |
| 验收 | KR-1：`git grep -n JUDGE_PROMPT -- rust` 无结果；同一句话「先查不查」的判断结果与改前一致（现有测试迁移）。KR-2：`knowledge_item` 函数删除，`agent24 components list` 里知识库行字段不变 |

## 乙.3 方舟

| 行 | 内容 |
|---|---|
| 形态 | 2 常驻服务（第一个样本）。建议档位：`on_demand` |
| 今天的专用代码 | 已合入 `ab/ui`、约 930 行 Rust + 180 行锁 + 176 行契约：`comp/src/resident/ark.rs`（229，私有锁、kiwix 下载、宽松解包、拼 zim 或写 `empty.xml`）、`comp/src/resident/ark/packs.rs`（399）、`comp/ark.lock.json`（私有格式）、`comp/src/resident.rs` 的 `enum ResidentLock { Release, Ark }` 及 7 处 `match`、`wait_ready` 里的方舟特判（`:462-493`，1 秒/只认 200/100 ms）、`register_ark`；`d/component_lifecycle.rs:27,57-59`；`d/component_routes/ark_packs.rs`（71）、`d/server.rs:288-303`、`d/capabilities/route_policy.rs:72-78`、`operations.rs:79,125,207`（`ArkPackDownload`）、`first_party.rs:445-450,846`（「remove Ark pack」）、`d/component_routes.rs:1286-1291`；`cr/agent24-attach/src/attached.rs:172`（`BUILTIN_COMPONENT_IDS` 含 `"ark"`）；`protocol/openapi.yaml` 4 个 `/components/ark/packs` 路径 + 3 个 schema；`cli/ark.rs`（121）。外壳：`desk/ark/ark-component.ts:12`（`/api/v1/components/ark/packs`）、`:93`（从完整视图的 `detail.port` 拼阅读器地址，服务模式下拿不到） |
| 按标准要改什么 | 模块方：无（Kiwix 原样，锁按甲.5 写）。内核：先做丙的 CS-1～CS-4，再做 **ARK-1**：删 `comp/src/resident/ark.rs`、`ark/`、`comp/ark.lock.json`、`ResidentLock` 枚举、`register_ark`、`wait_ready` 特判、`component_lifecycle.rs:57-59`、`component_routes.rs:1286-1291`（改为通用：身份目录有、本平台无资产 → `platform_unsupported`）、`attached.rs:172` 的 `"ark"`；`locks/ark.lock.json` 按下面的声明。外壳：桌面方舟页改从 `ui.url` 取地址（CS-4 已切内容接口） |
| 现状（ARK-1，2026-12-28） | **内核里方舟专用代码已归零**，`check-kernel-module-ids` 的 `ark` 命中 40 → 0。方舟经 `locks/ark.lock.json` 由通用注册加载：`ResidentRegistry::new` 对每个内嵌锁读 `assets`/`signing`（下载、校验、解包）、`run`（`{port}`、`{data_dir}`、`{content_files}`）、`content`/`content_dir`（内容目录）、`ui`、`start`；编进内核的锁是 `d/component_lifecycle.rs` 的一处数据清单 `LOCKS`，身份目录也读它。已删：`comp/src/resident/ark.rs` 与其测试、`comp/ark.lock.json`、`ResidentLock` 枚举、`register_ark`、`declare_ui`、`wait_ready` 特判、`content.rs` 手写的 `Localized` 序列化；`component_routes.rs` 按名字补「不支持本平台」改为通用（有常驻锁而本平台无资产 → `platform_unsupported`）。`declare_content` 只留给测试夹具。随之生效的行为变化：运行时装在 `releases/4.0.0/`（旧 `runtime/` 不认领、不删除，J-4）；无资料包 `start` 返回 409 `no_content`（A-2）；就绪判定用内核统一常量（2xx、200 ms 轮询、60 秒），不再是方舟的「只认 200、15 秒」。通用安装器要求组件目录为 0700，而旧版本和内容下载会以默认权限建它，故安装前把「属于本人且别人不可写」的组件目录收紧为 0700（通用，不按名字）。真机升级与阅读器未实测 |
| 已知卡点 | **A-1** 旧安装认领：0.7.15 的运行时在 `<state>/components/ark/runtime/`（`.installed.json` 记 sha256），通用安装器要 `releases/<版本>/` 与缓存归档（`comp/src/resident.rs:170-176,281-295`、`install.rs:288-299`），`state.rs:49-69` 无 `Stopped → Installing`。按甲.2 第 4 条不加认领特例，见丁问题 1（推荐：运行时重下一次，约 10 MB；资料包经 `content_dir: library` 原地沿用）。**A-2** 行为变化：没有资料包时后台与 CLI 的 `start` 返回 `no_content`（0.7.15 能空库启动），桌面本来就要求有资料包（`desk/ark/ark-component.ts:259-269`），写进发布说明。**A-3** 两平台真实归档的普通文件清单待 CS-2 实包生成 |
| 验收 | ① `git grep -niE '\bark\b\|Ark[A-Z_]\|_ark\b\|ark_' -- rust ':!locks'` 非测试零命中；CS-1 基线里 `ark` 条目全删。② 有包：不开桌面，`agent24 components content download ark <包>` → `start` → 阅读器 200 → `stop`。③ 无包：`start` 返回 `no_content`。④ 从 0.7.15 升级（arm64、x64 各一）：已下载的资料包仍在、可阅读；运行时按丁问题 1 的裁决处理。⑤ 服务模式下桌面方舟页能打开阅读器（截图） |

方舟的锁（按甲.5）：

```json
{
  "schema": 2, "id": "ark", "version": "v4.0.0",
  "source": { "repo": "https://github.com/kiwix/kiwix-tools", "commit": "<CS-2 对 4.0.0 标签核实>" },
  "signing": { "unsigned": "Kiwix 官方发布的第三方程序，没有我们的 Team ID；靠锁里的 sha256 与字节数" },
  "assets": {
    "darwin-arm64": { "name": "kiwix-tools_macos-arm64-4.0.0.tar.gz",
      "url": "https://download.kiwix.org/release/kiwix-tools/kiwix-tools_macos-arm64-4.0.0.tar.gz",
      "bytes": 9962585, "sha256": "05517a349f61a4166e8311ed2c7dff067e9055d6c91016c8e10918e4be1f4af9",
      "files": ["<CS-2 按真实包列出全部普通文件>"], "executables": ["kiwix-tools_macos-arm64-4.0.0/kiwix-serve"] },
    "darwin-x64": { "name": "kiwix-tools_macos-x86_64-4.0.0.tar.gz",
      "url": "https://download.kiwix.org/release/kiwix-tools/kiwix-tools_macos-x86_64-4.0.0.tar.gz",
      "bytes": 10650561, "sha256": "ee5cc55bbfc19e53de363f7522d766327e2ffe7ce1c51a5dfa780dd7268c0fa4",
      "files": ["<同上>"], "executables": ["kiwix-tools_macos-x86_64-4.0.0/kiwix-serve"] }
  },
  "run": { "form": "resident", "args": ["--address=127.0.0.1", "--port={port}", "{content_files}"], "ready_http_path": "/" },
  "content_dir": "library",
  "content": ["<照搬现 comp/ark.lock.json 的 8 项，title 改名 name>"],
  "ui": { "path": "/" },
  "provides": [], "requires": { "kernel": [], "operations": [] }
}
```

## 乙.4 AgentEar

| 行 | 内容 |
|---|---|
| 形态 | 3 附着。建议档位：不适用（模块自己起） |
| 今天的专用代码 | `d/module_notify.rs:404`（播报回退 `"agentear"`）、`:47,428`（私有 `agentear.command/1`）；`cr/agent24-attach/src/agentear_timings.rs`（502 行，其中非测试命中在 `:83-229`）与 `cr/agent24-attach/src/lib.rs:7`；`d/server/state.rs:334-335`、`events.rs:110`、`timing_recorder.rs:41`、`model_callback.rs:65`。共 24 处命中，AE-0 起登记在检查脚本基线里（J-8）。期望清单 `locks/expected/agentear.json`（AE-0 新增）；测试里另有手拼清单（`d/capabilities/requires.rs:381-387`） |
| 按标准要改什么 | 模块方：播报改能力契约、耗时改通用事件（契约见下）、清单声明 `provides: [{id: speech-out}]` 与内部语音模型例外。内核：删上列专用代码。外壳：无 |
| 已知卡点 | **E-1**（复核 H10）已解决（AE-0）：身份目录接受预留给附着模块的身份，AgentEar 本人登记即认领（甲.4）。**E-2** 已解决（AE-1）：模块方已发版（manifest v3 声明 `provides: [{id: speech-out}]`、`host_commands` 含 `speak`），内核一次切换完成（J-8 过渡第 2 步）：播报只发 `speech-out.command/1`、只按能力找提供者，耗时只认 `module.timing/1`，上表专用代码与基线 24 条同片删除，不保留双路径。**E-3** 内部模型例外的声明字段标准里还没有（审计 R23），仍延后单独成片（J-8） |
| 验收 | `agentear` 内核非测试零命中；签名包真机播报与耗时页照常 |

**播报契约 `speech-out.command/1`（J-8）**

按能力命名，不带模块名。内核经附着长连接的 `host_commands` 反向调用下发，命令名仍是 `speak`。信封形状与今天的 `agentear.command/1` 完全相同，只换 `schema` 的值。

| 字段 | 类型 | 规则 |
|---|---|---|
| `schema` | 字符串 | 固定 `speech-out.command/1` |
| `command_id` | 字符串 | 1–128 字节；内核生成（`cmd_<uuid>`） |
| `type` | 字符串 | `speak` |
| `payload.text` | 字符串 | 必填，1–2000 个字符 |
| `payload.lang` | 字符串 | 必填，`zh-CN`、`en-US`、`th-TH` 之一 |
| `payload.voice`、`payload.style` | 字符串 | 可选，非空 |
| `payload.tone` | 字符串 | 可选，取值由提供者定义 |
| `payload.rate` | 数字 | 可选，1.0–1.3 |

内核今天只填 `text` 与 `lang`。`payload` 里出现表外字段，提供者拒收该命令。

找提供者：内核取「已登记、已连接就绪、清单声明 `provides: speech-out` 且 `host_commands` 含 `speak`」的附着模块。找不到就跳过这次播报（记 debug 日志，不算失败），**不按模块名回退**。提供者拒收或调用失败，按现有 `host_commands` 的错误处理，不重试。

**耗时事件契约 `module.timing/1`（J-8）**

内核定义的通用事件，任何模块都可以发。模块经 `_a24/events/emit` 上报，`kind` 为 `module.timing`，载荷的 `schema` 为 `module.timing/1`。一个事件描述一轮处理（一次对话轮次、一次任务），内核把 `steps` 的每一项记成耗时表的一行。事件里不得带任何正文（提示词、回复、转写）。

| 字段 | 类型 | 必填 | 上限与规则 | 校验失败时 |
|---|---|---|---|---|
| `schema` | 字符串 | 是 | 固定 `module.timing/1` | 整条不入表 |
| `session_id` | 字符串 | 否 | 轮次所属会话的标识，不透明；≤256 字节 | 该字段按缺失处理（不截断） |
| `seq` | 非负整数 | 否 | 会话内的轮次序号 | 该字段按缺失处理 |
| `ok` | 布尔 | 是 | 这一轮是否成功完成 | 整条不入表 |
| `steps` | 对象：步骤名 → 耗时毫秒 | 是 | 1–16 项。**步骤名开放**，不设封闭表：匹配 `[a-z0-9][a-z0-9_.-]{0,31}`（小写字母、数字与 `-` `_` `.`，最长 32 字节）。值是非负整数，≤86 400 000（24 小时） | 缺失、不是对象或超过 16 项：整条不入表。单项名字或值不合规：只丢这一项 |
| `model` | 字符串 | 否 | 实际应答的模型标识；≤256 字节 | 该字段按缺失处理（不截断） |
| `tier` | 字符串 | 否 | `local` 或 `remote` | 该字段按缺失处理 |
| `served_by` | 字符串 | 否 | 推理走的通路名；≤256 字节 | 该字段按缺失处理（不截断） |
| `prompt_tokens`、`completion_tokens` | 非负整数 | 否 | — | 该字段按缺失处理 |

表外字段忽略。耗时行的 `source` 由内核记为 `module:<实际模块名>`，名字取自发事件那条连接已认证的登记名，载荷不能指定。校验失败只影响入表：事件照常按现有规则转发给订阅方，内核记一条 debug 日志，不向模块报错。

与今天 `agentear_timings.rs` 解析的形状对应：`steps` 的键是原 `timings` 里 `*_ms` 字段去掉 `_ms` 后的名字（`record`、`asr`、`llm_first`、`llm`、`tts_first`、`to_first_audio`、`play`、`total`）；`ok` 对应 `phase` 为 `idle`（真）或 `failed`（假）；`served_by` 对应 `llm_via`。

**过渡（J-8）**

1. 模块方先发版：同时接受 `speech-out.command/1` 与 `agentear.command/1` 两种播报信封；每轮同时发旧的 `agentear.event` 耗时与新的 `module.timing`；清单声明 `provides: [{id: speech-out}]`。
2. 该版本发布后的下一片，内核一次切换：播报只发新信封、只按能力找提供者，耗时只认 `module.timing`，同片删除上表全部专用代码与基线里的 24 条。内核不保留双路径。
3. 再下一个模块版本删除旧信封与旧耗时事件。

## 乙.5 Open Design

| 行 | 内容 |
|---|---|
| 形态 | 2 常驻服务。建议档位：`on_demand` |
| 今天的专用代码 | 内核：`d/handlers.rs:64-`、`d/capabilities/mint.rs:14-80`、`operations.rs:104`、`server.rs:356`、`route_policy.rs:98`（Creative 令牌）；`cli/acp.rs:152-156`（默认标题 `"Open Design"`、channel `"creative"`）；`d/component_routes.rs` 的 `DESKTOP_OWNED`、`desktop_item`。外壳托管：`desk/open-design-component.ts`、`open-design-sidecar.ts`、`open-design-report.ts`、`creative-serve-web.ts`。草稿 #2340（`origin/ab/ui-r46a`）约 900 行专用代码，按本标准应关闭 |
| 按标准要改什么 | 待裁决后定。方向：OD 启动器适配常驻服务协议，内核删 Creative 令牌与桌面托管 |
| 现状（2026-12-29） | 内核命中 3 → 2（#2386 把桌面上报的行改为按身份目录遍历）。分支仓库已有常驻入口 `agent24-resident`（iDoris-ai/open-design-agent24 #15，在审）：`node <入口> --port --data-dir`，web 监听内核端口、daemon 由 web 转发；用系统 node 实测首次启动约 12 秒就绪、整组 TERM 约 1.2 秒退出。打包脚本已写出未签名包并实跑通过（约 4 秒就绪），体积：含内置 opencode 压缩 281.6 MiB / 解包 682.6 MiB，不含则 238.0 / 549.1 MiB。**卡点结论**：O-1 见 J-A1（平台见 J-A2）；O-2 OD 包与桌面发版拆开，单独构建、签名公证、上传后把锁提交进 `locks/`，不需要「App 内封存锁」；O-3 入口用内核给的 `{port}`，`ready_http_path: /api/ready`；O-4 打包时把 pnpm 链接展开为真实目录并删 `.pnpm`，断言零符号链接；O-5 入口从 PATH 找 `agent24`，数据根由 `{data_dir}` 往上三级推出；O-6 入口首次启动沿用旧数据目录（记在 `data-root.json`，不搬不删），旧安装树不认领、重新下载（J-A8）；O-7 不再双写，内核读编进去的锁；O-8 加锁的同一片删掉桌面上报行与 `locks/expected/open-design.json`。另：Creative 令牌经核实无调用方，单独一片删除（进行中）。**OD-4a（内核侧）**：正式包已发布（签名公证，仅 darwin-arm64，293 141 952 字节、13 664 个文件），锁原样放进 `locks/open-design.lock.json` 并登记在 `component_lifecycle::LOCKS`，身份来源随之由「桌面上报」变为按锁常驻；同片删除 `locks/expected/open-design.json` 与 `from_open_design`，桌面对 open-design 的上报改为 404。其它平台上该行为 `absent` + `platform_unsupported`，不注册、不下载。按锁下载的总时限改为按锁里 `bytes` 推算（256 KiB/s，下限为调用方时限 300 秒，上限 2048 秒），并加 30 秒无数据超时。内核命中 2 → 1（只剩 `cli/acp.rs` 默认标题）。锁 1.28 MB，release 内核增大约 1.29 MB，解析一次约 5.5 毫秒。隔离环境实测（本机、debug 内核、真实下载）：下载约 243 秒，解包约 73 秒，解包后的落盘与校验约 204 秒（逐文件同步落盘为主）；首次 ensure 到 ready 约 33 秒（debug）；release 内核重启后不重新下载，启动前流式复核约 12 秒、OD 自身就绪约 2.4 秒；停止与内核退出后进程组无残留；入口经 PATH 找到 `agent24`。尚未做：CLI 默认标题中性化。**OD-4b（桌面侧）**：桌面改为使用内核托管的 Open Design，删掉自己下载、校验、解包、起进程、选端口、健康检查与上报的旧代码（`open-design-component.ts`、`open-design-sidecar.ts`、`open-design-report.ts`、`creative-serve-web.ts` 及其测试）、包内清单目录 `.open-design-component` 与 `release-mac.sh` 的组件构建/校验步骤；方舟的安装轮询、ensure、租约续期与释放抽成两者共用的 `desk/on-demand-service.ts`（方舟原有 50 个测试不改即过）。Design 页：进入时 ensure，`not_installed` 时按组件行显示安装入口、`platform_unsupported`（不出安装按钮）或失败固定码；点安装才 `install`，跟随 `progress` 显示阶段与字节；装完自动 ensure 到就绪，把内核给的 `ui.url` 载入原有嵌入视图；离开时还租约。服务模式：install 经提权（同方舟，弹系统确认）、ensure 为日常档；精简行不带 `reason`，失败显示通用文案，`platform_unsupported` 在服务模式下看不到（已知限制）。隔离端到端（本机、debug 内核、真实下载）：点安装到可用约 124 秒（下载约 62 秒、解包约 31 秒、校验约 7 秒、启动约 24 秒）；页面为 Open Design，`/api/agents` 中 agent24 可用且路径为内核目录下的 `agent24`；离开后约 630 秒进程组停止（空闲 600 秒 + 巡检）；再次进入不重新下载，约 79 秒打开（其中约 74 秒是 debug 内核启动前的流式复核）。旧桌面装的 `<数据目录>/components/open-design/<sha7>-<平台>` 不再使用，不迁移、不删除。|
| 已知卡点 | **O-1** 用哪个 Node 跑：借 App 内 Electron Helper（今天做法，#2340 `:487-496`）需要一个「宿主运行时」概念，标准里没有；或 OD 包自带 Node。**O-2** 签名与来源：OD 资产随 App 出包，sha256 烘进 App；需要「App 内封存锁」这一来源，按甲.3 预期身份要来自内核信任根（复核 H1：#2340 `comp/open-design.lock.json:1-8`、`open_design.rs:306-316,539-551`）。**O-3**（H5）就绪：OD 自选端口，就绪要轮询 web 的 `/api/ready`（#2340 `comp/open-design.lock.json:8-10`、`desk/open-design-sidecar.ts:240-249,404-407,476`），甲.5 只有内核分配端口的 `ready_http_path`；现有两阶段各 60 秒（`open-design-sidecar.ts:29-54`）。**O-4** 包内有符号链接（#2340 `:193-268`），甲.5 不允许。**O-5** `AGENT24_BIN` 三级回退（#2340 `:526-534`）与服务模式找 App（`<data>/desktop/app-bundle.path`，`desk/resident-service.ts:526-530`、`desk/main.ts:1452`）。**O-6**（H6）旧安装：安装在 `<data>/components/open-design/<odSha7>-<平台>-<架构>`（`desk/open-design-component.ts:186-202`），用户数据在 `<userData>/creative/open-design/data`，pgid 在 `…/runtime/`（`creative-serve-web.ts:608-626`）；旧进程按旧入口与 `--config` 识别（#2340 `open_design.rs:427-445`），数据迁移不能只保留一个版本。**O-7**（H7）旧桌面读平铺的 `open-design-component.json`（`pack-open-design-component.mjs:149-159`、`desk/open-design-component.ts:145-184`），切换期必须双写。**O-8** 状态去重会把后出现的同名项改名（`d/component_routes.rs:1209-1224`） |
| 验收 | 待裁决后定；至少：不开桌面能起到 ready，服务模式一次，已有项目升级后可见、旧进程不复活 |

## 乙.6 Sin90

| 行 | 内容 |
|---|---|
| 形态 | 1 领域包。作者 2026-12-28 裁决（甲.7 J-2）：没点开页面时提醒也照常工作。领域包清单没有 `start` 字段，也不加：随包的领域包在内核就绪后就被拉起且不因空闲停止，提醒由内核调度器到点投递并在投递前确保模块已启动，现有行为已满足这条裁决（2026-12-29 读代码核对：`component_activation.rs` 的 `run_boot`、`scheduler_deliver.rs`） |
| 今天的专用代码 | 内核与 CLI 已无（`d/briefing.rs` 与 `/api/v1/briefings/*`、CLI `briefing progress` 已由 R-20 删除；`d/module_notify.rs` 的 `LEGACY_MODULE` 由 R-19 删除）；`openapi.yaml` 的 `/sin90/*` 与 `cli/main.rs` 的 `BUNDLED_OS_NAMES` 已由 #2384 删除；外壳 `desk/sin90-key.ts:26-73`（读模块私钥）、`desk/sin90-write.ts`（写操作表）、`desk/backend-proxy.ts:74-82,131-189`（操作白名单） |
| 按标准要改什么 | 待裁决后定。方向：模块声明操作（甲.6 第 8 条），内核与外壳删写死的表；写授权改用内核令牌与委托 |
| 现状（2026-12-29） | 内核命中 102 → 19（#2384 删掉 CLI 的 `BUNDLED_OS_NAMES` 与契约文件里的 `/sin90/*`）；剩 19 处全在 `d/briefing.rs`，R-20 已删，现为 0。随包 Sin90 为 0.13.1（2026-12-30）：声明 84 条操作，覆盖桌面今天发往 `/api/v1/sin90/*` 的全部 66 种请求。0.13.0 启动不了（它编进的 `agent24-os-sdk-v0.3.0` 解析不了自带的 `operations`），0.13.1 把 SDK 指到带协议 5 的提交后修复，发布前用签名包和发布版内核做过真实挂载。外壳的 `sin90-write.ts`、`sin90-key.ts`、`backend-proxy.ts` 白名单改成读声明是下一片 |
| 已知卡点 | **S-1**（N1）操作访问要求怎样表达现有权限边界：风险枚举是 `Read/WriteLocal/Exec/External`（`cr/agent24-protocol/src/types.rs:1193-1218`），没有「不可逆」；现有路由另有提权 GET、仅 ProductHost、需模块委托等区别（`d/capabilities/route_policy.rs:83,201`、`middleware.rs:42-65,394-407,432-459`）。**S-2**（N2）`{name, method, path, risk}` 不足以描述复合写操作与授权信息（`desk/sin90-write.ts:72-108`）。**S-3**（N6）旧版 Sin90 没有操作声明时桌面如何兼容。**S-4** 写授权依赖桌面读出的 actor key（`x-sin90-actor-key`，`desk/sin90-key.ts`） |
| 验收 | 待裁决后定；至少：`sin90` 在内核与 CLI 非测试零命中 |

## 乙.7 WeKnora Lite

| 行 | 内容 |
|---|---|
| 形态 | 2 常驻服务。建议档位：`on_demand` |
| 今天的专用代码 | `cr/agent24-idoris/src/idoris_host/provision.rs:1345-1416`（`LITE_EMBED_OWNER`、单个 `lite-embed-key.json`）、`d/idoris_routes.rs:130-154`、`d/capabilities/middleware.rs:52-65`、`server.rs:320`、`route_policy.rs:88`；`d/component_routes.rs` 的 `desktop_item("weknora-lite")`；外壳 `desk/weknora-lite-*.ts`、`sidecar-manager.ts`、`sidecar-contract.ts` |
| 按标准要改什么 | 待裁决后定。前置：与 David 对一份 Lite 模块侧协议 |
| 现状（2026-12-29） | 内核命中 2 → 1（#2386）；剩 `provision.rs` 的 `LITE_EMBED_OWNER`。外壳托管改按需服务需要模块侧配合五项：接受内核分配的端口与实例密钥、无鉴权健康路由、默认知识库 id 可固定或可查、发布地址、配置改由内核按锁注入；已列入给模块维护者的问题 |
| 已知卡点 | **W-1**（H2）嵌入密钥撤销：`d/kernel_consent_routes.rs:209-235` 撤销的是同意记录，不撤已交给进程的 iDoris 密钥（`cr/agent24-idoris/src/keys.rs:186-191,321-340`）。**W-2**（H9）运行中密钥轮换没有传输路径（`cr/agent24-knowledge/src/provider/host/sidecar.rs:52-72`）。**W-3** 健康与知识库可用不同：现有探测带密钥和 KB id（`desk/weknora-lite-sidecar.ts:206-227,291-294`）。**W-4** UI 会话要申请 ticket（`desk/knowledge-ui-client.ts:1-12`）。**W-5** KB 身份不在 `knowledge/v1` 能力里（`cr/agent24-knowledge/src/capabilities.rs:22-31`）。**W-6** 发布来源 `url: null`（`desk/weknora-lite-pin.ts:41-53`）。**W-7** fd 3 私有握手、fd 4 生命线、健康重启（`weknora-lite-host.ts:280-314`）标准里都没有。**W-8** Lite 直连 iDoris（审计 R22）需按 5.2 第 7 条声明嵌入例外 |
| 验收 | 待裁决后定；至少：`weknora` 内核非测试零命中，不开桌面 `agent24 knowledge search` 能检索到 Lite |

## 乙.8 Documents

| 行 | 内容 |
|---|---|
| 形态 | 1 领域包。建议档位：`on_demand` |
| 今天的专用代码 | 内核 CLI 的 `agent24 documents` 已删（S1，PR #2445，已合入：`cli/documents.rs` 已不存在）。桌面改调模块自带的 `agent24-documents-client`（`cr/agent24-documents-client/Cargo.toml` 的 `[[bin]]`，`src/main.rs` 用 `read_line` 读 stdin 上一行 JSON，形如 `{"base","token",...}`；`desk/documents-cli.ts` 解析这个二进制，`documents.ts` 跑 `request --host-stdin --json`，`documents-import.ts` 跑 `import --host-stdin --json`）。`RunDocuments` 已从 `d/runs.rs` 删除（S2），结果由外壳从 `GET /api/v1/runs/{id}/trajectory` 计算（`apps/desktop/src/renderer/pages/chat/DocumentsOutcome.tsx` 的 `runDocumentsFromMessages`，D-3）。免审批读取与沙箱开口 `office_pipe` 来自编译进内核的目录（S3）：`rust/apps/agent24-documents/component.json` 的 `host_reads` 与 `sandbox`，`d/component_manifest.rs` 的 `PACKAGE_CATALOGS`，`d/component_routes.rs` 的 `compiled_host_grants`，`d/component_routes/package_catalog.rs`，`d/first_party_reads.rs`；`d/domain.rs` 把 `office_pipe` 写入启动规格（D-5）。`d/component_routes/documents_catalog.rs` 已不在。仍在：外壳 `desk/office-engine.ts`、`pdf-word-engine.ts`（引擎下载，D-6）、`documents-module.ts`。Documents 声明 `operations` 后可删客户端二进制 |
| 按标准要改什么 | 待裁决后定。已落地的见现状；剩下是声明 `operations` 后删客户端二进制，以及引擎下载（D-6） |
| 现状（2026-12-29） | 命中起点 397（分类为调研估计）。S1、S2、S3 都已合入 `ab/ui`：内核不再从 `runs.rs` 计算写入结果（D-3）；免审批读取与 `office_pipe` 改读编译进内核的目录（D-5）。S1（PR #2445）删掉内核 CLI 子命令。现在`scripts/kernel-module-ids.baseline.json` 里 `documents` 只剩 1 条：`cr/agent24-protocol/src/data_dir.rs` 的 `"Documents"`（用户主目录，误报）。D-1 看来已由 CS-3 解决（`domain.rs` 在基线里无命中，未跑测试验证）。分工见 J-A6。仍未做：Documents 声明 `operations` 后可删客户端二进制；两份清单合并（`component.json` 的 `provides` 15 个工具，`domain-os.yml` 10 个 `operation`）；引擎下载搬进模块（D-6）。组件行是否已通用化、写操作是否已按清单 `risk`、OpenAPI 是否已整份搬到模块契约，不在 S1–S3 的核对里，不在这里改结论 |
| 已知卡点 | **D-1**（H10）模块本人登记与预留身份（`d/domain.rs:498-506,582-606`）——甲.4 已修正，实现时验证。**D-2**（N2）分块上传要二进制请求体与请求头（`openapi.yaml:4075-4114`），页面渲染返回 PNG（`:4254-4296`），长文档分页（`:4315-4341`）。**D-3**（N2）已完成（S2）：内核不计算写入结果（`d/runs.rs` 无 `RunDocuments`）。桌面 `DocumentsOutcome.tsx` 的 `runDocumentsFromMessages` 读通用的 `GET /api/v1/runs/{id}/trajectory`。没有另做「模块产出的结果协议」。**D-4** 原 `consent_gate.rs:464-489` 已对不上：`cr/agent24-policy/src/consent_gate.rs` 里没有 documents 草稿免审分支（Read 不逐次审批，WriteLocal 与 Exec 仍要）。免审批读取已由目录 `host_reads` 表达，并由宿主核对程序字节（S3）。草稿免审没有新的专用代码，不记成已完成。**D-5** 已完成（S3）：开口写在 `component.json` 的 `sandbox: ["office_pipe"]`，经 `compiled_host_grants` 到 `d/domain.rs`；`cr/agent24-os-proto/src/launch.rs` 只把 `spec.office_pipe` 传给沙箱，不再按模块名开口。**D-6** 引擎（LibreOffice、pdf2docx）由桌面下载写进模块目录（审计 R20），可执行依赖与数据文件签名语义不同，不预设走 `content` |
| 验收 | 待裁决后定；至少：`documents` 在内核与 CLI 非测试零命中，`scripts/doc1-r6-accept.sh` 通过。三片合入后（`ab/ui` 当前基线）还剩 `data_dir.rs` 1 条误报，零命中尚未达到 |

## 乙.9 iDoris

| 行 | 内容 |
|---|---|
| 形态 | 2 常驻服务（模型调用路径本身合规：ARCHITECTURE 第 4 节第 5 条）。建议档位：`background`（对话要用，纯按需会让第一句话等模型加载） |
| 今天的专用代码 | 约 7400 行：`cr/agent24-idoris` 的 `supervisor*`、`setup.rs`、`install.rs`、`managed_idoris.rs`、`idoris_host/provision.rs` 安装部分；`d/idoris_routes.rs`（含 `:48-66` 写死 Qwen 推荐）；`d/main.rs:219-220`、`serve_steps.rs:331-419`、`server/serve.rs:75-105`、`server/shutdown.rs`、`first_party.rs:169-212`、`middleware.rs:484-501`、`default_model.rs`、`routes.rs:61-65,128-156`；`cr/agent24-hw/src/lib.rs:108-128`、`cr/agent24-protocol/src/shutdown_bounds.rs`；`openapi.yaml` 10 个 `/idoris/*`；`cli/idoris.rs`（620）；`d/component_routes.rs:633` `idoris_item` |
| 按标准要改什么 | 待裁决后定。iDoris 锁已声明 `model-gateway`（`cr/agent24-idoris/idoris.lock.json:25-29`）；「唯一模型出口」= 内嵌锁 + 该能力 |
| 现状（2026-12-29） | 命中 764（#2388 在审，合入后 653：模型网关一侧的标识符改为按角色命名）。分类（调研估计）：约 215 处是正当的模型网关代码，只是按名字写；约 520 处是安装与监管这个程序的专用代码，其中 OpenAPI `/idoris/*` 约 154。**卡点结论**：I-1 通用机制加随包归档离线安装；I-2 模块自己导入旧状态（J-A8）；I-3 通用机制加崩溃重启与遗留进程清理，不做接管（J-A4）；I-4 通用机制按锁的 `contract` 在就绪时核对；I-5 模块改单端口，通用机制每次启动经 stdin 交付一次性密钥，就绪后把地址与密钥交给使用该能力的一方；I-6 三阶段：模块发兼容入口 → 同片切监管方与调用者 → 删旧实现。切换前提见 J-A3，模型推荐见 J-A5。已向 iDoris 提出新版需求。最后的切换片需要新写一个在隔离环境真跑 iDoris、覆盖模型来回切换的验收脚本，现有脚本没有覆盖模型切换 |
| 现状（2026-12-30，SW-4） | 切换完成：`cr/agent24-idoris` 整个删除，`/api/v1/idoris/*` 全删；iDoris 由 `locks/idoris.lock.json`（v0.8.0，`start: background`、`stop_grace_ms` 20000、`run.ready_flag`）登记进通用常驻机制 `component_lifecycle::LOCKS`。模型调用经 `ModelGateway` 按能力 `model-gateway` 找提供方（`d/gateway_source.rs`），roles 读别名；推荐与本机模型走 `d/model_routes.rs`。内核不再播种默认模型（J-A5）。SW-7 已完成：迁移代码已删，iDoris 命中为 0。I-1 随包离线安装、I-3 崩溃重启、I-4 契约核对、I-5 单端口与 stdin 密钥都走通用机制；I-2 由 iDoris 首次启动自己导入。精简版嵌入（lite-embedding）删除，通用嵌入转发留给 SW-4b |
| 已知卡点 | **I-1**（N4）从 App 随附归档安装、无网络启动（`desk/main.ts:675-677`、`provision.rs:124-148`）。**I-2** 状态目录与安装目录分离（`cr/agent24-idoris/src/install.rs:20-30`）。**I-3** 恢复旧实例、加载已选模型、自动初始化（`d/serve_steps.rs:418-429,2555-2599`）。**I-4** 校验服务身份、版本、实例、契约、认证（`supervisor.rs:1333-1352`）。**I-5**（N3）data、admin 双端口与管理凭据（`supervisor.rs:778-791`），操作转发要选端点与鉴权。**I-6**（N6）切换必须三阶段：模块发兼容入口 → 同片切监管方与调用者 → 删旧实现 |
| 验收 | 待裁决后定；至少：iDoris 起不来时内核照常启动、模型请求报不可用（现有测试 `from_env_without_idoris_errors`）；签名包真机切换模型端到端 |

## 乙.10 Hyphae

| 行 | 内容 |
|---|---|
| 形态 | 2 常驻服务。建议档位：`background`（作者 2026-12-28 已裁决，见甲.7 J-2） |
| 今天的专用代码 | 约 1.15 万行：`d/hyphae_install.rs`（238）、`cr/agent24-comm`（约 9000）、`d/comm_routes.rs`（1151）、`d/inbound/hyphae_source.rs`（998）、`d/inbound/service.rs:545-551`、`admit.rs:31,41,51`、`inbound/routes.rs:48-49`、`cr/agent24-agent/src/run_manager/session.rs:372`（`INBOUND_SOURCE_CHANNELS = ["hyphae","wechat","remote"]`）、`d/server/serve.rs:261-274`、`serve_steps.rs:1222-1227`、`elevation_summaries.rs:636-640`、`cli/service.rs:321`；`openapi.yaml` 28 个 `/comm/*`；`cli/comm_groups.rs`；`d/component_routes.rs:673` `hyphae_item` |
| 按标准要改什么 | 待裁决后定 |
| 现状（2026-12-29） | 命中 260 → 249（#2387：入站来源名单改为由声明了 `message-in` 能力的模块 id 加内置渠道给出；锁的临时偏离见 J-A10）。分类：安装与锁 34、进程监管与探针 47、`/comm` 转 CLI 参数 18、身份导入导出 68、入站轮询适配 70、状态投影 12（入站来源名单 11 已清）。`agent24-comm` 约 9000 行是 Hyphae 的客户端适配（每次调用起 CLI 子进程，另有 `hyphae daemon`，无 HTTP），检查脚本抓不到其中不带名字的子命令串。`/comm/*` 的去向见 J-A9，切换前提见 J-A3。Hyphae 已给出 HTTP 接口草案 v0（`hyphae serve --port --data-dir`、`/health`、`/v1/*`、契约 2.0） |
| 已知卡点 | **H-1**（N5）发布物是裸二进制（`d/hyphae_install.rs:19,54-67,186-212`、`cr/agent24-comm/hyphae.lock.json:2-22`），通用安装器只解 tar.gz（`comp/src/install.rs:621-624`）；复核建议 Hyphae 改发 tar.gz。**H-2** 专属 HOME、密码、启动偏好（`d/comm_routes.rs:796-802`、`cr/agent24-comm/src/daemon.rs:748-786`）。**H-3** 自动启动前契约握手（`comm_routes.rs:529-554`）。**H-4**（N3）入站来源要绑定已验证模块身份并签发受限回调能力（`d/capabilities/bridge.rs:1-3`、`d/inbound/routes.rs:179-198`）。**H-5**（N1）身份导出导入仅 ProductHost（`middleware.rs:42-65,394-407`）、发消息需提权（`route_policy.rs:201`）。**H-6**（N6）`/comm/*` 的桌面与 CLI 调用方需要同片切换（`desk/backend-proxy.ts:74-82,131-149`、`cli/comm_groups.rs:91-215`）。**H-7**（2026-12-29 新增）无 HTTP 就绪。**H-8** 崩溃重启与降级，归通用机制。**H-9** 私有文件布局的导入导出移回模块。**H-10** 旧数据迁移（J-A8）。**H-11** 密钥保管：模块自己存钥匙串；「钥匙串不可用时退回明文密码文件」未被接受，待真机验证后再定 |
| 验收 | 待裁决后定；至少：升级后身份、联系人、历史都在，测试联系人 `a24e2e` 可收发 |

---

# 丙、前置的通用片

做任何模块改造之前必须先有的。只列方舟用得到的机制；后面模块需要的通用机制到时候按甲.7 裁决后再排片。每片合入后产品可用。

| 片 | 目标 | 涉及文件 | 验收 | 大小 |
|---|---|---|---|---|
| **CS-0** | 甲部分冻结，并入 ARCHITECTURE v2.0 | 新建 `docs/architecture/ARCHITECTURE-v2.0.md`（5.1 换甲.1、5.2 按甲.1 适用表与甲.6、第 7 节补审计差距） | 作者确认 | S |
| **CS-1** | 检查脚本棘轮 | `scripts/check-kernel-module-ids.mjs`（按甲.8 重写）、`scripts/kernel-module-ids.baseline.json`（新）、`.github/workflows/ci.yml:180-181` 加 `--enforce` | 自测植入：crate 里新建 `foo.rs`、`enum X { Foo }`、`register_foo`、`"/api/v1/components/foo/packs"`、`"foo.bar"`、`FooBar`，加锁 `foo` → 全部被抓；删一处命中不删基线 → 失败 | M |
| **CS-2** | 锁格式最小扩展 + 已验证锁类型 | `comp/src/lock.rs`（`assets.*.url`、`bytes`、`signing.unsigned`、`content`、`content_dir`、`ui`、`start`（甲.9，缺省 `on_demand`）；模板白名单 `{port}`/`{content_files}`/`{data_dir}`；已验证锁类型只能由内嵌常量构造）、`comp/src/download.rs`（非 GitHub https 分支，取自 `ark.rs:126-191`）、`comp/src/sign.rs`（`unsigned` 分支，签名分支不变）、`comp/src/resident.rs`（`ResidentRegistry::new` 与批量注册只收已验证锁）；建 `locks/`，把 iDoris、Hyphae 锁移入并改引用；按两平台真实 kiwix 包生成方舟 `files`。可复用 `.wt/ml1` 未提交改动中的 `locks/` 挪动与字段解析（先 rebase；丢弃其中 `matches!(self.id.as_str(), "idoris" \| "hyphae")` 一行） | iDoris、Hyphae 安装测试不变；`unsigned` 与 Team ID 混写、签名分支 `notarized: false`、白名单外模板、`{content_files}` 不独占都被拒；方舟新锁能解析但尚未注册（方舟仍走旧代码） | M |
| **CS-3** | 身份目录 | 新 `comp/src/identity.rs`（甲.4 三种记录，来源：内嵌锁 + 现有内置名）；`cr/agent24-attach/src/attached.rs:165-173,772`、`d/domain.rs:502-506,606`、`d/component_manifest.rs:133-148`、`d/component_routes.rs:763,1069,1156` 改查身份目录 | 现有受保护名的附着登记仍被拒；Documents 合法来源登记仍成功（认领）；同 id 第二个实例被拒；`mcp-*` 保护不变 | M |
| **CS-4** | 通用内容接口 + 界面地址投影 + 启动时机调度（端到端同片切桌面） | `comp/src/resident/ark/packs.rs` → `comp/src/resident/content.rs`（按锁的 `content`）；`d/component_routes/ark_packs.rs` → `content.rs`（`GET /components/{id}/content`、`POST …/content/{item}/download\|cancel`、`DELETE …/content/{item}`）；`operations.rs`（`ComponentContentDownload` 取代 `ArkPackDownload`）、`route_policy.rs`、`first_party.rs:445-450,846`（删除改通用提权摘要）、`server.rs`；`d/component_routes.rs` 组件状态按甲.5 加 `ui.url` 投影；常驻服务按 `start` 调度（`on_demand` 不在内核启动时起，第一次 `start`、内容接口或界面打开时起；`background` 在内核就绪后另起任务），未就绪时调用方立即得到 `starting`；`protocol/openapi.yaml` 删方舟路径加通用路径 + 重新生成 `packages/api-client`；`cli` 加 `components content`，删 `cli/ark.rs`；桌面 `desk/ark/ark-component.ts` 改调通用接口、从 `ui.url` 取地址 | 现有 `packs/tests.rs` 对通用路由全过；桥与模块令牌调用写操作 403；`node scripts/tui-coverage.mjs` 无未登记；服务模式下桌面方舟页列表、下载、取消、删除、打开阅读器可用（截图）；内核就绪时方舟未启动，打开方舟页后才启动；方舟启动中调用返回 `starting` 而非超时。方舟资料包路由与 `agent24 ark` 尚未发布，直接删 | M |
| **ARK-1** | 方舟改由通用锁加载，内核方舟专用代码归零 | 见乙.3「现状」 | **已完成（2026-12-28）**：棘轮 `ark` 40 → 0；夹具通用锁端到端、真实锁数据对照、旧目录沿用资料包、校验值改错必失败四类测试。乙.3 验收 ②④⑤（真机）未做 | M |

顺序：CS-0 → CS-1 → CS-2 → CS-3、CS-4（可并行）→ 乙.3 的 ARK-1。乙.1 的 MCP-1 已完成；D① 是安全修复，不受 CS-1 约束；D②–D④ 在 CS-1 之后（见 MCP-DECISIONS 第⑥节）；乙.2 的 KR-1、KR-2 可在 CS-1 之后随时做。

---

# 丁、需要作者拍板的问题（核心标准、前三个模块与启动时机）

**问题 1：方舟升级时，旧版下载的运行时怎么办？**　【已裁决 2026-12-28，甲.7 J-4：甲，作者「自己安排」】
0.7.15 把方舟运行时装在旧目录，新标准的通用安装器认不出来。甲：升级后重新下载一次运行时（约 10 MB，需要联网一次），已下载的资料包原地保留不用重下。乙：内核加一段「认领旧安装」的逻辑，断网也能直接用。**推荐甲**：乙要为一个模块写迁移特例，违背「内核不适配模块」；资料包才是大文件，已经保住了。

**问题 2：知识库算不算内核的事？**　【已裁决 2026-12-28，甲.7 J-5：「lite 版可以」，理解待作者纠正】
标准里内核负责六件事，没有知识库，但现在知识库宿主是内核里最大的子系统之一。甲：写 ADR，把「知识检索」定为内核第七件事，协议客户端和绑定留在内核。乙：按标准当差距，将来把知识库宿主做成模块。**推荐甲**：每次运行都要用，是产品主线。无论选哪个，「先查知识库」那段提示词都改成技能（KR-1）。

**问题 3：外部团队签名的模块包，能不能声明「常驻服务」？**　【已裁决 2026-12-28，甲.7 J-6：甲】
常驻服务没有沙箱。甲：只有我们自己随内核编译的锁能声明，外部团队只做领域包（macOS 上在沙箱里跑）。乙：信任名单里的团队也可以。**推荐甲**（已按甲写进甲.3）：放开就等于让外部团队在用户机器上不受限地跑程序。

**问题 4：Sin90 的提醒和 Hyphae 的消息，用户没点开它们页面时要不要照常工作？**　【已裁决 2026-12-28，甲.7 J-2：甲】
按新的懒加载规则，不点开就不加载。甲：要，这两个设为后台启动（`background`），内核就绪后空闲时慢慢起来，到点提醒、收消息照常。乙：不要，点开页面才起，期间提醒和消息都收不到。**推荐甲**：它们本来就是后台职责，点开才工作就失去了意义。

**问题 5：远程 MCP 服务算哪一种形态？**　【已裁决 2026-12-28，甲.7 J-3：甲】
甲：仍算「MCP」形态，只是换了一种传输（HTTP 代替子进程）。乙：算「远端服务」。**推荐甲**：发现工具、按外部风险审批、在 `mcp.json` 里配置，这些和本机 MCP 完全一样，只是连接方式不同；「远端服务」是内核按固定能力协议（如 `knowledge/v1`）调用的服务，管理方式不同，混在一起反而要加分支。
