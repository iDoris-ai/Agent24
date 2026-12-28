# Agent24 重构分片计划 v1.0

| 项 | 内容 |
|---|---|
| 日期 | 2026-12-27 |
| 基线 | Agent24 main `1d2f15e70`（v0.7.14）；Sin90 `edd6162`（v0.11.0，仓库在 `/Users/jason/Dev/iDoris-ai/Sin90`，不在 `~/Dev/auraai`） |
| 上位 | `ARCHITECTURE-v1.0.md`（下称「标准」）、`EVOLUTION-v1.0.md`（下称「演进」） |
| 核实方式 | 只读 grep 和读源码，没有构建，没有跑测试。行号都是 `1d2f15e70` 上的。没核实的标「（未核实）」 |
| 大小 | S ≤150 行，M ≤300 行，L 更大。不含测试、`openapi.yaml`、生成物 |
| 记号 | ⚙ = 改 `protocol/openapi.yaml`（同批里带 ⚙ 的片按顺序合，后合的 rebase 后重新生成契约产物）；🔀 = 跨仓库；⬆ = 有数据迁移或升级风险 |

路径省略前缀：`d/` = `rust/apps/agent24d/src/`，`cli/` = `rust/apps/agent24-cli/src/`，`crates/` = `rust/crates/`，`desk/` = `apps/desktop/src/`。

## 0. 核实中发现、与两份文档不一致的事实

写片之前先订正，后面的片都按这里的事实写。

1. **定时运行拒绝带技能的代码不在 agent24d。** 在 `crates/agent24-agent/src/run_manager/start.rs:118–127`（演进第三节写的是 `run_manager/start.rs:119–127`，没写 crate）。
2. **写死的名单不止三处，是六处。** `BUNDLED_OS_MODULES`（`d/kernel_consent.rs:19`）、`BUNDLED_NAMES`（`d/late_adopt.rs:40`）、`WARMUP_ORDER`（`d/component_activation.rs:29`，同样是 `sin90, documents, email, forms`）、`REGISTERED_CAPABILITIES`（`crates/agent24-skill/src/lib.rs:65`，注释写六个，实际七个）、`REGISTERED_PROVIDERS`（`d/component_manifest.rs:25`，能力 id → 提供方）、`first_party_reads::MODULE = "documents"`（`d/first_party_reads.rs:29`）。
3. **Sin90 在沙箱里不能联网。** 沙箱只放行到内核回调的本机套接字（`crates/agent24-os-proto/src/sandbox.rs:166–176`），`d/briefing.rs:2` 的文件头也写明了。所以「简报搬回 Sin90」必须先给内核加一个通用的「模块请求联网取数」回调。现有回调只有 approval、events、memory、model、scheduler 五组，没有联网。
4. **领域包清单不认识的字段会被拒绝。** `crates/agent24-domain/src/lib.rs:454` 的 `RawManifest` 带 `deny_unknown_fields`。Sin90 清单要加新字段，必须是内核先认识这个字段并合入，Sin90 才能发带这个字段的版本。
5. **主对话今天完全不进内核的库。** 桌面主对话调 `POST /api/v1/chat`（`desk/renderer/pages/Chat.tsx:223`），消息列表由桌面每次带上去，内核只生成一个临时的 `run_id`，不写 `runs` 和 `run_messages`（`d/routes.rs:567` 起）。对话里带的 `session_id` 是 `chat_*` 形式的记忆键，不是内核 `sessions` 表的行。`desk/shared/chat-history.ts:9–13` 自己写着「是过渡方案，以后导入内核会话」。只有带知识库或带技能的那一轮走 `/api/v1/runs`。
6. **桌面的脱敏规则有 1098 行**（`desk/main/knowledge-entry-redact.ts`）。Rust 内核里没有对应实现。轨迹脱敏和知识条目提炼都要它，移植是 L。
7. **内核里没有通用的「按锁安装并启动一个组件」的接口。** 接口只有 `GET /components` 和 `POST /components/{id}/report`（`openapi.yaml:608`、`:646`）；iDoris 和 Hyphae 各有专用安装代码（`d/hyphae_install.rs` 529 行）。方舟交内核之前要先有这个通用接口。CLI 的 `agent24 components` 也只有 `list`（`cli/main.rs:1741`）。
8. **Sin90 依赖 SDK 的固定 tag。** `Sin90/Cargo.toml:48` 用 `agent24-os-sdk-v0.2.0`。Sin90 要用新回调，Agent24 要先打新的 SDK tag。
9. **内核非测试代码里的模块 id 字面量，本次粗数约 47 处**：`hyphae` 17、`documents` 13、`sin90` 5、`idoris` 3、`email` 2、`forms` 2，其余各 1。以 R-01 的脚本首跑结果为准。

## 1. 三个假设（不同意就改对应的片）

- **A1**：演进第六节第 4 步的完成标志「搜不到任何模块 id 字面量」，本计划按「只允许 `idoris`」执行。理由：标准第 4 节第 5 条把 iDoris 写进了内核职责。`hyphae` 的 17 处单独一片（R-25）收敛。
- **A2**：Documents、WeKnora Lite、翻译导出是 David 的线。涉及它们的片（R-23、R-24、R-34 到 R-38、R-42、R-45）写码前先和 David 对一次，本计划只排顺序。
- **A3**：行为评测、提案收件箱、规则接进运行、复盘技能（演进第七节阶段二的后半）和专属小模型不在本计划内。本计划做完后，演进阶段一全部完成，阶段二完成前半（定时带技能、交付声明、结果标签、无人在场草稿），阶段三全部完成。

## 2. 每片通用要求（写进每份 brief，下文不重复）

- 只在指定 worktree 读写；不碰 `.env`、密钥、钥匙串、链；不跑格式化以外的全仓改写；不 commit、不 push；作者信息由主会话处理。
- Rust 片交卷前跑：`cargo fmt --check`、用 1.100 工具链跑 `cargo clippy -p <改到的 crate> --all-targets -- -D warnings`、`cargo test -p <改到的 crate>`。cargo 走 mbx，不设 `CARGO_TARGET_DIR`。
- 带 ⚙ 的片另跑：`node scripts/tui-coverage.mjs`（必须 0 个未登记）、契约测试 `pnpm --filter contract-tests test`（包名未核实，以 `ci.yml:314` 的 `contract` 作业为准）。新增接口操作必须同片补 CLI，不许进豁免表。
- 路由新增必须在 `d/capabilities/route_policy.rs` 加一行，否则路由策略测试会失败。
- 桌面片交卷前跑：`pnpm --filter desktop typecheck`、`pnpm --filter desktop test`（过滤名未核实，以根 `package.json` 为准）。有界面变化的片验收必须有截图。
- 只做主干。并发极端交错、有人改库改文件、磁盘网络极端故障一律不做，写成一行 FU。

## 3. 分片

### 第一组：账本（轨迹与结果标签）

#### R-01 内核模块名检查脚本，先只报告
- **目标**：有一个脚本能数出内核非测试代码里的模块 id 字面量，CI 里跑但不拦截。
- **对应**：标准 5.2 第 3 条；演进第六节第 4 步的完成标志。
- **文件**：新增 `scripts/check-kernel-module-ids.mjs`（照 `scripts/check-no-direct-model.mjs` 的结构，含 `--self-test`）；`.github/workflows/ci.yml:175` 附近（`rust` 作业里已有 `check-no-direct-model` 的那一步）加一步。
- **做法**：扫 `rust/apps/agent24d/src/**/*.rs`，跳过 `tests/`、`tests.rs`、`*_tests.rs`，每个文件在第一处 `#[cfg(test)]` 截断，去掉注释行；数带引号的 `sin90|documents|email|forms|agentear|hyphae|open-design|weknora-lite|ark|knowledge|cos72`；`idoris` 另列不计入。输出每个 id 的处数和文件清单。默认退出码 0，`--enforce` 时有命中才非 0。CI 里先不带 `--enforce`。
- **不做**：不改任何 Rust 代码；不做允许表上限（R-26 再做）。
- **验收**：`node scripts/check-kernel-module-ids.mjs --self-test` 通过；`node scripts/check-kernel-module-ids.mjs` 打印报告且退出码 0；改完 `ci.yml` 用 `python3 -c "import yaml,sys;yaml.safe_load(open('.github/workflows/ci.yml'))"` 验一次能解析。
- **依赖**：无。**大小**：S。**涉及**：脚本、CI。

#### R-02 结果标签的存储
- **目标**：内核库里有一张表能记一次运行的结果标签，暂时没有调用方。
- **对应**：演进第三节建议 3、第二节「运行：结果标签」。
- **文件**：新增 `crates/agent24-store/migrations/0040_run_outcomes.sql`（当前最大号是 `0039_assistant_sessions.sql`）；新增 `crates/agent24-store/src/run_outcome.rs`；`crates/agent24-store/src/lib.rs` 加 `mod` 和导出。
- **做法**：表 `run_outcomes`：`run_id` 主键并外键到 `runs(id)`、`verdict`（`adopted` / `modified` / `returned`，可空）、`verdict_source`（`human` / `implicit`）、`delivery`（JSON，可空，放交付回执）、`redo_of_run_id`（可空）、`note`（可空）、`updated_at`。两个函数：`upsert_run_outcome`、`get_run_outcome`。人给的标签不被隐式信号覆盖，这一条在 `upsert` 里判断。
- **不做**：不加接口，不接运行循环，不做修改历史表（改动留痕等 R-05 写审计）。
- **验收**：`cargo test -p agent24-store run_outcome`，新增测试 `run_outcome_round_trips`、`implicit_signal_does_not_overwrite_a_human_verdict`；现有迁移测试全绿。
- **依赖**：无。**大小**：S。**涉及**：Rust。

#### R-03 技能的能力 id 按形状准入
- **目标**：技能 `requires` 里写一个新模块的能力 id，安装时不再因为「不在名单里」被拒。
- **对应**：标准 5.2 第 3 条；演进第五节补充规则第 1 条（第七处不合规）的第一步。
- **文件**：`crates/agent24-skill/src/lib.rs:126`（`is_admitted_capability`）、`:619`（调用点）；`crates/agent24-skill/src/tests.rs:217`（断言要跟着改）。
- **做法**：`is_admitted_capability` 改成只判 `is_capability_id_shape`（`lib.rs:101`，已存在）。`REGISTERED_CAPABILITIES` 这一片先留着，只用来取中文名。运行前的依赖解析不动：没有提供者照旧拒绝（`crates/agent24-agent/src/skill_inject.rs:128–138` 的 `CapabilityMissing`），名单外的 id 此时中文名为空，显示 id。
- **不做**：不删名单（R-09）；不改 `skill_inject.rs`。
- **验收**：`cargo test -p agent24-skill`，新增 `a_shape_valid_unregistered_capability_parses`，`tests.rs:217` 那组非法形状的断言保留；`cargo test -p agent24-agent skill_inject` 全绿。
- **依赖**：无。**大小**：S。**涉及**：Rust。

