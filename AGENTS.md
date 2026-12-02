# AGENTS.md — Agent24 给 Codex / 编码代理的工作约定

> 2026-10-03 起 Agent24 的全部任务（派发、编译、测试、验收）都在**笔记本**上执行；B 机（Mac mini ab-codex）因磁盘不足不再构建 Agent24，下文已去掉 B 端专属约定。
> 发行包（UI-29）：普通测试版只构建 macOS；只有明确要求的正式 `vX.Y.Z` Release 才打 Linux 桌面与 CLI 包。常规 Linux CI 不受影响。

## 最高原则：只推主干（jason 2026-11-13）

这一条优先于下文所有约定。

- **只做主干流程和核心功能。** 边缘案例、低概率事件一律先不做：并发竞态的极端交错、有人篡改数据库或文件、恶意本机进程、磁盘或网络的极端故障、罕见输入组合等。需要记的写成一行 FU，以后再说。
- **评审只修影响主流程的问题。** 只修会让主流程错、不可用或越过安全底线的问题（Critical / High，以及直接打断主流程的 Medium）。Low 和边缘 Medium 不修，挂账。
- **不反复磨。** 设计文档一轮评审即冻结；每个分片默认一轮评审、一轮修复就合，不为边缘问题开第二、三轮。
- **分工。** 写码派 Grok（订阅额度）；主会话负责分析、出方案、分派任务和验收，少开 Claude 子代理。

## 分支规则
- 集成分支：`ab/<里程碑或方向>`（例如 `ab/m1-memory`、`ab/decide`），规则见下节「里程碑方向分支工作流」。**每个 task PR 的 base 必须是对应的 `ab/*` 集成分支**，绝不能是 `main`。
- task 分支：`ab/<里程碑>-NN-<短名>`，每个 task 一个 git worktree，放在 `~/Dev/auraai/` 下（笔记本 Agent24 主 checkout 是 `~/Dev/auraai/Agent24`）。
- task PR ≤ 300 行（不含锁文件/生成文件），超了就拆。
- **不许碰**：`main`、任何 `feat/*`、`ci/*`、`test/*`、`docs/*`、`build/*` 分支及其 PR（那些由笔记本 + PR-Daemon 管）。不许 force-push 别人的分支。
- 集成分支 → `main` 的 release PR 永远由人开、人审，worker 不开。

## 里程碑方向分支工作流（2026-10-07 jason 拍板，适用于每个方向的里程碑系列）
- **一个方向一条集成分支** `ab/<方向>`，例如：
  - `ab/decide`：决策服务 D1–D3；
  - `ab/memory-p1`：记忆 P1；
  - `ab/comm`：Hyphae COMM6b/7。

  各方向独立开发、互不阻塞。
- **task PR 合进集成分支**。每攒约 10 个，开一次 **release PR `ab/<方向>` → `main`**，作为该方向的阶段发布。
- **评审与合并门槛**（PR-Daemon 照常评审全部 PR，包括 base 为集成分支的 task PR）：
  - **普通 task PR**：CI 全绿 + `pre-pr-check.sh` 逐类回应 + 本地门禁通过后，即可合入集成分支；PR-Daemon 的意见在后续 task 中修复。
  - **安全 / 权限 / 授权、数据写入语义、存储迁移、对外协议 / wire 格式类 task PR**：必须等 PR-Daemon APPROVE 后再合。
  - **release PR**：必须 PR-Daemon APPROVE，并通过完整用例验收，才合入 main。
    - 完整用例是按 use case 模拟用户真实操作的用例，不是单元测试，也不是 e2e 测试。
    - 做法：发布负责人在本地用全新的数据目录起真实的 daemon，通过 CLI 按用户的操作顺序，走完本次发布涉及的每个对外功能的主流程和关键异常流程，核对用户实际看到的结果。
    - CLI 与桌面端共用业务逻辑：桌面端里凡不是纯显示的逻辑（例如文档导入、凭据、托管 daemon），CLI 都要有对应的入口，并且两边共用同一份代码。因此 CLI 用例通过，即视为桌面端的这部分通过。纯界面展示不要求跑用例，由人工另行确认。在 CLI 入口和共用代码补齐之前，缺口部分仍在桌面端按同样的方式补用例，并在 release PR 正文写明。
    - 例外（Q5 = (b)，jason 2026-11-10）：以下能力只在桌面端提供，CLI 不设入口，release 时在桌面端补用例：Open Design 下载、presence 确认、Comm 私钥备份与恢复、Knowledge 绑定与凭据。后两项在 daemon 上只允许桌面（ProductHost）调用，见 `rust/apps/agent24d/src/server.rs` 的 `host_only_route` 与 `rust/apps/agent24d/src/knowledge_routes.rs` 的 `host_capability`：本机共享令牌能证明的只是「同一用户、同一台机器」，不足以授权导出可解密的私钥或注入凭据。
    - release PR 正文列出跑过的用例、命令和结果。只有用户看不到的改动（内部重构、测试、文档等）和纯界面展示可以不跑用例，在正文里逐项写明；其他对外功能缺用例就不合并。
