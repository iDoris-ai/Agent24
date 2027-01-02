# 交接：模块加载规范化（2026-12-29）

唯一标准：`docs/architecture/COMPONENT-SPEC-v1.md`。硬规则：内核里不得出现针对某个模块的专用代码，差异只能来自锁与清单的数据。集成分支 `ab/ui`，`main` = `v0.7.15`。**0.7.16 不发**，重构做完并逐模块规范化后再整体发版。

## 作者的约束（仍有效）

- 所有发布不带 Linux 预编译包，只给自建指南（`docs/BUILD-LINUX.md`，J-A11）；CI 的 Linux 编译与测试保留。
- 不出内部验收包、不出旁路版本；真机验收留到正式发版前。
- 模块按标准加载不了时停下，由作者裁决，不在内核里加专用代码。
- 写码优先派本机 `grok`、`vibe`（Grok 每轮不超过 40 轮，大片拆成「实现」「收尾」两轮）；发现的问题直接修、事后告知；超范围的新功能先问。
- 清理进程只按 PID；不直连 oMLX；cargo 不设 `CARGO_TARGET_DIR`。

## 内核里各模块专用代码的命中数

`node scripts/check-kernel-module-ids.mjs --enforce`（基线 `scripts/kernel-module-ids.baseline.json`）：

| 模块 | 12-29 早 | 现在 | 余下的归谁 |
|---|---|---|---|
| 方舟 | 0 | 0 | 完成 |
| Open Design | 有 | 0 | 完成（#2400 内核按锁加载、#2404 桌面改用内核托管、#2406） |
| WeKnora Lite | 1 | 1 | 模块方 |
| Sin90 | 102 | 19 | 全在 `briefing.rs`。Sin90 0.13.0（带 `operations`，Sin90 仓库 #118，已批准）发版后做 OP-2 |
| AgentEar | 24 | 24 | 等 AgentEar 发版（AE-1、AE-2） |
| Documents | 397 | 80 | 等 David |
| Hyphae | 249 | 7 | HY-6 清理 OpenAPI |
| iDoris | 653 | 653 | 等 iDoris v0.8.0（模型网关切通用机制、SW-1、SW-2） |

原表合计 1026，其他模块的进度以各自交接记录为准。2027-01-01 本工作树实测共 112 条。

## 2027-01-01 Hyphae 内核切换（HY-4）

- 合入前整份替换 `locks/hyphae.lock.json`。临时锁仅将 v0.34.0 的契约改为 2.1，原资产会被拒绝。正式 v0.35.0 到位后复验只读路由、崩溃恢复和停止。
- 只使用常驻注册表给出的端口与当次密钥，每次发送前重新核对。401 记为内核凭据错误，403 按口令错误处理。私信历史按降序读取，群聊历史上限 200。
- HY-5 接随包归档。HY-6 切换桌面与 CLI 的安装启停，处理解锁同意保存的提示，未明确传 `remember:true` 会返回 400。
- FU 下一版删 Q1。`comm_routes.rs` 的一次性交接只读旧钥匙串条目，200 或 409 记完成。真实钥匙串与旧数据复制留真机验收。
- 验证记录（2027-01-01）　路由注册、权限、桌面状态快照、游标与口令交接的进程内测试通过。隔离测试读取 `HY4_BUNDLE` 指定的锁和归档，在临时目录按通用打包规则加文件名前缀。v0.34.0 在本沙箱中报 `Install(SignatureMismatch)`，没有启动服务。正式版待在能验签和监听回环端口的环境中复验 `isolated_comm_resident`。
- 外壳衔接　缺少服务按 HY-3 返回 503 `not_configured`，无默认身份仍为 409 `not_configured`。HY-6 同步 OpenAPI 的 `starting` 和 `unavailable` 枚举及外壳提示。

## 通用常驻服务机制（`rust/crates/agent24-components/src/resident.rs` 与 `resident/`）

已合入 `ab/ui`：