#### R-04 ⚙ 轨迹导出（只读，第一版）
- **目标**：一条命令把一次运行导出成一份完整记录。
- **对应**：演进第二节「审批与审计：轨迹导出」；第七节阶段一的验收标志。
- **文件**：新增 `d/trajectory.rs`；`d/server.rs:540`（`/api/v1/runs/{id}` 旁边加 `/api/v1/runs/{id}/trajectory`）；`d/capabilities/route_policy.rs`（加一行，沿用 `get_run` 的操作和等级）；`protocol/openapi.yaml`（加 `getRunTrajectory`）；`cli/runs.rs:16`（`RunsAction` 加 `Export { id }`）；`d/main.rs` 加 `mod`。
- **做法**：处理函数只读五样并拼成一个 JSON：运行本身（`d/runs.rs:582` `get_run` 用的同一个查询）、`list_run_messages`（`crates/agent24-store/src/repo.rs:1286`）、`list_tool_calls`（`:554`）、该运行的审批（`list_approvals` 在 `:643`，按 `run_id` 过滤）、`get_run_skill_pin`（`crates/agent24-store/src/skill_pin.rs:163`）。顶层带 `format: "agent24.trajectory"`、`version: 1`。CLI 把响应原样打到标准输出。
- **不做**：不脱敏（R-08）；不带结果标签（R-05 加）；不做批量导出；不做 `/api/v1/chat` 的对话（它不落库，见第 0 节第 5 条，R-28 之后自然有）。
- **验收**：新增 `d/tests/` 下的集成测试 `trajectory_has_messages_tool_calls_approvals_and_skill_pin`；`agent24 run export <id>` 对一条真实运行输出能被 `python3 -m json.tool` 解析；`node scripts/tui-coverage.mjs` 0 个未登记。
- **依赖**：无。**大小**：S（上限，约 150 行，契约另算）。**涉及**：Rust、契约。

#### R-05 ⚙ 结果标签的接口与 CLI
- **目标**：人和外壳能读写一次运行的结果标签，轨迹导出带上它。
- **对应**：演进第三节建议 3；作者拍板「交付通知加采纳 / 修改 / 退回」的内核一半。
- **文件**：`d/runs.rs`（加 `get_run_outcome`、`put_run_outcome` 两个处理函数）；`d/server.rs:540` 附近加 `/api/v1/runs/{id}/outcome`；`d/capabilities/route_policy.rs`、`d/capabilities/operations.rs`（写操作新增一个 `Operation`，等级同日常操作）；`d/trajectory.rs`（加 `outcome` 字段）；`protocol/openapi.yaml`；`cli/runs.rs`（`RunsAction` 加 `Outcome { id, set, note }`）。
- **做法**：`PUT` 只收 `verdict` 和 `note`，来源固定记 `human`；每次改动写一条审计。`GET` 没有记录时返回空标签而不是 404。
- **不做**：不做隐式信号（R-15）；不发新事件类型。
- **验收**：集成测试 `outcome_put_then_get`、`outcome_change_is_audited`、`trajectory_carries_outcome`；`agent24 run outcome <id> --set adopted` 后 `agent24 run export <id>` 里能看到。
- **依赖**：R-02、R-04。**大小**：M。**涉及**：Rust、契约。

#### R-06 桌面：任务卡上的「采纳 / 修改 / 退回」
- **目标**：定时任务和助手主动发起的运行，在对话里的任务卡上有三个按钮，点了写进结果标签。
- **对应**：作者拍板；演进第五节表第 6 步「外壳」一格。
- **文件**：`desk/renderer/pages/chat/TaskCard.tsx`、`desk/renderer/pages/chat/ProactiveBanner.tsx`（两个文件存在，内部结构未核实）；三语文案文件（路径未核实）。
- **做法**：只在已结束、且不是用户当场提问的运行上显示（`ChatHistoryRunKind` 是 `task` 或 `schedule`）。点「采纳」「退回」直接 `PUT /api/v1/runs/{id}/outcome`；点「修改」先写 `modified`，再把输入框聚焦让用户接着说。不点不提示，不强制。已选的状态从 `GET` 读回，不存在桌面本地。
- **不做**：不做系统通知里的按钮；不做统计页。
- **验收**：`TaskCard.test.tsx` 新增 `shows_verdict_buttons_on_a_finished_schedule_run`、`sends_the_verdict_to_the_daemon`；截图三张（未选、已采纳、已退回）；`agent24 run outcome <id>` 能读到桌面点的结果。
- **依赖**：R-05。**大小**：S。**涉及**：桌面 TypeScript。

#### R-07 脱敏规则进内核（拆两片）
- **目标**：内核有一套 Rust 脱敏规则，轨迹导出和知识条目提炼共用。
- **对应**：演进第六节第 2 步「脱敏规则随内核」；作者拍板「轨迹可脱敏后离开本机」的前置。
- **文件**：新增 crate `crates/agent24-redact`（或放进 `crates/agent24-core`，由写码方按依赖表选层，改完跑 `python3 scripts/gen-layer-deps.py --check`）；规则来源 `desk/main/knowledge-entry-redact.ts`（1098 行）和它的测试 `knowledge-entry-redact.test.ts`（存在性未核实）。
- **做法**：R-07a 移植规则里「确定性模式」的部分（密钥、令牌、邮箱、电话、证件号、路径中的用户名等，具体分类以 TS 文件为准）和对应测试语料；R-07b 移植余下部分，并加一个对账测试：同一批语料，Rust 输出和 TS 输出逐条相同（语料导出成 JSON 夹具，两边各读一次）。
- **不做**：不删桌面的 TS 版（R-40 才删）；不接任何调用方。
- **拆不小的原因**：规则是一个整体，输出要和 TS 版逐字节一致才能在 R-39 里替换；拆成两片已是下限。
- **验收**：`cargo test -p agent24-redact`；R-07b 的 `rust_and_ts_redaction_agree_on_the_shared_corpus`。
- **依赖**：无。**大小**：L（两片各 M 到 L）。**涉及**：Rust。

#### R-08 ⚙ 轨迹脱敏导出，按技能逐个同意
- **目标**：轨迹要离开本机时，只能导出脱敏版，并且该技能已被同意。
- **对应**：作者拍板「轨迹可脱敏后离开本机，按技能逐个同意，并告知用途和风险」。
- **文件**：新增迁移 `0041_skill_trajectory_consents.sql`（号以合入顺序为准）；`crates/agent24-store` 新增对应读写；`d/trajectory.rs`（加 `?redacted=true`）；`d/skill_routes.rs`（加同意的读、给、撤三个处理函数，现有函数表见 `:191–1250`）；`protocol/openapi.yaml`；`cli/skills.rs:20`（`SkillAction` 加 `TrajectoryConsent`）；`cli/runs.rs`（`Export` 加 `--redacted`）。
- **做法**：同意记录按技能 id 一条：用途说明、风险说明的版本号、同意时间。`redacted=true` 时所有消息正文、工具输入输出过 R-07 的规则。本机查看（不带参数）不要求同意。给同意的接口响应里带固定的用途和风险文案，CLI 先打印文案再要求 `--yes`。
- **不做**：不做真正的外发通道（那是复盘技能经 iDoris 云端通道的事，在 A3 范围外）；本片只保证「能出本机的那一份」是脱敏的、是被同意过的。不带技能的运行不提供脱敏导出。
- **验收**：`redacted_export_is_refused_without_consent`、`redacted_export_contains_no_corpus_secret`（用 R-07 语料里的密钥做探针）、`consent_can_be_revoked`。
- **依赖**：R-05、R-07。**大小**：M。**涉及**：Rust、契约。

### 第二组：技能闭环前半

#### R-09 能力名单改由清单生成
- **目标**：内核代码里不再有能力 id 的名单。
- **对应**：演进第五节补充规则第 1 条（第七处不合规）。
- **文件**：`crates/agent24-skill/src/lib.rs:56–98`（删 `RegisteredCapability`、`REGISTERED_CAPABILITIES`、`registered_capability`）；`crates/agent24-skill/src/tests.rs:273`；`crates/agent24-agent/src/skill_inject.rs:35–44`（`SkillProviderSource` 加 `capability_name`）、`:132`；`d/component_manifest.rs:25–51`（`REGISTERED_PROVIDERS`、`capability_id_reserved`）、`:132` 的测试；`d/component_routes.rs:1342`、`d/capabilities/requires.rs:276`（两处使用点）。
- **做法**：能力 id → 提供方的对照表在启动时从编译进来的清单生成：`crates/agent24-idoris/idoris.lock.json`、`crates/agent24-comm/hyphae.lock.json`、`rust/apps/agent24-documents/component.json` 的 `provides`（`ComponentLock.provides` 在 `crates/agent24-components/src/lock.rs:36`）。中文名：锁里有就用，没有就显示 id；`docs/capabilities/REGISTRY.md` 降为文档，不再被代码抄。「用户包不能冒领别人登记过的 id」的规则保留，只是对照表换了来源。
- **不做**：不改锁的格式；不给 Hyphae 的锁回写三语名（ADR-038 §7.4）。
- **验收**：`registry_lists_every_capability_id_the_components_emit`（`d/component_routes/tests.rs:2396`）仍绿；`registered_providers_match_registry_md` 改成「生成的表与 REGISTRY.md 一致」；新增 `a_user_package_cannot_claim_a_builtin_capability_id`；`grep -rn "REGISTERED_CAPABILITIES\|REGISTERED_PROVIDERS" rust --include='*.rs'` 无结果。
- **依赖**：R-03。**大小**：M。**涉及**：Rust。