- **三条硬约束**：
  1. **集成分支每周至少吸收一次 main**。用 merge，不用 rebase，避免 M10 那样漂移 600+ 提交。
  2. **集成分支受 ruleset 保护**：禁止 force-push，task PR 合并前 CI 必须全绿（ruleset `ab-integration`）。ruleset 按**精确分支名**列出集成分支，避免误伤 task 分支；新开一个方向时，先把它的集成分支名加进 ruleset。
  3. **命名**：集成分支 `ab/<方向>`；task 分支 `ab/<方向>-NN-<短名>`。task 分支只合进本方向的集成分支，不跨方向。
- 未经 jason 允许，**禁止在 Mac mini 上执行任何任务**（构建、测试、基准、下载模型）。

## 任务来源
- 当前里程碑的任务定义与验收标准只认集成分支上的计划文档（任务 prompt 会指明路径）。prompt 与计划冲突时以计划为准，并在 PR body 里指出冲突。

## 视觉规范
- 新页面和老页面都按 `docs/design/vi/README.md`（Agent24 视觉识别规范 V1.0，jason 2026-11-29 认可）来做。改界面外观、出图标、做对外图片或演示文稿之前先读它。标志文件在 `docs/design/vi/assets/`，直接用，不要重画；颜色只用规范里列的主题变量。

## 构建缓存
- jason 的笔记本从 2026-11-05 起由 mbx 接管 cargo：`~/.zshrc` 把 mbx 的 cargo shim 放在 PATH 最前面，直接跑 `cargo …` 就行。各 checkout 和 worktree 的 `rust/target` 都是指向共享缓存 `~/Library/Caches/mbx` 的链接，编译结果跨 worktree 复用，过期和超额由 mbx 自己回收。
- 在这台机器上**不要设 `CARGO_TARGET_DIR`**。一设，mbx 的托管 target 就被绕过，目录又会各自膨胀。也不要再用主 checkout 共享 target 的旧做法。
- 用 `mbx doctor` 检查安装，`mbx stats` 看命中率，`mbx gc --dry-run` 预览回收。没装 mbx 的机器（CI、Mac mini）照常用 cargo。

## 门禁（提交前必须全部通过，PR body 贴结果摘要）
Rust（在 `rust/` 下）：
```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
**Codex 沙箱已知失败（白名单）**：沙箱禁止 `ps`/跨进程信号，下面 4 个既有测试在 Codex 沙箱里必然失败，与你的改动无关：
`agent24-protocol state_file::tests::current_pid_is_alive`、`agent24-os-proto launch::tests::the_child_gets_its_own_process_group`、
`agent24-cli` 的 `uninstall_hot_stops_a_running_module_and_leaves_no_tombstone` 与 `daemon_stop_waits_for_the_lock_before_reporting_success`。
**只有这 4 个失败时视为门禁通过**：照常提交、推送、开 PR，在 PR body 写明「仅白名单沙箱失败」并列出 workspace 测试计数；最终以 PR 上 GitHub CI（完整 `cargo test --workspace`）为准。出现白名单外的任何失败都不算通过。
跑测试前先 `ulimit -n 4096`。

**PR 体积**：≤300 行是默认上限；单片确实不可再拆（拆开后中间版本不可用）时允许超出，在 PR body 说明为什么不拆。

TypeScript（只在改了 `apps/` 或 `packages/` 时跑，在仓库根）：
```
pnpm install --frozen-lockfile
pnpm typecheck && pnpm lint && pnpm test
```
改了 `protocol/` 时额外跑 `pnpm lint:openapi` 和 `pnpm gen:api` 并确认无 diff。

## 提交与 PR
- commit author：
  - jason 派发给编码代理的任务，author 用 `jhfnetboy <firsttorch66@gmail.com>`（CLA 检查）；
  - 已自行签署 CLA 的协作者，用**本人身份**提交本人负责的工作（例如 David：`David <david@idoris.ai>`（GitHub 账号 `davidxuxuxu`），负责 Documenting），不改用 jason 的身份；
  - 任何情况下都不要把 Codex/AI 写成 author，AI 协作只写在 `Co-Authored-By` 尾注里。
- commit message、PR 标题与正文用中文；标题格式 `<type>(<scope>): <任务ID> —— <摘要>`。
- 测试先行：验收判据先写成测试并确认它在修复前失败（反面对照），PR body 说明怎么证的。
- 只修真 bug，不做范围外重构；原型阶段不要过度设计。
- 包管理一律 pnpm，不要用 npm/yarn。
