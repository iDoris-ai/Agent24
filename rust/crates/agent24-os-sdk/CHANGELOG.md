# Changelog — agent24-os-sdk

All notable changes to the `agent24-os-sdk` crate (and its companion
`agent24-os-fd`) are documented here. This crate has its own version line,
separate from the Agent24 product version (`agent24d`/`agent24-cli`) — see
`docs/design/ME4-S3-os-sdk.md` §7/§8 Q9 for why. Tags are named
`agent24-os-sdk-v<version>` and pushed on the `main` merge commit that
contains the corresponding change (J-S14).

## [0.3.0] — 未发布

### 新增

- `NetClient`（`Module::net()`，R-18）：经 `_a24/net/fetch` 请内核替模块发一次 HTTPS 请求。模块要在 `kernel_capabilities` 里声明 `net`，
  且 URL 的 origin 必须写在清单的 `requires_apis` 里，否则 `ClientError::Forbidden`。
  内核检查 URL 中的 IP 和域名解析出的每个地址，任一地址不属于允许的公网单播范围就拒绝请求。连接只使用本次校验过的地址，不走代理，防止 DNS 重绑定。
  只许 GET、POST，请求头只许 `content-type`、`accept`。
  内核超时 15 秒、不跟随重定向、响应体上限 160 KiB（结果须装进 1 MiB 的单个 RPC 帧，按最坏 6 倍转义推算；超出为 `Unavailable { cause: ResponseTooLarge }`）。不支持流式。
- `clients::METHODS` 由 5 组变为 6 组（加 `net`）。

## [0.2.0] — 未发布

- N6：握手前自检 cwd 的 `domain-os.yml`，去掉顶层 `integrity` 后须与内嵌基准语义相等；握手和 facts 使用同一份磁盘原文。
- 内核拉起时包目录缺 `domain-os.yml` 即失败（`SdkError::ManifestMissing`）；只有 `with_env` 注入的测试环境使用内嵌清单。拒绝链接、非普通文件、超限、读取失败及非法或不一致清单。新增 `SdkError::ManifestCheck`，错误不泄露清单值或未知键名。
- YAML 比较及安全读取复用 proto 的现有依赖，SDK 不增加依赖。

### 新增

- `clients::MODEL_NO_PROVIDER_WAIT`（也从 `agent24_os_sdk::MODEL_NO_PROVIDER_WAIT` 导出）= 60s，
  即内核路由器冷却 provider 的最长时间（ME4-S2a §2.6）。模块收到 `unavailable` / `no_provider` 后等这么久再试，
  被冷却的 provider 就都会被再试一次。内核测试断言它与路由器的 `DEFAULT_MAX_COOLDOWN` 相等。
- `CompleteRequest.temperature: Option<f64>`（ME4-S2b）：采样温度，内核接受 0–2；`None` 时 params 里不写，请求与以前相同。
  NaN、无穷大在本地报 `ClientError::InvalidParams`，不发出。**需要协议版本 2 的内核**，老内核会以 unknown field 拒绝带温度的调用。
  公开结构体加字段，直接写结构体字面量的调用方（如 Sin90）要补上这个字段，源码不兼容（同 ME4-S2 R7）。

### 变更

- `PROTOCOL_MAX` 由 1 改为 2（ME4-S2b）：握手声明 `{min: 1, max: 2}`。v2 内核与 v1 的区别只是 `_a24/model/complete` 收 `temperature`；
  v1 内核照样协商到 1。用了 `temperature` 的模块要在 manifest 里写 `min_daemon_protocol: 2`，老内核在安装和挂载时就会拒绝它。
- `clients::MODEL_RESPONSE_TIMEOUT`（也从 `agent24_os_sdk::MODEL_RESPONSE_TIMEOUT` 导出，两个路径都保留）
  由 125s 改为 4461s，改为从 `agent24_os_proto::model_budget` 导入，与内核同一个数（ME4-S2a，
  `docs/design/ME4-S2a-model-call-progress-timeout.md`）。内核对一次模型调用改为按进展计时：
  截止时间 300s + `max_tokens` × 1s，首段 300s、间隔 60s 判定卡住；方法超时只是 4456s 的兜底。
  - 行为上只是 SDK 等得更久，不是不兼容。配老内核时，内核仍在 120s 回 `timeout`，SDK 照常收到。
  - 反过来，仍用 SDK 0.1.0（或自己写死 125s）的模块配新内核，会照旧在 125s 放弃并发出 `$/cancelRequest`，
    内核随之取消这次调用；要按进展计时，升级 SDK。
  - 直接断言这个常量等于 125s 的测试要跟着改（ME4-S3 §5.2 第 4 条提到的 Sin90 单测）。