#### R-10 ⚙ 定时任务可以带技能
- **目标**：定时任务的动作里可以写 `skill_id`，触发时固定版本、解析依赖，和手动运行一样。
- **对应**：演进第三节建议 1。
- **文件**：`crates/agent24-protocol/src/types.rs:929–937`（`ScheduleAction::AgentRun` 加 `skill_id: Option<String>`，`serde(default)`）；`crates/agent24-agent/src/run_manager/start.rs:22–25`（定时入口今天给 `providers` 传 `None`）、`:124`（删「scheduled runs cannot carry skill_id」这一支）；调度器调用定时入口的地方（`crates/agent24-scheduler`，具体函数未核实）；`protocol/openapi.yaml` 的 `ScheduleAction`；`cli/schedules.rs`（创建命令加 `--skill`）。
- **做法**：定时入口拿到和手动入口同一个 `SkillProviderSource`。技能缺依赖或未激活时，这一次触发记为失败并带原因，照现有的连续失败计数走（五次自动停用，`types.rs:989`）。入站运行、绑定工作区的运行仍然拒绝。
- **不做**：不做事件触发；不做无人在场的发送策略（R-13）；桌面定时任务表单里的技能选择器另开一片不在本计划（CLI 先行）。
- **验收**：`cargo test -p agent24-agent`，新增 `a_scheduled_run_carries_and_pins_its_skill`、`a_scheduled_run_with_a_missing_capability_fails_with_the_reason`；`inbound runs cannot carry skill_id` 的现有测试保持。`agent24 schedule add … --skill <id>` 后 `agent24 schedule run-now` 产生的运行，`agent24 run export` 里有 `skill_pin`。
- **依赖**：无（和 R-04 一起验收更方便）。**大小**：M。**涉及**：Rust、契约。

#### R-11 模块附带技能的入口
- **目标**：领域包里的 `skills/` 目录在安装时被读进技能库，等人激活。
- **对应**：演进第三节表「装入」的缺口；第五节表第 1、3 步。
- **文件**：`crates/agent24-skill/src/lib.rs:132`（`SkillOrigin` 加 `Module`）；`crates/agent24-agent/src/skill_inject.rs:89–97`（`parse_for_origin`）；`d/skill_routes.rs:287`（`scan_root`，现在只扫用户目录）、`:331`（`install_loaded`）；`crates/agent24-store` 里存 `origin` 的列（是否有 CHECK 约束未核实，有就加迁移）；`d/domain.rs` 里领域包挂载完成的位置（未核实具体行）。
- **做法**：包挂载成功后扫 `<包目录>/skills/*/SKILL.md`，按导入技能的同一套解析和校验入库，来源记 `module`，并记是哪个包。入库不等于生效：仍然要评测、要人激活。包卸载时它带来的技能停用，不删。
- **不做**：不执行技能附带的脚本（ADR-040 Q2）；不自动激活。
- **验收**：`a_mounted_package_contributes_its_skills_inactive`、`uninstalling_the_package_deactivates_its_skills`；`agent24 skill list` 能看到来源列。
- **依赖**：无。**大小**：M。**涉及**：Rust。

#### R-12 技能声明交付，工具声明副作用
- **目标**：技能清单能写「交付什么、用哪个能力交、怎样算完成」；工具能声明「对外产生动作」。
- **对应**：演进第三节建议 2；第五节补充规则第 2、3 条。
- **文件**：`crates/agent24-skill/src/lib.rs:228`（`SkillManifest`）、`:377–411`（解析；不认识的顶层字段记「无效」的逻辑在 `:407–411`，本片的新字段放 `metadata` 下，不走那条路）；工具 schema 里风险等级所在的结构（`crates/agent24-os-proto` 的模块工具定义，具体类型未核实）。
- **做法**：`metadata.agent24.delivery`：`capability`（能力 id）、`tool`（工具名）、`done_when`（`tool_succeeded` 一种，先只做这一种）。工具定义加 `external_effect: bool`，默认 `false`；内核自带的发消息类工具标 `true`（Hyphae 发送工具所在文件未核实）。本片只解析和保存，不改变执行。
- **不做**：不做回执内容的规范；不做演练模式。
- **验收**：`delivery_metadata_round_trips`、`a_skill_without_delivery_still_parses`、`unknown_done_when_is_rejected`。
- **依赖**：无。**大小**：M。**涉及**：Rust。

#### R-13 无人在场的对外发送：草稿与两次提示（内核）
- **目标**：定时技能要对外发送而没人在场时，不直接发也不直接失败：放成草稿，提示一次，隔一会儿再提示一次，之后休眠留在收件箱。
- **对应**：作者拍板；演进第九节问题 3；ADR-040 D6。
- **文件**：`crates/agent24-protocol/src/types.rs:617`（`ApprovalStatus`）、`:642`（`Approval`，有 `expires_at`）；`crates/agent24-store/src/repo.rs:765`（`timeout_expired_approvals`）；`crates/agent24-agent/src/run_manager/approval.rs`（审批等待，内部结构未核实）；迁移 `004x_approval_reminders.sql`。
- **做法**：只对「来源是定时任务、且工具 `external_effect` 为真」的审批生效。这类审批不走普通超时：建立时发第一次提示事件，间隔一段后发第二次（间隔做成一个常量，先定 30 分钟，数字作者可改），第二次之后把审批标成休眠。休眠的审批不占运行槽位：运行以「等待确认」结束，草稿内容（工具输入）留在审批记录里；人之后批准时，内核直接执行那一次工具调用并写结果标签的 `delivery`。审批表加两列：`reminders_sent`、`dormant_at`。
- **不做**：不做「连续几次原样通过后提示改成自动」；不改普通对话里的审批；不做批准后重新让模型续跑。
- **验收**：`a_scheduled_external_send_becomes_a_draft_not_a_timeout`、`two_reminders_then_dormant`、`approving_a_dormant_draft_executes_the_stored_call_once`。
- **依赖**：R-10、R-12。**大小**：M（偏大，若超 300 行把「批准休眠草稿后执行」拆成 R-13b）。**涉及**：Rust。

#### R-14 ⚙ 草稿收件箱的展示（CLI 与桌面）
- **目标**：休眠的草稿在 CLI 和桌面都看得到、批得了。
- **对应**：作者拍板「之后休眠进收件箱」；标准第 6 节第 4 条。
- **文件**：`d/approvals.rs`（列表接口加按休眠过滤）；`protocol/openapi.yaml`；CLI 的审批命令（`cli/main.rs:209` 的 `Approval`）；桌面 `desk/main/assistant-approvals.ts` 和对应页面（页面文件未核实）。
- **做法**：`agent24 approval list --dormant`。桌面在现有待办入口里加一组「等你确认的草稿」，显示技能名、对象、草稿正文、两个按钮。提示事件到达时桌面走现有的未读标记，不新做通知系统。
- **不做**：不做草稿编辑后再发（点「退回」后由人自己改技能或手动发）。
- **验收**：CLI 测试 `approval_list_dormant_shows_the_draft`；桌面测试加一条；截图一张。
- **依赖**：R-13。**大小**：M。**涉及**：Rust、桌面、契约。

#### R-15 隐式结果信号
- **目标**：带技能的运行结束时，内核自动记下能确定的信号，不用人点。
- **对应**：演进第三节建议 3 的前两类信号。
- **文件**：`crates/agent24-agent/src/run_manager/execute.rs`（运行收尾处，具体行未核实）；`crates/agent24-store/src/run_outcome.rs`。
- **做法**：技能声明了交付、且那个交付工具调用成功 → 写 `delivery`（工具调用 id、完成时间）。审批被人拒绝 → `verdict = returned`，来源 `implicit`。人给过的标签不覆盖（R-02 已保证）。
- **不做**：不做「同一件事被重做」的识别；不做模型判定。
- **验收**：`a_successful_delivery_tool_call_is_recorded_on_the_outcome`、`a_denied_approval_marks_the_run_returned_implicitly`。
- **依赖**：R-05、R-12。**大小**：S。**涉及**：Rust。

### 第三组：内核不按名字认识模块

#### R-16 模块事件触发通知（通用化提醒）
- **目标**：哪个模块的哪种事件要弹通知，由模块清单声明，内核不再写 `sin90` 和 `reminder.due`。
- **对应**：标准 5.2 第 3 条、5.3 第 1 问；作者拍板「提醒抽成通用的模块事件触发通知」。
- **文件**：`d/reminder_alert.rs` 改名为 `d/module_notify.rs`（常量在 `:31–39`，`parse_reminder_due` 在 `:63`，`start` 在 `:258`）；`d/server/serve.rs:223`（调用点）；`d/main.rs:120`；`cli/service.rs:278`（注释里提到开关名）；`crates/agent24-domain/src/lib.rs:454–470`（`RawManifest` 加可选字段 `notifies: Vec<String>`，放事件种类）和 `:1100` 附近的映射。
- **做法**：清单声明 `notifies: ["reminder.due"]`。内核订阅所有模块事件，只处理「发事件的模块在清单里声明过这个种类」的。载荷约定写成通用的：`fire_id`（去重）、`title`、`note`（可空）、`scheduled_for`，就是今天 Sin90 发的那几项（`:44–52`），多余字段忽略。标题常量 `Agent24 提醒` 保留。**过渡**：清单没有 `notifies` 的模块，保留一条旧回退「模块名是 `sin90` 且种类是 `reminder.due`」，标注 `TODO(R-19) 删除`，这样随包的 Sin90 0.11 不受影响。
- **不做**：不动播报那一段里的 `agentear`（R-17）；不改通知的呈现方式（仍是 `osascript`）；不做用户级的开关界面。
- **验收**：`cargo test -p agent24d module_notify`：现有 `reminder_alert` 的全部测试改名后保持；新增 `a_declared_kind_from_any_module_notifies`、`an_undeclared_kind_is_ignored`；`manifest_accepts_notifies`（在 `agent24-domain`）。
- **依赖**：无。**大小**：M。**涉及**：Rust。