- 按锁下载、流式校验、解包、签名核对；体积上限（压缩 512 MiB、解包 1 GiB，J-9）。
- 崩溃自动重启（J-10）；操作声明三档（J-11）。
- 启动密钥 `run.secret: "stdin"`（J-12）；就绪时按锁 `contract` 核对 `/health` 的 `service` 与 `contract_version`（J-13）。
- 安装发起后立即返回、轮询进度，失败用固定码（J-14）；落盘与管道提速（J-15）；`PATH` 前置内核目录、服务模式复制命令行副本（J-16）。
- 启动前逐文件复核改为有界并行，检查项不变（#2407）：693 MB、13664 个文件，release、热缓存，单线程约 2.5 秒，并行约 0.4 秒。

- 随包归档离线安装（J-18）与锁的 `run.env`（J-19），#2408：安装包可随带锁里资产的归档（`Contents/Resources/components/<sha256>-<资产名>`），校验与下载来的相同；内核自己发起的路径（开机拉起、安装后的补启动、崩溃重启）不联网，显式请求可以联网。

通用机制五样到此全部完成。

撤回：

- J-17「同一内核进程内全量复核只做一次」（#2405，已关闭）。评审指出缓存路径比全量路径弱（启动脚本不在 `executables` 里等）；实测全量复核本身不慢，改为并行后不需要跳过检查。教训：性能问题先量，再定方案。

## 与模块方的接口约定（已对齐，等对方发版）

- `serve --port --data-dir`；`/health` 带 `service` 与 `contract_version`；`run.secret: stdin`（64 位小写 hex 加换行，内核请求带 Bearer，就绪探测不带）。
- iDoris：`PUT /admin/api/v1/roles/{role}` 客户端超时 200 秒；内核重启时 iDoris 跟着重启一次；不可用时界面显示「准备中」。管理界面由桌面直连模块 `ui.url`，不带 Bearer。
- Hyphae：`/v1/unlock` 与 `/health.locked` 形状不变；体验版钥匙串用 `security` 命令行方案，正式版再换。
- 内核目前不转发外壳到常驻服务的请求。

## 模块方的进度（12-29 晚，直接与各模块会话对接）

| 模块 | 状态 | 可试构建 |
|---|---|---|
| iDoris | v0.8.0：两个 PR 一个已合并、一个在复审。归档约 9 MB，`run.env` 留空，`stop_grace_ms: 20000`，`contract` 为 `idoris` 1.6，`start: background` | 12-29 至 12-30 |
| AgentEar | 走形态 3「附着」（内核不安装、不启动、不停止）。v0.39.0 同时收新旧两种播报信封，每轮加发 `module.timing/1` | 12-29 |
| Hyphae | 9 个 PR 送审中，另有 5 块未做。`contract` 为 `hyphae` 2.0，`stop_grace_ms: 8000`，`start: background`；随 Agent24 安装包带上（作者 12-29 定） | 约 01-01 至 01-02，先给签名公证的预发布 tag |
| Sin90 | 0.13.0 声明 84 条操作（33 read、47 write、4 confirm），要求内核协议 ≥ 5，0.7.15 加载不了 | 合并后发版 |

已定的切换口径：

- AgentEar：内核切换后只发 `speech-out.command/1`，发给清单声明了 `provides: speech-out` 的附着模块；耗时只用 `module.timing` 入表，旧事件照常转发不入表。v0.38.0 及更早的 AgentEar 在切换当时就收不到播报，靠它自带的更新提示（预览阶段不兼容旧版）。
- Hyphae：每次启动后台自动解锁，`/v1/unlock` 只在迁移时用；已解锁再调返回 409，按已完成处理。
- iDoris：`/health` 端口一绑定就返回 200 并带 `service`、`contract_version`；业务是否可用看 `phase` 与 `daily_unbound_reason`（新原因码 `unmanaged_cards_present` 按「准备中」显示）。隔离测试要用假 HOME，否则会导入真实数据并托管本机的 oMLX；模型切换全链路只能真机验。
- Sin90：领域包清单不加 `start` 字段。随包的领域包在内核就绪后就会被拉起且不因空闲停止，提醒由内核调度器到点投递（投递前确保模块已启动），J-2 的要求现有行为已满足。

## 已确认、待修的问题

