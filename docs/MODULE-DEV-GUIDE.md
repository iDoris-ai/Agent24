# Agent24 模块开发手册

写给第一次为 Agent24 写模块的人（其他团队，或 AI 编码代理）：照第 1–7 节从空目录做，就能在你自己的仓库里做出一个被 Agent24 加载、能经内核调用的**领域包**——外部团队能做的只有这种形态（由 Agent24 启动、在沙箱里运行、给界面提供 HTTP 操作或给 Agent 提供工具），其它四种见第 9 节。唯一标准是 [模块加载标准 v1](architecture/COMPONENT-SPEC-v1.md)（下文「规范 甲.x」）；本页与规范或解析代码冲突时，以后两者为准。目前只支持 macOS（arm64）。

## 1. 目录结构

你的仓库里放 `Cargo.toml`、`src/main.rs`、`domain-os.yml`（清单源文件，编进程序）。第 4 节把产物组装到 `pkg/`：`pkg/domain-os.yml`（清单副本，会被追加 `integrity` 段）、`pkg/bin/notes`（可执行文件）、`pkg/files.json`。安装的是 `pkg/`。

## 2. 清单 `domain-os.yml`

```yaml
name: notes
version: "0.1.0"
route_namespace: /api/v1/notes      # 只能是 /api/v1/<name>
event_module: notes                 # 只能等于 name
data_dir: ~/.agent24/os/notes/      # 只能是 ~/.agent24/os/<name>/
impl_kind: out_of_process_provider
spawn:
  command: bin/notes                # 包内相对路径，不经 shell
min_daemon_protocol: 5              # 写了 operations 就必须 >= 5
operations:
  - { name: notes.list,   method: GET,    path: /notes,        access: read }
  - { name: notes.create, method: POST,   path: /notes,        access: write }
  - { name: notes.purge,  method: DELETE, path: "/notes/{id}", access: confirm, summary: 永久删除一条笔记 }
```

- 字段以 `DomainOsManifest::from_yaml`（`rust/crates/agent24-domain/src/lib.rs`）为准，未知字段直接拒绝。`name` 只能用小写字母、数字、`-`、`_`，不能用第一方模块已占用的名字（如 `documents`、`sin90`、`idoris`、`hyphae`、`agentear`、`ark`、`open-design`）。
- `operations`：界面经内核调用的 HTTP 操作，路径相对 `route_namespace`。`access` 三档：`read` 有令牌即可；`write` 要模块委托（`agent24 os delegate <名字>`，App 的正式会话才需要）；`confirm` 每次调用都要用户在场确认，必须写 `summary`。写了 `operations` 就是关闭式：表外请求一律 404（规范 甲.6）。
- `min_daemon_protocol`：**内核版本门槛**（当前内核是 5，`operations` 要求 ≥ 5）。它和 SDK 里的 `PROTOCOL_MIN/MAX`（=1/2，模块与内核握手的回调协议版本）是两回事，互不影响。
- `kernel_capabilities`：要用内核能力时才写，取值 `events`、`models`、`assistant`、`scheduler`、`policy`、`memory`、`approval`、`net`。写了就要用户同意（第 6 节），最小例子不写。
- `tools`：给 Agent 用的工具，每项要 `operation`、`description`、`input_schema`、`risk`（`read`/`write_local`/`exec`/`external`）、`output_privacy`、`timeout_ms`、`inline_wait_ms`；照抄 `rust/apps/agent24-documents/domain-os.yml`。

## 3. 程序怎么和内核说话