#### R-17 播报按能力找提供者
- **目标**：通知的语音播报不再写死 `agentear`。
- **对应**：标准 5.2 第 3、6 条；演进第六节第 4 步「播报经工具调用找 AgentEar」。
- **文件**：`d/module_notify.rs`（原 `reminder_alert.rs:37–39` 的三个常量、`:287` 的 `send_host_command`）；`crates/agent24-attach/src/attach_registry.rs:144–147`（附着模块握手里的 `provides`）。
- **做法**：在附着登记表里找声明了 `speech-out` 能力的模块，向它发 `speak`。找不到就静默跳过（今天 AgentEar 不在时也是静默跳过，`:760` 的测试）。
- **🔀 可能跨仓库**：AgentEar 今天握手里声明了哪些能力 id 未核实。若没有 `speech-out`，AgentEar 要先发一版加上；在那之前本片保留「模块名是 `agentear`」的回退，并在 R-26 之前删掉。
- **不做**：不改 `agentear.command/1` 的信封。
- **验收**：`speak_goes_to_whichever_attached_module_provides_speech_out`；`speaking_with_agentear_absent_is_a_silent_skip` 保持。
- **依赖**：R-16。**大小**：S。**涉及**：Rust，可能跨 AgentEar。

#### R-18 内核回调：模块请求联网取数
- **目标**：沙箱里的模块可以请内核替它发一次 HTTPS 请求，只能去清单里声明过的站点。
- **对应**：演进第六节第 4 步「联网取数这种待遇写进清单，由签名把关」；简报搬回 Sin90 的前置。
- **文件**：`crates/agent24-os-proto/src/rpc.rs`（回调方法表，现有 `_a24/approval|events|memory|model/*`）；`crates/agent24-os-proto/src/initialize.rs`（握手里的可用回调）；`crates/agent24-domain/src/lib.rs:464`（`requires_apis` 已经在清单结构里）以及能力字符串到枚举的映射处（加 `net`，具体行未核实）；`d/domain.rs:1916–2030`（回调处理函数注册处）；新增 `d/net_callback.rs`；`crates/agent24-os-sdk/src/clients/`（加 `net.rs`，照 `clients/model.rs`）。
- **做法**：方法 `_a24/net/fetch`：入参 `url`、`method`（只许 GET、POST）、`headers`（白名单：`content-type`、`accept`）、`body`。内核检查：模块清单的 `kernel_capabilities` 含 `net`；`url` 是 https 且 origin 在 `requires_apis` 里。上限照 `d/briefing.rs:28–30` 现有的：超时 15 秒，响应体上限另设一个常量（先定 2 MiB）。每次调用写一条审计。首次授权走现有的模块同意流程（`d/kernel_consent.rs`，同意记录里已有 `capabilities` 列，`0038_kernel_consents.sql`）。合入后打 tag `agent24-os-sdk-v0.3.0`（Sin90 按 tag 依赖 SDK）。
- **不做**：不做流式；不做重定向到清单外的站点；不做缓存。
- **验收**：`net_fetch_is_refused_for_an_origin_outside_requires_apis`、`net_fetch_is_refused_without_the_net_capability`、`net_fetch_returns_status_and_body`（用本机测试服务器）；`cargo test -p agent24-os-sdk`。
- **依赖**：无（和 R-16 都改 `agent24-domain/src/lib.rs` 的清单结构，不放同一批）。**大小**：M。**涉及**：Rust。

#### S-01 🔀 Sin90 v0.12.0：自己取简报、声明通知
- **仓库**：`/Users/jason/Dev/iDoris-ai/Sin90`（`iDoris-ai/Sin90`）。
- **目标**：Sin90 不再依赖内核替它取稿和替它认识提醒事件。
- **文件**：`Sin90/Cargo.toml:48`（SDK tag 升到 `agent24-os-sdk-v0.3.0`）；`Sin90/domain-os.yml`（`version`、`kernel_capabilities` 加 `net`、`requires_apis: ["https://blog.mushroom.cv"]`、`notifies: ["reminder.due"]`）；`Sin90/src/http/briefings.rs:156`（`generate`，请求体的 `items` 在 `:48`）；`Sin90/src/http/mod.rs:243–245`（路由表，加 `/briefings/progress`）；新增 `Sin90/src/ai/briefing_feed.rs`（取稿）；`Sin90/src/adapter_agent24/clients/`（加联网客户端句柄）；`Sin90/src/http/tests/briefings.rs`。
- **做法**：`POST /briefings/generate` 的请求体没有 `items` 时，Sin90 自己经 `_a24/net/fetch` 调 `get_daily_briefing`，取稿、筛选、转条目的逻辑从 `d/briefing.rs:392–480`（`fetch_items`、`select_items`、`to_item`、`accepted_confidence`、`missing_domains`）搬过来，对应测试一起搬。带 `items` 的旧请求体照旧接受（旧内核配新 Sin90 仍能用）。进度（`d/briefing.rs:134–265` 的 `Progress` 那一套）搬成 `GET /briefings/progress`。联网句柄不在时（旧内核）返回明确错误 `feed_unavailable`，不崩。
- **不做**：不改简报的提炼和存储；不改提醒事件的载荷。
- **验收**：Sin90 仓库 `cargo test briefings`，新增 `generate_without_items_fetches_through_the_kernel`、`generate_with_items_still_works`、`progress_reports_the_stages`；`domain-os.yml` 能被 Agent24 main 的清单解析测试接受（在 R-19 里验）。
- **依赖**：R-16、R-18 已合入 Agent24 main 并打了 SDK tag。**大小**：M 到 L（搬过来的逻辑约 250 行，加测试）。

#### R-19 🔀 ⬆ 随包 Sin90 升到 0.12.0，桌面改调 Sin90
- **目标**：产品里的简报走 Sin90 自己的路由，提醒走清单声明。
- **文件**：`apps/desktop/scripts/sin90-pin.json`（版本和两个 sha256）；`desk/main/sin90-write.ts:307`（今天调 `/api/v1/briefings/generate`）；`desk/main/backend-proxy.ts`（放行表里的 briefings 路径，行号未核实）；`desk/renderer/pages/sin90/BriefingCard.tsx`（进度轮询的地址）；`d/module_notify.rs`（删 R-16 留的 `sin90` 回退）。
- **做法**：桌面改调 `/api/v1/sin90/briefings/generate`（请求体只带 `date`）和 `/api/v1/sin90/briefings/progress`。超时沿用 `BRIEFING_GENERATE_TIMEOUT_MS`。
- **验收**：`sin90-write.test.ts`、`BriefingCard.test.tsx` 更新后通过；**升级用例**见第 6 节 U-3；签名包实测：点「生成简报」出结果，定一个一分钟后的提醒能弹通知。
- **依赖**：S-01 已发布。**大小**：S。**涉及**：桌面、Rust（几行）、跨仓库。

#### R-20 ⚙ 删除内核里的简报
- **目标**：`briefing.rs` 和它的路由、策略、契约全部删除。
- **文件**：删 `d/briefing.rs`（1224 行，非测试约 578 行）；`d/main.rs:17`；`d/server.rs:279–283`；`d/capabilities/route_policy.rs:217–223`；`d/capabilities/operations.rs:73`、`:170`、`:244`（`BriefingGenerate`）；`protocol/openapi.yaml:5794–5900` 左右的 `/briefings/generate`、`/briefings/progress` 和 `briefings` 标签；`protocol/tui-coverage-exemptions.yaml` 里对应项（有无未核实）；`crates/agent24-attach/src/attached.rs:97`（保留字表里的 `"briefings"`，留着，防止附着模块占用这个名字）。
- **做法**：纯删除。能力令牌里已签发的 `briefing.generate` 操作名：解析时遇到未知操作名的行为未核实，写码方先看 `operations.rs:244` 一带的反向映射，若未知名会导致令牌整体失效，就保留这个枚举值并标「已停用」。
- **验收**：`cargo test -p agent24d`；`grep -rn "briefing" rust/apps/agent24d/src` 只剩保留字相关；`node scripts/check-kernel-module-ids.mjs` 的 `sin90` 计数下降；`node scripts/tui-coverage.mjs`。
- **依赖**：R-19 已随一个版本发出去（留一个版本的回退余地）。**大小**：L（全是删除，净新增约 0）。**涉及**：Rust、契约。

#### R-21 预装与预热不靠名单
- **目标**：哪些领域包是随包的、按什么顺序预热，由安装包里的内容决定。
- **对应**：标准 5.2 第 3 条；演进第六节第 4 步「预装这种待遇写进清单，由签名把关」。
- **文件**：`d/late_adopt.rs:40`（`BUNDLED_NAMES`）及使用点 `:258`、`:270`、`:366`、`:898`、`:934`；`d/bundled_install.rs:36`、`:186`；`d/capabilities/first_party.rs:396`；`d/component_activation.rs:29`（`WARMUP_ORDER`）。
- **做法**：随包的包 = 安装包资源目录下实际存在、且签名校验为第一方的包；启动时枚举一次得到集合，替换名单的所有使用点。预热顺序改成清单里的可选整数 `warmup_priority`（内核先认识这个字段；没有就按名字排序，结果对现在只有 Sin90 和 Documents 的情况不变）。`email`、`forms` 这两个不存在的名字随之消失。
- **不做**：不改签名校验本身；不改安装流程。
- **验收**：`d/late_adopt.rs`、`d/bundled_install.rs` 的现有测试全绿（测试里的名单换成临时目录里的夹具包）；新增 `a_package_outside_the_bundle_cannot_be_bundled_installed`；`grep -n "BUNDLED_NAMES\|WARMUP_ORDER" -r rust` 无结果。
- **依赖**：无。**大小**：M。**涉及**：Rust。**⬆**：见第 6 节 U-4（升级后随包模块仍被认领）。

#### R-22 ⚙ 同意来源不靠名单，契约里的模块名枚举去掉
- **目标**：`BUNDLED_OS_MODULES` 删除；`openapi.yaml` 里的 `[sin90, documents, email, forms]` 枚举去掉。
- **文件**：`d/kernel_consent.rs:19`、`:38`；`d/kernel_consent_routes.rs:332`；`protocol/openapi.yaml:1260`、`:1314`（改成带格式约束的字符串）；桌面和契约测试里由枚举生成的类型（位置未核实）。
- **做法**：`kernel_consent_routes.rs:332` 判断「来源是随包」改用 R-21 的集合。
- **验收**：`cargo test -p agent24d kernel_consent`；契约测试；`grep -n "BUNDLED_OS_MODULES" -r rust` 无结果。
- **依赖**：R-21。**大小**：S。**涉及**：Rust、契约。

