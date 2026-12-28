> 来源：Codex 对 MCP-DECISIONS-2026-12-28 初稿的对抗评审全文，原样收录（2026-12-28）。作者裁决与更正见 [MCP-DECISIONS-2026-12-28](MCP-DECISIONS-2026-12-28.md)。

# 总评

**方向基本可取，但不建议按当前版本冻结决策、直接开工。**

我同意保留旧版兼容、按需连接、远程服务单独设计、审批权留在宿主机这几个方向。但文档对协议能力、现有权限边界和实现成本有几处实质性误判，其中两处直接影响安全，两处足以改变技术选型。

最重要的五个发现如下。

| 优先级 | 发现 | 对决策的影响 |
|---|---|---|
| 高 | MCP 桥并没有被限制为只能读取自己发起的运行 | 对外服务的权限设计建立在错误前提上 |
| 高 | `External` 并不保证每次都需要人工批准，已有风险覆盖和长期授权机制 | 工具列表动态更新可能继承旧工具的授权 |
| 高 | rmcp 当前使用的 `call_tool` 已经会自动处理部分 MRTR 重发 | 延后 MRTR 仍然需要现在改调用路径 |
| 高 | 官方 Tasks 扩展已经支持任务状态订阅，但 rmcp 3.17 尚未实现这部分订阅 | 「运行只能建模为资源」这个结论错误 |
| 中 | ACP 当前是有限的文本转发桥，无法跟随任意 MCP 运行的全过程 | 不能把实时过程需求直接划给现有 ACP |

**我的排期建议是先解决启动阻塞和调用语义，再开放新版自动协商，最后做动态订阅与远程服务。** 不建议原样实施调研报告里的 MCP-2a。

## 评审范围与证据等级

- 已确认当前 worktree 的 HEAD 与 `origin/ab/ui` 均为 `1eec318201b8d217d0062a96949ef4eb927c96b6`，两份评审文档均未跟踪。
- 已读取指定代码，以及实际负责运行过滤、审批、授权、ACP 转发的相关代码。
- 本机同时存在 rmcp **3.12.1 和 3.17.0**，两版源码均已核对。
- 当前 worktree 缺少 `COMPONENT-SPEC-v1.md`，我读取了调研报告引用的相邻 `../cspec` worktree 版本。
- 沙箱内直接使用 curl 无法解析规范网站，额外联网请求未获批准。但通过网页检索工具成功读取了指定规范、补充规范、官方 Tasks 扩展及若干服务商的公开文档。

全文区分规范确认、源码确认和工程判断。没有修改文件、提交、运行 cargo、运行测试或进行实际协议互通。

---

# 一、事实核查

## 1.1 取消初始化握手与会话

**结论：主体属实，有两处过度推论。**

| 文档陈述 | 核查结果 |
|---|---|
| 2026-07-28 取消 `initialize`、`notifications/initialized` | **属实** |
| 取消协议层会话和 `Mcp-Session-Id` | **属实** |
| 每个请求携带版本与客户端能力 | **属实**，两者都是 MUST |
| 客户端、服务端身份信息随请求和结果提供 | **属实**，属于 SHOULD |
| 服务端无连接状态 | **不准确**。禁止依赖前序请求建立隐式协议上下文，仍有传输连接、订阅和显式业务状态 |
| 工具列表只允许随授权变化 | **不准确**。允许随时间及实际可用工具变化，禁止按连接区分或因同连接上的其他请求而变化 |
| 单请求失败不连带 | **不准确**。协议独立不保证共享 stdio 进程退出时其他在途请求仍能成功 |
| 旧客户端连纯新版服务端失败 | **属实** |