- **内核怎么启动它**（`rust/crates/agent24-os-proto/src/launch.rs`）：第一次有请求打到 `/api/v1/<name>/…` 时，内核运行 `spawn.command`，工作目录是包目录，环境变量清空后只留 `PATH HOME LANG TZ TMPDIR TMP TEMP USER LC_*`，再加四个：`A24_LISTEN_FD`（=3，内核建好的 HTTP 监听口）、`A24_CALLBACK_SOCK`（回调 socket 路径）、`A24_HANDSHAKE_TOKEN`（一次性握手口令）、`A24_DATA_DIR`（你的数据目录，默认在这里写入业务数据，不能直接联网）。模块先连回调 socket 发 `initialize`，然后在 fd 3 上提供 HTTP。这些 SDK 都替你做了，**请用 SDK**。
- **界面调操作**：客户端请求 `http://127.0.0.1:<端口>/api/v1/notes/notes`，内核按 `operations` 判档，再把**原始完整路径**转发给模块，并加请求头 `X-A24-Caller: shell; audience=…; assurance=…; op=<操作名>`。单次请求首字节 ≤ 10 秒、总共 ≤ 30 秒，长任务做成「提交 + 查进度」。
- **Agent 调工具**：内核向模块 `POST /api/v1/<name>/_a24/tools/<operation>`，请求体 `{"context":{…},"arguments":{…}}`；模块回 `{"kind":"completed","payload":…}`、`{"kind":"pending","job":…}` 或 `{"kind":"error","code":"…","retryable":false}`（`rust/crates/agent24-os-proto/src/kernel_call.rs`）。

### macOS 沙箱

默认只允许运行模块程序本身和包目录内的程序。能读系统文件不代表能执行它们，例如模块不能直接运行 `/bin/sh`。可以 `fork`，子进程继承同一份规则。查询系统服务（`mach-lookup`）默认只开放 `base` 组。

只有宿主验证通过的第一方包能获得额外授权。宿主从编入内核的 `component.json` 读取 `sandbox` 字符串列表。没有编入 `component.json` 的第一方包可在 [第一方名单](../locks/first-party-packages.json) 的对应条目中按相同格式声明 `sandbox`，两处都有声明时合并去重。不要把它写进 `domain-os.yml`。随安装包提交的声明不会生效，第三方包和普通开发包使用默认规则。

```json
{
  "sandbox": ["exec:package/bin/", "readonly:data/engines/1.0/", "exec:data/engines/1.0/tool", "exec-system:os-version", "mach:frameworks", "mach:audio"]
}
```

- `exec:package/<路径>` 相对包目录，`exec:data/<路径>` 相对 `A24_DATA_DIR`。末尾带 `/` 放行目录及其内容，否则只放行精确文件。包内程序默认已可运行，显式列出 `bin/` 便于核对。路径不得是绝对路径，也不得包含空段、`.`、`..`、反斜杠、冒号或控制字符。
- 每条 `exec:data/` 路径都必须位于同一声明列表中的 `readonly:data/<相对目录>/` 下，否则内核拒绝挂载。目录末尾的 `/` 必填，模块不能在该目录及其子目录中写入。引擎由桌面端安装，升级时同步更新版本目录和程序路径。
- `exec-system:os-version` 只放行 `/usr/bin/sw_vers`。系统程序只能按内置组声明。
- `mach:<组名>` 可选 `base`（启动基础服务，自动加入）、`frameworks`（框架偏好和分析）、`audio`（音频播放）、`graphics`（图形和 PDF）、`fonts`（字体）和 `libreoffice`（含图形服务，不含字体）。播放音频需要 `frameworks` 和 `audio`，PDFKit 需要 `frameworks`、`graphics` 和 `fonts`。
- `office_pipe` 允许写入 `/private/var/tmp` 目录节点及指定格式的 `OSL_PIPE_…_SingleOfficeIPC_…` 管道，其他文件仍不可写。

[内置组表](../rust/crates/agent24-os-proto/sandbox-groups.json)列出了全部服务和系统程序。宿主声明中有未知项、未知组、重复项或非法路径时，内核拒绝挂载并报告原因。

**引用 SDK**：SDK（crate `agent24-os-sdk`）没发布到 crates.io，按 git 引用，标签用**你要装到的 Agent24 的发版标签**（`agent24 --version` 是 0.8.0 就用 `v0.8.0`）。SDK 会用它自带的清单解析器在启动时检查你的清单，标签太旧就不认识新字段。例如 `agent24-os-sdk-v0.3.0` 标签不认识 `operations`，模块一启动就退出，报 `ManifestCheck(InvalidYaml { origin: "embedded" })`。首次构建要拉整个 Agent24 仓库和它的两个 git 子模块，比较慢。
```toml
[package]
name = "notes"
version = "0.1.0"
edition = "2024"
[dependencies]
agent24-os-sdk = { git = "https://github.com/iDoris-ai/Agent24", tag = "v0.8.0" }
axum = { version = "0.8", default-features = false, features = ["json", "tokio", "http1"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync"] }
serde_json = "1"
```