#### R-23 Documents 特例清点（只出清单）
- **目标**：把内核里针对 `documents` 的每一处特例列成表，逐处写明改成清单里的什么声明。
- **文件**：只读 `d/domain.rs:501`、`:595`、`:604`，`d/first_party_reads.rs:29`，`d/component_manifest.rs`（2 处），`d/component_routes.rs`（3 处），`d/component_routes/documents_catalog.rs`，`d/kernel_consent.rs`，`d/late_adopt.rs`，`d/component_activation.rs`。产出一份 `docs/architecture/DOCUMENTS-SPECIAL-CASES.md`。
- **做法**：以 R-01 的脚本输出为底，逐处标：是什么待遇、能不能改成清单字段、要不要 Documents 仓库（或 `rust/apps/agent24-documents`）配合。和 David 对一次。
- **验收**：表里的处数与 `node scripts/check-kernel-module-ids.mjs` 对 `documents` 的计数一致。
- **依赖**：R-01。**大小**：S（文档）。**涉及**：文档。

#### R-24 Documents 特例按清单改（拆两片）
- **目标**：R-23 表里的每一处消掉。
- **文件**：同 R-23。具体拆法等 R-23 的表出来再定：预计 R-24a 是「免校验 digest、从安装包装入」这一类（`domain.rs:501`、`:595`、`:604`），R-24b 是「第一方只读路由」这一类（`first_party_reads.rs`、`documents_catalog.rs`）。
- **验收**：`documents` 计数为 0；Documents 的现有验收脚本 `scripts/doc1-r6-accept.sh` 通过。
- **依赖**：R-21、R-23。**大小**：L（两片各 M，未核实）。**涉及**：Rust，可能跨 Documents。

#### R-25 Hyphae 字面量收敛
- **目标**：内核里 17 处 `"hyphae"` 字面量收成一处，来源是 Hyphae 的锁。
- **文件**：R-01 脚本列出的 8 个文件（其中 `d/component_routes.rs:670`、`:676` 已核实，其余未逐处核实）；`crates/agent24-comm/hyphae.lock.json` 的 `id`。
- **做法**：在 `agent24-comm` 导出一个从锁读出来的组件 id，内核各处引用它。这是把名字收到锁里，不是去掉 Hyphae 的专用代码；Hyphae 的专用安装和路由仍在，按假设 A1 之外另算欠账，写进文档。
- **验收**：`hyphae` 计数为 0；`cargo test -p agent24d comm`。
- **依赖**：R-01。**大小**：M。**涉及**：Rust。

#### R-26 模块名检查转为拦截
- **目标**：CI 里这条检查开始拦截。
- **文件**：`.github/workflows/ci.yml`（给 R-01 那一步加 `--enforce`）；`scripts/check-kernel-module-ids.mjs`（允许表只留 `idoris`）。
- **验收**：在分支上故意加一个 `"sin90"` 字面量，CI 这一步失败；去掉后通过。
- **依赖**：R-17、R-20、R-22、R-24、R-25、R-47。**大小**：S。**涉及**：脚本、CI。

### 第四组：对话历史进内核

#### R-27 ⚙ 会话消息只读接口
- **目标**：给一个会话 id，内核能按时间顺序给出它的全部消息。
- **对应**：标准第 6 节第 2 条；演进第六节第 1 步。
- **文件**：`d/runs.rs:216`（`get_session` 旁边加 `get_session_messages`）；`d/server.rs:530` 附近加 `/api/v1/sessions/{id}/messages`；`d/capabilities/route_policy.rs`；`protocol/openapi.yaml:1684` 附近；CLI 的 `Session` 命令（`cli/main.rs:155`，加 `messages <id>`）。
- **做法**：取该会话的全部运行（按 `created_at`），逐个 `list_run_messages`，去掉系统消息和工具消息的正文（只留工具名和状态），每条带 `run_id`。分页用 `before` 加 `limit`。
- **不做**：不做搜索；不做写入。
- **验收**：`session_messages_are_ordered_across_runs`、`system_messages_are_not_returned`；`agent24 session messages <id>`。
- **依赖**：无。**大小**：S。**涉及**：Rust、契约。

#### R-28 ⚙ 主对话落库
- **目标**：`POST /api/v1/chat` 的每一轮在内核里留下会话、运行、消息三样记录。
- **对应**：演进第六节第 1 步；第一节结论 4。
- **文件**：`d/routes.rs:567` 起的 `post_chat`（约 400 行，`session_id` 的处理在 `:669` 一带）；`crates/agent24-store/src/repo.rs:1197`（`append_run_message`）；`crates/agent24-protocol/src/types.rs:408`（`Session`）；`protocol/openapi.yaml` 的 chat 请求体。
- **做法**：PR 开头附半页说明，定三件事并照做：（1）对话带的 `chat_*` id 直接作为 `sessions.id` 建一行，`channel` 记 `desktop`（`sessions.id` 有没有格式约束未核实，有就建映射表）；（2）每轮写一条 `runs`（状态、用量、起止时间）和两条 `run_messages`（本轮用户消息、助手回复），失败的轮也写；（3）客户端带上来的历史消息不重复写，只写最新一轮。请求体加可选 `persist`，缺省为真；起标题用的那次调用（`desk/renderer/pages/chat/title.ts:84`，不带 `session_id`）不落库。
- **不做**：不改桌面；不让内核自己拼历史（仍由客户端带）；流式路径若是另一段代码（未核实）同样处理，放不下就拆 R-28b。
- **验收**：`a_chat_turn_with_a_session_is_stored_as_a_run_with_two_messages`、`a_titling_call_without_session_is_not_stored`；`agent24 chat --session chat_x "你好"` 后 `agent24 session messages chat_x` 有两条；`agent24 run export <该 run>` 有消息。
- **依赖**：R-27。**大小**：M。**涉及**：Rust、契约。

#### R-29 ⚙ 会话改名与归档
- **目标**：标题和归档状态在内核里，可以经接口改。
- **文件**：`d/runs.rs`（加 `patch_session`）；`d/server.rs:530`；迁移（`sessions` 加 `archived_at`）；`protocol/openapi.yaml:1684`；CLI `session rename`、`session archive`。
- **不做**：分组和未读留在桌面，是显示状态。
- **验收**：`session_title_and_archive_can_be_patched`。
- **依赖**：无。**大小**：S。**涉及**：Rust、契约。

#### R-30 ⚙ ⬆ 导入已有的桌面对话
- **目标**：`chat-history/*.json` 里的旧对话一次性进内核。
- **文件**：新增 `d/session_import.rs` 和 `POST /api/v1/sessions/import`；`crates/agent24-memory/src/session_log.rs:232`（已有 `session.imported` 事件种类，可复用其语义，是否能直接复用代码未核实）；桌面 `desk/main/chat-history.ts:251`（`createChatHistoryStore`）旁新增 `desk/main/chat-history-upload.ts`；CLI `session import <文件>`。
- **做法**：接口收一条桌面格式的记录（`format: agent24.desktop.chat-history`、`version: 3`，定义在 `desk/shared/chat-history.ts:15–16`），建会话，每一对问答建一条运行（状态记完成，`ended_at` 用消息时间；有 `run_id` 且内核里已有这条运行的，只补挂会话不重复建）。按会话 id 幂等：已导入的返回「已存在」。桌面启动时扫目录，没上交过的逐个上交，成功后在本地记一个标记文件；原文件不删。
- **不做**：不导入版本 1、2 的文件（桌面今天也不读）；不删本地文件。
- **验收**：`importing_twice_is_idempotent`、`an_imported_conversation_reads_back_through_session_messages`；升级用例 U-1。
- **依赖**：R-28、R-29。**大小**：M。**涉及**：Rust、桌面、契约。

#### R-31 ⬆ 桌面对话改读内核（拆两片）
- **目标**：桌面的对话列表和消息以内核为准，本地只留显示状态。
- **文件**：`desk/main/chat-history.ts`（630 行）；`desk/shared/chat-history.ts`；`desk/main/ipc/index.ts`、`desk/main/preload.ts`（对话相关的通道）；`desk/renderer/pages/Chat.tsx`（读取处）；使用 `chat-history` 的其余 9 个主进程文件（`schedule-conversations.ts`、`knowledge-entry-*.ts`、`assistant-approvals.ts`、`knowledge-view.ts`、`knowledge-pending.ts`、`public-web-search.ts`）。
- **做法**：R-31a 只加对账，不改行为：桌面打开对话时同时从内核读一份，与本地逐条比，不一致只写日志和一个计数（设置页的诊断里能看到）。R-31b 切换：列表读 `GET /sessions`，消息读 `GET /sessions/{id}/messages`，保存消息正文的写路径删除；本地文件缩成 `{分组, 未读, 待确认标记, 标题来源}`，格式升到版本 4；旧版本 3 文件保留不删，改名加 `.imported` 后缀。
- **拆不小的原因**：R-31b 要同时改读路径和停写，分开会出现两份互相覆盖。
- **验收**：R-31a：对一个导入过的资料目录，对账计数为 0。R-31b：`chat-history.test.ts` 更新；手工把 `chat-history/` 整个移走后重开桌面，对话列表和内容都在（演进第六节第 1 步的完成标志）；截图；升级用例 U-1、U-2。
- **依赖**：R-30。**大小**：L（a 是 S，b 是 L）。**涉及**：桌面。

#### R-32 CLI 对话与桌面是同一份
- **目标**：`agent24 chat --session <id>` 的对话出现在桌面的列表里。
- **文件**：`cli/main.rs:55–80`（`Chat` 已有 `--session`）；不带 `--session` 时的行为（今天是否新建会话未核实）。
- **做法**：不带 `--session` 时新建一个 `chat_*` 会话并打印 id；`channel` 记 `cli`。桌面列表不过滤 `channel`。
- **验收**：`agent24 chat "你好"` 后 `agent24 session list` 多一条；R-31b 之后桌面能看到。
- **依赖**：R-28。**大小**：S。**涉及**：Rust。

#### R-33 定时任务的对话归属用内核会话
- **目标**：定时运行归到哪个对话，由内核的会话决定，桌面不再自己记。
- **文件**：`desk/main/schedule-conversations.ts`（322 行）；`ScheduleAction::AgentRun.session_id`（`types.rs:934`，已有）。
- **做法**：定时任务没写 `session_id` 时，内核为它建一个固定会话（每个定时任务一个），之后每次触发都挂在这个会话下。桌面这份文件删到只剩未读标记的更新。
- **验收**：不开桌面跑三次定时任务，再开桌面，三次运行都在同一个对话里。
- **依赖**：R-31b。**大小**：M。**涉及**：Rust、桌面。

