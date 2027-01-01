# Agent24 模块开发手册

给第一次为 Agent24 写模块的人（其他团队，或者 AI 编码代理）。读完就能开工；细节看唯一标准 [模块加载标准 v1](architecture/COMPONENT-SPEC-v1.md)（下文写成「规范 甲.x」）。本页和规范冲突时，以规范和解析代码为准。

## 1. 三条原则：对你意味着什么

1. **安全**：内核不认识你的名字，只认你交上来的清单或锁。你能做什么，全看清单或锁里的声明，声明以外一律拒绝（规范 甲.2、甲.6 声明了操作表就按关闭式处理）。领域包要签名、带 `files.json`，在 macOS 上跑在沙箱里；常驻服务没有沙箱，所以只能用随内核编译进去的锁登记，外部团队不能做常驻服务（甲.3，甲.7 J-6）。
2. **轻便**：默认不启动，用到才启动（`start` 缺省就是 `on_demand`）；按需服务空闲 10 分钟内核会停掉它。你的模块启动失败或者慢，只影响你自己，内核和基础对话照常可用（甲.9）。
3. **简单的模块化**：只有五种加载形态，不会再加。选一种，按它的协议适配就行。缺了标准里没有的东西，算「按标准加载不了」，内核不为你加特例（甲.1、甲.2）。

## 2. 先选形态

| 你要做的东西 | 形态 | 你要交付的文件 | 仓库里可以照抄的例子 |
|---|---|---|---|
| 由 Agent24 启动、给 Agent 提供工具或给界面提供 HTTP 操作的业务模块（外部团队只能选这个） | 1 领域包 | `domain-os.yml` + 签过名的可执行文件 + `files.json` | `rust/apps/agent24-documents/domain-os.yml`（用 SDK `rust/crates/agent24-os-sdk/`）；随包钉版本：`apps/desktop/scripts/sin90-pin.json` |
| 现成的独立程序（HTTP 服务），要内核替你下载、校验、启停 | 2 常驻服务 / 按需服务（仅第一方） | `locks/<id>.lock.json` | 一直开着：`locks/idoris.lock.json`；用到才开、带下载内容：`locks/ark.lock.json`；带界面：`locks/open-design.lock.json` |
| 用户自己启动的程序，启动后来内核登记 | 3 附着 | 登记用的 `domain-os.yml`（`impl_kind: attached_process`）；第一方另有预留身份 | `locks/expected/agentear.json`；设计 `docs/design/A3-ATTACHED-MODULE.md` |
| 在别处运行、实现了内核能力协议的服务 | 4 远端服务 | 实现能力协议（现有的只有 `knowledge/v1`），用户填地址和凭据 | 协议客户端 `rust/crates/agent24-knowledge/src/transport.rs` |
| 标准的 MCP server | 5 MCP | 用户的 `~/.agent24/mcp.json` 里加一项 `{command, args, env}` | 格式见 `rust/apps/agent24d/src/mcp.rs` 文件头；规范 乙.1 |

## 3. 最小步骤

1. **写清单或锁。** 领域包：字段以 `DomainOsManifest::from_yaml`（`rust/crates/agent24-domain/src/lib.rs`）为准；`route_namespace`、`event_module`、`data_dir` 都必须是从 `name` 推出来的那个值，不能自己另取。锁：字段以 `ComponentLock`（`rust/crates/agent24-components/src/lock.rs`，`deny_unknown_fields`）为准，写错字段名会直接被拒（甲.5）。
2. **声明能力和风险档位。**
   - 领域包要用内核哪些能力，写在 `kernel_capabilities` 里，取值只有 `events`、`models`、`assistant`、`scheduler`、`policy`、`memory`、`approval`、`net`。
   - 给 Agent 用的工具写在 `tools`，每个都带 `risk`，写法照抄 documents 的清单。
   - 给界面用的 HTTP 操作写在 `operations`：每项选 `read`（日常级）、`write`（要模块委托）或 `confirm`（每次调用都要用户在场确认，必须写 `summary`）。写了 `operations` 就必须写 `min_daemon_protocol: 5`（甲.6）。
   - 常驻服务对外提供的能力写在锁的 `provides`。
3. **声明启动时机。** 常驻服务在锁里写 `start: on_demand`（缺省值）或 `background`，没有第三档。只有必须在后台持续工作的才写 `background`（例如 iDoris）。领域包的清单里没有 `start` 字段（甲.9、乙.6）。
4. **打包、签名、写校验和。**
   - 领域包：先签好可执行文件，再运行 `agent24 package-integrity generate --root <目录> --executable <spawn.command>`，它会写出 `files.json` 和 `integrity` 段。在 macOS 上，签名的 Team ID 必须是内置团队，或者用户用 `agent24 os trust-team <TEAMID>` 信任过的团队。
   - 常驻服务：资产只能是 tar.gz。锁里写 `sha256`、`bytes`、`files`（只列普通文件，必须和解包结果完全一致，不能有符号链接）、`executables`（第一个就是启动的程序）。`signing` 二选一：`{macos_team_id, notarized: true}`，或 `{unsigned: "<理由>"}`。上限：压缩后 512 MiB，解包后 1 GiB（甲.3、甲.5）。