**最小骨架**（`src/main.rs`；路由写相对路径，`serve` 会挂到 `route_namespace` 下）：
```rust
use axum::{Json, Router, extract::{Path, State}, http::StatusCode, routing::{delete, get}};
use std::{path::PathBuf, sync::Arc};
type Db = Arc<tokio::sync::Mutex<PathBuf>>; // 数据文件；锁让读写串行

fn load(f: &PathBuf) -> Vec<String> {
    std::fs::read(f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn save(f: &PathBuf, v: &[String]) -> StatusCode {
    let ok = std::fs::write(f, serde_json::to_vec(v).unwrap_or_default()).is_ok();
    if ok { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR }
}
async fn list(State(db): State<Db>) -> Json<Vec<String>> { Json(load(&*db.lock().await)) }
async fn create(State(db): State<Db>, Json(text): Json<String>) -> StatusCode {
    let f = db.lock().await; let mut v = load(&f); v.push(text); save(&f, &v)
}
async fn purge(State(db): State<Db>, Path(i): Path<usize>) -> StatusCode {
    let f = db.lock().await; let mut v = load(&f);
    if i >= v.len() { return StatusCode::NOT_FOUND; }
    v.remove(i); save(&f, &v)
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let module = agent24_os_sdk::Module::builder(include_str!("../domain-os.yml")).connect().await?;
    std::fs::create_dir_all(module.data_dir())?;
    let db: Db = Arc::new(tokio::sync::Mutex::new(module.data_dir().join("notes.json")));
    let app = Router::new().route("/notes", get(list).post(create)).route("/notes/{i}", delete(purge));
    module.serve(app.with_state(db)).await?;
    Ok(())
}
```

`connect()` 会拿包目录里的 `domain-os.yml` 和编进去的那份比对（忽略 `integrity` 段），不一致就退出，所以改了清单要重新构建。内核能力用 `module.events()`、`models()`、`memory()`、`scheduler()`、`approval()`、`net()` 取客户端，没被同意的返回 `None`。

## 4. 构建与打包

```sh
cargo build --release                 # 链接器自带 ad-hoc 签名，开发模式够用
rm -rf pkg && mkdir -p pkg/bin && cp target/release/notes pkg/bin/notes
cp domain-os.yml pkg/                 # 每次从源文件重新复制
agent24 package-integrity generate --root pkg --executable bin/notes && agent24 package-integrity verify --root pkg
```

`generate` 写出 `pkg/files.json`，并**改写** `pkg/domain-os.yml`（追加 `integrity:` 段），所以只在 `pkg/` 副本上跑，别对源文件跑。可执行文件必须在 `generate` 之前签好，之后再动就对不上。

用 `agent24 package-integrity manifest-digest pkg/domain-os.yml` 可打印一行清单语义摘要（`sha256:` 加 64 位小写十六进制）。第一方名单用这个值比对。生成或更新顶层 `integrity`、调整注释和映射键顺序都不影响结果。启动握手仍校验整份清单的原始字节。

## 5. 本机安装（开发模式）

`agent24`、`agent24d` 两个命令：装了 Agent24 App 的机器在 `~/.agent24/bin/` 下；也可以从 Agent24 源码构建（`cargo build -p agent24-cli -p agent24d`，产物在 `rust/target/debug/`）。`agent24 os install --help` 里要有 `--dev` 才能用开发模式。第 7 节要改 `HOME`，改之前先把它们所在目录的**绝对路径**加进 `PATH`。