### 第五组：知识库绑定进内核（David 的线，先对一次）

#### R-34 设计片：知识库宿主改为内核
- **目标**：一份 ADR 修订，推翻两条旧决定：「凭据只在内核进程内存里」「绑定属于写入它的宿主」（`d/knowledge_routes.rs:1–36` 的文件头，10-24、10-25 定的）。
- **做法**：写清：绑定、开关持久化在哪张表；凭据放哪里（建议系统钥匙串，由内核读写；内核今天是否已有钥匙串访问未核实）；定时和入站运行用哪条绑定；桌面降为调接口的外壳后，`docs/knowledge/CONTRACT-*` 四份契约哪几份作废。一轮评审即冻结。
- **依赖**：无。**大小**：S（文档）。

#### R-35 ⚙ 内核持久化绑定与开关
- **文件**：`d/knowledge_routes.rs`（586 行）；`crates/agent24-knowledge/src/host/mod.rs`；迁移新增 `knowledge_bindings`；`protocol/openapi.yaml`（今天知识库宿主接口是私有的，不在契约里，本片把新的绑定接口写进去）。
- **做法**：按 R-34。旧的宿主重放接口保留并继续可用（桌面还没改）。
- **验收**：`a_binding_survives_a_daemon_restart`。
- **依赖**：R-34。**大小**：M。

#### R-36 ⬆ 凭据由内核保管
- **文件**：同 R-35，加凭据存取模块。
- **验收**：`the_credential_never_appears_in_a_response_or_a_log_line`（现有同类测试沿用）；重启内核后不经桌面能检索。升级用例 U-5。
- **依赖**：R-35。**大小**：M。

#### R-37 ⚙ `agent24 knowledge` 命令，定时和入站运行可用知识库
- **文件**：新增 `cli/knowledge.rs`；`cli/main.rs:53`（`Command` 加 `Knowledge`）；`crates/agent24-agent/src/run_manager/start.rs`（`RunCreate.knowledge_binding_id` 今天只许激活它的宿主使用，放开为内核自有绑定）。
- **验收**：演进第六节第 1 步的完成标志后半：不开桌面，`agent24 knowledge search "…"` 有结果；一条定时运行的轨迹里出现知识库工具调用。
- **依赖**：R-36。**大小**：M。

#### R-38 ⬆ 桌面知识库改为调接口
- **文件**：`desk/main/knowledge-host.ts`（617 行）、`knowledge-settings.ts`、`knowledge-logins.ts`（后两个的内容未核实）。
- **做法**：启动时把桌面已有的绑定、开关、凭据一次性交给内核（幂等），之后只调接口，不再重放。旧的宿主重放接口在下一片删除（不单列，合进 R-47 那一版的清理）。
- **验收**：升级用例 U-5；`knowledge-host.test.ts` 更新。
- **依赖**：R-36。**大小**：M。**涉及**：桌面。

### 第六组：桌面里的业务下沉

#### R-39 ⚙ 知识条目提炼改成内核里的一次技能运行
- **目标**：CLI 能发起「从对话提炼知识条目」并提交。
- **对应**：演进第六节第 2 步。
- **文件**：`skills/knowledge-entry/SKILL.md`（已是技能格式，带 `evals`）；`desk/main/knowledge-entry-skill.ts`（127 行，今天把提示词编译进桌面）、`knowledge-entry-extract.ts`（159 行）、`knowledge-entry-submit.ts`（306 行）；`d/knowledge_tools.rs`（365 行，是否已有「提交条目」工具未核实）。
- **做法**：`knowledge-entry` 作为内置技能随内核装入技能库（走 R-11 的入口，来源记 `module`，包名记内核自身，或单列 `builtin`，由写码方选小的）。提炼 = 一次带这个技能的运行，输入是会话 id（内核自己读消息，R-27），进模型前过 R-07 的脱敏。提交 = 知识库工具调用，走审批。CLI：`agent24 knowledge extract --session <id>`。
- **不做**：不改桌面（R-40）；候选条目的本地暂存（`knowledge-candidate-store.ts`）先不动。
- **验收**：`agent24 knowledge extract --session <id>` 产出一条待提交的条目；轨迹里看得到技能版本；`skills/knowledge-entry/evals` 的现有用例通过。
- **依赖**：R-07、R-11、R-27、R-37。**大小**：M 到 L。**涉及**：Rust、契约。

#### R-40 桌面删掉提炼实现
- **文件**：删 `desk/main/knowledge-entry-extract.ts`、`knowledge-entry-skill.ts`、`knowledge-entry-redact.ts`（1098 行）及测试；`knowledge-entry-ipc.ts`、`knowledge-entry-draft.ts`、`knowledge-entry-admission.ts` 改为调 R-39 的接口。
- **验收**：演进第六节第 2 步的完成标志：`grep -rn "knowledge-entry/SKILL" apps/desktop/src/main` 无结果，桌面主进程里搜不到那段提示词；桌面上点「提炼」仍能用（截图）。
- **依赖**：R-39 已随一个版本发出。**大小**：L（主要是删除）。**涉及**：桌面。

#### R-41 联网搜索与行情做成工具
- **文件**：`desk/main/public-web-search.ts`（137 行，在桌面主进程执行本机的 agent-reach）、`desk/main/spot-quote.ts`（72 行）、`desk/main/reply-export.ts`（引用方）。
- **做法**：做成一个随包的 MCP server 配置（能力 id 自动是 `mcp-<名字>`），内核经现有的 MCP 监管启动（`d/mcp.rs`）。桌面里的两份实现改为发起一次带工具的运行，然后删除。随包的 MCP 配置怎么和用户的 `~/.agent24/mcp.json` 并存未核实，写码前先看 `d/mcp.rs` 的加载处；若要改加载规则，先停下报告。
- **验收**：定时运行里能调到联网搜索工具；桌面主进程里搜不到 `agent-reach` 的调用。
- **依赖**：无。**大小**：M。**涉及**：Rust、桌面。

#### R-42 翻译导出与 Office 引擎归 Documents
- **文件**：`desk/main/translation-export.ts`（130 行）、`desk/main/ipc/translation-export.ts`、`desk/main/office-engine.ts`（279 行，下载 LibreOffice）。
- **做法**：翻译导出改成 Documents 模块的一个工具；Office 引擎的下载改走 R-43 的通用组件安装。和 David 对过再写。
- **依赖**：R-43。**大小**：L（未核实，可能要拆）。**涉及**：桌面、Rust、可能跨 Documents。

### 第七组：桌面托管的模块交给内核

#### R-43 ⚙ 通用的组件安装、启动、停止
- **目标**：任何有组件锁的常驻模块，内核都能按锁下载、校验、启动、停止，CLI 能操作。
- **对应**：标准 5.2 第 4 条；演进第六节第 3 步。
- **文件**：`crates/agent24-components/src/{download,install,integrity,lock,sign,state,storage}.rs`（通用件已有）；`d/hyphae_install.rs:139`、`:173`（专用安装，作为样板）；`d/component_routes.rs`（1540 行；`DESKTOP_OWNED` 在 `:47`）；`d/component_activation.rs`；`protocol/openapi.yaml:608–700`；`cli/main.rs:1741`（`ComponentsAction` 只有 `List`）。
- **做法**：PR 开头附半页说明。新增 `POST /components/{id}/install`、`/start`、`/stop`，只对「有锁、形态是常驻」的组件有效；进程监管复用内核已有的那一套（不复用 `agent24-sidecar-host`，演进第六节末尾的意见）。Hyphae 和 iDoris 的专用路径本片不动。
- **不做**：不迁移任何现有模块到新接口；不做带界面的窗口承载（那是桌面的事）。
- **验收**：用测试夹具里的一个假组件（本机文件源的锁）跑通 `install → start → ready → stop`；`agent24 components start <id>`。
- **拆不小的原因**：三个动作共用一套状态机，分开合入会出现能装不能起的半截接口。
- **依赖**：无。**大小**：L。**涉及**：Rust、契约。

#### R-44 ⬆ 方舟交给内核（拆两片）
- **文件**：`desk/main/ark/ark-component.ts`（476）、`ark-download.ts`（204）、`ark-manifest.ts`（173，运行时和资料包的地址与 sha256）、`ark-report.ts`（136）；新增 `crates/…/ark.lock.json`（放哪个 crate 由写码方按分层选）。
- **做法**：R-44a 内核侧：方舟的锁（运行时 kiwix-serve 是锁里的资产；资料包是「可选内容」，锁格式今天是否能表达多个可选资产未核实，不能就在锁里加一个可选的 `content` 段，内核先认识它）；`install`、`start` 经 R-43。R-44b 桌面侧：四个文件改成只调接口、只开窗口，删掉下载和固定版本；`DESKTOP_OWNED` 去掉 `ark`。
- **验收**：演进第六节第 3 步的完成标志之一：不开桌面，`agent24 components install ark && agent24 components start ark` 到就绪。升级用例 U-6（已下载的资料包不重下）。
- **依赖**：R-43。**大小**：L。**涉及**：Rust、桌面。

#### R-45 ⬆ WeKnora Lite 交给内核
- **文件**：`desk/main/weknora-lite-component.ts`（505）、`weknora-lite-host.ts`（333）、`weknora-lite-pin.ts`（54）。
- **做法**：同 R-44 的两步。David 的线。
- **依赖**：R-43、R-38。**大小**：L。

#### R-46 ⬆ Open Design 交给内核（拆两片）
- **文件**：`desk/main/open-design-component.ts`（1288）、`open-design-sidecar.ts`（518）、`sidecar-manager.ts`（402）、`sidecar-contract.ts`、`desk/shared/open-design.pin.json`。
- **做法**：R-46a 内核侧的锁、安装、启动；R-46b 桌面侧改为只承载界面并删除托管代码。Open Design 回调内核用的 ACP 桥（`cli/acp.rs`）不动。
- **拆不小的原因**：这是三个里最大的一个，桌面侧 2200 行托管代码要一次换掉，否则两边同时管一个进程。
- **依赖**：R-43、R-44（先拿方舟练手）。**大小**：L。