- Sin90 整库导出、导入经内核代理时超过 1 MiB 会失败（代理对请求体与响应体各限 1 MiB；导出回 502 `upstream_response_too_large`，导入回 413）。恢复自动备份不受影响。打算做成通用能力：操作声明里写明该操作需要的请求与响应上限，内核按声明放行并设总上限。先出方案。
- Sin90 的写入仍要 `x-sin90-actor-key`，由桌面读模块私有文件（标准乙.6 的 S-4）。方向：挂在内核下时改为信任内核注入的调用者身份。涉及安全模型，做之前先出方案给作者看。
- 桌面的「顺延」是三步编排（标准乙.6 的 S-2），暂留在桌面页面代码里。

## 没验证过的事

- 真实 Open Design 包在新安装代码上的端到端耗时（冷缓存下的启动前复核）没有重测。
- 服务模式真机、在 Open Design 页面里发起对话，没有验证。
- 随包归档机制没有用真实模块的归档、也没有在签名包上跑过；他人属主的安装包只有单测。
- 领域包的随包目录在服务模式的内核副本下找不到（原有行为，#2408 调查时发现），是否造成实际问题未确认。
- 更早的真机验收欠账：方舟全流程、Touch ID、简报、提醒通知、iDoris 0.7.3、MCP。

## 挂账

- 桌面收到 SIGTERM 不退出（`app.quit()` 正常）。已查到 Electron 关闭窗口过程中退出标记被重置，未修。
- 安装写完后等子进程退出没有时限（#2402 L4）。
- 崩溃后等待重启期间发起安装，重启被拒。
- 服务模式的精简组件行不带失败原因（要先改 ADR-038）。
- `service::install` 调 `copy_cli` 没有单测。
- 旧版桌面装的 Open Design 目录残留（0.5–0.7 GB）；升级后旧的 `releases/<旧版本>` 不清理。
- `open-design-mac-release.mjs` 里 `versionFromReleaseTag` 与 `release-tag` 子命令已无调用方。
- 打包脚本 `stage-bundled-components.mjs` 未接入发版流程（iDoris、Hyphae 接入时再接）；`background` 自动安装失败后不自动重试。
- #2408 评审留下的边缘项：缓存命中时不重查精确字节数；`Resources/components` 目录本身是符号链接；`kernel_started` 只在内核启动成功后置位；`{data_dir}` 展开用 lossy UTF-8；锁里没有 `bytes` 时坏的随包文件最多读 512 MiB 才被拒。
- AgentEar 被打断的轮次 `module.timing` 报 `ok=true`（契约里没有「打断」状态）；内部语音模型例外的声明字段（E-3）按 J-8 延后。
- 两条没能复现的偶发测试：`agent24-idoris` 的 `admin_rejects_unexpected_success_redirect_and_auth_errors`、`agent24-os-proto` 的 `sandbox::tests::the_data_dir_itself_cannot_be_moved_under_the_profile`。再遇到时留完整输出。

## 下次发版前必须做

- 仓库外的发版脚本目录还按旧流程写：等 Linux 桌面工作流、要求 Linux 资产与 `SHA256SUMS-desktop`、含 Open Design 旧组件的打包步骤。发版前先改（`tag-and-publish.sh`、`finish-*.sh`、`verify-published-*.py`、`linux-recovery/`、发布说明模板、`RUNBOOK.md`）。
- 在隔离环境把能自测的先跑一遍，再交真机验收。

## 送审前的检查（今天踩过的坑）

- 合入最新 `ab/ui` 后，在合并后的树上跑 clippy 与相关测试再送审。
- 删脚本或文件的片：照 CI 配置逐步本地跑一遍，并全仓搜残留引用（#2404）。
- 新读的环境变量会触发 `agent24-cli` 的 `passthrough_list_matches_what_the_daemon_actually_reads`，测试代码里读的也算（#2407）。
- 快照测试要考虑 Linux 与 macOS 的差异：CI 在 Linux，评审机在 macOS（#2398）。
- 答复评审时写到的行为要先对着代码或测试核一遍（#2408 里把失败码写错过一次）。
- 界面测试里「触发监听器」之前先等监听器已注册；今天修掉的四条偶发测试都是假定某件事已经发生（#2403、#2406、#2409）。