依据为官方[变更记录](https://modelcontextprotocol.io/specification/2026-07-28/changelog)、[基础协议](https://modelcontextprotocol.io/specification/2026-07-28/basic/index)、[版本兼容矩阵](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)和[工具规范](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)。

这里还有一个被调研报告误读的地方。无状态协议允许进程重启后重新请求，**不意味着有副作用的调用可以安全重试**。请求已经生效但响应丢失时，客户端可能无法判断执行结果。Agent24 必须把这种情况作为结果未知处理。

## 1.2 `server/discover`

**结论：主体属实，成本和探测可靠性被低估。**

- **属实**。新版服务端 MUST 实现，客户端 MAY 调用。兼容新旧协议的 stdio 客户端 SHOULD 优先探测。
- **不准确**。文档所谓「不建连接即可得知对方能力」，准确说法是无需初始化握手。stdio 仍需启动进程并建立管道。
- **属实**。遇到可识别的新版协议错误，应按新版处理，不能直接降级。
- **属实**。探测结果可以跨重启缓存，但缓存假设失效时应重新探测。
- **不准确**。`server/discover` 并没有要求向所有未授权调用者公开身份和能力。HTTP 服务可以在认证授权后才处理发现请求。
- **无法核实**。现存 MCP 服务大多数仍是旧版，文档没有给出样本或统计依据。

参见[Discovery](https://modelcontextprotocol.io/specification/2026-07-28/server/discover)、[stdio 兼容规则](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)及[版本协商](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)。

另外，`serverInfo` 和 `clientInfo` 都是对端自报信息。规范明确不建议据此作安全决策。不能拿它们充当外部 agent 身份。

## 1.3 `subscriptions/listen` 与事件

**结论：核心协议描述属实，关键产品结论错误。**

| 文档陈述 | 核查结果 |
|---|---|
| 取代 `resources/subscribe`、`unsubscribe` 和 HTTP GET 事件流 | **属实** |
| 核心订阅过滤器提供四类变化通知 | **属实** |
| 必须先收到订阅确认，再按 `subscriptionId` 归属 | **属实** |
| 一条流可以承载多类变化 | **属实**，也允许多个并行订阅 |
| 新版取消 SSE 续传和消息重放 | **属实** |
| 资源更新通知不携带新资源正文 | **属实**，包含 URI 等定位信息 |
| 标准内只有资源一种表达运行状态的方法 | **错误** |
| `listen` 绝对只能传四类通知 | **错误**，这个限制只适用于核心协议定义的过滤器 |

官方[订阅规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/subscriptions)和[资源规范](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)支持前半部分。

真正影响决策的是官方 **Tasks 扩展**。

它已定义以下机制。

- `resultType: "task"`，返回持久任务句柄。
- `tasks/get`，轮询状态及最终结果。
- `tasks/update`，补充输入。
- `tasks/cancel`，表达取消意图。
- `subscriptions/listen` 的 `taskIds` 过滤器。
- `notifications/tasks`，推送完整任务状态。

官方仓库存在稳定的 [2026-07-28 Tasks schema](https://github.com/modelcontextprotocol/ext-tasks/blob/main/schema/2026-07-28/schema.ts)，其中第 272–318 行直接定义了任务通知和订阅字段。另见[官方 Tasks 说明](https://modelcontextprotocol.io/extensions/tasks/overview)。

**但有一个现实限制。** 本机 rmcp 两版源码都明确拒绝通过其订阅 API 路由任务通知。

- 3.12.1 `src/service/server.rs:231–240`
- 3.17.0 `src/service/server.rs:280–290`
- 3.17.0 `src/model.rs:2348–2362`
- 3.17.0 `src/service/client.rs:757–778`

源码注释甚至明确写出了原因，`SubscriptionFilter` 尚无 `taskIds`。

所以目前能成立的结论是，**资源订阅是 rmcp 现有 API 比较容易落地的标准方案，Tasks 是必须评估的直接替代方案。**

这会改变第 1.3 节的决策依据。

## 1.4 MRTR

**结论：协议方向属实，调研遗漏了直接影响审批的行为。**

| 陈述 | 核查结果 |
|---|---|
| 新版服务端不能主动发 JSON-RPC 请求 | **属实** |
| MRTR 取代原有反向请求 | **属实** |
| 只有 `tools/call`、`resources/read`、`prompts/get` 能返回 `input_required` | **属实** |
| 重发需要新的 JSON-RPC ID | **属实** |
| Sampling 已弃用 | **属实**，弃用窗口内仍可使用 |
| 不声明 elicitation，服务端不得要求该能力 | **属实** |
| 不声明相关能力就不会遇到 MRTR | **错误** |

规范允许 `input_required` **只带 `requestState`，不带 `inputRequests`**。客户端可以自行决定是否重试。服务端也不得假设客户端一定会继续操作。

对于缺少必要客户端能力的请求，规范还定义了 `-32021 MissingRequiredClientCapabilityError`。

参见[MRTR 规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr)、[Elicitation 规范](https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation)和[基础协议](https://modelcontextprotocol.io/specification/2026-07-28/basic/index)。

因此，延后交互式补输入可以成立，但声称已经通过不声明能力解决重发问题，不能成立。

## 1.5 Streamable HTTP 与 OAuth

**结论：基本属实，需要明确兼容范围与安全边界。**

- **属实**。新版 Streamable HTTP 使用单端点 POST，响应可为 JSON 或请求范围内的 SSE。
- **属实**。关闭请求的 SSE 响应流必须被服务端视为取消该请求。
- **属实**。旧 HTTP+SSE 已弃用。实际上自 2025-03-26 起就已弃用。
- **属实**。HTTP 服务端必须验证 `Origin`，存在且不合法时返回 403。
- **属实**。MCP 授权机制本身是可选的，HTTP 实现 SHOULD 遵循 OAuth 授权规范，双方也可约定自定义认证。
- **不准确**。静态 bearer 能满足双方约定的认证方式，不能据此宣称实现了标准 OAuth 授权流程。
- **不准确**。stdio 规范建议从环境变量取得凭据，没有要求凭据以明文保存在 `mcp.json`。
- **需修正**。报告概括为 HTTP 任何非新版错误的 4xx 都回退，范围太宽。传输规范区分版本错误、旧传输探测及授权错误，工程上不能把 401、403、限流等统一降级。

依据为[Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)、[Authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)和[安全最佳实践](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices)。

OAuth 的 `iss` 校验也是条件性的。授权服务器声明支持后缺失必须拒绝，出现该字段必须比对，没有声明且没有返回时允许继续。调研的方向正确，实施时不能简化成无条件要求字段存在。

---

# 二、rmcp 源码核查

以下均为本机源码确认，运行结果仍需实测。

## 2.1 核心行为

| 调研结论 | 核查结果 | 3.12.1 源码 |
|---|---|---|
| 默认 `serve`、`serve_with_ct` 走 Initialize | **属实** | `service/client.rs:749–828` |
| `Auto` 超过 10 秒才对无响应服务回退 | **属实**，3.17 仍一样 | `service/client.rs:764,906–951` |
| 遇到明确的旧版错误可以立即回退 | **属实** | `service/client.rs:1175–1190` |
| 服务端默认同时处理新旧入口 | **属实** | `service/server.rs:595–664` |
| 服务端默认支持全部已知版本 | **属实**，共五个日期版本 | `handler/server.rs:480–490`、`model.rs:201–210` |
| `Peer::listen` 存在，返回独立订阅对象 | **属实** | `service/client.rs:1371–1420` |
| 已路由到订阅对象的通知不再交给常规 handler | **属实** | 同上 |
| Drop 订阅会发送取消 | **属实**，尽力发送 | `service/client.rs:731–740` |
| 服务端订阅需提供 filter 和 listen 实现 | **属实** | `handler/server.rs:241–276,568–590` |
| 当前客户端实际一定协商到 2025-11-25 | **不准确** | 下文解释 |

### 一个容易忽略的版本细节

`ProtocolVersion::LATEST` 是 2026-07-28，这个结论正确。

但是默认客户端 `ClientConfig` 最终使用 `ProtocolVersion::default()`，其值也是 `LATEST`。因此 3.12.1 默认客户端仍发送 `initialize`，其中填写的版本可能是 **2026-07-28**。

rmcp 自己的服务端收到这种握手时，会挑选可以握手的旧版本。与其他服务端实际协商到什么版本取决于对端。

相关源码为 `model.rs:156–160,1605–1615`、`handler/client.rs:308–327`、`service/client.rs:1001–1060` 和 `service/server.rs:478–518`。

报告应改成「当前走旧握手，未主动使用新版发现流程；实际版本以协商结果为准」。

## 2.2 第 5 节未核实的 rmcp 前提

其中有几项现在已经可以通过源码回答。

### 丢弃在途请求时会不会发送取消

**会，存在明确的尽力取消机制。**

3.12.1 的 `call_tool_once` 使用 `send_request_cancel_on_drop`，后者设置 `AbandonedRequestGuard`，在等待响应时被丢弃会调用 `try_cancel_request`。

相关位置为 `service/client.rs:531–554,1565–1604`、`service.rs:1046–1062`。

但发送使用 `try_send`，没有送达保证。因此，C13 不应默认再补一层发送，避免重复取消。应验证实际线路上的行为。

### 服务端取消是否已经停止 Agent24 的运行轮询

**没有。**

rmcp 收到取消后会取消 `RequestContext.ct`，并丢弃后续响应，但处理函数仍须配合停止。

[agent24-mcp/src/server.rs:303–317](rust/crates/agent24-mcp/src/server.rs#L303) 忽略了 `_context`，因此代理轮询仍可能继续。

调研 S5 的判断成立。

### 3.12.1 是否携带 `serverInfo`

**部分携带。**

- 默认 `ServerConfig::new` 会提供身份，默认身份来自 rmcp 自身构建环境。
- `DiscoverResult::from_server_info` 会将它放入结果 `_meta`。
- 普通 `tools/list`、`tools/call` 构造器默认 `meta: None`，当前路径没有看到统一补入 `serverInfo`。

参见 `model.rs:1298–1305,1540–1561,1722–1733,1991–2000,4285–4294`。

因此 S3 应分别解决真实产品身份和普通结果元数据。设置一次 `get_info` 没有证据表明能够覆盖全部结果。

### 3.12.1 是否已经在当前三个工具上漏填 `resultType`

**调研将 SDK 通用缺陷直接推到了 Agent24，证据不足。**

3.17.0 的 `CHANGELOG.md` 确认 3.15 修复 #1658。但 3.12.1 中 Agent24 实际使用的 `with_all_items`、`CallToolResult::success`、`CallToolResult::error` 已经直接设置了 `Some(ResultType::COMPLETE)`。

相关位置为 `model.rs:1991–2000,4285–4294,4343–4352`。

仍建议升级，但不能把当前这三个工具必然返回不合规结果作为升级理由。

### 3.17 的最低 Rust 版本

**已确认，声明的 MSRV 为 Rust 1.88。**

本机 `rmcp-3.17.0/Cargo.toml:13–16` 明确写出了 `rust-version = "1.88"`。SDK 仓库自身使用 Rust 1.99 不代表下游最低版本是 1.99。

工作区依赖组合能否编译仍未核实。

### 最重要的遗漏——MRTR 已经可能自动重发

[Agent24 当前调用](rust/crates/agent24-mcp/src/lib.rs#L187)是：

```rust
self.service.call_tool(params)
```

`service` 的实际类型是 `RunningService<RoleClient, ()>`。

这个类型有自己的 `call_tool`，会进入 `call_tool_with_mrtr_max_rounds`，默认最多十轮。仅提供 `requestState` 的回复也存在自动等待、继续重试的路径。

- 3.12.1 `service/client.rs:2381–2455,2549–2576`
- 3.12.1 `model/mrtr.rs:53`
- 3.17.0 `service/client.rs:2544–2584`

容易误读的是，`Peer::call_tool` 另有一个同名方法，行为不同。

**这是整个调研报告里最值得立即纠正的 SDK 判断。** 如果决定暂不支持 MRTR，应明确改用 `call_tool_once`，由 Agent24 自己匹配返回类型。单纯升级 rmcp 不会实现文档要求。

---

# 三、Agent24 现状核查

| 调研陈述 | 核查结果 | 代码依据 |
|---|---|---|
| 单服务连接预算 6 秒 | **属实**，还包括列工具时间 | [mcp.rs:35–49](rust/apps/agent24d/src/mcp.rs#L35)、[435–440](rust/apps/agent24d/src/mcp.rs#L435) |
| 全部挂载总预算 10 秒，顺序执行 | **属实** | [mcp.rs:379–440](rust/apps/agent24d/src/mcp.rs#L379) |
| 启动同步等待 MCP 挂载 | **属实** | [serve_steps.rs:681–701](rust/apps/agent24d/src/serve_steps.rs#L681) |
| 客户端只支持 stdio | **属实** | [Cargo.toml](rust/crates/agent24-mcp/Cargo.toml)、[lib.rs:127–143](rust/crates/agent24-mcp/src/lib.rs#L127) |
| 只接入 tools | **属实** | [lib.rs:169–190](rust/crates/agent24-mcp/src/lib.rs#L169) |
| 启动时发现工具，无运行中 MCP 更新路径 | **属实** | [lib.rs:350–374](rust/crates/agent24-mcp/src/lib.rs#L350) |
| 工具默认 External，调用超时 60 秒 | **属实** | [lib.rs:295–321](rust/crates/agent24-mcp/src/lib.rs#L295) |
| 每次都需要人工批准 | **不准确** | 风险覆盖与长期授权存在 |
| 出口约束使用逻辑 destination | **属实**，没有绑定网络地址 | [lib.rs:329–333](rust/crates/agent24-mcp/src/lib.rs#L329) |
| 子进程环境白名单与显式 env | **属实** | [lib.rs:103–111](rust/crates/agent24-mcp/src/lib.rs#L103) |
| 每 200ms 检查存活，退出后不重建 | **属实** | [mcp.rs:549–568](rust/apps/agent24d/src/mcp.rs#L549) |
| MCP 服务端只有三个工具 | **属实** | [server.rs:118–162](rust/crates/agent24-mcp/src/server.rs#L118) |
| `agent24_run` 默认等待 600 秒、每秒轮询 | **属实** | [server.rs:184–273](rust/crates/agent24-mcp/src/server.rs#L184) |
| 内核事件是 WS、容量 4096、没有重放 | **属实** | [events.rs:1–99](rust/apps/agent24d/src/events.rs#L1) |
| 工具注册表完全不可变 | **不准确**，已有共享登记机制，但缺少 MCP 原子替换、删除能力 | [agent24-tools/src/lib.rs:1857–1970](rust/crates/agent24-tools/src/lib.rs#L1857) |

## 3.1 高优先级问题：运行归属判断错误

决策稿第 33 行写道，今天 MCP 桥只能读取自己发起的运行。

**源码不支持这个说法。**

[BridgeRole::permits](rust/apps/agent24d/src/capabilities/first_party.rs#L24) 确认了以下权限。

| 路由 | MCP | ACP |
|---|---:|---:|
| `POST /api/v1/runs` | 允许 | 允许 |
| `GET /api/v1/peer/runs/{id}` | 允许 | 允许 |
| `GET /api/v1/peer/runs` | 允许 | 禁止 |
| `GET /api/v1/tools` | 允许 | 禁止 |
| `GET /api/v1/events` | 禁止 | 允许 |
| `POST /api/v1/sessions` | 禁止 | 允许 |

但是 [peer_runs.rs:155–177](rust/apps/agent24d/src/peer_runs.rs#L155) 的列表实现直接调用：

```rust
state.store.list_runs(None).await
```

[实际存储查询](rust/crates/agent24-store/src/repo.rs#L633)读取全部运行。单条查询同样按运行 ID 读取，没有调用者归属条件。

`peer_view` 实施的是内容来源分类和脱敏。受限内容被扣留，符合条件的普通运行可以返回提示词、输出和错误。它没有解决调用者是否有权知道这次运行存在的问题。

还有一处相关的不准确。`agent24_list_runs` 的工具描述声称使用过工具的运行一律不显示内容，实际 `peer_classification` 允许工具调用均有合格来源标签的情况。

**影响**：即使先做本机服务，也必须区分「本机同用户可信客户端」和「彼此隔离的外部 agent」。目前代码主要满足前者，不能声称已经满足后者。

## 3.2 高优先级问题：统一审批不保证逐次人工审批

`McpTool::info()` 确实声明 `External`，但实际执行时还会经过以下机制。

- [effective_risk](rust/crates/agent24-tools/src/lib.rs#L2049) 允许用户降低第三方工具的风险等级。
- [mcp.json 的 targetArgs](rust/apps/agent24d/src/mcp.rs#L64) 可以使工具具备按目标长期授权的资格。
- [审批策略](rust/crates/agent24-policy/src/lib.rs#L2413) 明确允许符合条件的 External 工具获得 `approve_for_target`。
- [既有测试源码](rust/crates/agent24-tools/src/lib.rs#L3306) 明确描述了第三方工具被用户降为 Read 后会跳过审批门。

因此，报告 C14 的「已经合规」和第 5 节「新工具照常 External 走审批」都缺少必要限定。

尤其在支持动态工具列表后，同名工具的定义可能改变，旧风险覆盖与旧授权是否仍有效，将直接成为安全问题。

## 3.3 MCP 桥不一定连接已有 daemon

报告称 `agent24 mcp` 连接正在运行的 daemon 并获取桥令牌。这只是其中一条路径。

[main.rs:1160–1230](rust/apps/agent24-cli/src/main.rs#L1160) 显示：

- 已有 capabilities daemon 时，按角色 enrollment。
- 已有 legacy daemon 时，走共享令牌。
- 没有可连接的 daemon 时，启动临时 daemon。
- CLI 退出时会终止自己启动的临时 daemon。

临时 daemon 使用[内存数据库](rust/apps/agent24d/src/serve_steps.rs#L352)，默认认证方式是 [LegacySingleToken](rust/apps/agent24d/src/main.rs#L174)。

这直接影响「取消后运行继续」和「可以断线后再查」两项产品承诺。现有所有运行模式并不具备相同的持久性和权限边界。

---

# 四、逐项决策评审

## A. 新旧两版都支持

**有争议。支持长期双版本，倾向于分阶段启用。**

| 方案 | 收益 | 代价 |
|---|---|---|
| 只升级 rmcp，保留旧握手 | 最小改动，获得 SDK 修复，不引入 discover 超时 | 纯新版服务仍不可用，不能兑现新版客户端支持 |
| 新版探测并自动回退 | 满足目标，保留旧服务兼容 | 探测、超时、缓存、版本错误及降级逻辑增加 |
| 仅支持新版 | 生命周期最简单 | 可能直接破坏既有配置 |
| 自动模式加显式旧版配置 | 可绕过已知慢服务，故障容易诊断 | 增加少量配置和维护成本 |

既然作者明确要求支持 2026-07-28，第一种可以作为过渡，不能作为最终交付。

我的建议是：

1. 先升级 SDK，保留已有行为，修正 MRTR 和取消语义。
2. 完成按需连接，解除启动总预算对协商的限制。
3. 开启自动协商，允许个别服务显式指定 legacy。
4. 不主动把服务端默认五个已知版本收窄成两个日期版本，除非明确接受更早客户端的兼容损失。

另一个实现细节是，报告建议直接换成 `serve_with_lifecycle`，但现有代码使用 `serve_with_ct` 保留 daemon 的取消链。应使用提供取消令牌的 `serve_client_with_lifecycle_and_ct` 或等价方式。

**反对原排期的关键原因**：6 秒外层超时会先于 10 秒 Auto 探测超时发生。缓存无法解决首次连接，单纯扩大启动预算又会撞上 CLI 的 15 秒就绪期限。

这不是增加一条超时测试就能解决的问题。

## B. MCP 管调用和状态，ACP 管实时过程

**应改进。协议职责划分可以保留，现有实现能力必须重新描述。**

我建议按业务语义拆解。

| 用户需求 | 优先考虑的机制 |
|---|---|
| 一次调用，等待最终返回 | MCP `tools/call` |
| 请求仍在进行时报告进度 | MCP `notifications/progress` |
| 长任务持久化、断线恢复、查询、取消 | MCP Tasks 扩展 |
| 独立读取某个运行的状态快照 | MCP Resource |
| 订阅运行状态变化 | Tasks 通知，或资源更新通知 |
| 交互式对话、增量文本和客户端会话 | ACP |

### progress 是最值得先实现的能力

现有 `await_run` 已经轮询状态，增加进度通知不需要开放 `/api/v1/events`。

但[进度规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/progress)要求：

- 请求携带 `progressToken`。
- 每条通知的数值进度严格增加。
- 请求完成后停止通知。
- 控制发送频率。

Agent24 的 `Running` 和 `AwaitingApproval` 可以反复切换。因此不能将几个运行状态机械映射成固定百分比。可以用单调递增的状态变化序号，消息只包含经过过滤的状态。

一秒轮询也会漏掉转瞬即逝的状态。调研 MCP-3 验收要求必须收到全部四个阶段，不适合作为当前轮询实现的无条件验收标准。

### 运行资源模型可行，但不应先定死

优点是现有 rmcp 可以支持，客户端也容易理解状态快照和资源更新。

需要同时解决的问题包括：

- 当前 `agent24_run` 通常只返回最终文本，调用者在运行期间没有稳定的运行句柄。
- 资源 URI 必须绑定调用主体，不能把 ID 当成授权。
- 状态与结果正文需要分别授权。
- 资源列表不能暴露其他调用者的运行。
- 断线重订阅后必须重新读取快照。
- `resources/read` 的缓存提示必须符合运行状态的新鲜度及权限要求。
- 运行删除、过期、撤权时需要停止后续订阅和读取。

完全可以通过受限的单运行查询来生成通知，**没有必要因此给 MCP 桥开放完整事件路由**。调研 S7 把扩大事件权限写成必要条件，依据不足。

### ACP 现在承担不了「全过程」

[ACP 实现](rust/apps/agent24-cli/src/acp.rs#L95) 当前主要支持 `session/new` 和 `session/prompt`。

[relay_run](rust/apps/agent24-cli/src/acp.rs#L303) 中：

- `ModelDelta` 用于转发经过过滤的文本。
- `ToolStarted` 用于重置内容转发判断。
- 处理完成、失败和取消终态。
- 没有完整转发工具执行详情、审批过程等事件。
- 没有附着既有 MCP 运行的入口。
- 没有看到完整的 `session/cancel` 处理。

此外，[events.rs:44–69](rust/apps/agent24d/src/events.rs#L44) 的 ACP 归属集合只允许该桥创建的运行事件。即使知道 MCP 运行 ID，现有 ACP 桥也没有自然获得该运行事件的能力。

还有一个实际限制。ACP 创建运行时传入 session，而 [peer_classification](rust/apps/agent24d/src/peer_runs.rs#L40) 在 session 存在且 daemon 开启记忆时，会将内容判定为 Unknown。由此推断，部分正常配置下 ACP 可见内容会受到很大限制，实际表现需要验证。

**我的裁决**：保留协议分工意图，删除「已有 ACP 桥即可承担全过程」的暗示。先实现 progress，同时比较 Tasks 轮询与资源订阅。明确承认早期版本尚不支持跨协议附着运行。

## C. MRTR 延后

**应保持延后交互功能，应立即明确单次调用行为。**

支持理由：

- 现有 Agent24 主要消费工具，不需要主动引入 sampling、roots。
- 补输入会牵涉人机交互、敏感信息、审批与重复执行。
- 不提供未实现的客户端能力符合规范。

反对理由：

- 依赖人工补充、外部授权或多阶段提交的工具可能无法使用。
- 即使没有声明 elicitation，也可能收到只包含 `requestState` 的响应。
- 不同服务可能依赖 MRTR 完成业务流程，当前缺少目标服务样本，无法量化损失。

**不能据现有材料认定常见 MCP 服务会大面积不可用，也不能保证没有影响。**

建议第一阶段采用以下规则。

1. 调用 `call_tool_once`。
2. 遇到 `input_required` 明确返回不支持继续交互，不自动重发。
3. 遇到 `-32021` 单独报告缺失能力。
4. 保留原调用的审计关联。
5. 不把 `requestState` 展开给模型、日志或审批界面。

未来实现 MRTR 时，我倾向于只有在原授权明确覆盖该后续步骤、有效参数和数据去向都没有变化时才允许复用审批。新增数据、改变目标、扩大权限或引入新的副作用，都需要重新审批。

同一 JSON-RPC 业务流程不意味着同一笔授权，更不保证业务执行具有幂等性。

## D. 静态令牌优先，OAuth 延后

**有争议，但静态令牌方案并非没有市场。支持有条件地先做。**

我查了几个真实的远程服务。

| 服务 | 官方公开支持情况 |
|---|---|
| [GitHub MCP](https://github.com/github/github-mcp-server#remote-github-mcp-server) | 支持远程服务直接使用 PAT 作为 Bearer |
| [Linear](https://linear.app/docs/mcp) | 支持直接传 Bearer 或 API Key |
| [Notion](https://developers.notion.com/guides/mcp/get-started-with-mcp) | Business、Enterprise 可使用专用 MCP Token |
| [Stripe](https://docs.stripe.com/mcp) | 支持专用 Agent API Key 作为 Bearer，同时推荐 OAuth |
| [Google Drive MCP](https://developers.google.com/workspace/drive/api/guides/configure-mcp-server) | 要求配置 OAuth 客户端，不能靠普通静态 API Key 替代 |

以上是公开文档确认，未执行实际连接，也没有核实每个服务支持的 MCP 协议版本。

所以：

- 「主流服务基本都必须 OAuth」不成立。
- 「静态令牌已经覆盖大部分需求」同样没有足够证据。
- 如果近期目标是 GitHub、Linear 或企业自建服务，静态令牌很务实。
- 如果目标是面向普通用户的一键接入和 Google Workspace 等场景，OAuth 就是产品能力的一部分，应提前排期。

建议将 OAuth 的触发条件改成**首批目标服务需要，或者需要面向最终用户的委托授权体验**。

还有一个实际实现遗漏。rmcp 3.17 的 `transport-streamable-http-client-reqwest` feature 只引入 reqwest 后端，默认没有替它选择 TLS 实现。应同时确认 `reqwest`、`reqwest-native-tls` 等 TLS feature。Agent24 当前使用的 reqwest 0.12 不会自动替 rmcp 的 0.13 开启 TLS。

## E. 外部 agent 取消时不连带取消运行

**有争议。我反对把它定成所有调用的统一行为。**

支持不连带取消的理由很充分。

- 避免给外部 agent 广泛的运行管理权限。
- 服务端可能已经完成不可逆操作。
- 网络断连属于正常现象，用户可能希望后台任务继续。
- 长任务需要能够脱离一次连接生存。

但反对理由也很重要。

- 当前 `agent24_run` 是同步提交并等待最终结果的工具。
- 调用者取消后，仍可能继续消耗模型额度、执行工具、产生审批。
- 调用者可能尚未获得运行 ID，无法恢复、查询或确认结果。
- 重试同一任务后可能出现两次运行。
- 临时 daemon 退出又会结束运行，当前无法保证一致的后台生命周期。

[取消规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation)要求服务端 SHOULD 停止处理并释放资源，允许在无法取消时忽略取消。HTTP 关流必须被视为取消请求，stdio 取消后也不得继续发送该请求的消息。

规范没有要求回滚已经产生的业务副作用。但如果 Agent24 将整个执行定义为这次同步请求的一部分，又无条件让后台工作继续，难以解释为什么没有尽力执行取消。

我建议区分两种契约。

| 调用形式 | 推荐取消语义 |
|---|---|
| 同步执行并等待 | 停止等待，并尽力取消该请求创建的运行，已经发生的副作用不承诺回滚 |
| 明确提交后台任务，返回持久句柄 | 断开等待不终止任务，通过独立的、按归属授权的取消操作处理 |

Tasks 的协作式取消尤其适合第二种情况。[官方 Tasks 取消说明](https://modelcontextprotocol.io/extensions/tasks/overview)

第一版如果不准备增加取消权限，可以暂时保留只停止等待，但必须明确告知客户端，设置运行与待审批的有效期限，提供按归属查询和宿主机终止能力。

取消自己创建的单个运行也不必意味着获得全局取消权限。

## F. 只把 MCP-2a、2d 放在现在

**应调整。2d 有明确的架构必要性，2a 主要属于协议能力升级。**

两者之间没有文档暗示的强前置关系。

- 旧版握手同样可以按需启动。
- 使用新版协议也可能继续在 daemon 启动时阻塞。
- 只升级库可以独立进行。
- 自动探测和连接预算需要放在同一个生命周期设计里。
- 动态工具更新和按需连接共享工具发现、快照及替换机制。

### 2d 有一个尚未解决的主流程问题

文档建议启动时读取缓存，首次调用才启动服务。

**第一次安装、没有缓存时，模型从哪里知道它可以调用什么工具？**

如果没有工具清单，模型发不出首次调用。如果为了发现所有工具又在首次对话中连接全部服务，就把启动阻塞搬到了首次对话。

此外，当前 `McpTool` 持有 `Arc<McpServer>`。尚未连接时不能直接按这个结构创建工具。注册表还需要处理重连时旧对象的替换。

建议首先明确以下行为：

- 有缓存时，可以先展示工具，但调用前验证当前定义。
- 无缓存时，由用户启用、配置完成或明确发现动作触发首次读取。
- 内核就绪不等待发现。
- 未就绪返回明确 `starting`，不让模型重复提交实际执行。
- 动态工具清单按服务整体替换，当前运行保存自己的工具快照。
- 发现的工具被删除或关键定义改变时，旧快照不继续盲目执行。

### 与上位计划存在直接冲突

相邻的 [COMPONENT-SPEC-v1.md:298](../cspec/docs/architecture/COMPONENT-SPEC-v1.md#L298) 明确规定 MCP-2、MCP-3 在 CS-1 之后。调研报告第七节给出了相同前置条件。

决策稿第 57 行却写成与 CS-1 并行。

此外，标准乙.1 的 MCP-2 验收包括远程服务，而当前决定已经将远程传输推到重构之后。

这两处需要显式修订计划或说明裁决，不能默认已经一致。

### 推荐顺序

| 顺序 | 内容 | 是否现在做 |
|---|---|---|
| 1 | SDK 升级、单次调用语义、取消和身份字段 | 是，CS-1 后 |
| 2 | 按需生命周期、冷启动发现、工具快照和授权绑定 | 是 |
| 3 | 新版发现、旧版回退、缓存及兼容验证 | 是 |
| 4 | 调用期间 progress | 可提前，依赖较少 |
| 5 | 工具列表订阅和动态替换 | 后续，复用第 2 步 |
| 6 | 远程客户端及认证 | 根据目标服务排序 |
| 7 | 对外长期运行和网络服务 | 权限方案完成后 |

我的判断是，现有 2a 和 2d 都被低估了。尤其是 2d，涉及工具发现、授权和生命周期，不是改掉一个 `await` 就能完成。

## G. 对外服务先出方案，回答四个问题

**应保持先设计的决定，但四个问题不够。**

文档原来的身份、权限上限、审批和可见性都是必要问题。建议至少补齐下面六项。

| 补充问题 | 必须形成的决定 |
|---|---|
| 运行归属与生命周期 | 创建者、委托人、所属设备、持久性、撤权、断线、取消、过期 |
| 资源消耗与配额 | 谁承担推理消耗，每个主体允许的并发、调用频率、运行时长和使用额度 |
| 工具面 | 对外提供哪些独立能力，通用 `agent24_run` 是否允许访问全部本机工具 |
| 审计与追责 | 记录外部主体、原始请求、派生运行、工具调用、审批人、结果释放与取消 |
| 数据边界 | 数据允许到达哪些服务、模型、区域，是否进入记忆、日志及外部返回 |
| 外部输入与委托 | 外部提示词能否选择会话、使用本机记忆、触发下游外部服务和长期授权 |

「身份与好友机制、组织化是同一件事」也过于武断。社交信任、设备认证、应用身份、代用户授权是不同层次。可以复用身份设施，不能直接继承全部权限。

### 特别需要重新审视对外工具面

目前只有三个工具，看起来很保守，但 `agent24_run(prompt, session_id?)` 本身就是一个开放式委托入口。

它的实际权限取决于运行可以看到的工具、记忆、工作区和授权，不能通过工具数量推断。

我倾向于第一版：

- 创建受限运行。
- 查询自己提交的运行状态。
- 获取获准释放的结果。
- 在明确授权下取消自己的运行。

对于网络主体，默认不提供全局 `agent24_list_runs`，谨慎提供完整的 `agent24_list_tools`，不接受未经归属验证的本机会话 ID。

---

# 五、被忽略的风险与替代方案

## 5.1 工具描述、结果和外部提示词的注入

[当前 McpTool](rust/crates/agent24-mcp/src/lib.rs#L267) 直接采用外部工具的 description 和 inputSchema。[render_result](rust/crates/agent24-mcp/src/lib.rs#L235) 将文本或结构化结果转换成模型可见内容。

统一审批能够约束部分动作，不能单独解决不可信内容影响模型决策的问题。

建议：

- 将外部工具描述、结果、错误和外部 agent 的 prompt 都视为不可信输入。
- 保留来源标记，限制返回体和进入模型的内容规模。
- 对敏感工具及外发数据继续执行独立策略。
- 不允许第三方返回内容授予新的权限。
- 不自动将外部调用内容写入个人长期记忆。
- 审批界面显示明确的调用方、服务、参数和目的地。

官方[工具安全要求](https://modelcontextprotocol.io/specification/2026-07-28/server/tools#security-considerations)还明确要求服务端验证输入、实施访问控制、限流和清理输出，客户端应在交给模型前验证结果。

当前三个工具加上协议升级，并不足以证明这些要求已经全部满足。

## 5.2 工具列表变化和授权继承

这是我认为实施 MCP-3 前最重要的安全事项。

「只在下一次运行生效」只能保证运行期间的工具视图相对稳定，无法保证下一次运行得到的工具仍然符合旧授权。

建议将长期授权、风险覆盖、工具快照至少关联到：

- 服务配置身份。
- 实际目标及认证上下文。
- 工具名称。
- 影响语义的工具定义和输入 schema。
- 用户声明的目标参数。

当关键定义或目标改变时，重新确认授权。通知只触发缓存失效和受控重新发现，不执行工具，不自动安装新的风险覆盖。

定义摘要只能发现已公开的定义变化，不能证明对端实现没有改变。这是外部服务固有的信任边界。

## 5.3 远程连接与凭据

调研报告已经识别 origin 问题，但还缺少以下内容。

| 风险 | 建议 |
|---|---|
| 网络服务的 Origin 与 DNS 重绑定 | 验证 Origin、监听地址和主机边界，认证独立执行 |
| 客户端访问非预期地址 | 对实际连接地址、重定向及授权发现目标执行统一出网约束 |
| 同一 origin 下服务路径改变 | 授权绑定应考虑规范化服务端点，不能只记录主机 |
| 认证主体改变 | 失效私有缓存、工具目录和相关授权 |
| 凭据进入日志 | 对请求头、配置、错误、追踪、诊断和调试输出统一脱敏 |
| `x-mcp-header` | 参数可能进入代理与网关日志，不能仅依赖服务端自觉避免敏感字段 |
| stdio 明文 env | 保留旧字符串格式，增加可选钥匙串引用，逐渐迁移 |

尤其反对调研报告中「`x-mcp-header` 在审批卡不用特别处理」的结论。官方[工具规范](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)已经指出这些值可能被网络中间设施看到。对 Agent24 来说，这属于数据披露范围的变化。

静态令牌只存钥匙串也未完全解决问题，还需要绑定允许使用该凭据的服务、主体和用途。

## 5.4 探测缓存和工具缓存必须分开

官方[缓存规范](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching)补充了调研报告没有完整考虑的约束。

| 缓存 | 失效条件 |
|---|---|
| 协议代际探测 | 配置变化、服务升级、缓存判断失败、重新建立进程 |
| discover 能力 | `ttlMs`、服务变化、认证上下文变化 |
| 工具列表 | TTL、列表变化通知、授权变化、调用报告工具不存在 |
| 运行状态和内容 | 主体变化、权限撤销、状态变化、结果过期 |

特别注意：

- `ttlMs=0` 表示立即过期。
- 旧服务缺少 TTL 时，建议默认立即过期。
- TTL 不应直接作为后台轮询周期。
- `private` 缓存不得跨授权上下文复用。
- 收到对应通知应该立即失效。
- 使用 MRTR 补充输入得到的结果禁止缓存。

rmcp 3.12.1 自身已经有默认启用的内存响应缓存，`service/client/cache.rs:24–65` 也提供私有分区和过期响应回退配置。

所以 C11 的准确描述应该是 Agent24 尚未实现跨连接、跨启动的工具目录缓存。SDK 已有缓存行为，需要一起考虑，避免两层缓存互相掩盖更新。

## 5.5 与 Agent24 架构标准的关系

依据 [ARCHITECTURE-v1.0.md](docs/architecture/ARCHITECTURE-v1.0.md#L78) 和相邻组件标准。

| 标准 | 评审判断 |
|---|---|
| 内核不按名字认识模块 | 现有 MCP 通用适配方向正确。远程接入也不应为 GitHub、Linear 等在内核增加专用分支 |
| 模型调用经 iDoris | Agent24 自己的模型调用必须保持该路径。禁止通过未来的 sampling 实现另开模型调用通道 |
| 工具统一审批 | 保持统一流水线，但需处理动态工具与已存授权的兼容问题 |
| 内核启动不依赖模块 | 当前 MCP 挂载明确违反按需启动目标，2d 有独立价值 |
| 生命周期归内核 | 连接、发现、重连和订阅任务应由同一个生命周期管理机制负责 |
| 远程 MCP 的形态归属 | 同意属于 MCP 的另一种传输，网络策略和认证仍须分别设计 |

这里还要区分，组件标准甲.1 的适用表将外部 MCP 服务内部模型行为列为不适用。Agent24 无法仅凭 MCP 协议保证第三方服务内部也使用 iDoris。对第三方服务的数据披露必须通过出口政策管理。

---

# 六、开工前必须先做的验证

以下是建议的验证清单，本次没有实际执行。

## P0：会改变决策，实施前必须验证

| 验证 | 最低成本做法 | 通过标准 |
|---|---|---|
| 现有桥的运行隔离 | 两个独立桥客户端和一条宿主机运行，分别检查列表、单条读取与返回字段 | 明确记录谁能读取哪些运行，确认当前差距和目标边界 |
| MRTR 重发 | 最小 stdio 夹具返回仅含 `requestState` 的 `input_required`，记录调用次数 | 暂不支持模式下只发一次业务请求，不隐式继续 |
| 新旧兼容 | 五类夹具，纯新版、旧版明确拒绝、忽略 discover、无共同版本、迟到响应 | 版本判定正确，不把新版错误误降级，无重复工具执行 |
| 按需冷启动 | 空缓存、过期缓存和慢服务三个场景 | 基础对话立即可用，首次发现有明确入口，启动不等待外部进程 |
| 授权继承 | 在已有风险覆盖或目标授权的条件下更新同名工具定义 | 关键定义改变后不能静默继承不再适用的授权 |
| 取消语义 | 分别观察取消 MCP 请求、关闭桥、终止临时 daemon 后的轮询和运行状态 | 代理及时停止，运行去留符合明确的产品契约 |

## P1：协议升级交付前验证

1. **服务端新版互通。** 使用独立的原始 JSON-RPC 夹具检查 discover、直接 `tools/list`、`tools/call`、错误结果、缺失元数据。不要只让同一个版本的 rmcp 客户端和服务端互测。

2. **SDK 实际输出。** 检查 `resultType`、`serverInfo`、缓存提示、协商版本、取消通知和旧协议结果形状。现有 [server.rs:678](rust/crates/agent24-mcp/src/server.rs#L678) 的互通测试主要覆盖默认旧握手。

3. **进度语义。** 验证带与不带 progressToken、反复等待审批、取消与快速完成。确认数值递增、结束后不再发送以及不泄露内容。

4. **Tasks 可行性。** 用一个持久任务夹具验证 `tasks/get`、终态结果、撤权、断线恢复和取消。任务订阅应单独验证 SDK 缺口，不能因为存在类型定义就判定已经支持。

5. **ACP 实际能力。** 检查有记忆与无记忆、调用工具、等待审批、桥断开等场景，确认真实可见的文本和事件。之后再决定是否值得扩展跨协议附着。

## P2：远程片启动前验证

- 从实际产品需求中确定至少两个首批远程服务，核实协议版本和可用认证方式。
- 通过 HTTPS 夹具确认 rmcp 的 TLS 配置、认证头、错误分类与重定向行为。
- 使用无敏感信息的测试凭据检查日志、错误、配置及诊断输出。
- 确认远程端点和授权主体变化后旧策略、私有缓存不会继续生效。

---

# 最终裁决建议

| 决策 | 我的意见 |
|---|---|
| 支持 2026-07-28 | **保持** |
| 保留旧协议兼容 | **保持，分阶段启用** |
| 按需连接 | **保持，优先实施** |
| 直接使用 Auto 替换旧握手 | **修改，先解决生命周期和时限冲突** |
| 工具变化走 subscriptions/listen | **保持，增加授权失效机制** |
| 运行必须建模为资源 | **撤回，先比较 Tasks 与 Resources** |
| ACP 承担实时全过程 | **修改，现有实现能力不足** |
| MRTR 延后 | **保持，但立即禁止未授权的自动重发** |
| 静态令牌优先 | **有条件保持，依据目标服务决定 OAuth 排期** |
| 取消一律只停止等待 | **修改，区分同步运行和后台任务** |
| stdio 明文 env 暂时兼容 | **可以保持，删除规范要求明文的错误理由** |
| 远程 MCP 归为同一种模块形态 | **保持** |
| MCP-2a、2d 与 CS-1 并行 | **调整，先解决上位计划冲突** |
| 对外服务先出方案 | **保持，补齐运行归属、工具面、配额和审计** |

**最应该先做的决定，是 Agent24 对外究竟提供一次受控调用，还是一项可持续管理的委托任务。** 两种产品契约分别影响运行句柄、授权、取消、断线恢复、状态订阅和结果释放。这个问题没有确定之前，提前拍板资源模型、ACP 分工和取消策略，都会增加返工概率。