#### R-47 ⚙ 删除 `DESKTOP_OWNED` 与桌面上报接口
- **文件**：`d/component_routes.rs:47`、`:1444`、`:1496`；`protocol/openapi.yaml:646`（`reportComponentState`）；桌面上报的调用方（`ark-report.ts` 等）；R-38 留下的旧知识库宿主重放接口。
- **验收**：演进第六节第 3 步的完成标志：`grep -rn "DESKTOP_OWNED" rust` 无结果；`desk/shared/open-design.pin.json`、`weknora-lite-pin.ts`、`ark-manifest.ts` 三个文件不存在。
- **依赖**：R-44、R-45、R-46。**大小**：S。

### 第八组：CLI 对齐

#### R-48 `planned-tui-2` 三十项补齐（拆三片）
- **文件**：`protocol/tui-coverage-exemptions.yaml`（190 行，60 项：7 纯视觉、30 `planned-tui-2`、23 `planned-tui-3`）；`cli/` 下对应的命令文件。
- **做法**：按接口的标签分三片，每片约十项，每项一个子命令加一条冒烟测试，同片从豁免表删掉。
- **验收**：每片合入后 `node scripts/tui-coverage.mjs` 的豁免数减少对应的数目。
- **依赖**：无（可以随时插空派）。**大小**：三片各 M。

#### R-49 `planned-tui-3` 二十三项：领域命令走通用入口
- **文件**：`cli/module_tools.rs`（已存在，能力未核实）；豁免表。
- **做法**：Sin90 和 Documents 的领域操作不逐个写子命令，用一个通用的 `agent24 os call <模块> <操作> [--json 入参]`，覆盖判定脚本 `scripts/tui-coverage.mjs` 认这个通用入口（要改脚本的判定规则，改前先报告）。
- **验收**：演进第六节第 6 步的完成标志：豁免只剩七个纯视觉项。
- **依赖**：R-48。**大小**：M。

## 4. 执行顺序与并行批次

同一批里的片不碰同一批文件，可以同时派。带 ⚙ 的同批最多两片，按写的顺序先后合。

| 批 | 片 | 说明 |
|---|---|---|
| **1（今天派）** | R-01、R-02、R-03、R-04⚙ | 全是 S，纯新增或只放宽，不改现有行为 |
| 2 | R-05⚙、R-27⚙、R-09、R-16、R-07a、R-23（文档）、R-34（文档） | R-05 先合，R-27 后合 |
| 3 | R-10⚙、R-28⚙、R-06、R-12、R-18、R-21、R-07b、R-48a | R-18 和 R-16 都改清单结构，所以错开一批；R-18 合后打 SDK tag。R-12 和 R-11 都改 `agent24-skill/src/lib.rs`，所以 R-12 在这批、R-11 在下一批 |
| 4 | R-29⚙、R-22⚙、R-11、R-17、R-32、**S-01🔀**、R-35⚙ | 本批 ⚙ 三片，R-35 放最后合 |
| 5 | R-08⚙、R-30⚙⬆、R-13、R-15、**R-19🔀⬆**、R-36⬆、R-41、R-43⚙ | R-43 的 ⚙ 排在 R-08、R-30 之后合 |
| 6 | R-14⚙、R-37⚙、R-31a、R-24a、R-25、R-44a、R-48b | |
| 7 | R-20⚙、R-39⚙、R-31b⬆、R-38⬆、R-24b、R-44b⬆、R-48c | R-20 要等 R-19 已随版本发出 |
| 8 | R-33、R-40、R-45⬆、R-46a、R-49 | |
| 9 | R-46b⬆、R-42、R-47⚙、R-26 | 本批内有先后：R-46b → R-47 → R-26 |

同批内需要留意的共用文件：`d/server.rs`、`d/capabilities/route_policy.rs`、`d/main.rs` 的 `mod` 列表。它们每片只加一两行，冲突是相邻行，后合的 rebase 即可；不要为此把片串行化。

## 5. 跨仓库的片

| 片 | Agent24 这边 | 另一个仓库 | 先后 |
|---|---|---|---|
| R-16 → S-01 → R-19 | R-16：内核认识清单字段 `notifies`，保留 `sin90` 回退。R-19：升随包版本，删回退 | Sin90 0.12.0 清单加 `notifies` | 内核先（清单 `deny_unknown_fields`，顺序反了旧内核会拒绝新 Sin90） |
| R-18 → S-01 → R-19 → R-20 | R-18：`_a24/net/fetch` 回调，打 `agent24-os-sdk-v0.3.0`。R-19：桌面改调 Sin90 路由。R-20：删 `briefing.rs` | Sin90 0.12.0：自己取稿，加进度接口，清单加 `net` 和 `requires_apis` | 内核回调 → SDK tag → Sin90 发版 → 升随包版本 → 隔一个版本再删内核里的简报 |
| R-17 | 播报按 `speech-out` 能力找提供者，暂留 `agentear` 回退 | AgentEar 握手声明 `speech-out`（今天有没有未核实） | 若 AgentEar 已声明则不跨仓库 |
| R-24、R-42 | Documents 特例改清单声明；翻译导出归 Documents | `rust/apps/agent24-documents` 在本仓库内；Documents 若另有仓库则未核实 | 等 R-23 的表 |

**过渡期怎么保证随包的 Sin90 和内核对得上：**

1. Sin90 是随安装包带的，版本由 `apps/desktop/scripts/sin90-pin.json` 固定。内核和 Sin90 的配对只在 R-19 这一个 PR 里变，R-19 合入前主干一直是「新内核配 Sin90 0.11」，靠 R-16 留的回退和内核里还在的 `briefing.rs` 正常工作。
2. Sin90 0.12.0 对旧内核向下兼容：带 `items` 的旧请求体照旧接受；联网句柄不在时返回 `feed_unavailable`。但旧内核会因为清单里的 `net` 和 `notifies` 拒绝挂载 0.12.0，所以 **0.12.0 不能被旧版 Agent24 装上**。Sin90 的发布说明里写明「需要 Agent24 ≥ 发 R-19 的那个版本」。
3. R-19 所在的版本发出去之后，内核里的 `briefing.rs` 再留一个版本（R-20 放下一个版本），期间桌面已经不调它，只是万一要回退随包版本时还有路可走。
4. R-19 的验收必须包含「从上一版升级」：升级后 `agent24 os list` 显示 sin90 是 0.12.0（历史上出过服务模式下随包 Sin90 不升级的问题，#1922）。

## 6. 有数据迁移或升级风险的片，及升级验收用例

这些片的验收都要用**签名包、从上一个正式版升级**来做，不能只用全新安装。

| 用例 | 涉及的片 | 要点 |
|---|---|---|
| **U-1 旧对话都在** | R-30、R-31b | 上一版里建 3 个对话（一个普通、一个带知识库的一轮、一个定时任务产生的），升级。打开桌面：3 个对话的标题、顺序、每条消息都在；`agent24 session list` 也是这 3 个；本地 `chat-history/` 里旧文件还在（改名带 `.imported`）。再启动一次不重复导入 |
| **U-2 删掉本地目录仍能用** | R-31b | 升级并启动一次后，退出桌面，把 `chat-history/` 整个移走，再开：对话全在，只丢分组和未读 |
| **U-3 Sin90 跟着升** | R-19 | 上一版里定一个提醒、生成过一次简报。升级后：`agent24 os list` 显示 sin90 0.12.0；旧提醒到点仍弹通知；点「生成简报」成功；旧简报还在 |
| **U-4 随包模块仍被认领** | R-21、R-22 | 升级后 Sin90 和 Documents 都是就绪状态，没有重新弹同意卡；`agent24 os list` 的来源一栏仍是随包 |
| **U-5 知识库不用重新登录** | R-36、R-38 | 上一版里连好一个知识库并打开开关。升级后不做任何操作：桌面里知识库是已连接；退出桌面后 `agent24 knowledge search` 有结果；内核日志和任何接口响应里搜不到凭据 |
| **U-6 已下载的大文件不重下** | R-44b、R-45、R-46b | 上一版里装好方舟和一个资料包（或 Open Design、WeKnora Lite）。升级后内核把已有文件校验后认领，不重新下载；模块能启动到就绪 |

没有迁移风险但改了库结构的片（R-02、R-08、R-13、R-29、R-35）：只加表加列，旧版本的库升级后跑一次全量 `cargo test -p agent24-store` 的迁移测试即可。

## 7. 每一处不合规由哪几片消除

| # | 不合规 | 消除它的片 | 最终可验证的标志 |
|---|---|---|---|
| 1 | 桌面托管模块 | R-43、R-44、R-45、R-46、R-47 | `DESKTOP_OWNED` 清空并删除；不开桌面，`agent24 components` 能把方舟启动到就绪；桌面的三份固定版本文件删除 |
| 2 | 桌面持有业务数据 | 对话：R-27、R-28、R-29、R-30、R-31、R-32、R-33。知识库：R-34 到 R-38 | 删掉桌面的 `chat-history/` 目录后，桌面仍列得出全部对话；`agent24 chat` 的对话出现在桌面；有 `agent24 knowledge` 命令，定时运行能检索到知识库 |
| 3 | 桌面实现业务 | R-07、R-39、R-40、R-41、R-42 | CLI 能发起提炼并提交条目；桌面主进程里搜不到那段提示词；联网搜索等功能在定时运行里可用 |
| 4 | 内核按名字认识模块 | R-01、R-16、R-17、R-18、S-01、R-19、R-20、R-21、R-22、R-23、R-24、R-25、R-26 | CI 检查拦截：`rust/apps/agent24d/src` 非测试代码里搜不到模块 id 字面量（按假设 A1 只允许 `idoris`）；`openapi.yaml` 里的模块名枚举去掉；`BUNDLED_NAMES` 删除 |
| 5 | 清单和锁不止一套 | R-44、R-45、R-46、R-47（顺带消掉桌面的三种格式）；不另立片 | 清单与锁的格式从六种降到三种（组件锁、领域包清单、`mcp.json`），技能清单另算 |
| 6 | CLI 未对齐 | 每片带 ⚙ 的都同片补 CLI；R-48、R-49 补存量 | `node scripts/tui-coverage.mjs` 的豁免只剩七个纯视觉项 |
| 7 | 能力 id 名单写死 | R-03、R-09 | `grep -rn "REGISTERED_CAPABILITIES\|REGISTERED_PROVIDERS" rust` 无结果；新增一个带 `provides` 的领域包，内核代码零改动，它的能力 id 能写进技能的 `requires` 并通过运行前的依赖解析 |