安装：`agent24 os install --dev --yes pkg`（交互终端可去掉 `--yes`，按提示输入「我确认安装」）。开发模式只跳过「Developer ID + Hardened Runtime + 受信任团队」这一项；清单、`files.json`、沙箱、同意都照旧。安装在**下次内核启动**时生效。改了代码或清单：重新构建打包 → `agent24 os uninstall notes` → 再 `--dev` 安装 → 重启内核。`uninstall` 只移除包，不清 `~/.agent24/os/<名字>/` 里的数据，重装后旧数据还在。安装和卸载的输出会建议 `agent24 daemon stop && agent24 daemon start`——那是给 App 后台服务用的；第 7 节的隔离内核一律用 `agent24d serve --port 0 --auth-mode legacy-single-token` 启动、按 PID 停止。

## 6. 同意（只在写了 `kernel_capabilities` 时需要）

安装**不会**弹同意卡，同意要单独做。先 `agent24 os consent show <名字>`，它打印 `<名字> missing`、`指纹 k=events;o=` 和每项能力一句说明；再 `agent24 os consent grant <名字> --fingerprint 'k=events;o=' --capabilities events`。没同意时模块照样挂载，HTTP 操作照样能用，只是 `GET /api/v1/os` 里 `granted: []`，内核能力一项都拿不到。**限制（如实写）**：内核只接受两种来源写入同意：桌面 App，或经过在场确认的已登记终端会话（capabilities 模式）。也就是说，只有在**装了 Agent24 App 的机器上、对 App 的后台服务**操作才能完成同意，由 App 弹确认框或系统认证。第 7 节的隔离内核是旧令牌模式：`show` 能用；`grant` 会报「旧令牌无法请求桌面确认…」；直接 `curl` 也只会得到 403 `consent_host_required`。所以**需要内核能力的功能，目前没法只靠命令行在隔离内核里验证**。

## 7. 验证：起一个隔离内核

用一个假 HOME 起独立内核，不影响本机正在用的 Agent24。**另开一个终端**做（构建用的终端别改 HOME，cargo/rustup 要用它），路径要短（回调 socket 路径上限 103 字节）：

```sh
export W=$(mktemp -d /tmp/a24dev.XXXXXX); export HOME=$W TMPDIR=$W A24_COMM_PASSWORD_STORE=memory   # 不碰真实数据和钥匙串
agent24 os install --dev --yes <你的仓库>/pkg
agent24d serve --port 0 --auth-mode legacy-single-token > $W/daemon.log 2>&1 & echo $! > $W/daemon.pid; sleep 3
agent24 os list                        # 看到 notes、mounted 和开发标记
PORT=$(jq -r .port $W/.agent24/daemon.json); A="Authorization: Bearer $(jq -r .token $W/.agent24/daemon.json)"
U=http://127.0.0.1:$PORT/api/v1/notes
curl -s -H "$A" $U/notes                                                     # read
curl -s -w '%{http_code}\n' -X POST -H "$A" -H 'Content-Type: application/json' -d '"第一条"' $U/notes   # write
curl -s -H "$A" $U/notes                                                     # 再读，能看到刚写的
curl -s -H "$A" http://127.0.0.1:$PORT/api/v1/os | jq '.modules[] | select(.name=="notes")'
kill $(cat $W/daemon.pid)              # 结束：只停自己这个 PID，再删 $W
```

预期结果：`os list` 显示 `notes  0.1.0  [mounted]  [开发模式·未签名]`（第一次请求前下面一行是 `standby`，模块用到才启动）；第一次读返回 `[]`，写返回 `200`，再读返回 `["第一条"]`；`/api/v1/os` 里能看到 `"dev":true` 和三项 `operations`。模块数据在 `$W/.agent24/os/notes/`，模块的 stderr 会进 `$W/daemon.log`，出错先看这里。隔离内核是旧令牌模式：`write` 不需要委托，`confirm` 一律 403 `elevation_unavailable`。旧令牌模式要显式写 `--auth-mode legacy-single-token`，内核启动时在 `daemon.log` 里打一行「只供测试」的提示；不写时 `agent24d serve` 默认是 capabilities + 登记口的服务模式，`daemon.json` 里没有令牌。App 的后台服务是 capabilities 模式，`daemon.json` 里没有令牌，上面的 `curl` 只能对隔离内核用。在 App 上，`write` 要先 `agent24 os delegate notes`，`confirm` 会弹确认框。

## 8. 正式分发：签名