5. **登记进 Agent24。**
   - 领域包：用户运行 `agent24 os install <目录>` 安装（会弹同意卡，内核下次启动时生效），用 `agent24 os list` 查看状态。
   - 常驻服务：在 Agent24 仓库里加 `locks/<id>.lock.json`，再在 `rust/apps/agent24d/src/component_lifecycle.rs` 的 `LOCKS` 列表里加一行 `include_str!`。这个列表是数据，不算内核逻辑。
   - 附着：运行 `agent24 os attach add <清单>`。
   - **这几种都不需要改内核代码。** 如果你觉得非改不可，说明通用机制有缺口：把卡点写进规范 乙 对应模块的「卡点」行，走甲.7 裁决，不要加专用代码（甲.2 第 4 条）。
6. **本地用真实内核挂载或启动一次。**
   - 领域包：`agent24 package-integrity verify --root <目录>`，然后 `agent24 os install`，重启内核，再用 `agent24 os list` 和 `GET /api/v1/os` 确认模块挂上了、`operations` 和你写的一致。
   - 常驻服务：`agent24 components install <id>` → `start` → `list` → `stop`。
   - MCP：`agent24 components discover mcp-<名字>`。

## 4. 最小领域包清单示例

```yaml
# domain-os.yml：名字叫 notes 的进程外领域包
name: notes
version: "0.1.0"
route_namespace: /api/v1/notes      # 只能是 /api/v1/<name>
event_module: notes                 # 只能等于 name
data_dir: ~/.agent24/os/notes/      # 只能是 ~/.agent24/os/<name>/
impl_kind: out_of_process_provider
spawn:
  command: bin/notes                # 包内相对路径，不经 shell
kernel_capabilities: [events]
min_daemon_protocol: 5              # 写了 operations 就必须 >= 5
operations:
  - { name: notes.list,   method: GET,    path: /notes,        access: read }
  - { name: notes.create, method: POST,   path: /notes,        access: write }
  - { name: notes.purge,  method: DELETE, path: "/notes/{id}", access: confirm, summary: 永久删除一条笔记 }
```

常驻服务的锁直接复制 `locks/ark.lock.json` 改：`id`、`version`（`v` 加不带预发布后缀的 semver）、`source`（GitHub 仓库 + 40 位 commit）、`assets`、`run`。

## 5. 红线

- 不要求在 `agent24d`、`agent24-cli` 里出现你的模块名。门禁是 `node scripts/check-kernel-module-ids.mjs --enforce`，CI 会跑（甲.8）。
- `run.args` 不经 shell；模板变量只有 `{port}`、`{data_dir}`、`{content_files}`，写别的会在解析时被拒。
- `run.env` 不设 `PATH`、`HOME`、`TMPDIR`、`LANG`、`NODE_OPTIONS`，也不设 `DYLD_*`、`LD_*` 开头的变量。
- 一次 HTTP 操作首字节不超过 10 秒，总共不超过 30 秒；长任务做成「提交 + 查进度」（甲.6 第 9 条）。
- 模块之间不直接调用；模型调用经内核路由（ARCHITECTURE 5.2 第 6、7 条）。
- 不阻塞内核就绪，不要求「随内核立即启动」（甲.9）。
- 外部团队不声明常驻服务（J-6）；未签名的第三方程序只能出现在内嵌锁里，并且必须写理由（甲.3）。
- 不把新平台写成已支持：目前发布只有 macOS 包（J-A11）。你的锁里没有某个平台的资产，那个平台就显示 `platform_unsupported`。

## 6. 交付前自查

- [ ] 形态选对了，交付文件和第 2 节表里那一行一致
- [ ] 清单或锁的每个字段都能在解析代码里找到（没有自创字段）
- [ ] 每个工具都有 `risk`，每个操作都有 `access`；不可逆的操作用 `confirm` 并写了 `summary`
- [ ] 需要的启动档位写对了（缺省 `on_demand`；只有必须在后台持续工作的才写 `background`）
- [ ] 签名、`sha256`、`bytes`、`files` 都和真实发布物核对过
- [ ] 没有任何 HTTP 操作会超过 30 秒
- [ ] 用真实内核挂载或启动过一次，`list` 显示正常，停止后没有遗留进程
- [ ] 没有改内核代码；碰到缺口已经写进规范 乙 的卡点