作者拍板的事项落在哪里：轨迹脱敏与按技能同意 → R-07、R-08；采纳 / 修改 / 退回 → R-05、R-06；无人在场的草稿与两次提示 → R-12、R-13、R-14；简报搬回 Sin90 → R-18、S-01、R-19、R-20；提醒通用化 → R-16、R-17、R-19。

## 8. 总表

| 片 | 目标 | 大小 | 依赖 | 批 |
|---|---|---|---|---|
| R-01 | 模块名检查脚本，只报告 | S | — | 1 |
| R-02 | 结果标签存储 | S | — | 1 |
| R-03 | 能力 id 按形状准入 | S | — | 1 |
| R-04 ⚙ | 轨迹导出第一版 | S | — | 1 |
| R-05 ⚙ | 结果标签接口与 CLI | M | R-02、R-04 | 2 |
| R-06 | 桌面采纳 / 修改 / 退回 | S | R-05 | 3 |
| R-07a | 脱敏规则进内核（一） | M–L | — | 2 |
| R-07b | 脱敏规则进内核（二），与 TS 对账 | M–L | R-07a | 3 |
| R-08 ⚙ | 轨迹脱敏导出，按技能同意 | M | R-05、R-07 | 5 |
| R-09 | 能力名单由清单生成 | M | R-03 | 2 |
| R-10 ⚙ | 定时任务可带技能 | M | — | 3 |
| R-11 | 模块附带技能入口 | M | — | 4 |
| R-12 | 技能声明交付，工具声明副作用 | M | — | 3 |
| R-13 | 无人在场草稿与两次提示（内核） | M | R-10、R-12 | 5 |
| R-14 ⚙ | 草稿收件箱展示 | M | R-13 | 6 |
| R-15 | 隐式结果信号 | S | R-05、R-12 | 5 |
| R-16 | 模块事件触发通知 | M | — | 2 |
| R-17 | 播报按能力找提供者 | S | R-16 | 4 |
| R-18 | 内核回调：联网取数 | M | — | 3 |
| S-01 🔀 | Sin90 0.12.0 | M–L | R-16、R-18 | 4 |
| R-19 🔀⬆ | 升随包 Sin90，桌面改调 | S | S-01 | 5 |
| R-20 ⚙ | 删内核简报 | L（删除） | R-19 已发版 | 7 |
| R-21 ⬆ | 预装与预热不靠名单 | M | — | 3 |
| R-22 ⚙ | 同意来源不靠名单，去契约枚举 | S | R-21 | 4 |
| R-23 | Documents 特例清点（文档） | S | R-01 | 2 |
| R-24a/b | Documents 特例按清单改 | L | R-21、R-23 | 6、7 |
| R-25 | Hyphae 字面量收敛 | M | R-01 | 6 |
| R-26 | 模块名检查转拦截 | S | R-17、R-20、R-22、R-24、R-25、R-47 | 9 |
| R-27 ⚙ | 会话消息只读接口 | S | — | 2 |
| R-28 ⚙ | 主对话落库 | M | R-27 | 3 |
| R-29 ⚙ | 会话改名与归档 | S | — | 4 |
| R-30 ⚙⬆ | 导入桌面旧对话 | M | R-28、R-29 | 5 |
| R-31a | 桌面对话对账，只报告 | S | R-30 | 6 |
| R-31b ⬆ | 桌面对话改读内核 | L | R-31a | 7 |
| R-32 | CLI 对话与桌面同一份 | S | R-28 | 4 |
| R-33 | 定时任务对话归属用内核会话 | M | R-31b | 8 |
| R-34 | 知识库宿主改内核（设计） | S | — | 2 |
| R-35 ⚙ | 内核持久化绑定与开关 | M | R-34 | 4 |
| R-36 ⬆ | 凭据由内核保管 | M | R-35 | 5 |
| R-37 ⚙ | `agent24 knowledge`，定时运行可用 | M | R-36 | 6 |
| R-38 ⬆ | 桌面知识库改调接口 | M | R-36 | 7 |
| R-39 ⚙ | 提炼改成内核技能运行 | M–L | R-07、R-11、R-27、R-37 | 7 |
| R-40 | 桌面删提炼实现 | L（删除） | R-39 已发版 | 8 |
| R-41 | 联网搜索与行情做成工具 | M | — | 5 |
| R-42 | 翻译导出与 Office 引擎归 Documents | L | R-43 | 9 |
| R-43 ⚙ | 通用组件安装、启动、停止 | L | — | 5 |
| R-44a/b ⬆ | 方舟交内核 | L | R-43 | 6、7 |
| R-45 ⬆ | WeKnora Lite 交内核 | L | R-43、R-38 | 8 |
| R-46a/b ⬆ | Open Design 交内核 | L | R-43、R-44 | 8、9 |
| R-47 ⚙ | 删 `DESKTOP_OWNED` 与上报接口 | S | R-44、R-45、R-46 | 9 |
| R-48a/b/c | `planned-tui-2` 三十项 | 3×M | — | 3、6、7 |
| R-49 | `planned-tui-3` 走通用入口 | M | R-48 | 8 |

合计：Agent24 49 个编号，拆开后 56 个 PR；Sin90 1 个 PR；共 57 个 PR，9 批。S 级 17 个，M 级 24 个，L 级 12 个，介于 M 和 L 之间 4 个（R-07a、R-07b、S-01、R-39）。

## 9. 发布节奏建议

六个版本走完。两条原则：有迁移的片不扎堆（对话历史和知识库凭据分在两个版本）；「先切换、后删除」的一对不放同一个版本（R-19 与 R-20，R-39 与 R-40）。

| 版本 | 包含的批 | 用户看得到的变化 | 发版前必跑的升级用例 |
|---|---|---|---|
| 0.7.15 | 1、2 | 基本没有（`agent24 run export`、`run outcome`、`session messages` 三个新命令） | — |
| 0.7.16 | 3、4 | 任务卡上的采纳 / 修改 / 退回；定时任务可带技能（CLI）；CLI 对话进同一份库 | U-4 |
| 0.8.0 | 5、6 | 简报改由 Sin90 自己取；旧对话导入内核；无人在场的草稿与收件箱；知识库 CLI | U-1（导入部分）、U-3、U-5（内核一半） |
| 0.8.1 | 7 | 桌面对话以内核为准；知识库不再依赖桌面；方舟由内核管 | U-1、U-2、U-5、U-6（方舟） |
| 0.8.2 | 8 | WeKnora Lite 由内核管；提炼在桌面里改走内核 | U-6（WeKnora Lite） |
| 0.9.0 | 9 | Open Design 由内核管；CI 开始拦截模块名 | U-6（Open Design） |

每个版本包含 6 到 8 个 PR，多于「攒 3 到 5 个再发」的习惯；0.7.15 和 0.7.16 没有迁移，可以按习惯各拆成两个小版本先发。

## 10. 还没核实、派片前要先看一眼的地方

1. `sessions.id` 有没有格式约束（影响 R-28 用 `chat_*` 直接当会话 id）。
2. `/api/v1/chat` 的流式路径是不是另一段代码（影响 R-28 的大小）。
3. 调度器调用定时入口的具体函数，以及它怎样拿到 `SkillProviderSource`（影响 R-10）。
4. 能力令牌遇到未知操作名时是整体失效还是忽略（影响 R-20 能不能删 `BriefingGenerate`）。
5. AgentEar 握手里声明的能力 id（影响 R-17 是否跨仓库）。
6. 内核有没有钥匙串访问（影响 R-36）。
7. 组件锁能不能表达「可选的内容资产」（影响 R-44a）。
8. 随包 MCP 配置和用户 `mcp.json` 怎样并存（影响 R-41）。
9. 桌面脱敏规则的测试语料是否齐全（影响 R-07 的对账测试）。
10. 审批等待的实现细节（`run_manager/approval.rs`，影响 R-13 的大小）。
11. 根 `package.json` 里契约测试和桌面测试的确切命令名。
12. Documents 特例的确切处数与分类（R-23 的产出）。

## 11. 重构完成后的两条新线（作者 2026-12-27 认可方向，暂不开工）

这两条不在 57 片之内。顺序：先做完本计划并发布、向作者汇报，再排这两条。

### 11.1 联网统一出口与 Agent 浏览器

分两层，不合成一个东西。

- **第一层，联网出口闸门（内核）**。模块和技能要联网，只能向内核提请求。内核按规则放行或拒绝、可缓存、每次记审计；指向内部系统的请求由内核转给 Agent24 自己处理，不出本机。R-18（模块联网取数回调）是这一层的第一块。R-41（联网搜索与行情）改作这一层的第二步，原先「随包 MCP 还是内置工具」的选择并入这里决定。
- **第二层，Agent 浏览器（模块）**。能渲染、交互、登录、抽正文的浏览器是一个提供「浏览」能力的模块，可替换，不进内核。它能去哪里由第一层管。

三条约束：

1. 不需要渲染的请求（接口、RSS、搜索）直接走闸门，不经过浏览器。
2. 浏览器读回来的内容一律标成不可信来源，不能直接触发有副作用的动作。
3. 浏览器的登录态与用户自己的浏览器隔离，按模块或按任务分隔。

开工前先调研现有的 Agent 浏览器，再定选型。

### 11.2 训练模块

- **分工**：iDoris 管模型的装载、路由和推理。训练是独立模块，负责准备数据、跑训练、评测，产物交给 iDoris 加载。内核只做三件事：按同意导出轨迹、脱敏、记录某个产物是用哪些数据训的。
- **训练产出的是什么**：一个适配器文件，不是新模型，也不是提示词。基础模型的权重不动；适配器是一小组额外的权重（几十到几百 MB），挂在指定的那个基础模型上才起作用，可以摘掉和回滚。把轨迹和指令整理成更好的技能、规则、示例，属于下面的第 1 到 3 级，不叫训练。
- **企业场景分四级，前三级不训练**：(1) 经验写成技能和规则；(2) 资料进知识库检索；(3) 好的轨迹作为示例放进提示；(4) 前三级到顶后再训适配器。数据不够时，第 4 级不如第 1 级。
- **地基已在本计划里**：轨迹导出（R-04）、结果标签（R-02、R-05）、脱敏（R-07、R-08）、按技能同意。
- **做法**：攒到一批带标签的轨迹后做一次实验。选一个窄任务，训一个适配器，与不训练的基线在同一批留出样本上比。赢了再产品化。用哪个训练框架、本机能训多大的模型，开工前查资料确定。