开发模式只在本机、只对 `--dev` 装的那份生效。正式分发：可执行文件用 **Developer ID Application** 证书签名并打开 Hardened Runtime（`codesign -o runtime`），然后再 `generate`；用户要先 `agent24 os trust-team <你的 10 位 Team ID>`，否则安装报 `signature_invalid`。ad-hoc 签名和 Apple Development 证书都没有可信的 Team ID，过不了（规范 甲.3）。

## 9. 其它四种形态

- **常驻 / 按需服务**（形态 2，仅第一方）：现成的 HTTP 程序，内核按编进内核的锁 `locks/<id>.lock.json` 下载、校验、启停。字段见 `ComponentLock`（`rust/crates/agent24-components/src/lock.rs`）和规范 甲.5；`start` 只有 `on_demand`（缺省）和 `background`（甲.9）。外部团队不能做（甲.7 J-6）。
- **附着**（形态 3）：用户自己启动的程序，运行时用 `agent24 os attach add <清单>` 登记（`impl_kind: attached_process`）。没有 `/api/v1/<name>` HTTP 操作。见 `docs/design/A3-ATTACHED-MODULE.md`。
- **远端服务**（形态 4）：在别处运行、实现内核能力协议的服务，现在只有 `knowledge/v1`（`rust/crates/agent24-knowledge/src/transport.rs`），用户在设置里填地址和凭据（规范 乙.2）。
- **MCP**（形态 5）：在用户的 `~/.agent24/mcp.json` 加一项 `{command, args, env}`，格式见 `rust/apps/agent24d/src/mcp.rs` 文件头（规范 乙.1）。

## 10. 常见报错

| 报错原文 | 原因 | 怎么办 |
|---|---|---|
| `integrity_manifest_invalid: manifest: operations requires min_daemon_protocol >= 5 (this manifest says 0)` | 写了 `operations` 没写 `min_daemon_protocol: 5` | 补上这一行 |
| `source package rejected: signature_invalid: bin/notes (requires Developer ID and Hardened Runtime)` | 没加 `--dev`，或正式包签名不符 | 开发加 `--dev`；分发见第 8 节 |
| `开发模式安装需要确认：非交互环境请加 --yes` | 脚本里没有终端可确认 | 加 `--yes` |
| `a domain OS named "notes" is already installed; uninstall it first` | 重复安装 | `agent24 os uninstall notes` 再装 |
| ``daemon not running; start it with `agent24 daemon start`.`` | 当前 `HOME` 下没有运行中的内核 | 隔离环境用 `agent24d serve --port 0 --auth-mode legacy-single-token`，并确认 `HOME` 和起内核时一样 |
| `os list` 里 `[refused]`、`signature_rejected: signature_rejected` | 用了预留名字，开发模式不放行 | 改 `name` |
| 请求返回 `module_not_ready` `exited (the module exited with code 1)`；日志里 `Error: ManifestCheck(InvalidYaml { origin: "embedded" })` | SDK 标签太旧，不认识清单里的字段 | 换成与 Agent24 版本相同的标签（第 3 节） |
| 日志里 `Error: ManifestCheck(Mismatch { keys: ... })` | 包里的清单和编进程序的不一致 | 重新构建，再从第 4 节打包 |
| 401 `unauthorized` / 404 `operation_not_declared` | 没带或带错 `Authorization: Bearer` / 方法加路径不在 `operations` 里 | 令牌从 `$HOME/.agent24/daemon.json` 取 / 在清单里补上 |
| 403 `elevation_unavailable` | 旧令牌模式调了 `confirm` 操作 | 预期行为；在 App 上验证 |
| `旧令牌无法请求桌面确认。…` / 403 `consent_host_required` | 隔离内核里做同意 | 见第 6 节的限制 |

## 11. 红线

不要求在 `agent24d`、`agent24-cli` 里出现你的模块名，也不改内核代码，缺机制就写进规范 乙 的「卡点」走甲.7 裁决（甲.2、甲.8）；模块之间不直接调用，模型调用经内核（`models` 能力）；不阻塞内核就绪（甲.9）；目前只有 macOS 包，别把别的平台写成已支持。