## [0.1.0] — 2026-09-28

**最低内核版本 = agent24 0.4.0.** 这是 SDK 与 `agent24-os-fd` 的首个原型版本，
需要 Agent24 daemon（`agent24d`）≥ v0.4.0（本版本首次交付进程外领域 OS 的
调度回调 `_a24/scheduler/*` 与推理回调 `_a24/model/complete`，SDK 的
`SchedulerClient`/`ModelClient` 依赖这两个内核回调的 wire 形状）。

**原型阶段声明**：这是从两个真实调用方（ME4 调度/推理回调实现、Sin90 计划中的
迁移）提炼出的第一版公共接口，**接口可能变**——尤其 `ClientError` 的分类、
`FiredBody`/`RequestContext` 的字段集合，随 Sin90（ME4-5.2.1）迁移过程中的
真实反馈调整。

### 新增

- `agent24-os-proto` 新增模块侧 transport/握手：`ModuleEnv`、`Hello`、
  `InitializeReply`、`connect_from_env`；`manifest::{ManifestFacts,
  facts_from_yaml}`；`manifest_digest`；`Connection` mux（读写任务、按 id
  分发、64 在途、`declare_dead`、drop 取消、响应/写超时、`slot_wait`）；
  `module::testing`（`test-util` feature）（#515）
- 新 crate `agent24-os-fd`：`take_inherited_listener`（唯一 `unsafe`，两平台
  分支）+ proto 侧 `take_listener`/`InheritedListener`，负责继承监听 socket
  的 fd 传递（#515）
- `agent24-os-sdk` 骨架：`clippy.toml`、`Module`/`ModuleBuilder`/`SdkError`/
  `serve`/`with_env`、`ClientError`/`UnavailableCause`（不含 `retry_class`，
  见下方「不提供」）、`RequestContext`/`RequestId`/`ApprovalToken`（#516）
- 五个客户端：`EventsClient`、`MemoryClient`（含 `remember_once`，写前
  `recall` 预查 dedup 标记，`RECALL_PRECHECK_MAX_PAGES = 10`）、
  `ApprovalClient`（advise，孤儿约束）、`SchedulerClient`、`ModelClient`，
  各自与 agentd 对等的 wire 测试（#516）
- `FiredBody` 挪进 `agent24_os_proto::kernel_call`（内核序列化、SDK 反序列
  化共享同一个类型）+ fired 提取器 + `with_fired` 注册点（#516）
- `examples/minimal` + 挂载冒烟测试 + 探针 `4c SDK`（#516）

### 不提供（原型阶段的有意省略，见 `docs/agent/followups.md`）

- `ClientError::retry_class()`（FU-87）：v0.1.0 只给 `is_permanent()`/
  `is_retryable()`；`Cancelled` 在不同调用方的语义不一致，等 Cos72 有了
  outbox 代码后再决定是否提取统一的重试分类。
- `agent24-os-proto` 未拆 `kernel`/`module` cargo feature（FU-86）：引入本
  crate 会连带编译 `command-fds`、`close_fds`、`rustix`、`hyper`/
  `hyper-util`、`agent24-domain`（→ `serde_yaml`、`schemars`）。
- SDK 侧 `handshake` 无超时、响应缺字符串 `id` 时要等到连接级
  `CALL_TIMEOUT`（35s）才失败、`PASSTHROUGH_VARS` 未做成显式枚举、
  `agent24-os-fd` 缺跨 `exec` 集成测试（FU-95，随 ME4-5.2.1 一起处理）。

### 已知问题

- 握手 token 非合法 UTF-8 时误报 `EnvError::Missing`（FU-94，非阻塞）。
- `MemoryClient` 的 `delete_and_list_round_trip` 测试未实际断言 list 之后
  确实不再返回已删记录；fired 提取器对全空白 `X-A24-Fire-Id` 未做非空校验
  （FU-98，均非阻塞）。

### 评审状态

`agent24-os-proto` 模块侧改动（#515）与 `agent24-os-sdk` 骨架（#516）均只
经 PR-Daemon 本地评审（各两轮 CHANGES → APPROVE），**未经 Codex 对抗评审**
（`docs/agent/followups.md` `ME4-CODEX-DEBT-9`，Codex 额度 2026-09-29
19:28 恢复后补审）。
