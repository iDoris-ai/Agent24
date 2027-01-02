//! agent24 — CLI for the Agent24 daemon (B6 skeleton).
//!
//! Two connection modes:
//! - Attached: a running agent24d is discovered via ~/.agent24/daemon.json
//! - Standalone: no daemon found → spawn an ephemeral agent24d for this
//!   invocation and terminate it afterwards

use std::io::BufRead;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use agent24_protocol::state_file::{self, DaemonState};
use agent24_protocol::{
    AttachedAddRequest, AttachedAddResponse, AttachedList, AttachedUpdate, ChatMessage,
    ChatRequest, ChatResponse,
};
use clap::{Parser, Subcommand};
use tokio::io::{AsyncBufReadExt, BufReader};
use zeroize::{Zeroize, Zeroizing};

#[cfg(all(feature = "test-support", not(debug_assertions)))]
compile_error!("test-support must not be enabled in release builds");

mod acp;
mod bridge_token;
mod comm_groups;
mod component_content;
mod enroll;
mod module_tools;
mod offline_db;
mod package_integrity;
mod query;
mod runs;
mod schedules;
mod service;
mod skills;
mod tui;

#[derive(Parser)]
#[command(
    name = "agent24",
    version,
    about = "Agent24 CLI — 24/7 personal agent daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// One-shot chat with the agent
    Chat {
        /// The message to send
        message: String,
        /// Model id override
        #[arg(long)]
        model: Option<String>,
        /// Save this turn in the given session. Omit to create a new chat and
        /// print its ID. Only this message is sent. The daemon recalls shared
        /// personal memory and reports the result of explicit "记住…" requests.
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        session: Option<String>,
        /// Confirm using iDoris's reserved memory headroom for this request
        #[arg(long)]
        confirm_headroom: bool,
        /// Print the reply as it arrives, then the same token line and memory receipt
        #[arg(long)]
        stream: bool,
    },
    /// List models, inspect them or set the default chat model
    Models {
        #[command(subcommand)]
        action: Option<ModelsAction>,
    },
    /// Lifecycle state of every component: resident services, Hyphae, attached modules, Documents,
    /// and Knowledge (ADR-038 D5)
    Components {
        #[command(subcommand)]
        action: ComponentsAction,
    },
    /// Install/remove 24/7 unattended operation (macOS LaunchAgent)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Manage the daemon process
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Launch the terminal UI (runs · events · approval queue)
    Tui,
    /// Inspect and toggle the domain OSes this daemon provides
    Os {
        #[command(subcommand)]
        action: OsAction,
    },
    /// Manage the embedded Hyphae-based agent communication layer:
    /// identities, contacts, and relays (COMM-HYPHAE.md §4). A REST client
    /// of `/api/v1/comm/*`, same shape as `agent24 os`.
    Comm {
        #[command(subcommand)]
        action: CommAction,
        /// 原样输出完整 JSON 响应
        #[arg(long, global = true)]
        json: bool,
    },
    /// Serve agent24d as an MCP server over stdio, so an external MCP client
    /// (Claude Desktop, another agent) can run tasks on it and introspect it.
    /// Risky actions are still approved on THIS host, never by the caller (E4).
    Mcp,
    /// Serve Agent24 as an ACP agent over newline-delimited JSON-RPC on stdio.
    /// Modules that drive an agent session use this bridge.
    Acp,
    /// Export/delete the local decision log (D0-2; `docs/agent/PLAN-DECIDE.md`
    /// §2.1-§2.3). No export/delete route exists, so these use the offline
    /// database gate — see `cmd_decide`. `profile` is the exception: a
    /// read-only daemon GET.
    Decide {
        #[command(subcommand)]
        action: DecideAction,
    },
    /// Local hardware inspection (HW-1). Does NOT go through the daemon.
    Hw {
        #[command(subcommand)]
        action: HwAction,
    },
    /// 生成或校验 OS 包的 files.json，或打印清单语义摘要。不连接 daemon，也不验签名。
    #[command(name = "package-integrity")]
    PackageIntegrity {
        #[command(subcommand)]
        action: package_integrity::Action,
    },
    /// 会话：列出、读取、改名、归档
    Session {
        #[command(subcommand)]
        action: query::SessionAction,
    },
    /// run：列出、读取、取消，或列出 peer 可见的 run（桌面端 Runs 页）
    #[command(alias = "runs")]
    Run {
        #[command(subcommand)]
        action: query::RunAction,
    },
    #[command(about = "查看入站名单、策略和事件")]
    Inbound {
        #[command(subcommand)]
        action: query::InboundAction,
        #[arg(long, global = true, help = "原样输出 JSON 响应")]
        json: bool,
    },
    #[command(about = "查看停靠态 daemon 的迁移诊断")]
    Migration {
        #[command(subcommand)]
        action: query::MigrationAction,
        #[arg(long, global = true, help = "原样输出 JSON 响应")]
        json: bool,
    },
    /// 管理长期授权（用 tools grants 查看）
    #[command(subcommand)]
    Grant(query::GrantAction),
    /// 管理工具风险覆盖规则（用 tools overrides 查看）
    #[command(subcommand)]
    ToolOverride(query::ToolOverrideAction),
    #[command(about = "列出或遗忘个人记忆断言、读取或设置暂停开关")]
    Memory {
        #[command(subcommand)]
        action: query::MemoryAction,
    },
    /// 定时任务：列出、读取、创建、修改、删除、立即触发（桌面端 Schedules 页）
    #[command(alias = "schedules")]
    Schedule {
        #[command(subcommand)]
        action: query::ScheduleAction,
    },
    /// 本次 daemon 启动以来的 token / 费用（只读）
    Usage {
        #[arg(long, help = "原样输出 JSON 响应")]
        json: bool,
    },
    /// 模型调用耗时：逐行，或 --summary 汇总（只读）
    Timings {
        /// 按 source、model、step 汇总
        #[arg(long)]
        summary: bool,
        /// 只看这个 source（不能和 --summary 一起用）
        #[arg(long)]
        source: Option<String>,
        /// 时间下界，原样传给 timing store
        #[arg(long)]
        since: Option<String>,
        /// 条数。daemon 默认 500，上限 5000（不能和 --summary 一起用）
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long, help = "原样输出 JSON 响应")]
        json: bool,
    },
    /// 模块工具授权：列出或导出（只读）
    Consent {
        #[command(subcommand)]
        action: query::ConsentAction,
    },
    /// 模块工具授权卡片与决定
    ModuleConsents {
        #[command(subcommand)]
        action: module_tools::Action,
    },
    #[command(about = "查询和处理运行审批、草稿与模块审批")]
    Approval {
        #[command(subcommand)]
        action: query::ApprovalAction,
    },
    /// 工具清单、长期授权、风险覆盖（只读）
    Tools {
        #[command(subcommand)]
        action: query::ToolsAction,
    },
    /// 技能：列出、查看、导入、重扫、经桌面确认的激活，以及用已激活技能跑一句提示
    Skill {
        #[command(subcommand)]
        action: skills::SkillAction,
        /// 原样输出 JSON 响应
        #[arg(long, global = true)]
        json: bool,
    },
    /// 开发工具。`A24_DEV_TOOL=1` 才可用。
    Dev {
        #[command(subcommand)]
        action: DevAction,
    },
}

#[derive(Subcommand)]
enum ModelsAction {
    /// Set the resident daemon's default chat model after approval in the app
    SetDefault {
        model: String,
        #[arg(long)]
        json: bool,
    },
    /// Ask the model gateway which local chat model fits this machine
    Recommend {
        #[arg(long)]
        json: bool,
    },
    /// List locally installed models and their kinds
    Local {
        #[arg(long)]
        json: bool,
    },
}

/// `agent24 dev …`
#[derive(Subcommand)]
enum DevAction {
    /// 经桌面确认签发 8 小时微信桥令牌，写入状态目录 dev/wechat-bridge.token。
    /// `--revoke` 撤销该文件里的令牌并删除文件。
    BridgeToken {
        /// 撤销令牌文件中的 capability id，成功后删除文件
        #[arg(long)]
        revoke: bool,
    },
}

/// `agent24 hw …` (HW-1).
#[derive(Subcommand)]
enum HwAction {
    /// Probe this machine now and print JSON: profile, level, usable_bytes,
    /// reasons. `A24_HW_BUDGET_CAP_GB=<n>` simulates a smaller machine.
    Probe,
}

/// `agent24 decide …` (D0-2).
#[derive(Subcommand)]
enum DecideAction {
    /// Export the decision log as JSONL — one line per decision, including
    /// every outcome recorded against it (§2.1/§2.3: "可查看、导出（JSONL）").
    Export {
        /// Required for now: JSONL is the only export shape PLAN-DECIDE.md
        /// asks for. Kept as an explicit flag (rather than assumed) so a
        /// future second shape cannot silently change today's default.
        #[arg(long)]
        jsonl: bool,
        /// Only decisions at this decision point (e.g. `retain.intent`).
        #[arg(long)]
        point: Option<String>,
        /// Only decisions at/after this ISO-8601 timestamp.
        #[arg(long)]
        since: Option<String>,
    },
    /// Delete entries from the decision log — exactly one granularity per
    /// invocation (§2.3: "按条删除、按 point 删除、全部删除").
    Delete {
        #[command(subcommand)]
        action: DecideDeleteAction,
    },
    /// 读取硬件档位与决策模型有效档（只读，走 daemon）
    Profile {
        #[arg(long, help = "原样输出 JSON 响应")]
        json: bool,
    },
}

#[derive(Subcommand)]
enum DecideDeleteAction {
    /// Delete one decision (and its outcomes) by id.
    Id {
        /// The `decision_id` field, as printed by `export`.
        decision_id: String,
    },
    /// Delete every decision recorded at one decision point.
    Point { point: String },
    /// Delete the ENTIRE decision log. Destructive — requires `--confirm`.
    All {
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand)]
enum OsAction {
    /// 调用已配对模块清单中声明的命令
    Command {
        name: String,
        command: String,
        /// 传给模块的 JSON 对象
        #[arg(long, default_value = "{}")]
        body: String,
    },
    /// Explicitly trust a macOS Developer ID team (daemon required; next verification)
    TrustTeam { team_id: String },
    /// Remove an added team; the built-in team cannot be removed (does not stop running modules)
    UntrustTeam { team_id: String },
    /// List trusted teams; the built-in team is marked and cannot be removed
    TrustedTeams,
    /// Show every domain OS the daemon knows about, and what it did with each
    List {
        #[arg(long)]
        json: bool,
    },
    // `Disable`'s line EXPIRED with SUP-5: the daemon's disable path now drains
    // and stops a running out-of-process module at once, so that line says so,
    // and keeps "the next daemon start" only for a compiled-in module, which
    // nothing stops at runtime. The test that pins it is
    // `a_disable_drains_and_stops_the_running_package` (agent24d
    // `tests/daemon_modules.rs`).
    //
    // `Enable`'s line is STILL true, for one reason only: nothing starts a
    // module at runtime — a switched-on module waits for the next start. What
    // makes it false is the daemon spawning a module at runtime (not planned:
    // the user's decision D2 was hot disable only). Whoever does that changes
    // this line, the `os_routes.rs` module docs, and `restart_required` for an
    // enable, together.
    //
    // The note lives here rather than in the follow-ups ledger so that it is
    // read by whoever changes the thing that makes it false.
    /// Turn one on (applies at the next daemon start)
    Enable {
        /// Module name, e.g. sin90
        name: String,
    },
    /// Turn one off (a running out-of-process module stops taking requests now, drains for up to 30s, then is stopped; a compiled-in one at the next daemon start)
    Disable { name: String },
    /// Install a domain-OS package directory (takes effect at the next daemon start)
    ///
    /// Unlike list/enable/disable this does NOT go through the daemon, and does not
    /// need one running. Installing writes files; the daemon reads them when it
    /// starts. Routing it through the daemon would make writing depend on someone
    /// reading — and would mean you cannot install a module while the daemon is
    /// down, which is exactly when you are most likely to be fixing one.
    Install {
        /// Directory containing `domain-os.yml`
        path: PathBuf,
        /// 已签名的市场条目 JSON；安装时验签并钉住到状态目录
        #[arg(long, conflicts_with = "dev")]
        entry: Option<PathBuf>,
        /// 开发模式：只对本机目录生效，不校验 Developer ID 签名（可执行文件至少要 ad-hoc 签名），仍校验 files.json、仍进沙箱、仍需同意；仅供开发，正式分发必须签名
        #[arg(long)]
        dev: bool,
        /// 跳过开发模式的确认（非交互环境必须带）
        #[arg(long, requires = "dev")]
        yes: bool,
    },
    /// Remove an installed domain-OS package (takes effect at the next daemon start)
    ///
    /// File removal works with the daemon down, same as install. If a daemon is
    /// reachable, a running module of it is also told to stop now (best-effort).
    /// If no daemon was reachable at all, a module of it still running elsewhere
    /// keeps serving until its own next restart, which answers
    /// 409 `os_package.<code>` instead of crash-looping. If a daemon WAS reachable but
    /// could not confirm the stop, `agent24 os list` shows why — that module will
    /// not restart on its own from this.
    Uninstall { name: String },
    /// A3: manage attached modules (a user-started process registering
    /// itself against a running daemon — `docs/design/A3-ATTACHED-MODULE.md`
    /// §3). Unlike install/uninstall this always goes through the daemon:
    /// the registry it writes to (`attached.json`) is daemon-owned the same
    /// way `os.json` is.
    Attach {
        #[command(subcommand)]
        action: OsAttachAction,
    },
    /// Let first-party clients write to a module's current HTTP routes
    /// (capabilities mode). ProductHost executes directly; first-party clients
    /// require approval in the Agent24 app. A new module version or route set
    /// needs a new delegation.
    Delegate {
        /// Module name, e.g. documents
        name: String,
    },
    /// Activate a verified bundled package that was installed after startup.
    /// The daemon uses only its own package directory. `NAME` must be a
    /// package bundled with the desktop; the daemon rejects any other name.
    Adopt {
        /// Bundled package name
        name: String,
    },
    /// Install and activate a bundled package from the desktop staging slot.
    /// Takes no path: the daemon installs only what the desktop already
    /// verified and staged. `NAME` must be a package bundled with the
    /// desktop; the daemon rejects any other name.
    BundledInstall {
        /// Bundled package name
        name: String,
    },
    /// Kernel-capability consent for an OS module that is not bundled with the desktop
    Consent {
        #[command(subcommand)]
        action: OsConsentAction,
    },
}

/// `agent24 os consent show|grant|revoke`.
#[derive(Subcommand)]
enum OsConsentAction {
    /// Print the card: fingerprint, and one sentence per capability
    Show {
        /// Module name
        name: String,
    },
    /// Store the checked subset. The fingerprint must be the one `show` just printed.
    Grant {
        /// Module name
        name: String,
        /// Fingerprint printed by `show`
        #[arg(long)]
        fingerprint: String,
        /// Comma-separated capability ids. Empty is a refusal.
        #[arg(long)]
        capabilities: String,
    },
    /// Delete the record. The next start holds no kernel capabilities.
    Revoke {
        /// Module name
        name: String,
    },
}

/// `agent24 os attach …` (A3-2a; §3.2/§3.6).
#[derive(Subcommand)]
enum OsAttachAction {
    /// Register (first time) or rotate the token of an already-registered
    /// attached module, from a `domain-os.yml`-shaped manifest file.
    ///
    /// Prints the new token on success — SAVE IT, the daemon never shows it
    /// again (`GET`/`os attach list` never include it, §3.2/§3.3).
    Add {
        /// Path to the manifest file (§3.1)
        manifest: PathBuf,
        /// Confirm a registration that WIDENS privacy (first-time
        /// `remote_allowed`, or a new capability, §3.5). Only takes effect
        /// when stdin is a TTY and the prompt is answered "yes" — run
        /// non-interactively (as AgentEar's own auto-pairing does), this
        /// flag has no effect and a relaxing manifest is refused by the
        /// daemon (`relax_requires_confirmation`). This is deliberate: A3
        /// does not let an unattended process silently widen its own
        /// privacy.
        #[arg(long)]
        allow_remote: bool,
        /// Print exactly one JSON object to stdout: the same shape as the
        /// daemon's `201`/`200` body on success, or `{"error":{...}}` on
        /// failure (§3.6) — what AgentEar's own auto-pairing parses.
        #[arg(long)]
        json: bool,
    },
    /// List attached modules (never shows the token, §3.2)
    List {
        #[arg(long)]
        json: bool,
    },
    /// Revoke (de-register) an attached module. `revoke` is accepted as an
    /// alias — the design doc's own CLI contract (§3.6) spells this verb
    /// `revoke`; this project's task brief spelled it `remove`. Both work.
    #[command(alias = "revoke")]
    Remove {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Enable an attached module
    Enable {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Disable an attached module
    Disable {
        name: String,
        #[arg(long)]
        json: bool,
    },
}

/// `agent24 comm …` (COMM-2a/2b; COMM-HYPHAE.md §4's CLI/REST 1:1 mapping).
#[derive(Subcommand)]
enum CommAction {
    /// Download, verify, and set up the pinned Hyphae component
    Install {
        #[arg(long)]
        json: bool,
    },
    /// 群聊管理与消息投递
    Groups {
        #[command(subcommand)]
        action: comm_groups::GroupsAction,
    },
    /// Manage Hyphae identities
    Identity {
        #[command(subcommand)]
        action: CommIdentityAction,
    },
    /// Manage Hyphae contacts
    Contact {
        #[command(subcommand)]
        action: CommContactAction,
    },
    /// Manage Hyphae relays
    Relay {
        #[command(subcommand)]
        action: CommRelayAction,
    },
    /// Import an existing, unmanaged `~/.hyphae` HOME (COMM-HYPHAE.md §4.1,
    /// D3). The source is only ever read — nothing is deleted, moved, or
    /// modified there (non-blocking probes of `outbox.json.lock` and, when
    /// present, `daemon.lock` aside).
    ///
    /// STOP the `hyphae` daemon using `from` before running this. The
    /// server-side probes catch a daemon mid-outbox-operation, and — only
    /// on a Hyphae build that ships `daemon.lock` (Hyphae#104+) — an idle
    /// one too, but neither can prove every daemon touching this HOME has
    /// actually stopped.
    Import {
        /// The old Hyphae HOME to import — the directory that used to be
        /// `$HOME` when `hyphae` ran unmanaged (i.e. the parent of its own
        /// `.hyphae/`, not `.hyphae` itself).
        from: PathBuf,
        /// Confirm the import. Required even with `--dry-run` — import
        /// always needs an explicit confirmation (COMM-HYPHAE.md §4's
        /// `confirm_required` row). Make sure the `hyphae` daemon using
        /// `from` is stopped before passing this — see the command's own
        /// help text above.
        #[arg(long)]
        yes: bool,
        /// Only validate the source and report identity/contact/outbox
        /// counts; never writes a password or touches the real Hyphae
        /// HOME.
        #[arg(long)]
        dry_run: bool,
    },
    /// Verify and temporarily unlock the encrypted Hyphae keystore
    Unlock {
        /// Also persist the verified password in the OS keychain
        #[arg(long)]
        remember: bool,
    },
    /// Manage the Hyphae daemon `agent24d` supervises (COMM-4a)
    Daemon {
        #[command(subcommand)]
        action: CommDaemonAction,
    },
    /// Send a message (COMM-3; COMM-HYPHAE.md §4/§5.1). There is no "resend"
    /// anywhere under `comm` — `outbox retry` is the only way to retry an
    /// already-sent message, and it reuses the original event_id.
    Send {
        /// Recipient nickname or npub
        to: String,
        /// Message content (COMM-HYPHAE.md §3 M7: this goes to Hyphae via
        /// argv, so it is visible to `ps` run by other users on this host)
        content: String,
        /// Sender identity nickname (defaults to the default identity)
        #[arg(long)]
        from: Option<String>,
        /// Send unencrypted (encrypted is the default)
        #[arg(long)]
        no_encrypt: bool,
    },
    /// Read received message history — pull-based, not push-based (see
    /// `pull`): a daemon normally keeps this current; without one, run
    /// `pull` first to see new messages here.
    History {
        /// Identity nickname to read as (defaults to the default identity)
        #[arg(long = "as")]
        as_: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
        /// Show the two-way conversation with this contact (nickname or npub)
        /// instead of the received-only inbox
        #[arg(long)]
        with: Option<String>,
    },
    /// Manually pull new inbound messages once. The daemon's own relay
    /// polling normally does this automatically (COMM-4a); use this only
    /// when no daemon is managing the relay connection for you.
    Pull {
        #[arg(long = "as")]
        as_: Option<String>,
    },
    /// Manage the outbox (queued/failed sends)
    Outbox {
        #[command(subcommand)]
        action: CommOutboxAction,
    },
}

#[derive(Subcommand)]
enum CommDaemonAction {
    /// Show the supervised Hyphae daemon's state
    Status,
    /// Start the Hyphae daemon
    Start,
    /// Stop the Hyphae daemon
    Stop,
}

#[derive(Subcommand)]
enum CommIdentityAction {
    /// List every identity
    List,
    /// Create a new identity (the very first one encrypts the keystore and
    /// generates its password automatically — see COMM-HYPHAE.md §6.4)
    Create {
        nickname: String,
        /// Make this the default identity
        #[arg(long)]
        default: bool,
    },
    /// Switch the default identity
    Use { nickname: String },
}

#[derive(Subcommand)]
enum CommContactAction {
    /// List every contact
    List,
    /// Add a contact
    Add {
        nickname: String,
        npub: String,
        #[arg(long)]
        role: Option<String>,
    },
    /// Rename a contact by nickname or npub
    Rename { name: String, new: String },
    /// Remove a contact; chat history and friend relations are kept
    Remove { name: String },
}

#[derive(Subcommand)]
enum CommRelayAction {
    /// Show the configured relays and whether they were actually configured
    /// (vs. Hyphae's own built-in default, COMM-HYPHAE.md §9 R1)
    List,
    /// Replace the relay set — one call, full replace, not an incremental add
    Set {
        /// One or more `ws://`/`wss://` relay urls (1..=8)
        #[arg(required = true)]
        relays: Vec<String>,
    },
    /// Probe a relay (or every configured one) for connectivity
    Probe { url: Option<String> },
}

#[derive(Subcommand)]
enum CommOutboxAction {
    /// List outbox entries
    List {
        /// Only entries that have failed at least once
        #[arg(long)]
        failed_only: bool,
    },
    /// Retry a queued/failed outbox entry — reuses its original event_id,
    /// never mints a new one
    Retry { event_id: String },
    /// Clear local outbox bookkeeping (never un-sends an event a relay
    /// already accepted)
    Clear {
        /// Required: this is a destructive, local-only operation
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        min_failures: Option<u32>,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Start agent24d in the background (no-op if already running)
    Start,
    /// Show daemon status
    Status,
    /// Stop the running daemon
    Stop,
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install the LaunchAgent so the daemon starts at login and self-heals
    Install,
    /// Stop and remove the LaunchAgent
    Uninstall,
    /// Report whether the installed LaunchAgent plist is stale or current
    Plist {
        /// Refresh the template and app resource paths, preserving the installed environment
        #[arg(long)]
        refresh: bool,
    },
    /// Show whether 24/7 operation is installed and loaded
    Status,
}

struct Endpoint {
    base: String,
    /// The bearer in legacy / ephemeral mode. Empty in capabilities mode:
    /// there the enrolled token stays in the session's `Zeroizing` buffer and
    /// is read through [`Endpoint::token`], so no plain copy is kept (#1446 F4).
    token: String,
    /// Ephemeral child to terminate when the CLI exits (standalone mode)
    child: Option<tokio::process::Child>,
    /// Capabilities-mode enrolment (CORE-2 S4): holds the live enrolment
    /// connection that `elevate` needs. `None` in legacy/ephemeral mode.
    session: Option<Box<enroll::Session>>,
}

enum Bearer<'a> {
    Legacy(&'a str),
    Enrolled(tokio::sync::watch::Ref<'a, zeroize::Zeroizing<String>>),
}

impl std::ops::Deref for Bearer<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Legacy(token) => token,
            Self::Enrolled(token) => token,
        }
    }
}

impl Endpoint {
    fn token(&self) -> Bearer<'_> {
        match &self.session {
            Some(session) => Bearer::Enrolled(session.token.borrow()),
            None => Bearer::Legacy(&self.token),
        }
    }
}

const HOST_AUTHORITY_UNAVAILABLE: &str = "host authority unavailable";

/// The shutdown part of `agent24 daemon status` (SHUT-1c): the budgets and
/// the bound they give, anything rejected, the daemon before this one, and
/// which modules its shutdown found too slow — each with the knob to turn.
fn shutdown_lines(r: &agent24_protocol::ShutdownReport) -> Vec<String> {
    let mut out = vec![format!(
        "shutdown · drain {}ms · stop grace {}ms · exits within {}ms of SIGTERM",
        r.drain_ms, r.stop_grace_ms, r.exit_bound_ms
    )];
    for w in &r.config_warnings {
        out.push(format!("  ! {w}"));
    }
    match (&r.last_shutdown, r.previous.as_str()) {
        _ if r.ephemeral => {}
        (Some(last), "clean") => out.push(format!(
            "  previous shutdown: {} ({}ms)",
            last.stop_result, last.took_ms
        )),
        (_, "no_history") => {}
        (_, other) => out.push(format!(
            "  previous shutdown: {other}{}",
            r.previous_detail
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default()
        )),
    }
    if let Some(last) = &r.last_shutdown {
        if !last.killed_after_grace.is_empty() {
            out.push(format!(
                "  SIGKILLed after their stop grace: {} — raise A24_COMPONENT_STOP_GRACE_MS \
                 (then re-run `agent24 service install` for the launchd service)",
                last.killed_after_grace.join(", ")
            ));
        }
        if !last.cut_requests.is_empty() {
            out.push(format!(
                "  requests cut when the drain ran out: {} — raise A24_MODULE_DRAIN_MS",
                last.cut_requests.join(", ")
            ));
        }
    }
    out
}

/// Client for CLI/TUI → daemon calls, which always target `127.0.0.1` (see the
/// `format!("http://127.0.0.1:{}", state.port)` call sites below) and carry the
/// bearer token plus chat content.
///
/// FU-74: the default reqwest client reads `HTTP_PROXY`/`ALL_PROXY` and does
/// NOT bypass loopback for them, and follows redirects — either behaviour
/// would send the bearer token and message content somewhere other than the
/// daemon whenever the user's shell happens to export a proxy. The daemon
/// itself never redirects, so a 3xx means something else is impersonating it;
/// following it would hand over the bearer token to that impersonator.
fn client() -> reqwest::Client {
    agent24_protocol::client::loopback_client(Duration::from_secs(2))
}

async fn health_ok(base: &str, token: &str) -> bool {
    let req = client().get(format!("{base}/api/v1/health"));
    let req = if token.is_empty() {
        req
    } else {
        req.bearer_auth(token)
    };
    matches!(
        req.timeout(Duration::from_secs(3)).send().await,
        Ok(r) if r.status().is_success()
    )
}

fn discovery_health_token(state: &DaemonState) -> &str {
    &state.token
}

/// Resolve a discovery record for an operation that needs the host bearer.
/// Capability discovery is intentionally not upgraded into authority by
/// treating an absent token as an anonymous request.
fn host_token(state: &DaemonState) -> Result<&str, String> {
    state.bearer_token().map_err(|err| match err {
        HOST_AUTHORITY_UNAVAILABLE => HOST_AUTHORITY_UNAVAILABLE.to_owned(),
        _ => format!("invalid daemon discovery state: {err}"),
    })
}

fn endpoint_from_state(state: DaemonState) -> Result<Endpoint, String> {
    let token = host_token(&state)?.to_owned();
    Ok(Endpoint {
        base: format!("http://127.0.0.1:{}", state.port),
        token,
        child: None,
        session: None,
    })
}

/// Parse the ready line without ever manufacturing a host token for a
/// capability daemon. The daemon output remains backward-compatible: missing
/// `auth_mode` means legacy, and legacy ready lines must still carry `token`.
fn parse_ready_state(value: &serde_json::Value, pid: u32) -> Result<DaemonState, String> {
    if value["type"] != "ready" {
        return Err("not a daemon ready line".to_owned());
    }
    let port = value["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .ok_or_else(|| "ready line has invalid port".to_owned())?;
    let auth_mode = value
        .get("auth_mode")
        .cloned()
        .map(serde_json::from_value::<agent24_protocol::state_file::AuthMode>)
        .transpose()
        .map_err(|_| "ready line has unknown auth_mode".to_owned())?
        .unwrap_or_default();
    let token = value
        .get("token")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let protocol_version = value
        .get("protocol_version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|version| u32::try_from(version).ok());
    let state = DaemonState {
        port,
        token,
        pid,
        version: value["version"].as_str().unwrap_or("").to_owned(),
        generation: value["generation"].as_str().unwrap_or("").to_owned(),
        auth_mode,
        protocol_version,
        enroll_endpoint: value["enroll_endpoint"].as_str().map(str::to_owned),
        host_child: value.get("product_host_token").is_some(),
        startup_state: None,
    };
    state
        .validate()
        .map_err(|e| format!("invalid ready line: {e}"))?;
    Ok(state)
}

fn agent24d_binary() -> String {
    if let Some(bin) = std::env::var_os("AGENT24D_BIN") {
        return bin.to_string_lossy().into_owned();
    }
    // Default: agent24d next to this binary (release layout); dev fallback PATH
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("agent24d")))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "agent24d".to_owned())
}

/// Why `spawn_daemon` got no ready line.
#[derive(Debug)]
struct SpawnError {
    message: String,
    /// The start may have lost a concurrent-start race, so a winner may be
    /// coming up: the daemon said `already_running`, or it gave no reason.
    /// A daemon that said why it failed otherwise had no winner to wait for.
    maybe_raced: bool,
}

impl From<String> for SpawnError {
    fn from(message: String) -> Self {
        Self {
            message,
            maybe_raced: true,
        }
    }
}

impl From<&str> for SpawnError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

/// A SPEC-002 §4 `failed` line: what the daemon said before exiting.
fn start_failure(line: &serde_json::Value) -> SpawnError {
    let error = line["error"].as_str().unwrap_or("it gave no reason");
    SpawnError {
        message: format!("agent24d did not start: {error}"),
        maybe_raced: line["code"] == "already_running",
    }
}

#[cfg(target_os = "macos")]
fn cli_can_enroll() -> bool {
    // Both ends belong to this process. Use the same kernel audit token and
    // running-code checks as the endpoint, which still verifies every client.
    let Ok((socket, _peer)) = std::os::unix::net::UnixStream::pair() else {
        return false;
    };
    let Ok(token) = agent24_os_proc::peer_audit_token(&socket) else {
        return false;
    };
    agent24_os_proc::verify_code_identity(
        token,
        agent24_os_proc::DEVELOPER_ID_TEAM_ID,
        agent24_os_proc::ENROLL_IDENTIFIERS,
    )
    .is_ok()
}

#[cfg(not(target_os = "macos"))]
fn cli_can_enroll() -> bool {
    false
}

fn daemon_args(ephemeral: bool, can_enroll: impl FnOnce() -> bool) -> Vec<&'static str> {
    let mut args = vec!["serve", "--port", "0", "--auth-mode"];
    if !ephemeral && can_enroll() {
        args.extend(["capabilities", "--enroll-endpoint"]);
    } else {
        args.push("legacy-single-token");
        if ephemeral {
            args.push("--ephemeral");
        }
    }
    args
}

async fn spawn_daemon(ephemeral: bool) -> Result<(DaemonState, tokio::process::Child), SpawnError> {
    let bin = agent24d_binary();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(daemon_args(ephemeral, cli_can_enroll))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Ephemeral children die with the CLI no matter which return path runs
        // (early ? returns and panics included; SIGKILL of the CLI is the one
        // exception)
        .kill_on_drop(ephemeral);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {bin}: {e}"))?;
    let state = wait_daemon_ready(&mut child, Duration::from_secs(15)).await?;
    // The child's stderr is discarded. Report only an actual new legacy start.
    if state.auth_mode == state_file::AuthMode::LegacySingleToken {
        eprintln!(
            "agent24d: legacy single-token mode: write operations need no delegation; for testing only"
        );
    }
    Ok((state, child))
}

async fn wait_daemon_ready(
    child: &mut tokio::process::Child,
    budget: Duration,
) -> Result<DaemonState, SpawnError> {
    let result = async {
        let stdout = child.stdout.take().ok_or("no stdout from agent24d")?;
        let mut lines = BufReader::new(stdout).lines();
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let next = tokio::time::timeout_at(deadline, lines.next_line()).await;
            let line = match next {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => return Err("agent24d exited before ready line".into()),
                Ok(Err(e)) => return Err(format!("reading agent24d stdout: {e}").into()),
                Err(_) => return Err("agent24d did not become ready within 15s".into()),
            };
            let Ok(state) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if state["type"] == "ready" {
                let pid = child.id().unwrap_or(0);
                let parsed = parse_ready_state(&state, pid)?;
                return Ok(parsed);
            }
            if state["type"] == "failed" {
                return Err(start_failure(&state));
            }
        }
    }
    .await;
    if result.is_err() {
        // Startup never transferred ownership to the caller.
        let _ = child.kill().await;
    }
    result
}

/// What `connect` should do with a daemon `read_live` already found.
enum DiscoveredAttach {
    Ready(Endpoint),
    /// Protocol mismatch, or a capability daemon that still has no host bearer.
    /// `connect` returns this to the user and does not spawn another daemon.
    Incompatible(String),
    /// Capabilities-mode enrolment was attempted and refused (CORE-2 S4).
    /// Kept apart from `Incompatible` so `--json` can print the daemon's code.
    EnrollFailed(enroll::EnrollError),
    /// Nothing answered. `connect` may spawn an ephemeral daemon.
    Unreachable,
}

#[derive(serde::Deserialize)]
struct HealthAdvertisement {
    #[serde(default)]
    protocol_version: Option<u32>,
}

/// What `daemon status` reads from `GET /api/v1/health`. Unlike the strict
/// `Health` resource, a missing `protocol_version` is an old daemon, not a
/// parse error. Other fields added after that daemon shipped are skipped
/// the same way.
#[derive(serde::Deserialize)]
struct StatusHealth {
    #[serde(default)]
    version: String,
    #[serde(default)]
    backend: String,
    #[serde(default)]
    protocol_version: Option<u32>,
}

/// `Ok(None)` is a live daemon that did not advertise a protocol version
/// (an old `/health`). `Err` means the probe itself failed.
async fn fetch_protocol_version(base: &str, token: &str) -> Result<Option<u32>, ()> {
    let req = client().get(format!("{base}/api/v1/health"));
    let req = if token.is_empty() {
        req
    } else {
        req.bearer_auth(token)
    };
    let response = req
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    match response.json::<HealthAdvertisement>().await {
        Ok(body) => Ok(body.protocol_version),
        // A 200 that is not the health object is still a live peer we must
        // not attach to, and must not paper over by spawning a second daemon.
        Err(_) => Ok(None),
    }
}

fn incompatible_daemon_error(daemon: Option<u32>, client: u32, recorded: Option<u32>) -> String {
    let reason = match agent24_protocol::protocol_compatibility(daemon, client) {
        Err(reason) => reason,
        Ok(()) => "协议版本不兼容".to_owned(),
    };
    let daemon_label = match daemon {
        Some(version) => version.to_string(),
        None => "未知".to_owned(),
    };
    let recorded_note = match recorded {
        Some(version) => format!("daemon.json 记录的协议版本为 {version}。"),
        None => "daemon.json 没有记录协议版本。".to_owned(),
    };
    format!(
        "无法接入 daemon：{reason}。daemon 协议版本 {daemon_label}，客户端协议版本 {client}。\
         {recorded_note}\
         请升级较旧的一方，使两边协议版本一致，然后先 agent24 daemon stop 再 agent24 daemon start（或 service install）。\
         协议版本不一致时不要继续使用这个 daemon。"
    )
}

/// `enroll_if_possible = false` keeps the pre-S4 answer for capabilities mode
/// (`host authority unavailable`): best-effort callers such as the uninstall
/// hot-stop must not pop an approval prompt or enrol just to probe.
async fn attach_discovered_with(state: &DaemonState, enroll_if_possible: bool) -> DiscoveredAttach {
    attach_as(state, enroll_if_possible, None).await
}

async fn attach_as(
    state: &DaemonState,
    enroll_if_possible: bool,
    role: Option<&str>,
) -> DiscoveredAttach {
    // Probe first. A leftover daemon.json with no protocol_version, or a
    // record that names another version, must not refuse a port that is
    // down or a live daemon that actually speaks this protocol. The record
    // is quoted only after a successful probe.
    let base = format!("http://127.0.0.1:{}", state.port);
    let daemon_protocol = match fetch_protocol_version(&base, discovery_health_token(state)).await {
        Ok(version) => version,
        Err(()) => {
            if state.auth_mode.is_capabilities() {
                // Health is deliberately anonymous, but it never grants the
                // bearer needed by the operation that called `connect`.
                return DiscoveredAttach::Incompatible(HOST_AUTHORITY_UNAVAILABLE.to_owned());
            }
            return DiscoveredAttach::Unreachable;
        }
    };
    attach_probed(state, base, daemon_protocol, enroll_if_possible, role).await
}

async fn attach_probed(
    state: &DaemonState,
    base: String,
    daemon_protocol: Option<u32>,
    enroll_if_possible: bool,
    role: Option<&str>,
) -> DiscoveredAttach {
    let client_version = agent24_protocol::PROTOCOL_VERSION;
    if agent24_protocol::protocol_compatibility(daemon_protocol, client_version).is_err() {
        return DiscoveredAttach::Incompatible(incompatible_daemon_error(
            daemon_protocol,
            client_version,
            state.protocol_version,
        ));
    }
    if state.auth_mode.is_capabilities() {
        if let (true, Some(socket)) = (enroll_if_possible, state.enroll_endpoint.as_deref()) {
            // The session's `enrolled` frame must name `state.port`, or the
            // token would go to whoever listens there (#1446 F1).
            let enrolled = enroll::enroll(
                std::path::Path::new(socket),
                &state.generation,
                state.port,
                role,
            )
            .await;
            return match enrolled {
                Ok(session) => DiscoveredAttach::Ready(Endpoint {
                    base,
                    token: String::new(),
                    child: None,
                    session: Some(Box::new(session)),
                }),
                Err(err) => DiscoveredAttach::EnrollFailed(err),
            };
        }
        return DiscoveredAttach::Incompatible(HOST_AUTHORITY_UNAVAILABLE.to_owned());
    }
    match endpoint_from_state(state.clone()) {
        Ok(endpoint) => DiscoveredAttach::Ready(endpoint),
        Err(err) => DiscoveredAttach::Incompatible(err),
    }
}

/// Attached if a live daemon is discoverable, healthy, and on this protocol.
/// An incompatible daemon is an error: do not attach, and do not spawn another.
/// Standalone (ephemeral) only when nothing is there to attach to.
async fn connect() -> Result<Endpoint, String> {
    connect_detailed().await.map_err(|e| e.message)
}

/// Like [`connect`], but keeps the machine-readable error code for `--json`
/// callers (`daemon_unavailable` unless enrolment itself said otherwise).
async fn connect_detailed() -> Result<Endpoint, enroll::EnrollError> {
    connect_as(None).await
}

async fn connect_as(role: Option<&str>) -> Result<Endpoint, enroll::EnrollError> {
    let unavailable = |message: String| enroll::EnrollError {
        code: "daemon_unavailable".to_owned(),
        message,
    };
    if let Some(state) = state_file::read_live() {
        match attach_as(&state, true, role).await {
            DiscoveredAttach::Ready(endpoint) => return Ok(endpoint),
            DiscoveredAttach::Incompatible(err) => return Err(unavailable(err)),
            DiscoveredAttach::EnrollFailed(err) => return Err(err),
            DiscoveredAttach::Unreachable => {}
        }
    }
    let (state, child) = spawn_daemon(true)
        .await
        .map_err(|err| unavailable(err.message))?;
    let base = format!("http://127.0.0.1:{}", state.port);
    Ok(Endpoint {
        base,
        token: host_token(&state).map_err(unavailable)?.to_owned(),
        child: Some(child),
        session: None,
    })
}

async fn finish(mut ep: Endpoint) {
    if let Some(child) = ep.child.as_mut() {
        let _ = child.kill().await;
    }
}

/// Attaches to an already-running, healthy daemon; NEVER starts one (unlike
/// `connect`, which falls back to `spawn_daemon` when none is found) — for a
/// best-effort step (FU-61's `uninstall` hot-disable) that must not bring up
/// a fresh ephemeral daemon, which could run the very package being removed.
///
/// `Ok(None)` if no live daemon is discoverable or healthy. `Err` is a daemon
/// that is up but must not be used; callers keep that error and do not send.
async fn attach_only() -> Result<Option<Endpoint>, String> {
    attach_only_with_enrollment(false).await
}

async fn attach_only_with_enrollment(enroll: bool) -> Result<Option<Endpoint>, String> {
    match state_file::read_live() {
        Some(state) => attach_only_from(&state, enroll).await,
        None => Ok(None),
    }
}

async fn attach_only_from(state: &DaemonState, enroll: bool) -> Result<Option<Endpoint>, String> {
    // Same checks as `connect`: probe `/health` first, then the live
    // advertisement. `Ok(None)` only when there is nothing to attach to.
    match attach_discovered_with(state, enroll).await {
        DiscoveredAttach::Ready(endpoint) => Ok(Some(endpoint)),
        DiscoveredAttach::Unreachable => Ok(None),
        // Capability discovery has no host bearer. Callers already treat that
        // as "nothing to attach to". A protocol mismatch must stay an error
        // so os enable/disable and the uninstall hot-stop do not send.
        DiscoveredAttach::Incompatible(err) if err == HOST_AUTHORITY_UNAVAILABLE => Ok(None),
        DiscoveredAttach::Incompatible(err) => Err(err),
        DiscoveredAttach::EnrollFailed(err) => Err(err.message),
    }
}

/// Serve agent24d as an MCP server over stdio (E4). Attaches to the running
/// daemon (or a private ephemeral one) and proxies a curated, host-gated surface
/// to it. Runs until the MCP client closes stdin.
async fn cmd_mcp() -> Result<(), String> {
    let ep = connect_as(Some("mcp-bridge"))
        .await
        .map_err(|e| e.message)?;
    // C-04: `agent24_run` gets a total time limit (default 600s).
    let run_timeout = agent24_mcp::server::parse_run_timeout(
        std::env::var(agent24_mcp::server::RUN_TIMEOUT_ENV)
            .ok()
            .as_deref(),
    );
    use agent24_mcp::server::Agent24Server;
    let server = if let Some(session) = &ep.session {
        let token = session.token.clone();
        Agent24Server::with_token_provider(ep.base.clone(), move || token.borrow().to_string())
    } else {
        Agent24Server::new(ep.base.clone(), ep.token.clone())
    };
    let result = server
        .with_run_timeout(run_timeout)
        .serve_stdio()
        .await
        .map_err(|e| e.to_string());
    finish(ep).await;
    result
}

/// Serve the running daemon through the Agent Client Protocol over stdio.
/// Prototype-first: the bridge reuses the daemon's existing run/session/event
/// APIs; richer ACP capabilities are added only after the M4 product path runs.
async fn cmd_acp() -> Result<(), String> {
    let ep = connect_as(Some("acp-bridge"))
        .await
        .map_err(|e| e.message)?;
    let result = acp::serve(&ep).await;
    finish(ep).await;
    result
}

async fn cmd_dev(action: DevAction) -> Result<(), String> {
    match action {
        DevAction::BridgeToken { revoke } => cmd_bridge_token(revoke).await,
    }
}

/// Enrol, ask the desktop to confirm, and write the dev-bridge file.
///
/// Stdout is the path and `expires_at` only. The bearer stays in the file.
/// The development switch is checked before any daemon request, so a closed
/// CLI gate never asks for elevation. A daemon that was not started with
/// `A24_DEV_TOOL=1` answers 404 on the first POST; that is not
/// `presence_required`, so this command does not ask the desktop either.
async fn cmd_bridge_token(revoke: bool) -> Result<(), String> {
    if !bridge_token::dev_tool_enabled() {
        return Err(bridge_token::DEV_TOOL_REQUIRED.to_owned());
    }
    if revoke {
        return cmd_bridge_token_revoke().await;
    }
    let Some(ep) = attach_only_with_enrollment(true).await? else {
        return Err(
            "找不到运行中的 agent24d。先以 capabilities 模式启动它（A24_DEV_TOOL=1），再运行 agent24 dev bridge-token。"
                .to_owned(),
        );
    };
    let root = match agent24_protocol::data_dir::data_dir() {
        Ok(root) => root,
        Err(err) => {
            finish(ep).await;
            return Err(err.to_string());
        }
    };
    // Remember the id before the new file replaces it. Revoke only after the
    // new bearer is on disk, so a failed issue or write leaves the old bearer
    // usable. A failed revoke is a warning and does not roll back the file.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let previous_id = bridge_token::live_bridge_id(&root, now);
    let reply = send_elevating(
        &ep,
        reqwest::Method::POST,
        "/api/v1/capabilities/bridge",
        None,
        Duration::from_secs(30),
        false,
    )
    .await
    .map_err(|err| {
        let (code, message) = err.parts();
        format!("{code}: {message}")
    });
    let reply = match reply {
        Ok(reply) => reply,
        Err(err) => {
            finish(ep).await;
            return Err(err);
        }
    };
    if !reply.status.is_success() {
        let status = reply.status;
        let body = reply.json_value().await;
        finish(ep).await;
        return Err(bridge_http_error(status, &body));
    }
    let body = reply.json_value().await;
    let Some(token_text) = body["token"].as_str().filter(|token| !token.is_empty()) else {
        finish(ep).await;
        return Err("签发响应没有令牌".to_owned());
    };
    let token = Zeroizing::new(token_text.to_owned());
    let expires_at = body["expires_at"].as_u64();
    let capability_id = body["capability_id"]
        .as_str()
        .filter(|id| bridge_token::capability_id_ok(id))
        .map(str::to_owned);
    let (Some(expires_at), Some(capability_id)) = (expires_at, capability_id) else {
        finish(ep).await;
        return Err("签发响应没有 expires_at 或 capability_id".to_owned());
    };
    let path = match bridge_token::write_bridge_token_at(
        &root,
        token.as_str(),
        expires_at,
        capability_id.as_str(),
    ) {
        Ok(path) => path,
        Err(err) => {
            let note = match send_elevating(
                &ep,
                reqwest::Method::POST,
                &format!("/api/v1/capabilities/{capability_id}/revoke"),
                None,
                Duration::from_secs(30),
                false,
            )
            .await
            {
                Ok(reply) if reply.status.is_success() => {
                    let _ = reply.json_value().await;
                    "已撤销刚签发的令牌。".to_owned()
                }
                Ok(reply) => {
                    let status = reply.status;
                    let body = reply.json_value().await;
                    format!(
                        "撤销刚签发的令牌没有成功（{}）。",
                        bridge_token::http_failure(status.as_u16(), &body)
                    )
                }
                Err(err) => {
                    let (code, message) = err.parts();
                    format!("撤销刚签发的令牌没有成功（{code}: {message}）。")
                }
            };
            finish(ep).await;
            return Err(format!("{err}。{note}"));
        }
    };
    if let Some(old_id) = previous_id
        .as_deref()
        .filter(|id| *id != capability_id.as_str())
    {
        revoke_previous_bridge_id(&ep, old_id).await;
    }
    finish(ep).await;
    print!("{}", bridge_token::stdout_lines(&path, expires_at));
    Ok(())
}

/// Best-effort revoke of an id captured before the new file was published.
///
/// A 404 `bridge_token_unknown` means the daemon restarted and that id is
/// already gone. That is not a warning. Any other failure is printed and
/// does not remove the new file. The bearer is not part of the warning.
async fn revoke_previous_bridge_id(ep: &Endpoint, old_id: &str) {
    let reply = send_elevating(
        ep,
        reqwest::Method::POST,
        &format!("/api/v1/capabilities/{old_id}/revoke"),
        None,
        Duration::from_secs(30),
        false,
    )
    .await;
    match reply {
        Ok(reply) if reply.status.is_success() => {
            let _ = reply.json_value().await;
        }
        Ok(reply) => {
            let status = reply.status;
            let body = reply.json_value().await;
            if let Some(warning) = bridge_token::previous_revoke_warning(status.as_u16(), &body) {
                eprintln!("{warning}");
            }
        }
        Err(err) => {
            let (code, message) = err.parts();
            eprintln!("撤销上一枚桥令牌没有成功（{code}: {message}）。新令牌已经写入。");
        }
    }
}

/// Revoke the id stored in the token file, then delete the file.
///
/// The id is read before the daemon is contacted. A missing file does not
/// request elevation.
async fn cmd_bridge_token_revoke() -> Result<(), String> {
    let root = agent24_protocol::data_dir::data_dir().map_err(|err| err.to_string())?;
    let capability_id = bridge_token::read_bridge_capability_id(&root)?;
    let Some(ep) = attach_only_with_enrollment(true).await? else {
        return Err(
            "找不到运行中的 agent24d。先以 capabilities 模式启动它（A24_DEV_TOOL=1），再运行 agent24 dev bridge-token --revoke。"
                .to_owned(),
        );
    };
    let reply = send_elevating(
        &ep,
        reqwest::Method::POST,
        &format!("/api/v1/capabilities/{capability_id}/revoke"),
        None,
        Duration::from_secs(30),
        false,
    )
    .await
    .map_err(|err| {
        let (code, message) = err.parts();
        format!("{code}: {message}")
    });
    let reply = match reply {
        Ok(reply) => reply,
        Err(err) => {
            finish(ep).await;
            return Err(err);
        }
    };
    if !reply.status.is_success() {
        let status = reply.status;
        let body = reply.json_value().await;
        finish(ep).await;
        if let Some(outcome) = bridge_token::revoke_reply_when_daemon_lost_the_id(
            &root,
            &capability_id,
            status.as_u16(),
            &body,
        ) {
            return outcome;
        }
        return Err(bridge_token::http_failure(status.as_u16(), &body));
    }
    finish(ep).await;
    let path = bridge_token::bridge_token_path(&root);
    // Only a 2xx reply reaches here. A different id in the file is kept.
    bridge_token::remove_bridge_token_if_id(&root, &capability_id)?;
    print!("{}\nrevoked\n", path.display());
    Ok(())
}

fn bridge_http_error(status: reqwest::StatusCode, body: &serde_json::Value) -> String {
    if status == reqwest::StatusCode::NOT_FOUND
        && body["error"]["code"].as_str() == Some("not_found")
    {
        return bridge_token::DAEMON_DEV_TOOL_REQUIRED.to_owned();
    }
    bridge_token::http_failure(status.as_u16(), body)
}

fn bearer(ep: &Endpoint, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let token = ep.token();
    if token.is_empty() {
        rb
    } else {
        rb.bearer_auth(&*token)
    }
}

/// Legacy replies retain reqwest's decoding and body-read error semantics.
/// Capabilities replies are buffered to inspect the presence_required code.
struct Reply {
    status: reqwest::StatusCode,
    body: ReplyBody,
}

enum ReplyBody {
    Legacy(reqwest::Response),
    Buffered(Vec<u8>),
}

impl Reply {
    async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T, String> {
        match self.body {
            ReplyBody::Legacy(res) => res.json().await.map_err(|e| e.to_string()),
            ReplyBody::Buffered(body) => serde_json::from_slice(&body).map_err(|e| e.to_string()),
        }
    }

    async fn json_value(self) -> serde_json::Value {
        self.json().await.unwrap_or_default()
    }

    fn presence_required(&self) -> bool {
        self.status == reqwest::StatusCode::FORBIDDEN
            && match &self.body {
                ReplyBody::Buffered(body) => serde_json::from_slice::<serde_json::Value>(body)
                    .is_ok_and(|value| value["error"]["code"] == "presence_required"),
                ReplyBody::Legacy(_) => false,
            }
    }
}

/// Why [`send_elevating`] produced no reply.
enum SendError {
    Http(reqwest::Error),
    /// Enrolment/elevation failed; carries the `--json` error code.
    Enroll(enroll::EnrollError),
}

impl SendError {
    /// `(code, message)` for the A3 §3.6 failure shape.
    fn parts(self) -> (String, String) {
        match self {
            Self::Http(e) => ("daemon_unavailable".to_owned(), e.to_string()),
            Self::Enroll(e) => (e.code, e.message),
        }
    }
}

/// `{"error":{"code","message"}}` with an explicit code.
fn error_envelope(code: &str, message: &str) -> serde_json::Value {
    serde_json::json!({"error": {"code": code, "message": message}})
}

const ELEVATION_UNAVAILABLE: &str =
    "旧令牌无法请求桌面确认。请改用已登记的第一方会话（capabilities 模式）或在桌面端操作。";

/// Send one daemon request. In capabilities mode (an enrolled session), a
/// `403 presence_required` is answered by one `elevate` round on the same
/// enrolment connection, then ONE retry carrying `X-Agent24-Elevation`.
/// Keep legacy writes available except for operations that require a session.
/// `body`, when present, is the exact JSON bytes sent (and hashed).
async fn send_elevating(
    ep: &Endpoint,
    method: reqwest::Method,
    path: &str,
    body: Option<Vec<u8>>,
    timeout: Duration,
    json_content: bool,
) -> Result<Reply, SendError> {
    // #2353 checks before discovery in query::elevated_write. Skill activation
    // checks before its initial GET. These existing denials also need a session.
    if ep.session.is_none()
        && match method {
            reqwest::Method::PUT => path == "/api/v1/models/default",
            reqwest::Method::POST => {
                path == "/api/v1/capabilities/bridge"
                    || (path.starts_with("/api/v1/capabilities/") && path.ends_with("/revoke"))
                    || (path.starts_with("/api/v1/os/")
                        && matches!(
                            path.rsplit('/').next(),
                            Some("delegation" | "kernel-consent" | "bundled-install")
                        ))
            }
            _ => false,
        }
    {
        return Err(SendError::Enroll(enroll::EnrollError {
            code: "elevation_unavailable".to_owned(),
            message: ELEVATION_UNAVAILABLE.to_owned(),
        }));
    }
    let url = format!("{}{path}", ep.base);
    let build = |grant: Option<&str>| {
        let mut rb = bearer(ep, client().request(method.clone(), &url)).timeout(timeout);
        if let Some(bytes) = &body {
            if json_content {
                rb = rb.header(reqwest::header::CONTENT_TYPE, "application/json");
            }
            rb = rb.body(bytes.clone());
        }
        if let Some(grant) = grant
            && let Ok(mut value) = reqwest::header::HeaderValue::from_str(grant)
        {
            value.set_sensitive(true);
            rb = rb.header("X-Agent24-Elevation", value);
        }
        rb
    };
    let response = build(None).send().await.map_err(SendError::Http)?;
    let Some(session) = &ep.session else {
        return Ok(Reply {
            status: response.status(),
            body: ReplyBody::Legacy(response),
        });
    };
    let first = read_reply(Ok(response)).await.map_err(SendError::Http)?;
    if !first.presence_required() {
        return Ok(first);
    }
    let grant = session
        .elevate(method.as_str(), path, body.as_deref().unwrap_or_default())
        .await
        .map_err(SendError::Enroll)?;
    read_reply(build(Some(grant.as_str())).send().await)
        .await
        .map_err(SendError::Http)
}

async fn send_elevating_json(
    ep: &Endpoint,
    method: reqwest::Method,
    path: &str,
    body: serde_json::Value,
    raw: bool,
) -> Result<String, String> {
    let reply = send_elevating(
        ep,
        method,
        path,
        Some(body.to_string().into_bytes()),
        Duration::from_secs(15),
        true,
    )
    .await
    .map_err(|e| e.parts().1)?;
    let status = reply.status;
    let text = match reply.body {
        ReplyBody::Legacy(res) => res.text().await.map_err(|e| e.to_string())?,
        ReplyBody::Buffered(bytes) => String::from_utf8(bytes).map_err(|e| e.to_string())?,
    };
    if !status.is_success() {
        return Err(format!("daemon returned {status}: {text}"));
    }
    let body: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("daemon returned {status} but the body is not JSON: {e}"))?;
    if raw {
        Ok(text)
    } else {
        serde_json::to_string_pretty(&body).map_err(|e| e.to_string())
    }
}

async fn read_reply(
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<Reply, reqwest::Error> {
    let res = sent?;
    let status = res.status();
    let body = res.bytes().await?.to_vec();
    Ok(Reply {
        status,
        body: ReplyBody::Buffered(body),
    })
}

fn chat_request(
    message: String,
    model: Option<String>,
    session: Option<String>,
    confirm_headroom: bool,
    stream: bool,
) -> ChatRequest {
    ChatRequest {
        thinking: None,
        headroom_confirmed: confirm_headroom,
        messages: vec![ChatMessage {
            role: "user".to_owned(),
            content: message,
        }],
        model,
        session_id: Some(
            session.unwrap_or_else(|| format!("chat_{}", uuid::Uuid::new_v4().simple())),
        ),
        persist: true,
        stream,
    }
}

fn receipt_line(receipt: agent24_protocol::MemoryReceipt) -> &'static str {
    match receipt {
        agent24_protocol::MemoryReceipt::Saved => "remembered",
        agent24_protocol::MemoryReceipt::PausedNotSaved => {
            "not remembered: personal memory is paused"
        }
        agent24_protocol::MemoryReceipt::Failed => "not remembered: saving it failed",
        agent24_protocol::MemoryReceipt::NotSaved => "this turn was not saved to the session",
        agent24_protocol::MemoryReceipt::Partial => {
            "conversation saved, but the memory itself was not"
        }
    }
}

fn print_chat_tail(body: &ChatResponse, record_id: Option<&str>) {
    println!("· {} tokens", body.usage.total_tokens);
    // What the daemon did with an explicit "记住…", never what the
    // reply claims (the desktop shows the same receipt).
    if let Some(receipt) = body.memory_receipt {
        println!("· {}", receipt_line(receipt));
    }
    if let Some(record_id) = record_id {
        println!("· iDoris record {record_id}");
    }
}

fn chat_failure(status: reqwest::StatusCode, body: &str) -> Result<(), String> {
    if serde_json::from_str::<agent24_protocol::ErrorEnvelope>(body)
        .is_ok_and(|body| body.error.code == "idoris_headroom_confirmation_required")
    {
        eprintln!(
            "iDoris needs reserved memory headroom. Resend with --confirm-headroom to confirm this request."
        );
    }
    Err(format!("daemon returned {status}: {body}"))
}

fn write_stdout(text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut out = std::io::stdout();
    out.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn take_sse_block(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            let block = buf.drain(..i + 2).collect();
            return Some(block);
        }
        if i + 3 < buf.len() && buf[i..i + 4] == *b"\r\n\r\n" {
            let block = buf.drain(..i + 4).collect();
            return Some(block);
        }
        i += 1;
    }
    None
}

fn sse_event(block: &[u8]) -> Option<(String, String)> {
    let text = std::str::from_utf8(block).ok()?;
    let mut event = String::new();
    let mut data = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("event:") {
            event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    (!event.is_empty()).then_some((event, data))
}

async fn render_chat_stream(mut res: reqwest::Response) -> Result<(), String> {
    let record_id = res
        .headers()
        .get("x-idoris-record-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut buf = Vec::new();
    let mut failure: Option<String> = None;
    let mut done: Option<ChatResponse> = None;
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        buf.extend_from_slice(&chunk);
        while let Some(block) = take_sse_block(&mut buf) {
            let Some((event, data)) = sse_event(&block) else {
                continue;
            };
            match event.as_str() {
                "delta" => {
                    let text = serde_json::from_str::<serde_json::Value>(&data)
                        .ok()
                        .and_then(|value| value["text"].as_str().map(str::to_owned))
                        .ok_or_else(|| format!("malformed chat delta: {data}"))?;
                    write_stdout(&text)?;
                }
                "done" => {
                    done = Some(
                        serde_json::from_str(&data)
                            .map_err(|e| format!("malformed chat done: {e}"))?,
                    );
                }
                "error" => {
                    if serde_json::from_str::<agent24_protocol::ErrorEnvelope>(&data).is_ok_and(
                        |body| body.error.code == "idoris_headroom_confirmation_required",
                    ) {
                        eprintln!(
                            "iDoris needs reserved memory headroom. Resend with --confirm-headroom to confirm this request."
                        );
                    }
                    failure = Some(format!("daemon returned error: {data}"));
                }
                _ => {}
            }
        }
    }
    if let Some(failure) = failure {
        return Err(failure);
    }
    let body = done.ok_or_else(|| "chat stream ended before done".to_owned())?;
    println!();
    print_chat_tail(&body, record_id.as_deref());
    Ok(())
}

async fn cmd_chat(req: ChatRequest, print_session: bool) -> Result<(), String> {
    let ep = connect().await?;
    let streaming = req.stream;
    let result = bearer(&ep, client().post(format!("{}/api/v1/chat", ep.base)))
        .header(reqwest::header::USER_AGENT, "agent24-cli")
        // A streamed answer may run to the gateway's 600s deadline.
        .timeout(Duration::from_secs(if streaming { 610 } else { 180 }))
        .json(&req)
        .send()
        .await;
    let out = match result {
        Ok(res) if res.status().is_success() && streaming => render_chat_stream(res).await,
        Ok(res) if res.status().is_success() => {
            let gateway_record_id = res
                .headers()
                .get("x-idoris-record-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body: ChatResponse = res.json().await.map_err(|e| e.to_string())?;
            println!("{}", body.message.content);
            print_chat_tail(&body, gateway_record_id.as_deref());
            Ok(())
        }
        Ok(res) => {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            chat_failure(status, &body)
        }
        Err(e) => Err(e.to_string()),
    };
    finish(ep).await;
    if out.is_ok()
        && print_session
        && let Some(id) = req.session_id
    {
        println!("· session {id}");
    }
    out
}

#[derive(Subcommand)]
enum ComponentsAction {
    /// One line per component: id, state, version and the capabilities it provides. With a
    /// capability token the daemon returns the redacted view (no reasons, ports or paths); in
    /// legacy auth mode it returns the full view, which `--json` prints whole.
    List {
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// Download, verify and unpack a component the daemon manages by lock. The daemon
    /// installs in the background; this follows it and shows progress until it ends.
    /// Ctrl-C only stops waiting
    Install {
        id: String,
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// Start an installed component and wait until it is ready
    Start {
        id: String,
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// Stop a running component
    Stop {
        id: String,
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// Make sure an installed component is running, without waiting for it. Answers
    /// not_installed, starting or ready, and a lease that expires unless renewed
    Ensure {
        #[arg(value_parser = component_content::name)]
        id: String,
        /// Renew this lease instead of taking a new one
        #[arg(long, value_parser = component_content::name)]
        lease: Option<String>,
        /// Give the lease back; starts nothing
        #[arg(long, requires = "lease")]
        release: bool,
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// Have a configured MCP server (component id mcp-…) list its tools again, starting
    /// it if it is not running. Returns at once; follow the state with "components list"
    Discover {
        #[arg(value_parser = component_content::name)]
        id: String,
        /// 原样输出完整 JSON 响应
        #[arg(long)]
        json: bool,
    },
    /// List, download, cancel or remove the content files a component declares
    Content {
        #[command(subcommand)]
        action: component_content::ContentAction,
        /// Print the immediate daemon response, without waiting for the download
        #[arg(long, global = true)]
        json: bool,
    },
}

fn component_lines(body: &serde_json::Value) -> Vec<String> {
    body["components"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|c| {
                    let provides: Vec<&str> = c["provides"]
                        .as_array()
                        .map(|p| p.iter().filter_map(|p| p["id"].as_str()).collect())
                        .unwrap_or_default();
                    format!(
                        "{:<12} {:<12} {:<10} {}",
                        c["id"].as_str().unwrap_or("?"),
                        c["state"].as_str().unwrap_or("?"),
                        c["version"].as_str().unwrap_or("-"),
                        provides.join(",")
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The route of a lifecycle action and whether `--json` was given. `None` for `list`.
fn component_request(action: &ComponentsAction) -> Option<(reqwest::Method, String, bool)> {
    Some(match action {
        ComponentsAction::Start { id, json } => (
            reqwest::Method::POST,
            format!("/api/v1/components/{id}/start"),
            *json,
        ),
        ComponentsAction::Stop { id, json } => (
            reqwest::Method::POST,
            format!("/api/v1/components/{id}/stop"),
            *json,
        ),
        ComponentsAction::List { .. }
        | ComponentsAction::Install { .. }
        | ComponentsAction::Ensure { .. }
        | ComponentsAction::Discover { .. }
        | ComponentsAction::Content { .. } => return None,
    })
}

/// A component started here must outlive this command, so only a resident daemon will
/// do: a private one would be killed, and the component orphaned, when the command ends.
fn resident_daemon(attached: Option<Endpoint>) -> Result<Endpoint, String> {
    attached.ok_or_else(|| {
        "daemon not running; components are run by the resident daemon. Start it with \
         `agent24 daemon start`"
            .to_owned()
    })
}

/// One lifecycle call. Elevated: in service mode the daemon answers
/// `presence_required` and the call is retried once with the grant.
async fn execute_component(
    ep: &Endpoint,
    method: reqwest::Method,
    path: &str,
) -> Result<serde_json::Value, String> {
    // A start waits for the component to answer ready; an install answers at once.
    let reply = send_elevating(ep, method, path, None, Duration::from_secs(360), false)
        .await
        .map_err(|e| e.parts().1)?;
    let status = reply.status;
    let body = reply.json_value().await;
    if status.is_success() {
        Ok(body)
    } else {
        Err(format!(
            "daemon returned {status}: {}",
            body["error"]["message"].as_str().unwrap_or("no message")
        ))
    }
}

/// `start` and `stop`: one line `id state version [port]`, or the JSON body.
async fn component_lifecycle(
    method: reqwest::Method,
    path: String,
    json: bool,
) -> Result<(), String> {
    let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
    let out = execute_component(&ep, method, &path).await.map(|body| {
        if json {
            println!("{body}");
        } else {
            let port = body["port"]
                .as_u64()
                .map(|p| format!(" port={p}"))
                .unwrap_or_default();
            println!(
                "{} {} {}{port}",
                body["id"].as_str().unwrap_or("?"),
                body["state"].as_str().unwrap_or("?"),
                body["version"].as_str().unwrap_or("-"),
            );
        }
    });
    finish(ep).await;
    out
}

/// One progress line for an `installing` row: the phase, and the bytes when known.
fn install_progress_line(row: &serde_json::Value) -> String {
    let progress = &row["progress"];
    let phase = progress["phase"].as_str().unwrap_or("installing");
    let mb = |b: u64| format!("{:.1}", b as f64 / 1_048_576.0);
    match (
        progress["received_bytes"].as_u64(),
        progress["total_bytes"].as_u64(),
    ) {
        (Some(done), Some(total)) => format!("{phase} {}/{} MB", mb(done), mb(total)),
        (Some(done), None) => format!("{phase} {} MB", mb(done)),
        (None, Some(total)) => format!("{phase} 0.0/{} MB", mb(total)),
        (None, None) => phase.to_owned(),
    }
}

/// The component's row from `GET /api/v1/components`.
async fn component_row(ep: &Endpoint, id: &str) -> Result<serde_json::Value, String> {
    let res = bearer(ep, client().get(format!("{}/api/v1/components", ep.base)))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("daemon returned {}", res.status()));
    }
    let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    body["components"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .cloned()
        .ok_or_else(|| format!("component {id} is no longer listed"))
}

/// Ask for the install, then poll the row until it is no longer `installing`. On a
/// terminal the progress line is redrawn in place on stderr; otherwise a line is
/// printed only when the phase changes.
async fn follow_install(ep: &Endpoint, id: &str) -> Result<serde_json::Value, String> {
    follow_install_every(ep, id, Duration::from_secs(1), INSTALL_STALL).await
}

/// How long the row's progress (phase and byte counts) may stay exactly the same before
/// `components install` stops waiting. Not a limit on the whole install.
const INSTALL_STALL: Duration = Duration::from_secs(10 * 60);

async fn follow_install_every(
    ep: &Endpoint,
    id: &str,
    poll: Duration,
    stall: Duration,
) -> Result<serde_json::Value, String> {
    let mut row = execute_component(
        ep,
        reqwest::Method::POST,
        &format!("/api/v1/components/{id}/install"),
    )
    .await?;
    let tty = std::io::stderr().is_terminal();
    let mut phase = String::new();
    let mut seen = serde_json::Value::Null;
    let mut changed = std::time::Instant::now();
    while row["state"] == "installing" {
        if row["progress"] != seen {
            seen = row["progress"].clone();
            changed = std::time::Instant::now();
        } else if changed.elapsed() >= stall {
            if tty {
                eprintln!();
            }
            return Err(format!(
                "no install progress for {} minutes; the daemon may still be installing {id}. \
                 See `agent24 components list`",
                stall.as_secs() / 60
            ));
        }
        let line = install_progress_line(&row);
        if tty {
            eprint!("\r\x1b[2K{line}");
        } else if row["progress"]["phase"].as_str().unwrap_or("") != phase {
            eprintln!("{line}");
        }
        phase = row["progress"]["phase"].as_str().unwrap_or("").to_owned();
        tokio::time::sleep(poll).await;
        row = component_row(ep, id).await?;
    }
    if tty {
        eprint!("\r\x1b[2K");
    }
    Ok(row)
}

/// `components install`: the final row as one line or JSON. `failed`, or an install
/// the daemon's shutdown cancelled, is an error.
async fn component_install(id: String, json: bool) -> Result<(), String> {
    let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
    let out = tokio::select! {
        row = follow_install(&ep, &id) => row,
        _ = tokio::signal::ctrl_c() => Err(format!(
            "stopped waiting; the daemon goes on installing {id}. \
             See `agent24 components list`"
        )),
    };
    finish(ep).await;
    let row = out?;
    if json {
        println!("{row}");
    } else {
        println!(
            "{} {} {}",
            row["id"].as_str().unwrap_or("?"),
            row["state"].as_str().unwrap_or("?"),
            row["version"].as_str().unwrap_or("-"),
        );
    }
    let reason = row["reason"].as_str();
    if row["state"] == "failed" || reason == Some("install_cancelled") {
        return Err(format!(
            "install of {id} did not finish: {}",
            reason.unwrap_or(row["state"].as_str().unwrap_or("?"))
        ));
    }
    Ok(())
}

async fn cmd_components(action: ComponentsAction) -> Result<(), String> {
    if let Some((method, path, json)) = component_request(&action) {
        return component_lifecycle(method, path, json).await;
    }
    let json = match action {
        ComponentsAction::Install { id, json } => return component_install(id, json).await,
        ComponentsAction::List { json } => json,
        ComponentsAction::Content { action, json } => {
            return component_content::run(action, json).await;
        }
        ComponentsAction::Ensure {
            id,
            lease,
            release,
            json,
        } => {
            let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
            let result = component_content::ensure(&ep, &id, lease.as_deref(), release, json).await;
            finish(ep).await;
            return result;
        }
        ComponentsAction::Discover { id, json } => {
            let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
            let result = component_content::discover(&ep, &id, json).await;
            finish(ep).await;
            return result;
        }
        _ => return Err("not a components action".to_owned()),
    };
    let ep = connect().await?;
    let result = bearer(&ep, client().get(format!("{}/api/v1/components", ep.base)))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let out = match result {
        Ok(res) if res.status().is_success() => {
            let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
            if json {
                println!("{body}");
            } else {
                for line in component_lines(&body) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        Ok(res) => Err(format!("daemon returned {}", res.status())),
        Err(e) => Err(e.to_string()),
    };
    finish(ep).await;
    out
}

async fn cmd_models() -> Result<(), String> {
    let ep = connect().await?;
    let result = bearer(&ep, client().get(format!("{}/api/v1/models", ep.base)))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let out = match result {
        Ok(res) if res.status().is_success() => {
            let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
            let models = body["models"].as_array().cloned().unwrap_or_default();
            if models.is_empty() {
                println!("(no models — is a local LLM runtime running?)");
            }
            for m in models {
                println!(
                    "{}  [{} · {}{}]",
                    m["id"].as_str().unwrap_or("?"),
                    m["provider"].as_str().unwrap_or("?"),
                    m["tier"].as_str().unwrap_or("?"),
                    if m["loaded"].as_bool().unwrap_or(false) {
                        " · loaded"
                    } else {
                        ""
                    },
                );
            }
            Ok(())
        }
        Ok(res) => Err(format!("daemon returned {}", res.status())),
        Err(e) => Err(e.to_string()),
    };
    finish(ep).await;
    out
}

async fn cmd_model_set_default(model: String, json: bool) -> Result<(), String> {
    let ep = attach_only_with_enrollment(true)
        .await?
        .ok_or_else(|| "daemon not running; start it with `agent24 daemon start`".to_owned())?;
    let body = serde_json::json!({ "model": model });
    let reply = send_elevating(
        &ep,
        reqwest::Method::PUT,
        "/api/v1/models/default",
        Some(body.to_string().into_bytes()),
        // The daemon may need to load the model before saving the binding.
        Duration::from_secs(360),
        true,
    )
    .await
    .map_err(|e| e.parts().1)?;
    let status = reply.status;
    let result: serde_json::Value = reply.json().await?;
    if !status.is_success() {
        return Err(format!("daemon returned {status}: {result}"));
    }
    if json {
        println!("{result}");
    } else {
        println!("{}", result["model"].as_str().ok_or("missing model")?);
    }
    Ok(())
}

async fn cmd_model_read(json: bool, chat_role: bool) -> Result<(), String> {
    let ep = connect().await?;
    let request = if chat_role {
        client()
            .get(format!("{}/api/v1/models/recommendation", ep.base))
            .query(&[("role", "chat")])
    } else {
        client().get(format!("{}/api/v1/models/local", ep.base))
    };
    let result = bearer(&ep, request)
        .timeout(Duration::from_secs(12))
        .send()
        .await;
    let out = match result {
        Ok(res) if res.status().is_success() => {
            let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?
                );
            } else if chat_role {
                println!("{}", recommendation_line(&body));
            } else {
                println!("{}", body);
            }
            Ok(())
        }
        Ok(res) => Err(format!("daemon returned {}", res.status())),
        Err(e) => Err(e.to_string()),
    };
    finish(ep).await;
    out
}

/// One line for `models recommend`: the model gateway's pick, or why there is
/// none yet. The daemon names no model of its own while the gateway is not serving.
fn recommendation_line(body: &serde_json::Value) -> String {
    match body["status"].as_str() {
        Some("ready") => match body["recommendation"]["model_id"].as_str() {
            Some(model) => model.to_owned(),
            None => format!(
                "the model gateway has no recommendation: {}",
                body["recommendation"]
            ),
        },
        Some("starting") => "the model gateway is starting; try again shortly".to_owned(),
        Some("unavailable") => format!(
            "the model gateway is unavailable ({})",
            body["reason"].as_str().unwrap_or("unknown")
        ),
        _ => body.to_string(),
    }
}

/// Where installed packages live, honoring `A24_OS_PACKAGES` over `$HOME`.
///
/// The state dir is OPTIONAL here, and passing it as an option rather than
/// resolving it first is the whole difference: `A24_OS_PACKAGES` is consulted
/// before it, so a container or CI runner with the override set and no `HOME`
/// installs into the directory it asked for. Resolving `state_dir()` first
/// reimposed the `HOME` requirement that the override exists to lift, and
/// reported it with a message identical to the one for "neither is set" —
/// indistinguishable outputs for two situations, one of which was wrong.
fn packages_root() -> Result<PathBuf, String> {
    agent24_os_packages::resolve_packages_root(
        agent24_os_packages::env_override().as_deref(),
        state_file::state_dir().as_deref(),
        false,
    )
    .map_err(|e| {
        format!(
            "{e} (set HOME, or set {})",
            agent24_os_packages::PACKAGES_ROOT_ENV
        )
    })
}

/// `agent24 os install` — does NOT go through the daemon.
///
/// Installing writes files into the packages root; the daemon reads them when it
/// next starts. Making this an RPC would make writing depend on someone reading,
/// and would mean a module cannot be installed while the daemon is down — which
/// is exactly when an operator is most likely to be fixing one. `uninstall` is
/// handled separately by [`cmd_uninstall`] (FU-61: it also does a best-effort hot
/// stop of a running daemon, which `install` never needs to).
///
/// Every decision lives in `agent24-os-packages`: which directory to write to,
/// what the installed name is (the manifest's, not the source directory's), and
/// whether one is already there. This function maps arguments onto that and
/// prints the result. If it ever needs to compute a path or check for a duplicate
/// itself, the seam is in the wrong place and that logic belongs in the library.
async fn os_local(action: &OsAction) -> Option<Result<(), String>> {
    let root = match packages_root() {
        Ok(root) => root,
        Err(e) => return Some(Err(e)),
    };
    match action {
        OsAction::Install {
            path,
            entry,
            dev,
            yes,
        } => {
            // The development-mode warning and confirmation come before
            // anything is revoked or written.
            if *dev
                && let Err(e) = confirm_dev_install(
                    *yes,
                    std::io::stdin().is_terminal(),
                    &mut std::io::stdin().lock(),
                )
            {
                return Some(Err(e));
            }
            // `attach_only` is `None` for capabilities mode. The consent step
            // must finish (or be shown impossible) before `install` writes.
            let state = state_file::state_dir();
            // An incompatible daemon is an error (CORE-4), not "offline".
            let online = match attach_only().await {
                Ok(online) => online,
                Err(e) => return Some(Err(e)),
            };
            Some(
                install_package_with_entry(
                    path,
                    &root,
                    state.as_deref(),
                    online.as_ref(),
                    *dev,
                    entry.as_deref(),
                )
                .await,
            )
        }
        _ => None,
    }
}

const DEV_INSTALL_PHRASE: &str = "我确认安装";

/// `os install --dev`: one prominent warning, then a typed confirmation on a
/// terminal (`--yes` skips it; non-interactive without `--yes` is refused),
/// following `session delete`.
fn confirm_dev_install(
    yes: bool,
    interactive: bool,
    input: &mut impl std::io::BufRead,
) -> Result<(), String> {
    eprintln!(
        "⚠ 开发模式：这个包不校验 Developer ID 签名（可执行文件只需 ad-hoc 签名），仅供本机开发。不要用 --dev 安装来历不明的包。\n  在 macOS 上它照样在沙箱里运行；内核能力照样要 `agent24 os consent grant`；改了代码要先 `agent24 os uninstall` 再重新 --dev 安装。"
    );
    if yes {
        return Ok(());
    }
    if !interactive {
        return Err("开发模式安装需要确认：非交互环境请加 --yes".to_owned());
    }
    eprint!("请输入「{DEV_INSTALL_PHRASE}」继续：");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| format!("读取确认失败：{e}"))?;
    if answer.trim() == DEV_INSTALL_PHRASE {
        Ok(())
    } else {
        Err("未确认，已取消，未安装任何内容".to_owned())
    }
}

/// `agent24 os uninstall`. Consent is revoked before any file is removed.
/// A failed revocation leaves the package where it is and fails the command,
/// so a retry cannot report success just because the package is already gone.
/// A package that is not installed is still success and does not open the
/// store. Hot-disable (FU-61) runs only after a real removal.
async fn cmd_uninstall(name: &str) -> Result<(), String> {
    let root = packages_root()?;
    let state = state_file::state_dir();
    // An incompatible daemon is an error (CORE-4), not "offline".
    let online = attach_only().await?;
    uninstall_with_consent(name, &root, state.as_deref(), online.as_ref()).await
}

/// Package files stay untouched until consent revocation has succeeded.
/// `online == None` is what capabilities mode produces (`attach_only`).
/// With `dev`, a development install: the signer
/// check is skipped for this install only, and the installed manifest digest
/// is recorded in the kernel's own state directory so the daemon accepts
/// exactly these bytes at mount and restart (`dev_installs`).
#[cfg(test)]
async fn install_package(
    src: &std::path::Path,
    packages_root: &std::path::Path,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
    dev: bool,
) -> Result<(), String> {
    install_package_with_entry(src, packages_root, state_dir, online, dev, None).await
}

async fn install_package_with_entry(
    src: &std::path::Path,
    packages_root: &std::path::Path,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
    dev: bool,
    entry: Option<&std::path::Path>,
) -> Result<(), String> {
    install_package_with_policy(
        src,
        packages_root,
        state_dir,
        online,
        dev,
        entry,
        install_signature_policy(),
    )
    .await
}

async fn install_package_with_policy(
    src: &std::path::Path,
    packages_root: &std::path::Path,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
    dev: bool,
    entry: Option<&std::path::Path>,
    mut signature: agent24_os_packages::signature::Policy,
) -> Result<(), String> {
    if dev && entry.is_some() {
        return Err("--entry cannot be combined with --dev".into());
    }
    signature.market.record = state_dir.map(|dir| dir.join(agent24_os_packages::market::FILE_NAME));
    let raw = entry
        .map(std::fs::read_to_string)
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(raw) = &raw {
        signature.market.prepare(raw, src, &signature)?;
    }
    let dev_record = match (dev, state_dir) {
        (false, _) => None,
        (true, Some(dir)) => Some(dir.join(agent24_os_packages::dev_installs::FILE_NAME)),
        (true, None) => {
            return Err("开发模式安装需要状态目录（设置 HOME 或 AGENT24_DATA_DIR）".to_owned());
        }
    };
    let module =
        agent24_os_packages::install::source_module_name(src).map_err(|e| e.to_string())?;
    if dev {
        refuse_first_party_dev_name(
            &module,
            &agent24_os_packages::bundled::installer_package_names(),
        )?;
    }
    if agent24_os_packages::install::package_is_installed(&module, packages_root)
        .map_err(|e| e.to_string())?
    {
        return Err(
            agent24_os_packages::install::InstallError::AlreadyInstalled(module).to_string(),
        );
    }
    // Revoke before `install` creates directories. A busy or docked gate must
    // leave the packages root byte-for-byte unchanged.
    revoke_module_consent(&module, state_dir, online).await?;
    if dev {
        signature = signature.dev_install();
    }
    let installed = match raw.as_deref() {
        Some(raw) => {
            agent24_os_packages::install::install_with_entry(src, packages_root, &signature, raw)
        }
        None => agent24_os_packages::install::install_with_policy(src, packages_root, &signature),
    };
    match installed {
        Ok(dest) => {
            if let Some(record) = &dev_record {
                let recorded =
                    std::fs::read(dest.join(agent24_os_packages::discovery::MANIFEST_FILE))
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| {
                            let digest = agent24_os_packages::discovery::manifest_digest(&bytes);
                            agent24_os_packages::dev_installs::set(record, &module, Some(&digest))
                        });
                if let Err(e) = recorded {
                    // Without the record the daemon would refuse the package
                    // as unsigned; take it back out rather than leave it.
                    let _ = agent24_os_packages::install::uninstall(&module, packages_root);
                    return Err(format!("could not record the development install: {e}"));
                }
            }
            if dev_record.is_none() {
                // A normal install under a name once installed with --dev
                // must not keep that record around.
                forget_dev_install(&module, state_dir);
            }
            println!("installed {}", dest.display());
            if dev {
                println!("  开发模式（未签名，仅供开发）");
            }
            println!(
                "{}",
                install_takes_effect_line(service::service_installed())
            );
            // An ephemeral daemon (`agent24 chat` with nothing running)
            // resolves a different packages root and will never see this
            // package.
            println!(
                "  (a daemon started implicitly by `agent24 chat` does NOT read installed packages)"
            );
            Ok(())
        }
        // The shared message names Developer ID; in development mode the
        // requirement is only an intact signature.
        Err(e) if dev && e.to_string().contains("signature_invalid") => Err(format!(
            "{e}\n  开发模式只要求可执行文件至少 ad-hoc 签名：codesign -s - -f <可执行文件>，然后重新 package-integrity generate"
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// Removal happens only after consent revocation succeeds. A missing package
/// is still a success. Its kernel-consent row is deleted anyway: the files
/// may already be gone, and the next install of the same name must not
/// inherit the old agreement.
async fn uninstall_with_consent(
    name: &str,
    packages_root: &std::path::Path,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
) -> Result<(), String> {
    match agent24_os_packages::install::package_is_installed(name, packages_root) {
        Err(e) => return Err(e.to_string()),
        Ok(false) => {
            println!("{name} was not installed; nothing to remove");
            forget_dev_install(name, state_dir);
            delete_kernel_consent(name, state_dir, online).await?;
            return Ok(());
        }
        Ok(true) => {}
    }
    revoke_module_consent(name, state_dir, online).await?;
    // Install does not delete this row. Uninstall does, before the files move,
    // so a retry cannot report success while the consent is still stored.
    delete_kernel_consent(name, state_dir, online).await?;
    match agent24_os_packages::install::uninstall(name, packages_root) {
        Err(e) => Err(e.to_string()),
        Ok(false) => {
            println!("{name} was not installed; nothing to remove");
            forget_dev_install(name, state_dir);
            Ok(())
        }
        Ok(true) => {
            forget_dev_install(name, state_dir);
            println!("removed {name}");
            println!("  it takes effect at the next daemon start");
            hot_disable_best_effort(name).await;
            Ok(())
        }
    }
}

/// `--dev` may not take a package name the desktop app ships: the daemon
/// would refuse it as a development install anyway, and a same-named package
/// would block the real bundled install. Names reserved only inside the
/// daemon's identity directory are not visible here; the daemon refuses those
/// at mount.
fn refuse_first_party_dev_name(
    module: &str,
    bundled: &std::collections::BTreeSet<String>,
) -> Result<(), String> {
    if bundled.contains(module) {
        return Err(format!(
            "开发模式不能使用随包第一方模块的名字 {module:?}：请在 domain-os.yml 里换一个名字"
        ));
    }
    Ok(())
}

/// Drop the development-install record for `name`. Best effort: the record
/// is bound to a manifest digest, so a stale entry accepts nothing else.
fn forget_dev_install(name: &str, state_dir: Option<&std::path::Path>) {
    let Some(dir) = state_dir else { return };
    let record = dir.join(agent24_os_packages::dev_installs::FILE_NAME);
    if let Err(e) = agent24_os_packages::dev_installs::set(&record, name, None) {
        eprintln!("warning: could not clear the development-install record for {name}: {e}");
    }
}

/// Revoke persisted enablement consent after a package lifecycle change.
/// Fail-closed (ADR-K1-03 §3): every way this can fail — no state directory
/// at all, a store that will not open, a write that does not land — is an
/// `Err` the caller turns into a visible, non-zero result. Never a silent
/// skip.
///
/// An attached daemon uses `DELETE /api/v1/module-consents/modules/{module}`
/// and does not open the database. Otherwise this uses the offline gate.
async fn revoke_module_consent(
    name: &str,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
) -> Result<(), String> {
    let revoked = if let Some(ep) = online {
        revoke_module_consents_online(ep, name, state_dir).await
    } else {
        invalidate_module_consents_in(state_dir, name).await
    };
    revoked.map_err(|e| consent_revocation_failed_message(&e))
}

async fn revoke_module_consents_online(
    ep: &Endpoint,
    name: &str,
    state_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    let url = format!("{}/api/v1/module-consents/modules/{name}", ep.base);
    match bearer(ep, client().delete(url))
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => Ok(()),
        Ok(res) => {
            let status = res.status();
            let body: serde_json::Value = res.json().await.unwrap_or_default();
            if body["error"]["message"].as_str().is_some() {
                Err(format!(
                    "could not revoke {name} module consent: {}",
                    daemon_error_line(&body)
                ))
            } else {
                Err(format!(
                    "could not revoke {name} module consent: daemon returned {status}"
                ))
            }
        }
        // Connection failure may use the offline gate. A live daemon holds
        // the lock, so that path returns busy and does not open the database.
        Err(err) => match invalidate_module_consents_in(state_dir, name).await {
            Ok(()) => Ok(()),
            Err(offline) => Err(format!(
                "could not reach the daemon to revoke {name} module consent ({err}); {offline}"
            )),
        },
    }
}

async fn invalidate_module_consents_in(
    state_dir: Option<&std::path::Path>,
    name: &str,
) -> Result<(), String> {
    // ADR-K1-03 §3: the one exception to fail-closed. Without HOME no consent
    // store can be reached (a daemon does not start without one either), so the
    // command stands and says so, rather than breaking the documented
    // `A24_OS_PACKAGES` container install (review G3, David 2026-10-26).
    let Some(dir) = state_dir else {
        eprintln!(
            "  HOME is not set: cannot reach a consent store, so any grants of {name} were not revoked"
        );
        return Ok(());
    };
    // No database file means there is no consent row to revoke, and this must
    // not create one.
    let db = offline_db::open_offline_store(dir).await.map_err(|err| {
        format!("could not open the consent store to revoke {name} module consent: {err}")
    })?;
    let result = match &db {
        offline_db::OfflineDb::Absent(_lock) => Ok(()),
        offline_db::OfflineDb::Ready(store, _lock) => store
            .invalidate_module_consents(name)
            .await
            .map_err(|err| format!("could not revoke {name} module consent: {err}")),
    };
    let closed = db.close().await;
    result.and(closed)
}

async fn delete_kernel_consent(
    name: &str,
    state_dir: Option<&std::path::Path>,
    online: Option<&Endpoint>,
) -> Result<(), String> {
    let deleted = if let Some(ep) = online {
        delete_kernel_consent_online(ep, name, state_dir).await
    } else {
        delete_kernel_consent_in(state_dir, name).await
    };
    deleted.map_err(|why| consent_revocation_failed_message(&why))
}

async fn delete_kernel_consent_online(
    ep: &Endpoint,
    name: &str,
    state_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    let sent = send_elevating(
        ep,
        reqwest::Method::DELETE,
        &format!("/api/v1/os/{name}/kernel-consent"),
        None,
        Duration::from_secs(10),
        false,
    )
    .await;
    match sent {
        Ok(res) if res.status.is_success() => Ok(()),
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            // An exempt module has nothing to revoke. The row is already gone.
            if status == reqwest::StatusCode::CONFLICT && body["error"]["code"] == "consent_exempt"
            {
                return Ok(());
            }
            if body["error"]["message"].as_str().is_some() {
                Err(format!(
                    "could not revoke {name} kernel consent: {}",
                    daemon_error_line(&body)
                ))
            } else {
                Err(format!(
                    "could not revoke {name} kernel consent: daemon returned {status}"
                ))
            }
        }
        Err(err) => match delete_kernel_consent_in(state_dir, name).await {
            Ok(()) => Ok(()),
            Err(offline) => Err(format!(
                "could not reach the daemon to revoke {name} kernel consent ({}); {offline}",
                err.parts().1
            )),
        },
    }
}

async fn delete_kernel_consent_in(
    state_dir: Option<&std::path::Path>,
    name: &str,
) -> Result<(), String> {
    let Some(dir) = state_dir else {
        eprintln!(
            "  HOME is not set: cannot reach a consent store, so the kernel consent for {name} was not revoked"
        );
        return Ok(());
    };
    let db = offline_db::open_offline_store(dir).await.map_err(|err| {
        format!("could not open the consent store to revoke {name} kernel consent: {err}")
    })?;
    let result = match &db {
        offline_db::OfflineDb::Absent(_lock) => Ok(()),
        offline_db::OfflineDb::Ready(store, _lock) => store
            .delete_kernel_consent(name)
            .await
            .map_err(|err| format!("could not revoke {name} kernel consent: {err}")),
    };
    let closed = db.close().await;
    result.and(closed)
}

/// One sentence per kernel capability. The daemon dialog uses the same words.
fn kernel_phrase(capability: &str) -> &'static str {
    match capability {
        "events" => "以这个模块的名字发出事件",
        "models" => "让内核替它调用模型",
        "scheduler" => "登记和查看定时任务",
        "memory" => "使用只属于它自己的那一份记忆",
        "approval" => "发起审批、查询审批结果",
        "net" => "替它访问清单里声明的网站",
        _ => "一项没有对应说明的内核能力",
    }
}

fn print_kernel_consent(body: &serde_json::Value) {
    println!(
        "{} {}",
        body["module"].as_str().unwrap_or("?"),
        body["class"].as_str().unwrap_or("?")
    );
    println!("指纹 {}", body["fingerprint"].as_str().unwrap_or(""));
    let agreed = body["consented"].as_array();
    for cap in body["capabilities"].as_array().into_iter().flatten() {
        let id = cap.as_str().unwrap_or("");
        let on = agreed.is_some_and(|list| list.iter().any(|item| item.as_str() == Some(id)));
        println!(
            "{}{}",
            kernel_phrase(id),
            if on { "（已同意）" } else { "" }
        );
    }
}

async fn cmd_os_consent(action: OsConsentAction) -> Result<(), String> {
    let ep = match attach_only_with_enrollment(true).await {
        Ok(Some(ep)) => ep,
        Err(err) => return Err(err),
        Ok(None) => {
            return Err(
                "daemon not running; start it with `agent24 daemon start`.\n  \
                 start the daemon, then run `agent24 os consent`"
                    .to_owned(),
            );
        }
    };
    let sent = match &action {
        OsConsentAction::Show { name } => {
            send_elevating(
                &ep,
                reqwest::Method::GET,
                &format!("/api/v1/os/{name}/kernel-consent"),
                None,
                Duration::from_secs(10),
                false,
            )
            .await
        }
        OsConsentAction::Revoke { name } => {
            send_elevating(
                &ep,
                reqwest::Method::DELETE,
                &format!("/api/v1/os/{name}/kernel-consent"),
                None,
                Duration::from_secs(10),
                false,
            )
            .await
        }
        OsConsentAction::Grant {
            name,
            fingerprint,
            capabilities,
        } => {
            let caps: Vec<&str> = capabilities
                .split(',')
                .map(str::trim)
                .filter(|cap| !cap.is_empty())
                .collect();
            let bytes = serde_json::to_vec(&serde_json::json!({
                "fingerprint": fingerprint,
                "capabilities": caps,
            }))
            .map_err(|err| err.to_string())?;
            send_elevating(
                &ep,
                reqwest::Method::POST,
                &format!("/api/v1/os/{name}/kernel-consent"),
                Some(bytes),
                Duration::from_secs(10),
                true,
            )
            .await
        }
    };
    let out = match sent {
        Ok(res) if res.status.is_success() => {
            match &action {
                OsConsentAction::Revoke { name } => println!("已撤销 {name} 的内核同意"),
                OsConsentAction::Show { .. } | OsConsentAction::Grant { .. } => {
                    print_kernel_consent(&res.json_value().await);
                }
            }
            Ok(())
        }
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(err) => Err(err.parts().1),
    };
    finish(ep).await;
    out
}

/// Consent revocation did not land. Package files have not been changed.
fn consent_revocation_failed_message(why: &str) -> String {
    format!(
        "{why}\n  the package files were not changed; an earlier consent for this module may \
         still be recorded; fix the state store and re-run the command"
    )
}

/// Render a daemon error envelope the way every call site here should
/// (ERR-1 — "CLI 原样打印"): the `message`, and — when the daemon gave one —
/// the `hint` on its own line right after it, unchanged text, no extra
/// wrapping. Shared by the two call sites that actually parse
/// `error.message` (`hot_disable_best_effort` and `cmd_os`); a bare
/// "daemon returned {status}" fallback for a response with no parseable
/// body is each call site's own concern, not this function's.
fn daemon_error_line(body: &serde_json::Value) -> String {
    let message = body["error"]["message"].as_str().unwrap_or("(no detail)");
    match body["error"]["hint"].as_str() {
        Some(hint) if !hint.is_empty() => format!("{message}\n  {hint}"),
        _ => message.to_owned(),
    }
}

/// Best-effort: tells an already-running daemon to stop serving `name` now,
/// rather than leaving a healthy module to keep answering until it next
/// happens to restart (which the daemon's own re-check then answers as
/// 409 `os_package.<code>` — but only for a module that DOES eventually
/// restart; for a long-healthy one that could be indefinite). Never starts a daemon
/// (`attach_only`, not `connect`) and never turns into an `Err` of its own —
/// `cmd_uninstall`'s result is decided by the removal and the consent
/// revocation, not by this.
async fn hot_disable_best_effort(name: &str) {
    let ep = match attach_only().await {
        Ok(Some(ep)) => ep,
        Ok(None) => {
            println!(
                "  no reachable daemon right now; a module of it running elsewhere will answer \
                 409 `os_package.<code>` after its own next restart"
            );
            return;
        }
        // Version mismatch must stay visible. Do not POST /stop to that daemon.
        Err(err) => {
            println!("  {err}");
            return;
        }
    };
    // POST .../stop, NOT the PATCH `agent24 os disable` uses — that one
    // persists `enabled:false` into `os.json`, which is actively wrong for a
    // package about to vanish from discovery entirely (it would trip
    // `unknown_disabled`'s fail-closed check on the daemon's next start and
    // degrade every OTHER module too). This is a one-shot "stop it now",
    // nothing written for next time.
    let sent = bearer(
        &ep,
        client().post(format!("{}/api/v1/os/{name}/stop", ep.base)),
    )
    .timeout(Duration::from_secs(5))
    .send()
    .await;
    match sent {
        // 2xx covers the daemon's `Stopping`/`Already`/`NotRunning` alike —
        // the body alone does not say which, so this must not claim "it was
        // running and I stopped it".
        Ok(res) if res.status().is_success() => println!(
            "  told the running daemon to stop serving it — `agent24 os list` shows whether a \
             running module was actually there to stop"
        ),
        // `disable_pending` / `stop_failed`: the stop was handed off before
        // either of these is returned, and nothing was persisted either
        // way — this module will not restart on its own from a config
        // change it never received. Relay the daemon's own message.
        Ok(res) => {
            let body: serde_json::Value = res.json().await.unwrap_or_default();
            println!(
                "  the daemon could not fully confirm the stop: {}",
                daemon_error_line(&body)
            );
        }
        // Genuinely ambiguous: the request may never have reached the
        // daemon, or it may have applied the change and the response was
        // lost. Neither "not stopped" nor "will answer os_package.<code>" can
        // be asserted here — say so plainly instead of guessing.
        Err(e) => println!(
            "  could not confirm the daemon received this ({e}) — if it did not, a module of \
             it still running there will answer 409 `os_package.<code>` after its own next \
             restart; if it did, that module has already been told to stop"
        ),
    }
}

/// `agent24 os` — read and toggle the domain-OS registry.
///
/// `list` / `enable` / `disable` go through the daemon; this never touches
/// `os.json`. That is what makes `agent24 os disable sin09` fail HERE, naming the
/// modules that do exist, instead of writing a file that breaks the registry at
/// the next start. `install` / `uninstall` are different in kind and are handled
/// before any of that — `install` by [`os_local`], `uninstall` by
/// [`cmd_uninstall`] (FU-61: it also does a best-effort hot stop, which needs
/// the daemon call `os_local`'s shared return shape cannot carry).
async fn cmd_os(action: OsAction) -> Result<(), String> {
    if let OsAction::Command {
        name,
        command,
        body,
    } = action
    {
        runs::segment(&name)?;
        runs::segment(&command)?;
        let body = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&body)
            .map_err(|e| format!("--body 必须是 JSON 对象：{e}"))?;
        return query::elevated_write(
            reqwest::Method::POST,
            &format!("/api/v1/os/{name}/commands/{command}"),
            Some(body.into()),
        )
        .await;
    }
    // A3-2a: always goes through the daemon (the registry it writes,
    // `attached.json`, is daemon-owned the same way `os.json` is) but has its
    // own request/response shapes and its own `--json`/TTY handling, so it is
    // its own function rather than another arm of the `req`/`out` match below.
    if let OsAction::Attach { action } = action {
        return cmd_os_attach(action).await;
    }
    if let OsAction::Uninstall { name } = &action {
        return cmd_uninstall(name).await;
    }
    if let OsAction::Delegate { name } = &action {
        return cmd_os_delegate(name).await;
    }
    if let OsAction::Adopt { name } = &action {
        return cmd_os_late_package(LatePackage::Adopt, name).await;
    }
    if let OsAction::BundledInstall { name } = &action {
        return cmd_os_late_package(LatePackage::Install, name).await;
    }
    if let OsAction::TrustTeam { team_id } | OsAction::UntrustTeam { team_id } = &action {
        return cmd_os_trusted_team(matches!(action, OsAction::TrustTeam { .. }), team_id).await;
    }
    if let OsAction::Consent { action } = action {
        return cmd_os_consent(action).await;
    }
    if let Some(done) = os_local(&action).await {
        return done;
    }
    let ep = match attach_only_with_enrollment(true).await {
        Ok(Some(ep)) => ep,
        // A daemon that answered on the wrong protocol is not "not running".
        // Enable/disable must fail with that error and must not PATCH it.
        Err(err) => return Err(err),
        // `connect` would start an ephemeral daemon with an isolated package
        // root. Its empty catalogue would report false facts about the user's
        // installed OS packages, so these commands only use a resident daemon.
        Ok(None) => {
            let path = agent24_protocol::state_file::state_dir()
                .map(|d| d.join("os.json").display().to_string())
                .unwrap_or_else(|| "~/.agent24/os.json".to_owned());
            let hint = format!(
                "daemon not running; start it with `agent24 daemon start`.\n  {}",
                offline_hint(&path, &action)
            );
            if matches!(action, OsAction::List { json: false }) {
                println!("{hint}");
                return Ok(());
            }
            return Err(hint);
        }
    };
    use reqwest::Method;
    let (method, path, body) = match &action {
        // Handled before the daemon lookup above; see `os_local`.
        OsAction::Install { .. } | OsAction::Uninstall { .. } => unreachable!(),
        // Handled at the top of this function, before it ever reaches here.
        OsAction::Command { .. }
        | OsAction::Attach { .. }
        | OsAction::Delegate { .. }
        | OsAction::TrustTeam { .. }
        | OsAction::UntrustTeam { .. }
        | OsAction::Consent { .. }
        | OsAction::Adopt { .. }
        | OsAction::BundledInstall { .. } => unreachable!(),
        OsAction::TrustedTeams => (Method::GET, "/api/v1/os/trusted-teams".to_owned(), None),
        OsAction::List { .. } => (Method::GET, "/api/v1/os".to_owned(), None),
        OsAction::Enable { name } | OsAction::Disable { name } => {
            let enabled = matches!(action, OsAction::Enable { .. });
            let body = serde_json::to_vec(&agent24_protocol::DomainOsUpdate { enabled })
                .map_err(|e| e.to_string())?;
            (Method::PATCH, format!("/api/v1/os/{name}"), Some(body))
        }
    };
    let out = match send_elevating(&ep, method, &path, body, Duration::from_secs(10), true).await {
        Ok(res) if res.status.is_success() => {
            if matches!(action, OsAction::List { json: true }) {
                let body: serde_json::Value = res.json().await?;
                println!("{body}");
            } else if matches!(action, OsAction::TrustedTeams) {
                let body: serde_json::Value = res.json().await?;
                for team in body["teams"]
                    .as_array()
                    .ok_or("invalid trusted teams response")?
                {
                    println!(
                        "{}{}",
                        team["team_id"].as_str().ok_or("missing Team ID")?,
                        if team["builtin"] == true {
                            " (内置，不可移除)"
                        } else {
                            ""
                        }
                    );
                }
            } else {
                let body: agent24_protocol::DomainOsList = res.json().await?;
                print_os(&body);
                if matches!(action, OsAction::List { .. })
                    && body.bundled_resources.is_some_and(|resources| {
                        resources.state == agent24_protocol::BundledResourcesState::Missing
                    })
                {
                    eprintln!(
                        "找不到 App 随包目录，随包模块不会自动安装或升级；请从 App 里重新安装后台服务"
                    );
                }
            }
            Ok(())
        }
        // Surface the daemon's own message: for a bad name it names the modules
        // that DO exist, which is the whole point of asking the daemon.
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => Err(e.parts().1),
    };
    finish(ep).await;
    out
}

fn cmd_hw(_action: HwAction) -> Result<(), String> {
    let report = agent24_hw::HardwareReport::from_env(&agent24_hw::SystemProbe::new());
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    println!("{json}");
    Ok(())
}

/// `agent24 decide export`/`delete` (D0-2). No export/delete route exists,
/// so this always uses the offline gate and does not migrate.
async fn cmd_decide(action: DecideAction) -> Result<(), String> {
    let dir = agent24_protocol::state_file::state_dir().ok_or_else(|| "HOME not set".to_owned())?;
    cmd_decide_in(&dir, action).await
}

async fn cmd_decide_in(dir: &std::path::Path, action: DecideAction) -> Result<(), String> {
    match &action {
        DecideAction::Export { jsonl, .. } => require_jsonl(*jsonl)?,
        DecideAction::Delete { .. } => {}
        DecideAction::Profile { json } => return query::decide_profile(*json).await,
    }
    let db = offline_db::open_offline_store(dir).await?;
    let result = async {
        match &db {
            // Nothing was ever recorded, so export is an empty set and delete
            // removes nothing. Do not create `agent24.db`.
            offline_db::OfflineDb::Absent(_lock) => decide_without_database(action),
            offline_db::OfflineDb::Ready(store, _lock) => match action {
                DecideAction::Export { point, since, .. } => {
                    let rows = store
                        .export_decision_log(point.as_deref(), since.as_deref())
                        .await
                        .map_err(|e| e.to_string())?;
                    for row in &rows {
                        println!("{}", decision_log_export_line(row)?);
                    }
                    Ok(())
                }
                DecideAction::Delete { action } => cmd_decide_delete(store, action).await,
                DecideAction::Profile { .. } => {
                    unreachable!("profile returns before the store opens")
                }
            },
        }
    }
    .await;
    let closed = db.close().await;
    result.and(closed)
}

/// Same operator-visible outcome as an empty decision log, without a store.
fn decide_without_database(action: DecideAction) -> Result<(), String> {
    match action {
        DecideAction::Export { .. } => Ok(()),
        DecideAction::Delete { action } => match action {
            DecideDeleteAction::Id { .. } => {
                println!("no decision with that id");
                Ok(())
            }
            DecideDeleteAction::Point { point } => {
                println!("deleted 0 decision(s) at point {point:?}");
                Ok(())
            }
            DecideDeleteAction::All { confirm } => {
                require_confirm(confirm)?;
                println!("deleted 0 decision(s)");
                Ok(())
            }
        },
        DecideAction::Profile { .. } => unreachable!("profile returns before the store opens"),
    }
}

/// `export`'s `--jsonl` guard, pulled out to a pure function so it is
/// directly unit-testable (pre-pr-check T2) without a `Store` or `HOME` —
/// see `jsonl_flag_is_required_and_checked_before_touching_the_store` below.
fn require_jsonl(jsonl: bool) -> Result<(), String> {
    if jsonl {
        Ok(())
    } else {
        Err("only --jsonl export is supported today (PLAN-DECIDE.md's own ask)".to_owned())
    }
}

/// `delete all`'s `--confirm` guard, pulled out for the same reason — see
/// `delete_all_without_confirm_is_rejected_and_deletes_nothing` below.
fn require_confirm(confirm: bool) -> Result<(), String> {
    if confirm {
        Ok(())
    } else {
        Err("this deletes the ENTIRE decision log — pass --confirm to proceed".to_owned())
    }
}

async fn cmd_decide_delete(
    store: &agent24_store::Store,
    action: DecideDeleteAction,
) -> Result<(), String> {
    match action {
        DecideDeleteAction::Id { decision_id } => {
            let deleted = store
                .delete_decision_log_by_id(&decision_id)
                .await
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                if deleted {
                    "deleted 1 decision"
                } else {
                    "no decision with that id"
                }
            );
            Ok(())
        }
        DecideDeleteAction::Point { point } => {
            let deleted = store
                .delete_decision_log_by_point(&point)
                .await
                .map_err(|e| e.to_string())?;
            println!("deleted {deleted} decision(s) at point {point:?}");
            Ok(())
        }
        DecideDeleteAction::All { confirm } => {
            require_confirm(confirm)?;
            let deleted = store
                .delete_all_decision_log()
                .await
                .map_err(|e| e.to_string())?;
            println!("deleted {deleted} decision(s)");
            Ok(())
        }
    }
}

/// Assembles one `export`'s JSONL line from a stored row: every `*_json`
/// column agent24-store hands back as raw text gets parsed into real nested
/// JSON (never double-encoded as a string), and the key is `final` — not
/// `final_action` — to match `PLAN-DECIDE.md` §2.1's field name exactly (same
/// rename `agent24_decide::log::LogEntry` applies on the write side).
fn decision_log_export_line(row: &agent24_store::DecisionLogExportRow) -> Result<String, String> {
    let log = &row.log;
    let parse = |s: &str| -> Result<serde_json::Value, String> {
        serde_json::from_str(s).map_err(|e| format!("corrupt stored JSON in decision log: {e}"))
    };
    let context = match &log.context_json {
        Some(s) => parse(s)?,
        None => serde_json::Value::Null,
    };
    let question = parse(&log.question_json)?;
    let layers = parse(&log.layers_json)?;
    let outcomes = row
        .outcomes
        .iter()
        .map(|o| -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({
                "ts": o.ts,
                "signal": o.signal,
                "label": parse(&o.label_json)?,
                "quality": o.quality,
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let obj = serde_json::json!({
        "schema_version": log.schema_version,
        "decision_id": log.decision_id,
        "ts": log.ts,
        "point": log.point,
        "input": log.input,
        "context": context,
        "question": question,
        "layers": layers,
        "final": log.final_action,
        "hw_tier": log.hw_tier,
        "scrubbed_at": log.scrubbed_at,
        "outcomes": outcomes,
    });
    serde_json::to_string(&obj).map_err(|e| e.to_string())
}

/// Minimal query-string/path-segment percent-encoding (no new dependency):
/// everything but unreserved characters is escaped, which is always safe
/// even though most nicknames/event_ids here never actually need it.
fn qs_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `agent24 comm …`: a REST client of `/api/v1/comm/*`
/// (COMM-HYPHAE.md §4) — one method/path/body per leaf subcommand, sent with
/// the same bearer/timeout/error-reporting shape as `cmd_os`. Unlike `cmd_os`
/// there is no local/offline path: every comm operation needs a running
/// daemon (it is the only thing holding the Hyphae runner).
/// Codex 挑战（B 端 gpt-6-astra）Medium：`send`/`outbox retry` 的
/// `partial`/`conflict` 错误带着 `data`（`event_id`、relay 接受情况
/// `published_to`、记账异常 `audit_error`，或 retry 的
/// `sent`/`superseded`），而旧实现只打印 `error`/`message` 两个字段，这些
/// data 在 CLI 上直接丢了，用户拿不到可用来查 outbox/history 的
/// event_id。这里直接把完整 envelope（而不只是 `data`）打到错误行里——
/// `error`/`message` 不带 data 的路由（identity/contact/relay/…）行为不变，
/// 因为它们的 `body["data"]` 本就是 `null`。
fn format_comm_error(body: &serde_json::Value) -> String {
    let error = body["error"].as_str().unwrap_or("error");
    let message = body["message"].as_str().unwrap_or_default();
    let mut out = format!("comm: {error} — {message}");
    if let Some(data) = body.get("data").filter(|d| !d.is_null())
        && let Ok(pretty) = serde_json::to_string_pretty(data)
    {
        out.push_str(&format!("\n  data: {pretty}"));
    }
    out
}

async fn cmd_comm(action: CommAction, json: bool) -> Result<(), String> {
    // Import's server-side work (copy + verify + a Hyphae-side password
    // check) is real file and subprocess I/O, not a quick REST round trip —
    // give it a much longer client-side timeout than every other comm
    // action's 15s.
    //
    // `send`/`outbox retry` can take up to `5s × 8 relays + 10s = 50s`
    // server-side (COMM-HYPHAE.md §3); give those two a generous timeout too
    // rather than the default 15s.
    let installing = matches!(action, CommAction::Install { .. });
    let install_json = matches!(action, CommAction::Install { json: true });
    let timeout = if installing {
        Duration::from_secs(360)
    } else if matches!(action, CommAction::Unlock { .. }) {
        Duration::from_secs(30)
    } else if matches!(action, CommAction::Import { .. }) {
        Duration::from_secs(120)
    } else if matches!(
        action,
        CommAction::Groups { .. }
            | CommAction::Send { .. }
            | CommAction::Outbox {
                action: CommOutboxAction::Retry { .. },
            }
    ) {
        Duration::from_secs(65)
    } else {
        Duration::from_secs(15)
    };
    let json = json || install_json;
    if installing && !json {
        eprintln!("正在下载并校验 Hyphae，随后设置通信服务…");
    }
    let (method, path, body) = comm_request(action)?;
    let mut body = CommRequestBody(body);

    let ep = connect().await.map_err(|e| {
        format!("{e}\n  `agent24 comm` always goes through the daemon — there is no offline path")
    })?;
    let result = execute_comm(&ep, method, &path, &mut body, timeout, json && !installing).await;
    finish(ep).await;
    let output = result?;
    if installing && !json {
        eprintln!("Hyphae 安装完成。");
    }
    println!("{output}");
    Ok(())
}

fn comm_request(
    action: CommAction,
) -> Result<(reqwest::Method, String, Option<serde_json::Value>), String> {
    Ok(match action {
        CommAction::Install { .. } => (
            reqwest::Method::POST,
            "/api/v1/comm/install".to_owned(),
            None,
        ),
        CommAction::Groups { action } => comm_groups::request(action),
        CommAction::Import { from, yes, dry_run } => {
            let password = if dry_run {
                None
            } else {
                Some(read_password_from_stdin()?)
            };
            (
                reqwest::Method::POST,
                "/api/v1/comm/import".to_owned(),
                Some(serde_json::json!({
                    "from": from.to_string_lossy(),
                    "confirm": yes,
                    "password": password.as_deref(),
                    "dry_run": dry_run,
                })),
            )
        }
        CommAction::Unlock { remember } => {
            let password = read_password_from_stdin()?;
            (
                reqwest::Method::POST,
                "/api/v1/comm/unlock".to_owned(),
                Some(serde_json::json!({
                    "password": password.as_str(),
                    "remember": remember,
                })),
            )
        }
        CommAction::Identity { action } => match action {
            CommIdentityAction::List => (
                reqwest::Method::GET,
                "/api/v1/comm/identity".to_owned(),
                None,
            ),
            CommIdentityAction::Create { nickname, default } => (
                reqwest::Method::POST,
                "/api/v1/comm/identity".to_owned(),
                Some(serde_json::json!({"nickname": nickname, "default": default})),
            ),
            CommIdentityAction::Use { nickname } => (
                reqwest::Method::POST,
                "/api/v1/comm/identity/default".to_owned(),
                Some(serde_json::json!({"nickname": nickname})),
            ),
        },
        CommAction::Contact { action } => match action {
            CommContactAction::List => (
                reqwest::Method::GET,
                "/api/v1/comm/contact".to_owned(),
                None,
            ),
            CommContactAction::Add {
                nickname,
                npub,
                role,
            } => (
                reqwest::Method::POST,
                "/api/v1/comm/contact".to_owned(),
                Some(serde_json::json!({"nickname": nickname, "npub": npub, "role": role})),
            ),
            CommContactAction::Rename { name, new } => (
                reqwest::Method::PATCH,
                format!("/api/v1/comm/contact/{}", qs_encode(&name)),
                Some(serde_json::json!({"nickname": new})),
            ),
            CommContactAction::Remove { name } => (
                reqwest::Method::DELETE,
                format!("/api/v1/comm/contact/{}", qs_encode(&name)),
                None,
            ),
        },
        CommAction::Relay { action } => match action {
            CommRelayAction::List => (reqwest::Method::GET, "/api/v1/comm/relay".to_owned(), None),
            CommRelayAction::Set { relays } => (
                reqwest::Method::PUT,
                "/api/v1/comm/relay".to_owned(),
                Some(serde_json::json!({"relays": relays})),
            ),
            CommRelayAction::Probe { url } => (
                reqwest::Method::POST,
                "/api/v1/comm/relay/probe".to_owned(),
                Some(serde_json::json!({"url": url})),
            ),
        },
        CommAction::Daemon { action } => match action {
            CommDaemonAction::Status => {
                (reqwest::Method::GET, "/api/v1/comm/daemon".to_owned(), None)
            }
            CommDaemonAction::Start => (
                reqwest::Method::POST,
                "/api/v1/comm/daemon/start".to_owned(),
                None,
            ),
            CommDaemonAction::Stop => (
                reqwest::Method::POST,
                "/api/v1/comm/daemon/stop".to_owned(),
                None,
            ),
        },
        CommAction::Send {
            to,
            content,
            from,
            no_encrypt,
        } => (
            reqwest::Method::POST,
            "/api/v1/comm/send".to_owned(),
            Some(serde_json::json!({
                "to": to, "content": content, "from": from, "encrypt": !no_encrypt
            })),
        ),
        CommAction::History { as_, limit, with } => (
            reqwest::Method::GET,
            {
                let mut path = match &with {
                    Some(peer) => {
                        let mut path = "/api/v1/comm/history/conversation".to_owned();
                        comm_groups::append_query(&mut path, "with", peer);
                        path
                    }
                    None => "/api/v1/comm/history".to_owned(),
                };
                if let Some(a) = as_ {
                    comm_groups::append_query(&mut path, "as", &a);
                }
                if let Some(limit) = limit {
                    comm_groups::append_query(&mut path, "limit", &limit.to_string());
                }
                path
            },
            None,
        ),
        CommAction::Pull { as_ } => (
            reqwest::Method::POST,
            "/api/v1/comm/inbox/pull".to_owned(),
            Some(serde_json::json!({"as": as_})),
        ),
        CommAction::Outbox { action } => match action {
            CommOutboxAction::List { failed_only } => (
                reqwest::Method::GET,
                if failed_only {
                    "/api/v1/comm/outbox?failed_only=true".to_owned()
                } else {
                    "/api/v1/comm/outbox".to_owned()
                },
                None,
            ),
            CommOutboxAction::Retry { event_id } => (
                reqwest::Method::POST,
                format!("/api/v1/comm/outbox/{}/retry", qs_encode(&event_id)),
                None,
            ),
            CommOutboxAction::Clear {
                confirm,
                min_failures,
            } => (
                reqwest::Method::POST,
                "/api/v1/comm/outbox/clear".to_owned(),
                Some(serde_json::json!({"confirm": confirm, "min_failures": min_failures})),
            ),
        },
    })
}

async fn execute_comm(
    ep: &Endpoint,
    method: reqwest::Method,
    path: &str,
    body: &mut CommRequestBody,
    timeout: Duration,
    json: bool,
) -> Result<String, String> {
    let mut req = bearer(ep, client().request(method, format!("{}{path}", ep.base)));
    if let Some(body) = &body.0 {
        req = req.json(body);
    }
    let result = req.timeout(timeout).send().await;
    body.zeroize_password();
    let response = result.map_err(|e| e.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|e| e.to_string())?;
    let body: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("daemon returned {status} but the body is not JSON: {e}"))?;
    if !status.is_success() {
        return Err(format_comm_error(&body));
    }
    if json {
        Ok(text)
    } else {
        serde_json::to_string_pretty(&body["data"]).map_err(|e| e.to_string())
    }
}

/// A comm JSON body can contain a password for import/unlock. Clear that
/// application-owned string as soon as the request has been serialized and
/// sent, and also on every earlier return path.
struct CommRequestBody(Option<serde_json::Value>);

impl CommRequestBody {
    fn zeroize_password(&mut self) {
        if let Some(serde_json::Value::String(password)) =
            self.0.as_mut().and_then(|body| body.get_mut("password"))
        {
            password.zeroize();
        }
    }
}

impl Drop for CommRequestBody {
    fn drop(&mut self) {
        self.zeroize_password();
    }
}

/// Disables local terminal echo on stdin for the lifetime of the guard,
/// restoring the original termios settings on drop — including on an
/// early return or a panic unwind (Codex 挑战 Medium #6: "异常退出时也要
/// 恢复"). Only ever constructed when stdin is actually a TTY; a non-TTY
/// pipe has no termios to touch and `disable` simply isn't called for it.
struct EchoGuard {
    original: rustix::termios::Termios,
    fd: rustix::fd::OwnedFd,
}

impl EchoGuard {
    /// Returns `None` (leaving the terminal untouched) if `tcgetattr`
    /// itself fails — a best-effort feature, not something worth failing
    /// the whole password read over.
    fn disable() -> Option<Self> {
        let stdin = std::io::stdin();
        Self::disable_fd(&stdin)
    }

    fn disable_fd(fd: impl rustix::fd::AsFd) -> Option<Self> {
        let owned_fd = rustix::io::dup(&fd).ok()?;
        let original = rustix::termios::tcgetattr(&owned_fd).ok()?;
        let mut silenced = original.clone();
        silenced
            .local_modes
            .remove(rustix::termios::LocalModes::ECHO);
        rustix::termios::tcsetattr(&owned_fd, rustix::termios::OptionalActions::Now, &silenced)
            .ok()?;
        Some(Self {
            original,
            fd: owned_fd,
        })
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        // Best-effort restore: if this fails, the user's shell is left
        // with echo off until they run `stty sane`/open a new shell —
        // there is no better fallback at this point, and panicking out of
        // a `Drop` would only make things worse.
        let _ = rustix::termios::tcsetattr(
            &self.fd,
            rustix::termios::OptionalActions::Now,
            &self.original,
        );
    }
}

/// Reads the Hyphae keystore password for `agent24 comm import` and
/// `agent24 comm unlock` from
/// stdin — never from a `--password`-style CLI flag, which would put the
/// plaintext on argv, visible to any other user on the same host via `ps`
/// (COMM-HYPHAE.md §3's rule for Hyphae's own `--password-stdin`, applied
/// here too). When stdin is a TTY, local echo is turned off for the
/// duration of the read (Codex 挑战 Medium #6) and always restored before
/// returning, including on an error path — a non-TTY pipe (the normal
/// `echo "$PASSWORD" | agent24 comm import ...` usage) is left completely
/// untouched. Reads one line and strips exactly one trailing `\n`/`\r\n`
/// (keeping any other whitespace the password itself might contain, same
/// rule the design doc uses for message content).
fn read_password_from_stdin() -> Result<Zeroizing<String>, String> {
    use std::io::Write;
    let is_tty = std::io::stdin().is_terminal();
    let _echo_guard = if is_tty {
        eprint!("Hyphae keystore password (input hidden): ");
        let _ = std::io::stderr().flush();
        EchoGuard::disable()
    } else {
        None
    };

    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let result = read_password_line(&mut input);
    if is_tty {
        // With echo off, the Enter key the user pressed never printed a
        // newline on the terminal — print one ourselves so whatever comes
        // next doesn't start on the same line as the prompt.
        eprintln!();
    }
    // `_echo_guard` drops here on both success and error, restoring terminal echo.
    result
}

const PASSWORD_MAX_BYTES: usize = 4096;

fn read_password_line(reader: &mut impl BufRead) -> Result<Zeroizing<String>, String> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut limited = std::io::Read::take(&mut *reader, (PASSWORD_MAX_BYTES + 3) as u64);
    let read_result = limited.read_until(b'\n', &mut bytes);
    read_result.map_err(|e| format!("reading password from stdin: {e}"))?;

    let content = strip_one_password_line_ending(&bytes);
    if content.is_empty() {
        return Err(
            "no password was read from stdin; pipe the Hyphae keystore password in".to_owned(),
        );
    }
    if content.len() > PASSWORD_MAX_BYTES {
        return Err("password must be between 1 and 4096 UTF-8 bytes".to_owned());
    }
    let password =
        std::str::from_utf8(content).map_err(|_| "password must be valid UTF-8".to_owned())?;
    Ok(Zeroizing::new(password.to_owned()))
}

fn strip_one_password_line_ending(line: &[u8]) -> &[u8] {
    if let Some(without_lf) = line.strip_suffix(b"\n") {
        without_lf.strip_suffix(b"\r").unwrap_or(without_lf)
    } else {
        line
    }
}

/// The v1 error envelope's `error.code`/`error.message`, as a bare JSON value
/// — `serde_json::Value::default()` reads as `null`, which is why every call
/// site below only trusts this when `["error"]["message"]` is actually a
/// string (same rule `daemon_error_line` already applies).
fn error_envelope_or(status: reqwest::StatusCode, body: &serde_json::Value) -> serde_json::Value {
    if body["error"]["message"].as_str().is_some() {
        body.clone()
    } else {
        serde_json::json!({"error": {"code": "daemon_unavailable", "message": format!("daemon returned {status}")}})
    }
}

fn daemon_unavailable_envelope(e: &str) -> serde_json::Value {
    serde_json::json!({"error": {"code": "daemon_unavailable", "message": e}})
}

/// §3.5/§3.6: whether to send `allow_relax: true`. Only when the caller asked
/// (`--allow-remote`) AND stdin is a TTY AND the prompt is answered "yes".
/// Run non-interactively — exactly how AgentEar's own auto-pairing invokes
/// this (§5.6) — this is always `false`, so a relaxing manifest is refused by
/// the daemon rather than silently approved by an unattended process.
fn resolve_allow_relax(allow_remote: bool) -> bool {
    if !allow_remote || !std::io::stdin().is_terminal() {
        return false;
    }
    use std::io::Write;
    eprint!(
        "this registration requests wider privacy (remote model access, or a new capability) — \
         type \"yes\" to confirm: "
    );
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    line.trim() == "yes"
}

/// `agent24 os trust-team` / `untrust-team`. Capabilities mode answers
/// `403 presence_required` with one elevation round, the same way
/// `os delegate` does. The body is empty; the daemon summary is the Team ID.
async fn cmd_os_trusted_team(trust: bool, team_id: &str) -> Result<(), String> {
    if !agent24_os_proc::valid_team_id(team_id) {
        return Err("Team ID must be 10 uppercase letters or digits".into());
    }
    let ep = match attach_only_with_enrollment(true).await {
        Ok(Some(ep)) => ep,
        Err(err) => return Err(err),
        Ok(None) => {
            return Err("daemon not running; start it with `agent24 daemon start`".to_owned());
        }
    };
    let sent = send_elevating(
        &ep,
        if trust {
            reqwest::Method::PUT
        } else {
            reqwest::Method::DELETE
        },
        &format!("/api/v1/os/trusted-teams/{team_id}"),
        None,
        Duration::from_secs(10),
        false,
    )
    .await;
    let out = match sent {
        Ok(res) if res.status.is_success() => {
            let body = res.json_value().await;
            for team in body["teams"]
                .as_array()
                .ok_or("invalid trusted teams response")?
            {
                println!(
                    "{}{}",
                    team["team_id"].as_str().ok_or("missing Team ID")?,
                    if team["builtin"] == true {
                        " (内置，不可移除)"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else if let Some(message) = body["message"].as_str() {
                message.to_owned()
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => Err(e.parts().1),
    };
    finish(ep).await;
    out
}

/// `agent24 os attach …` (A3-2a). Always goes through the daemon — see
/// `cmd_os`'s doc comment on why `Attach` is intercepted before that
/// function's own `req`/`out` match, which has different response shapes.
/// `agent24 os delegate <name>` (CORE-2 §10 R1). Only a resident daemon holds
/// delegation records, so this never starts an ephemeral one.
async fn cmd_os_delegate(name: &str) -> Result<(), String> {
    let ep = match attach_only_with_enrollment(true).await {
        Ok(Some(ep)) => ep,
        Err(err) => return Err(err),
        Ok(None) => {
            return Err("daemon not running; start it with `agent24 daemon start`".to_owned());
        }
    };
    let sent = send_elevating(
        &ep,
        reqwest::Method::POST,
        &format!("/api/v1/os/{name}/delegation"),
        None,
        Duration::from_secs(10),
        false,
    )
    .await;
    let out = match sent {
        Ok(res) if res.status.is_success() => {
            println!("delegated {name}: first-party clients may now write to its current routes");
            Ok(())
        }
        Ok(res) => {
            let status = res.status;
            let body: serde_json::Value = res.json_value().await;
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => Err(e.parts().1),
    };
    finish(ep).await;
    out
}

#[derive(Clone, Copy)]
enum LatePackage {
    Adopt,
    Install,
}

/// Name for adopt / bundled-install. It must pass the rule a module manifest
/// is held to ([`agent24_domain::is_valid_module_name`]), and only its
/// percent-encoded form goes into the path, so `a/../b` cannot change the URL.
/// Whether such a package exists is the daemon's call: a name outside its
/// bundled catalogue gets 404.
fn late_package_name(name: &str) -> Result<String, String> {
    if !agent24_domain::is_valid_module_name(name) {
        return Err("name must be a module name: lowercase letters, digits, '-' or '_'".to_owned());
    }
    Ok(name.to_owned())
}

fn late_package_request(
    kind: LatePackage,
    raw_name: &str,
) -> Result<(reqwest::Method, String, Vec<u8>, String), String> {
    let name = late_package_name(raw_name)?;
    let segment = qs_encode(&name);
    let (method, path) = match kind {
        LatePackage::Adopt => (reqwest::Method::POST, format!("/api/v1/os/{segment}/adopt")),
        LatePackage::Install => (
            reqwest::Method::POST,
            format!("/api/v1/os/{segment}/bundled-install"),
        ),
    };
    Ok((method, path, b"{}".to_vec(), name))
}

/// `agent24 os adopt` / `os bundled-install`. Same elevation round as
/// `os delegate`: one resident daemon, `403 presence_required` retried once
/// with `X-Agent24-Elevation`. Neither command accepts a path.
async fn cmd_os_late_package(kind: LatePackage, raw_name: &str) -> Result<(), String> {
    // Reject a bad name before looking for a daemon, so the offline hint is
    // not what a typo or a path segment hears.
    let (method, path, body, name) = late_package_request(kind, raw_name)?;
    let ep = attach_only_with_enrollment(true)
        .await?
        .ok_or_else(|| "daemon not running; start it with `agent24 daemon start`".to_owned())?;
    let sent = send_elevating(
        &ep,
        method,
        &path,
        Some(body),
        Duration::from_secs(10),
        true,
    )
    .await;
    let out = match sent {
        Ok(res) if res.status.is_success() => match res.json::<serde_json::Value>().await {
            Ok(value) => consume_late_package(kind, &name, &value),
            Err(err) => Err(format!("daemon returned an unreadable response: {err}")),
        },
        Ok(res) => {
            let status = res.status;
            let value = res.json_value().await;
            Err(if value["error"]["message"].as_str().is_some() {
                daemon_error_line(&value)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(err) => Err(err.parts().1),
    };
    finish(ep).await;
    out
}

fn consume_late_package(
    kind: LatePackage,
    name: &str,
    body: &serde_json::Value,
) -> Result<(), String> {
    let status = body["status"]
        .as_str()
        .filter(|status| !status.is_empty())
        .ok_or_else(|| "daemon returned a response without status".to_owned())?;
    match kind {
        LatePackage::Adopt => {
            let mut line = format!("adopted {name}: {status}");
            if let Some(activation) = body["activation"].as_str() {
                line.push_str(&format!(" ({activation})"));
            }
            println!("{line}");
            Ok(())
        }
        LatePackage::Install => {
            if status != "installed" || body["name"].as_str() != Some(name) {
                return Err("daemon returned an unexpected bundled install result".to_owned());
            }
            if body["activation"] == "retryable" {
                return Err(format!(
                    "{name} was installed but could not start; retry with `agent24 os adopt {name}`"
                ));
            }
            println!("installed {name} from the desktop staging slot");
            Ok(())
        }
    }
}

async fn cmd_os_attach(action: OsAttachAction) -> Result<(), String> {
    match action {
        OsAttachAction::Add {
            manifest,
            allow_remote,
            json,
        } => cmd_attach_add(&manifest, allow_remote, json).await,
        OsAttachAction::List { json } => cmd_attach_list(json).await,
        OsAttachAction::Remove { name, json } => cmd_attach_remove(&name, json).await,
        OsAttachAction::Enable { name, json } => cmd_attach_set_enabled(&name, true, json).await,
        OsAttachAction::Disable { name, json } => cmd_attach_set_enabled(&name, false, json).await,
    }
}

async fn cmd_attach_add(
    manifest_path: &std::path::Path,
    allow_remote: bool,
    json: bool,
) -> Result<(), String> {
    let manifest = std::fs::read_to_string(manifest_path).map_err(|e| {
        let msg = format!("cannot read {}: {e}", manifest_path.display());
        if json {
            println!(
                "{}",
                serde_json::json!({"error": {"code": "invalid_manifest", "message": msg}})
            );
        }
        msg
    })?;
    // Resolved BEFORE contacting the daemon: a TTY prompt after an ephemeral
    // daemon has already been spawned would be a strange place to block.
    let allow_relax = resolve_allow_relax(allow_remote);
    let ep = match connect_detailed().await {
        Ok(ep) => ep,
        Err(e) => {
            if json {
                println!("{}", error_envelope(&e.code, &e.message));
            }
            return Err(e.message);
        }
    };
    let request_body = match serde_json::to_vec(&AttachedAddRequest {
        manifest,
        allow_relax,
    }) {
        Ok(bytes) => bytes,
        Err(e) => {
            finish(ep).await;
            return Err(e.to_string());
        }
    };
    let sent = send_elevating(
        &ep,
        reqwest::Method::POST,
        "/api/v1/attached",
        Some(request_body),
        Duration::from_secs(10),
        true,
    )
    .await;
    // No `?` below: any early return here would skip `finish(ep)` (the
    // ephemeral daemon it may have spawned would never be reaped), and under
    // `--json` a 2xx with an unreadable/unresizable body must still print
    // exactly one JSON object rather than nothing — the non-zero exit
    // already comes from returning `Err` below, `main` maps that to
    // `ExitCode::FAILURE`.
    let out = match sent {
        Ok(res) if res.status.is_success() => match res.json::<AttachedAddResponse>().await {
            Ok(body) => match serde_json::to_string(&body) {
                Ok(text) => {
                    if json {
                        // Exactly one JSON object on stdout (§3.6) — the same
                        // shape the daemon's own `201`/`200` body has.
                        println!("{text}");
                    } else {
                        println!("registered {} (token_id {})", body.name, body.token_id);
                        println!("  token (shown once — save it now): {}", body.token);
                        println!("  manifest digest: {}", body.manifest_digest);
                        println!("  socket: {}", body.socket_path);
                    }
                    Ok(())
                }
                Err(e) => {
                    let msg = format!("could not re-serialize the daemon's response: {e}");
                    if json {
                        println!("{}", daemon_unavailable_envelope(&msg));
                    }
                    Err(msg)
                }
            },
            Err(e) => {
                let msg = format!("daemon returned an unreadable response: {e}");
                if json {
                    println!("{}", daemon_unavailable_envelope(&msg));
                }
                Err(msg)
            }
        },
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            if json {
                println!("{}", error_envelope_or(status, &body));
            }
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => {
            let (code, message) = e.parts();
            if json {
                println!("{}", error_envelope(&code, &message));
            }
            Err(message)
        }
    };
    finish(ep).await;
    out
}

fn print_attached(list: &AttachedList) {
    if list.modules.is_empty() {
        println!("(no attached module registered)");
        return;
    }
    for m in &list.modules {
        println!("{}  [{}]  token_id {}", m.name, m.attach_status, m.token_id);
        println!(
            "    digest {}  registered {}",
            m.manifest_digest, m.created_at
        );
    }
}

async fn cmd_attach_list(json: bool) -> Result<(), String> {
    let ep = match connect_detailed().await {
        Ok(ep) => ep,
        Err(e) => {
            if json {
                println!("{}", error_envelope(&e.code, &e.message));
            }
            return Err(e.message);
        }
    };
    let sent = send_elevating(
        &ep,
        reqwest::Method::GET,
        "/api/v1/attached",
        None,
        Duration::from_secs(10),
        false,
    )
    .await;
    // See `cmd_attach_add`'s comment: no `?` here either, for the same two
    // reasons (must not skip `finish(ep)`; `--json` must still emit exactly
    // one JSON object even on an unreadable/unresizable 2xx body).
    let out = match sent {
        Ok(res) if res.status.is_success() => match res.json::<AttachedList>().await {
            Ok(body) => match serde_json::to_string(&body) {
                Ok(text) => {
                    if json {
                        println!("{text}");
                    } else {
                        print_attached(&body);
                    }
                    Ok(())
                }
                Err(e) => {
                    let msg = format!("could not re-serialize the daemon's response: {e}");
                    if json {
                        println!("{}", daemon_unavailable_envelope(&msg));
                    }
                    Err(msg)
                }
            },
            Err(e) => {
                let msg = format!("daemon returned an unreadable response: {e}");
                if json {
                    println!("{}", daemon_unavailable_envelope(&msg));
                }
                Err(msg)
            }
        },
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            if json {
                println!("{}", error_envelope_or(status, &body));
            }
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => {
            let (code, message) = e.parts();
            if json {
                println!("{}", error_envelope(&code, &message));
            }
            Err(message)
        }
    };
    finish(ep).await;
    out
}

async fn cmd_attach_remove(name: &str, json: bool) -> Result<(), String> {
    let ep = match connect_detailed().await {
        Ok(ep) => ep,
        Err(e) => {
            if json {
                println!("{}", error_envelope(&e.code, &e.message));
            }
            return Err(e.message);
        }
    };
    let sent = send_elevating(
        &ep,
        reqwest::Method::DELETE,
        &format!("/api/v1/attached/{name}"),
        None,
        Duration::from_secs(10),
        false,
    )
    .await;
    let out = match sent {
        Ok(res) if res.status == reqwest::StatusCode::NO_CONTENT => {
            if json {
                println!("{}", serde_json::json!({"removed": name}));
            } else {
                println!("removed {name}");
            }
            Ok(())
        }
        Ok(res) => {
            let status = res.status;
            let body = res.json_value().await;
            if json {
                println!("{}", error_envelope_or(status, &body));
            }
            Err(if body["error"]["message"].as_str().is_some() {
                daemon_error_line(&body)
            } else {
                format!("daemon returned {status}")
            })
        }
        Err(e) => {
            let (code, message) = e.parts();
            if json {
                println!("{}", error_envelope(&code, &message));
            }
            Err(message)
        }
    };
    finish(ep).await;
    out
}

async fn cmd_attach_set_enabled(name: &str, enabled: bool, json: bool) -> Result<(), String> {
    let ep = match connect_detailed().await {
        Ok(ep) => ep,
        Err(e) => {
            if json {
                println!("{}", error_envelope(&e.code, &e.message));
            }
            return Err(e.message);
        }
    };
    let out = match execute_attached_update(&ep, name, enabled, json).await {
        Ok(text) => {
            println!("{text}");
            Ok(())
        }
        Err(message) => {
            if json {
                println!("{}", error_envelope("daemon_error", &message));
            }
            Err(message)
        }
    };
    finish(ep).await;
    out
}

async fn execute_attached_update(
    ep: &Endpoint,
    name: &str,
    enabled: bool,
    json: bool,
) -> Result<String, String> {
    let body = serde_json::to_vec(&AttachedUpdate { enabled }).map_err(|e| e.to_string())?;
    let sent = send_elevating(
        ep,
        reqwest::Method::PATCH,
        &format!("/api/v1/attached/{name}"),
        Some(body),
        Duration::from_secs(10),
        true,
    )
    .await
    .map_err(|e| e.parts().1)?;
    if !sent.status.is_success() {
        let status = sent.status;
        let body = sent.json_value().await;
        return Err(if body["error"]["message"].as_str().is_some() {
            daemon_error_line(&body)
        } else {
            format!("daemon returned {status}")
        });
    }
    let list: AttachedList = sent.json().await?;
    if json {
        serde_json::to_string(&list).map_err(|e| e.to_string())
    } else {
        Ok(format!(
            "{} {name}",
            if enabled { "enabled" } else { "disabled" }
        ))
    }
}

/// What to tell a user who cannot reach the daemon.
///
/// **It prints ONE ENTRY TO ADD, never a whole document.** The first version
/// printed a complete, valid `os.json` after the words "edit this file
/// directly" — and a user with `{"default": "disabled", ...}` who followed that
/// literally would have wiped their allow-list and silently switched ON every
/// module in the build. That is precisely the failure this whole feature treats
/// as fatal ("a config mistake that silently keeps something on"), arrived at by
/// obeying the tool instead of by mistyping. It is also printed at the WORST
/// possible moment — only when the daemon will not start, when a user is most
/// likely to copy something verbatim.
///
/// The name is serialised as JSON rather than interpolated, because it reaches
/// here without ever passing the daemon's name check: `agent24 os disable 'a"b'`
/// would otherwise print a broken document.
fn late_package_offline_hint(verb: &str, name: &str) -> String {
    let shown = serde_json::to_string(name).unwrap_or_else(|_| "\"?\"".to_owned());
    format!(
        "start the daemon, then run `agent24 os {verb} {shown}`. \
         These commands take no package path; bundled-install only installs \
         what the desktop already verified and staged"
    )
}

fn offline_hint(path: &str, action: &OsAction) -> String {
    match action {
        // Unreachable: `os_local` handles these before `cmd_os` ever looks for a
        // daemon, so an offline hint is never needed for them. Spelled out rather
        // than caught by a `_` arm — a `_` here would silently swallow a FUTURE
        // subcommand that really does need a hint, and the compiler is the only
        // thing that would otherwise have noticed. (It noticed this one.)
        OsAction::Install { .. } | OsAction::Uninstall { .. } => {
            "this command does not need the daemon".to_owned()
        }
        // Unreachable for the same reason as the `Install`/`Uninstall` arms
        // above are commented unreachable in `cmd_os`'s own match: `Attach`
        // returns from `cmd_os` before this function is ever called.
        OsAction::Command { .. } | OsAction::Attach { .. } | OsAction::Delegate { .. } => {
            unreachable!()
        }
        OsAction::Adopt { name } => late_package_offline_hint("adopt", name),
        OsAction::BundledInstall { name } => late_package_offline_hint("bundled-install", name),
        OsAction::TrustedTeams | OsAction::TrustTeam { .. } | OsAction::UntrustTeam { .. } => {
            "start the daemon to manage trusted teams".to_owned()
        }
        OsAction::Consent { .. } => "start the daemon, then run `agent24 os consent`".to_owned(),
        OsAction::List { .. } => format!("read {path} to see what is configured"),
        OsAction::Enable { name } | OsAction::Disable { name } => {
            let key = serde_json::to_string(name).unwrap_or_else(|_| "\"?\"".to_owned());
            let enabled = matches!(action, OsAction::Enable { .. });
            format!(
                "add this ONE entry inside the \"domainOs\" object in {path} \
                 (keep everything else that is already there): \
                 {key}: {{\"enabled\": {enabled}}}"
            )
        }
    }
}

/// FU-68: an installed LaunchAgent must be restarted with `kickstart`,
/// not `daemon stop && daemon start` (a clean exit is not restarted, and
/// the manual start is not launchd's child). No plist: the old command.
fn install_takes_effect_line(service_installed: bool) -> String {
    format!(
        "  it takes effect at the next daemon start: {}",
        service::restart_command(service_installed)
    )
}

fn restart_apply_line(enabled: bool, service_installed: bool) -> String {
    format!(
        "    config says {} — restart the daemon to apply ({})",
        if enabled { "enabled" } else { "disabled" },
        service::restart_command(service_installed)
    )
}

fn print_os(list: &agent24_protocol::DomainOsList) {
    print_os_with(list, service::service_installed())
}

/// Name, version and running state; a development install is marked.
fn os_head_line(m: &agent24_protocol::DomainOsView) -> String {
    let mut line = format!("{}  {}  [{}]", m.name, m.version, m.state);
    if m.dev {
        line.push_str("  [开发模式·未签名]");
    }
    line
}

fn print_os_with(list: &agent24_protocol::DomainOsList, service_installed: bool) {
    // The registry problem FIRST, because until it is fixed nothing else the user
    // does here takes effect — including the toggle they probably just tried.
    if let Some(err) = &list.registry_error {
        eprintln!("registry: {err}\n");
    }
    if list.modules.is_empty() {
        println!("(no domain OS installed)");
        return;
    }
    for m in &list.modules {
        // The RUNNING state leads, because that is what a request will hit. The
        // config only gets its own line when the two disagree.
        // Both states, always: the running one leads because that is what a
        // request will hit, and the config follows in parentheses when it differs
        // from what is running. An earlier version printed the config only when
        // `restart_required` was set, which hid it entirely for a REFUSED module.
        let mut line = os_head_line(m);
        if m.state != if m.enabled { "mounted" } else { "disabled" } {
            line.push_str(if m.enabled {
                "  (config: enabled)"
            } else {
                "  (config: disabled)"
            });
        }
        if !m.granted.is_empty() {
            line.push_str(&format!("  grants: {}", m.granted.join(",")));
        }
        println!("{line}");
        println!("    {}", m.namespace);
        if let Some(detail) = &m.detail {
            println!("    {detail}");
        }
        if m.resources == "missing" {
            println!(
                "    missing models: {}  (mounted anyway; features needing them \
                 will fail)",
                m.missing_models.join(", ")
            );
        } else if m.resources == "unknown" {
            println!("    declared models could not be checked");
        }
        if m.restart_required {
            println!("{}", restart_apply_line(m.enabled, service_installed));
        }
    }
}

/// How long `agent24 daemon stop` waits for the old daemon to actually
/// release its singleton lock before giving up and saying so. `POST
/// /shutdown` returns as soon as shutdown is REQUESTED — draining modules,
/// persisting the shutdown summary and the runtime's own teardown all still
/// run after that. The budgets are tunable, so the bound is the worst case with
/// every knob at its cap (10s drain + 30s stop grace, which also caps a component
/// lock's own grace, plus ~1s of tail), plus a margin: `agent24_protocol::shutdown_bounds`, shared
/// with the daemon's `lifecycle.rs` and the LaunchAgent's `ExitTimeOut`.
const STOP_CONFIRM_BUDGET: Duration =
    Duration::from_secs(agent24_protocol::shutdown_bounds::WAIT_SECS);

/// Waits until the daemon that was just asked to stop has actually released
/// its singleton lock — the SAME lock `agent24 daemon start` will contend
/// for — rather than trusting `POST /shutdown`'s immediate `202`. Health
/// going false is not enough evidence: it only means the accept loop closed,
/// not that the process exited or released the lock (a daemon started by
/// `agent24 service install` may also still be mid-teardown after that,
/// which is a distinct, tracked limitation — see FU-68 in followups.md, not
/// solved here). Probing the lock directly and releasing it at once is a
/// cheap, non-blocking, cross-process check (`try_lock_exclusive`) — the
/// exact same test `daemon start`'s own spawn path needs to pass.
async fn wait_for_stop(state: &DaemonState) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + STOP_CONFIRM_BUDGET;
    loop {
        match agent24_protocol::state_file::try_acquire_singleton() {
            Ok(Some(lock)) => {
                drop(lock); // release at once — this call only probes
                println!("stopped (pid {}, port {})", state.pid, state.port);
                return Ok(());
            }
            Ok(None) => {}
            Err(e) => return Err(format!("could not check whether it stopped: {e}")),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "shutdown requested (pid {}, port {}) but it did not release its lock \
                 within {}s — check its logs before starting a new one",
                state.pid,
                state.port,
                STOP_CONFIRM_BUDGET.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `daemon status`'s reading of `GET /api/v1/health`.
fn daemon_status_summary(pid: u32, port: u16, body: &str) -> Result<String, String> {
    let health: StatusHealth = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let backend = &health.backend;
    let version = &health.version;
    let mut lines = vec![format!(
        "running · pid {pid} · port {port} · backend {backend} · v{version}"
    )];
    if health.protocol_version.is_none() {
        lines.push("daemon 版本过旧，请升级".to_owned());
    }
    Ok(lines.join("\n"))
}

async fn cmd_daemon(action: DaemonAction) -> Result<(), String> {
    match action {
        DaemonAction::Start => {
            if let Some(state) = state_file::read_live() {
                let base = format!("http://127.0.0.1:{}", state.port);
                if health_ok(&base, discovery_health_token(&state)).await {
                    println!(
                        "daemon already running (pid {}, port {})",
                        state.pid, state.port
                    );
                    return Ok(());
                }
            }
            let (state, child) = match spawn_daemon(false).await {
                Ok(v) => v,
                Err(err) if !err.maybe_raced => return Err(err.message),
                Err(err) => {
                    // Lost a concurrent-start race? The winner holds the
                    // singleton lock and our child exited before ready. The
                    // winner may still be booting — poll briefly for its
                    // state file before giving up.
                    for _ in 0..30 {
                        if let Some(state) = state_file::read_live() {
                            let base = format!("http://127.0.0.1:{}", state.port);
                            if health_ok(&base, discovery_health_token(&state)).await {
                                println!(
                                    "daemon already running (pid {}, port {})",
                                    state.pid, state.port
                                );
                                return Ok(());
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    return Err(err.message);
                }
            };
            // Detach: without kill_on_drop, dropping the handle leaves the
            // daemon running (same session — production autostart is F1's
            // launchd/systemd job; this is the dev/manual path).
            drop(child);
            println!("daemon started (pid {}, port {})", state.pid, state.port);
            Ok(())
        }
        DaemonAction::Status => match state_file::read_live() {
            Some(state) => {
                let base = format!("http://127.0.0.1:{}", state.port);
                if health_ok(&base, "").await {
                    let res = client()
                        .get(format!("{base}/api/v1/health"))
                        .send()
                        .await
                        .map_err(|e| e.to_string())?;
                    let body = res.text().await.map_err(|e| e.to_string())?;
                    let summary = daemon_status_summary(state.pid, state.port, &body)?;
                    println!("{summary}");
                    // SHUT-1c. Only a daemon from before it (405) is skipped
                    // quietly; any other failure is said, since the report is
                    // how a budget that is too tight gets noticed (review of
                    // SHUT-1c, round 1).
                    // The whole exchange is bounded, not just the connect: a
                    // daemon that stalls mid-response must not hang `status`
                    // (review of SHUT-1c, round 2).
                    if state.auth_mode.is_capabilities() {
                        // The shutdown report requires host authority. A CLI
                        // can also start this mode, so don't infer its owner.
                        println!("{}", service_mode_line(&state));
                    } else {
                        match client()
                            .get(format!("{base}/api/v1/shutdown"))
                            .bearer_auth(host_token(&state).map_err(|e| e.to_owned())?)
                            .timeout(Duration::from_secs(5))
                            .send()
                            .await
                        {
                            Ok(res) if res.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED => {}
                            Ok(res) if res.status().is_success() => {
                                match res.json::<agent24_protocol::ShutdownReport>().await {
                                    Ok(report) => {
                                        for line in shutdown_lines(&report) {
                                            println!("{line}");
                                        }
                                    }
                                    Err(e) => println!("  (shutdown report unreadable: {e})"),
                                }
                            }
                            Ok(res) => {
                                println!("  (shutdown report: daemon returned {})", res.status())
                            }
                            Err(e) => println!("  (shutdown report unavailable: {e})"),
                        }
                    }
                } else {
                    println!(
                        "state file present (pid {}) but daemon not responding",
                        state.pid
                    );
                }
                Ok(())
            }
            None => {
                println!("not running");
                Ok(())
            }
        },
        DaemonAction::Stop => match state_file::read_live() {
            Some(state) => {
                let ep = if state.auth_mode.is_capabilities() {
                    if service::service_pid() == Some(state.pid) {
                        service::stop_service_daemon()?;
                        return wait_for_stop(&state).await;
                    }
                    // A desktop child can publish an enrolment socket too.
                    if state.host_child || state.enroll_endpoint.is_none() {
                        return Err(HOST_AUTHORITY_UNAVAILABLE.to_owned());
                    }
                    attach_only_from(&state, true)
                        .await?
                        .ok_or_else(|| HOST_AUTHORITY_UNAVAILABLE.to_owned())?
                } else {
                    endpoint_from_state(state.clone())?
                };
                // Authenticate the discovered daemon. Never signal a possibly reused pid.
                let res = send_elevating(
                    &ep,
                    reqwest::Method::POST,
                    "/api/v1/shutdown",
                    None,
                    Duration::from_secs(5),
                    false,
                )
                .await;
                match res {
                    Ok(r) if r.status.is_success() => wait_for_stop(&state).await,
                    Ok(r) => Err(format!("daemon refused shutdown: {}", r.status)),
                    Err(SendError::Enroll(e)) => Err(format!("{}: {}", e.code, e.message)),
                    Err(SendError::Http(_)) => Err(format!(
                        "daemon not responding on port {} — if it is truly gone, remove ~/.agent24/daemon.json",
                        state.port
                    )),
                }
            }
            None => {
                println!("not running");
                Ok(())
            }
        },
    }
}

async fn cmd_tui() -> Result<(), String> {
    // Attach to a running daemon when present; otherwise spawn an ephemeral
    // one that lives for this TUI session (killed on exit via finish()).
    let ep = connect().await?;
    let conn = tui::Conn {
        base: ep.base.clone(),
        token: ep.token().to_owned(),
    };
    let result = tui::run(conn).await;
    finish(ep).await;
    result
}

/// M5 B1: how the running daemon authenticates, and where it enrols.
fn service_mode_line(st: &DaemonState) -> String {
    let mode = match st.auth_mode {
        state_file::AuthMode::Capabilities => "capabilities",
        state_file::AuthMode::LegacySingleToken => "legacy_single_token",
    };
    match &st.enroll_endpoint {
        Some(endpoint) => format!("mode:      {mode} (enrolment endpoint {endpoint})"),
        None => format!("mode:      {mode} (no enrolment endpoint)"),
    }
}

fn cmd_service(action: ServiceAction) -> Result<(), String> {
    match action {
        ServiceAction::Install => {
            let exec = std::path::PathBuf::from(agent24d_binary());
            // Resolve to an absolute path: launchd has no working directory of
            // ours, so a relative or PATH-only name would never start.
            let exec = exec.canonicalize().map_err(|e| {
                format!(
                    "resolving {}: {e} — set AGENT24D_BIN to the built binary",
                    exec.display()
                )
            })?;
            let (plist, copy, captured) = service::install(&exec)?;
            println!("24/7 enabled.");
            println!("  agent:  {}", plist.display());
            println!(
                "  daemon: {} (a copy of {})",
                copy.display(),
                exec.display()
            );
            println!("  mode:   capabilities, with the enrolment endpoint");
            if let Some(logs) = service::log_dir() {
                println!("  logs:   {}", logs.display());
            }
            if !captured.is_empty() {
                println!(
                    "  env:    captured {} (snapshot — re-run install to refresh)",
                    captured.join(", ")
                );
            }
            println!("It now starts at login and restarts if it crashes.");
            println!("A clean `agent24 daemon stop` is respected (not resurrected).");
            if let Err(e) = service::write_resident_consent("allow") {
                eprintln!("warning: could not update resident consent: {e}");
            }
            Ok(())
        }
        ServiceAction::Uninstall => {
            service::uninstall()?;
            if let Err(e) = service::write_resident_consent("declined") {
                eprintln!("warning: could not update resident consent: {e}");
            }
            println!("24/7 disabled; the LaunchAgent and its daemon copy are stopped and removed.");
            Ok(())
        }
        ServiceAction::Plist { refresh } => {
            let stale = service::installed_plist_stale(refresh)?;
            println!("{}", if stale { "stale" } else { "current" });
            Ok(())
        }
        ServiceAction::Status => {
            let (installed, plist, loaded) = service::status();
            println!("installed: {}", if installed { "yes" } else { "no" });
            println!("loaded:    {}", if loaded { "yes" } else { "no" });
            if let Some(p) = plist {
                println!("plist:     {}", p.display());
            }
            match state_file::read_live() {
                Some(st) => {
                    println!("daemon:    running (pid {}, port {})", st.pid, st.port);
                    println!("{}", service_mode_line(&st));
                }
                None => println!("daemon:    not running"),
            }
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Chat {
            message,
            model,
            session,
            confirm_headroom,
            stream,
        } => {
            let print_session = session.is_none();
            let req = chat_request(message, model, session, confirm_headroom, stream);
            cmd_chat(req, print_session).await
        }
        Command::Models { action: None } => cmd_models().await,
        Command::Models {
            action: Some(ModelsAction::SetDefault { model, json }),
        } => cmd_model_set_default(model, json).await,
        Command::Models {
            action: Some(ModelsAction::Recommend { json }),
        } => cmd_model_read(json, true).await,
        Command::Models {
            action: Some(ModelsAction::Local { json }),
        } => cmd_model_read(json, false).await,
        Command::Daemon { action } => cmd_daemon(action).await,
        Command::Service { action } => cmd_service(action),
        Command::Tui => cmd_tui().await,
        Command::Os { action } => cmd_os(action).await,
        Command::Components { action } => cmd_components(action).await,
        Command::Comm { action, json } => cmd_comm(action, json).await,
        Command::ModuleConsents { action } => module_tools::run(action).await,
        Command::Mcp => cmd_mcp().await,
        Command::Acp => cmd_acp().await,
        Command::Decide { action } => cmd_decide(action).await,
        Command::Hw { action } => cmd_hw(action),
        Command::PackageIntegrity { action } => package_integrity::run(action),
        Command::Session { action } => query::session(action).await,
        Command::Run { action } => query::run_cmd(action).await,
        Command::Inbound { action, json } => query::inbound(action, json).await,
        Command::Migration { action, json } => query::migration(action, json).await,
        Command::Grant(action) => query::grant(action).await,
        Command::ToolOverride(action) => query::tool_override(action).await,
        Command::Memory { action } => query::memory(action).await,
        Command::Schedule { action } => query::schedule(action).await,
        Command::Usage { json } => query::usage(json).await,
        Command::Timings {
            summary,
            source,
            since,
            limit,
            json,
        } => query::timings(summary, source, since, limit, json).await,
        Command::Consent { action } => query::consent(action).await,
        Command::Approval { action } => query::approval(action).await,
        Command::Tools { action } => query::tools(action).await,
        Command::Skill { action, json } => skills::run(action, json).await,
        Command::Dev { action } => cmd_dev(action).await,
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// The signature policy `os install` checks a package against. Unit tests use the
/// injected test policy; every other build uses the host's (codesign + trusted
/// teams). Kept down here with the test code: `scripts/tui-coverage.mjs` reads
/// the CLI source only up to the first `#[cfg(test)]`.
fn install_signature_policy() -> agent24_os_packages::signature::Policy {
    #[cfg(test)]
    {
        agent24_os_packages::test_support::signature_policy()
    }
    #[cfg(not(test))]
    {
        agent24_os_packages::signature::Policy::default()
    }
}

#[cfg(test)]
mod coverage_tests;

#[cfg(test)]
mod market_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn documents_is_not_a_cli_subcommand() {
        assert!(Cli::try_parse_from(["agent24", "documents", "list"]).is_err());
    }

    async fn attach_discovered(state: &DaemonState) -> DiscoveredAttach {
        attach_discovered_with(state, true).await
    }

    #[test]
    fn recommendation_line_names_only_what_the_gateway_sent() {
        let ready = serde_json::json!({"status":"ready","source":"gw",
            "recommendation":{"model_id":"from-gateway","installed":true}});
        assert_eq!(recommendation_line(&ready), "from-gateway");
        let starting = serde_json::json!({"status":"starting","source":null,"recommendation":null});
        assert_eq!(
            recommendation_line(&starting),
            "the model gateway is starting; try again shortly"
        );
        let unavailable = serde_json::json!({"status":"unavailable","source":null,
            "recommendation":null,"reason":"not_installed"});
        assert_eq!(
            recommendation_line(&unavailable),
            "the model gateway is unavailable (not_installed)"
        );
    }

    #[test]
    fn restart_hints_kickstart_when_the_launch_agent_is_installed() {
        let apply = restart_apply_line(true, true);
        assert!(
            apply.contains("launchctl kickstart -k gui/$(id -u)/ai.idoris.agent24"),
            "{apply}"
        );
        assert!(
            !apply.contains("agent24 daemon stop && agent24 daemon start"),
            "{apply}"
        );
        let install = install_takes_effect_line(true);
        assert!(install.contains("launchctl kickstart -k"), "{install}");
        assert!(!install.contains("daemon stop"), "{install}");
    }

    #[test]
    fn restart_hints_stay_stop_then_start_when_no_launch_agent_is_installed() {
        assert_eq!(
            restart_apply_line(false, false),
            "    config says disabled — restart the daemon to apply (agent24 daemon stop && agent24 daemon start)"
        );
        assert_eq!(
            install_takes_effect_line(false),
            "  it takes effect at the next daemon start: agent24 daemon stop && agent24 daemon start"
        );
    }

    #[test]
    fn trusted_team_commands_parse_and_help_explains_builtin() {
        use clap::CommandFactory;
        for args in [
            vec!["agent24", "os", "trust-team", "ABCDE12345"],
            vec!["agent24", "os", "untrust-team", "ABCDE12345"],
            vec!["agent24", "os", "trusted-teams"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("os")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains("built-in team"));
        let verify = command
            .find_subcommand_mut("package-integrity")
            .unwrap()
            .find_subcommand_mut("verify")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(verify.contains("不验签"));
    }

    #[test]
    fn service_status_says_the_daemons_mode_and_where_it_enrols() {
        // M5 B1 (#1710).
        let state = |auth_mode, enroll_endpoint: Option<&str>| DaemonState {
            port: 1,
            token: String::new(),
            pid: 2,
            version: String::new(),
            generation: String::new(),
            auth_mode,
            protocol_version: None,
            enroll_endpoint: enroll_endpoint.map(str::to_owned),
            host_child: false,
            startup_state: None,
        };
        assert_eq!(
            service_mode_line(&state(
                state_file::AuthMode::Capabilities,
                Some("/d/enroll.sock")
            )),
            "mode:      capabilities (enrolment endpoint /d/enroll.sock)"
        );
        assert_eq!(
            service_mode_line(&state(state_file::AuthMode::LegacySingleToken, None)),
            "mode:      legacy_single_token (no enrolment endpoint)"
        );
    }

    #[test]
    fn package_integrity_command_reaches_the_shared_checker() {
        let missing = tempfile::tempdir().unwrap();
        let err = package_integrity::run(package_integrity::Action::Verify {
            root: missing.path().to_path_buf(),
            arch: std::env::consts::ARCH.to_owned(),
        })
        .unwrap_err();
        assert!(err.contains("integrity_manifest_invalid"), "{err}");

        let cli = Cli::try_parse_from([
            "agent24",
            "package-integrity",
            "generate",
            "--root",
            "dist/sin90",
            "--executable",
            "bin/sin90",
            "--executable",
            "bin/helper",
        ])
        .unwrap();
        match cli.command {
            Command::PackageIntegrity {
                action:
                    package_integrity::Action::Generate {
                        root,
                        executable,
                        arch,
                    },
            } => {
                assert_eq!(root, PathBuf::from("dist/sin90"));
                assert_eq!(arch, std::env::consts::ARCH);
                assert_eq!(executable, ["bin/sin90", "bin/helper"]);
            }
            _ => panic!("package-integrity generate was not parsed"),
        }
    }

    #[test]
    fn components_list_prints_id_state_version_and_capabilities() {
        let body = serde_json::json!({"components": [
            {"id": "hyphae", "state": "ready", "version": "v0.28.1",
             "provides": [{"id": "nostr-dm"}, {"id": "nostr-group"}]},
            {"id": "open-design", "state": "absent", "version": null, "provides": []},
        ]});
        let lines = component_lines(&body);
        assert!(lines[0].starts_with("hyphae") && lines[0].ends_with("nostr-dm,nostr-group"));
        assert!(lines[0].contains(" ready ") && lines[0].contains("v0.28.1"));
        assert!(lines[1].contains(" absent ") && lines[1].contains(" - "));
        assert!(component_lines(&serde_json::json!({})).is_empty());
    }

    /// No HOME, no store to reach: the command stands (ADR-K1-03 §3, review
    /// G3; the `A24_OS_PACKAGES` install the CLI documents for containers),
    /// and says the grants, if any, were not revoked.
    #[tokio::test]
    async fn consent_revocation_without_state_dir_stands() {
        invalidate_module_consents_in(None, "consent-mod")
            .await
            .unwrap();
    }

    #[test]
    fn consent_revocation_failure_message_says_files_were_not_changed() {
        let msg = consent_revocation_failed_message("boom");
        assert!(msg.contains("may"), "{msg}");
        assert!(msg.contains("were not changed"), "{msg}");
    }

    #[tokio::test]
    async fn consent_revocation_store_failure_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the database file should be: opening it fails.
        std::fs::create_dir(dir.path().join("agent24.db")).unwrap();
        let err = invalidate_module_consents_in(Some(dir.path()), "consent-mod")
            .await
            .unwrap_err();
        assert!(err.contains("consent-mod"), "{err}");
    }

    #[tokio::test]
    async fn consent_revocation_succeeds_with_a_writable_store() {
        let dir = tempfile::tempdir().unwrap();
        migrated_db(dir.path()).await;
        invalidate_module_consents_in(Some(dir.path()), "consent-mod")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn uninstall_deletes_the_kernel_consent_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent24.db");
        let store = agent24_store::Store::open(&path).await.unwrap();
        store
            .upsert_kernel_consent(&agent24_store::KernelConsentRow {
                module: "widget".into(),
                fingerprint: "k=events;o=".into(),
                capabilities: vec!["events".into()],
                team_id: None,
                version: "1".into(),
                decided_at: "2026-11-18T00:00:00Z".into(),
                expires_at: "2026-12-18T00:00:00Z".into(),
            })
            .await
            .unwrap();
        drop(store);
        delete_kernel_consent_in(Some(dir.path()), "widget")
            .await
            .unwrap();
        let store = agent24_store::Store::open(&path).await.unwrap();
        assert!(store.get_kernel_consent("widget").await.unwrap().is_none());
    }

    /// The package files are already gone. Uninstall still deletes the row.
    /// Removing the `delete_kernel_consent` call on that branch fails this test.
    #[tokio::test]
    async fn uninstall_of_a_missing_package_deletes_the_kernel_consent_row() {
        let dir = tempfile::tempdir().unwrap();
        let packages = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent24.db");
        let store = agent24_store::Store::open(&path).await.unwrap();
        store
            .upsert_kernel_consent(&agent24_store::KernelConsentRow {
                module: "kc-missing-pkg".into(),
                fingerprint: "k=events;o=".into(),
                capabilities: vec!["events".into()],
                team_id: None,
                version: "1".into(),
                decided_at: "2026-11-18T00:00:00Z".into(),
                expires_at: "2099-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        drop(store);
        uninstall_with_consent("kc-missing-pkg", packages.path(), Some(dir.path()), None)
            .await
            .unwrap();
        let store = agent24_store::Store::open(&path).await.unwrap();
        assert!(
            store
                .get_kernel_consent("kc-missing-pkg")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// `409 consent_exempt` means there is nothing to revoke. Both the missing
    /// package branch and the installed branch succeed, and the installed
    /// directory is moved away. Treating that 409 as an error fails this test.
    #[tokio::test]
    async fn uninstall_accepts_consent_exempt_for_a_missing_and_an_installed_package() {
        let port = consent_exempt_stub();
        let online = Endpoint {
            base: format!("http://127.0.0.1:{port}"),
            token: String::new(),
            child: None,
            session: None,
        };
        let packages = tempfile::tempdir().unwrap();
        uninstall_with_consent("kc-exempt-missing", packages.path(), None, Some(&online))
            .await
            .unwrap();

        let installed = packages.path().join("kc-exempt-installed");
        std::fs::create_dir(&installed).unwrap();
        uninstall_with_consent("kc-exempt-installed", packages.path(), None, Some(&online))
            .await
            .unwrap();
        assert!(
            !installed.exists(),
            "the installed package directory must be moved away"
        );
    }

    /// Kernel-consent DELETE is `409 consent_exempt`. Any other path is 204,
    /// so module-consent revocation can finish before the kernel DELETE.
    fn consent_exempt_stub() -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut socket) = incoming else { continue };
                let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0u8; 8192];
                let n = socket.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if req.contains("kernel-consent") {
                    (
                        "409 Conflict",
                        r#"{"error":{"code":"consent_exempt","message":"exempt"}}"#,
                    )
                } else {
                    ("204 No Content", "")
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        port
    }

    #[test]
    fn kernel_consent_phrases_are_the_card_sentences() {
        assert_eq!(kernel_phrase("events"), "以这个模块的名字发出事件");
        assert_eq!(kernel_phrase("models"), "让内核替它调用模型");
    }

    // ── CORE-5a / T10: offline entries share the daemon lock and dock markers ──

    /// `fs2` exclusive locks are per process on macOS, so a second try in this
    /// process would not look held (FU-61). The child holds the real lock.
    #[test]
    #[ignore = "spawned by the offline lock test; holds daemon.singleton.lock until stdin closes"]
    fn offline_db_lock_holder() {
        let Ok(dir) = std::env::var("AGENT24_HOLD_SINGLETON_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let lock = agent24_protocol::state_file::try_acquire_singleton_in(&dir)
            .expect("lock io")
            .expect("singleton lock already held");
        std::fs::write(dir.join("holder.ready"), b"1").expect("ready");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        drop(lock);
    }

    pub(super) struct KillOnDrop(std::process::Child);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub(super) fn hold_singleton(dir: &std::path::Path) -> KillOnDrop {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::offline_db_lock_holder",
                "--ignored",
                "--nocapture",
            ])
            .env("AGENT24_HOLD_SINGLETON_DIR", dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let ready = dir.join("holder.ready");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if ready.exists() {
                return KillOnDrop(child);
            }
            if let Some(status) = child.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(stderr) = child.stderr.as_mut() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err);
                }
                panic!("lock holder exited {status}: {err}");
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("lock holder did not become ready");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn db_snapshot(dir: &std::path::Path) -> String {
        ["agent24.db", "agent24.db-wal", "agent24.db-shm"]
            .into_iter()
            .map(|name| match std::fs::metadata(dir.join(name)) {
                Ok(meta) => format!("{name}:{}:{:?}", meta.len(), meta.modified().ok()),
                Err(_) => format!("{name}:absent"),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn migrated_db(dir: &std::path::Path) {
        let store = agent24_store::Store::open(&dir.join("agent24.db"))
            .await
            .unwrap();
        agent24_store::test_hooks::checkpoint(&store).await.unwrap();
        drop(store);
        let _ = std::fs::remove_file(dir.join("agent24.db-wal"));
        let _ = std::fs::remove_file(dir.join("agent24.db-shm"));
    }

    async fn both(dir: &std::path::Path) -> (Result<(), String>, Result<(), String>) {
        let consent = invalidate_module_consents_in(Some(dir), "mod").await;
        let decide = cmd_decide_in(
            dir,
            DecideAction::Export {
                jsonl: true,
                point: None,
                since: None,
            },
        )
        .await;
        (consent, decide)
    }

    fn assert_rejected(got: &(Result<(), String>, Result<(), String>), needle: &str) {
        for (label, result) in [("consent", &got.0), ("decide", &got.1)] {
            let err = result.as_ref().expect_err(label);
            assert!(err.contains(needle), "{label}: {err}");
        }
    }

    #[tokio::test]
    async fn offline_entries_return_busy_without_touching_the_database_when_the_singleton_lock_is_held()
     {
        let empty = tempfile::tempdir().unwrap();
        let _empty_holder = hold_singleton(empty.path());
        let absent = db_snapshot(empty.path());
        assert_rejected(&both(empty.path()).await, "busy:");
        assert_eq!(
            absent,
            db_snapshot(empty.path()),
            "busy must not create a database file"
        );

        let dir = tempfile::tempdir().unwrap();
        migrated_db(dir.path()).await;
        let before = db_snapshot(dir.path());
        assert!(
            before.contains("agent24.db-shm:absent"),
            "quiesce failed: {before}"
        );
        let _holder = hold_singleton(dir.path());
        assert_rejected(&both(dir.path()).await, "busy:");
        assert_eq!(
            before,
            db_snapshot(dir.path()),
            "busy must not open the database"
        );
    }

    async fn refuse_marker(name: &str, needle: &str) {
        let dir = tempfile::tempdir().unwrap();
        migrated_db(dir.path()).await;
        std::fs::write(dir.path().join(name), b"{}").unwrap();
        let before = db_snapshot(dir.path());
        assert_rejected(&both(dir.path()).await, needle);
        assert_eq!(
            before,
            db_snapshot(dir.path()),
            "{name} must be refused before the database is opened"
        );
    }

    #[tokio::test]
    async fn offline_entries_return_docked_when_migration_failed_exists() {
        refuse_marker("migration_failed", "docked: migration_failed").await;
    }

    #[tokio::test]
    async fn offline_entries_return_docked_when_migration_guard_log_exists() {
        refuse_marker("migration-guard.json", "docked: migration-guard.json").await;
    }

    #[tokio::test]
    async fn offline_entries_refuse_a_behind_schema_and_leave_the_version_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent24.db");
        let latest = agent24_store::test_hooks::embedded_schema_version();
        agent24_store::test_hooks::prepare_db_stopped_before(&path, latest)
            .await
            .unwrap();
        let before = agent24_store::test_hooks::applied_schema_version(&path)
            .await
            .unwrap();
        assert!(
            before < latest,
            "fixture must be behind ({before} < {latest})"
        );
        assert_rejected(&both(dir.path()).await, "请先启动 daemon 完成升级");
        let after = agent24_store::test_hooks::applied_schema_version(&path)
            .await
            .unwrap();
        assert_eq!(before, after, "offline open must not migrate");
    }

    #[tokio::test]
    async fn offline_entries_run_when_the_lock_is_free_and_the_schema_is_current() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent24.db");
        let store = agent24_store::Store::open(&path).await.unwrap();
        store
            .insert_decision_log(&agent24_store::NewDecisionLogEntry {
                decision_id: "d1".to_owned(),
                ts: "2026-10-07T00:00:00Z".to_owned(),
                schema_version: 1,
                point: "retain.intent".to_owned(),
                input: None,
                context_json: None,
                question_json: "[]".to_owned(),
                layers_json: "[]".to_owned(),
                final_action: "execute".to_owned(),
                hw_tier: None,
            })
            .await
            .unwrap();
        agent24_store::test_hooks::checkpoint(&store).await.unwrap();
        drop(store);

        invalidate_module_consents_in(Some(dir.path()), "consent-mod")
            .await
            .unwrap();
        // Probe from another process: a same-process flock retry on macOS
        // does not prove that the previous offline entry released its lock.
        drop(hold_singleton(dir.path()));
        cmd_decide_in(
            dir.path(),
            DecideAction::Delete {
                action: DecideDeleteAction::Id {
                    decision_id: "d1".to_owned(),
                },
            },
        )
        .await
        .unwrap();

        std::fs::remove_file(dir.path().join("holder.ready")).unwrap();
        drop(hold_singleton(dir.path()));
        let store = agent24_store::Store::open_without_migration(&path)
            .await
            .unwrap();
        let revocations = agent24_store::test_hooks::revocation_count(&store, "consent-mod")
            .await
            .unwrap();
        assert_eq!(revocations, 1, "consent revocation must land");
        let remaining = store.export_decision_log(None, None).await.unwrap();
        assert!(
            remaining.is_empty(),
            "decide delete must remove the seeded row"
        );
    }

    fn write_domain_package(dir: &std::path::Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 requires_models: []\nrequires_apis: []\nrequires_deps: []\n\
                 kernel_capabilities: []\nimpl_kind: in_process_crate\n"
            ),
        )
        .unwrap();
        // In-process manifests have no spawn. The stub exists so the package
        // carries a native executable in its integrity manifest.
        agent24_os_packages::test_support::seal_exit_stub(dir, "bin/stub").unwrap();
    }

    /// `os install --dev` writes the kernel-side record bound to the
    /// installed manifest digest; a normal install writes none; uninstall
    /// clears it.
    #[tokio::test]
    async fn dev_install_records_the_digest_and_uninstall_clears_it() {
        let state = tempfile::tempdir().unwrap();
        let packages = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let record = state
            .path()
            .join(agent24_os_packages::dev_installs::FILE_NAME);
        write_domain_package(&sources.path().join("devmod"), "devmod");
        write_domain_package(&sources.path().join("plainmod"), "plainmod");

        install_package(
            &sources.path().join("devmod"),
            packages.path(),
            Some(state.path()),
            None,
            true,
        )
        .await
        .unwrap();
        let digest = agent24_os_packages::discovery::manifest_digest(
            &std::fs::read(packages.path().join("devmod/domain-os.yml")).unwrap(),
        );
        assert!(agent24_os_packages::dev_installs::contains(
            &record, "devmod", &digest
        ));

        // A record left from an earlier --dev install of the same name is
        // dropped by a normal install; other records stay.
        agent24_os_packages::dev_installs::set(&record, "plainmod", Some("sha256:old")).unwrap();
        install_package(
            &sources.path().join("plainmod"),
            packages.path(),
            Some(state.path()),
            None,
            false,
        )
        .await
        .unwrap();
        let left = agent24_os_packages::dev_installs::load(&record);
        assert_eq!(left.keys().collect::<Vec<_>>(), ["devmod"]);

        uninstall_with_consent("devmod", packages.path(), Some(state.path()), None)
            .await
            .unwrap();
        assert!(agent24_os_packages::dev_installs::load(&record).is_empty());
    }

    #[test]
    fn dev_install_refuses_a_name_the_app_ships() {
        let bundled = std::collections::BTreeSet::from(["sin90".to_owned()]);
        assert!(
            refuse_first_party_dev_name("sin90", &bundled)
                .unwrap_err()
                .contains("随包第一方模块")
        );
        assert!(refuse_first_party_dev_name("mynotes", &bundled).is_ok());
    }

    #[test]
    fn dev_install_needs_a_typed_confirmation_or_yes() {
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(confirm_dev_install(true, false, &mut empty).is_ok());
        assert_eq!(
            confirm_dev_install(false, false, &mut empty).unwrap_err(),
            "开发模式安装需要确认：非交互环境请加 --yes"
        );
        let mut wrong = std::io::Cursor::new(b"yes\n".to_vec());
        assert!(confirm_dev_install(false, true, &mut wrong).is_err());
        let mut right = std::io::Cursor::new(format!("{DEV_INSTALL_PHRASE}\n").into_bytes());
        assert!(confirm_dev_install(false, true, &mut right).is_ok());
        // `--yes` alone is not a way into development mode.
        assert!(Cli::try_parse_from(["agent24", "os", "install", "/p", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["agent24", "os", "install", "/p", "--dev", "--yes"]).is_ok());
    }

    #[test]
    fn os_list_marks_a_development_package() {
        let view: agent24_protocol::DomainOsView = serde_json::from_value(serde_json::json!({
            "name": "notes", "namespace": "/api/v1/notes", "version": "0.1.0",
            "enabled": true, "state": "mounted", "granted": [], "missing_models": [],
            "resources": "not_checked", "restart_required": false, "dev": true
        }))
        .unwrap();
        assert_eq!(
            os_head_line(&view),
            "notes  0.1.0  [mounted]  [开发模式·未签名]"
        );
        let plain: agent24_protocol::DomainOsView = serde_json::from_value(serde_json::json!({
            "name": "notes", "namespace": "/api/v1/notes", "version": "0.1.0",
            "enabled": true, "state": "mounted", "granted": [], "missing_models": [],
            "resources": "not_checked", "restart_required": false
        }))
        .unwrap();
        assert_eq!(os_head_line(&plain), "notes  0.1.0  [mounted]");
    }

    /// Every directory and file under `root`, in order. Directory entries end
    /// with `/` and carry no bytes, so an added or removed directory is visible
    /// even when it is empty. File bytes are the contents, not a size.
    fn package_tree(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
        fn walk(
            base: &std::path::Path,
            dir: &std::path::Path,
            out: &mut Vec<(String, Option<Vec<u8>>)>,
        ) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap())
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(&path).unwrap();
                    out.push((
                        rel,
                        Some(target.to_string_lossy().into_owned().into_bytes()),
                    ));
                } else if meta.is_dir() {
                    out.push((format!("{rel}/"), None));
                    walk(base, &path, out);
                } else {
                    out.push((rel, Some(std::fs::read(&path).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        if root.exists() {
            walk(root, root, &mut out);
        }
        out
    }

    fn assert_busy(result: Result<(), String>) -> String {
        let err = result.expect_err("install/uninstall must fail while the lock is held");
        assert!(err.contains("busy:"), "expected busy, got {err}");
        err
    }

    /// Capabilities mode makes `attach_only` return `None`. This passes that
    /// `None` in directly and holds `daemon.singleton.lock` in another process.
    #[tokio::test]
    async fn install_and_uninstall_stay_busy_and_leave_every_package_entry_unchanged() {
        let state = tempfile::tempdir().unwrap();
        let packages = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let installed_src = sources.path().join("busyun");
        let fresh_src = sources.path().join("busyinst");
        write_domain_package(&installed_src, "busyun");
        write_domain_package(&fresh_src, "busyinst");

        install_package(
            &installed_src,
            packages.path(),
            Some(state.path()),
            None,
            false,
        )
        .await
        .unwrap();
        let before = package_tree(packages.path());
        assert!(
            before.iter().any(|(rel, _)| rel == "busyun/"),
            "setup must install busyun: {before:?}"
        );
        assert!(
            before.iter().all(|(rel, _)| !rel.starts_with("busyinst")),
            "busyinst must not be installed yet"
        );

        let _holder = hold_singleton(state.path());

        assert_busy(
            install_package(&fresh_src, packages.path(), Some(state.path()), None, false).await,
        );
        assert_eq!(
            before,
            package_tree(packages.path()),
            "a busy install must not add, remove, or rewrite any package entry"
        );
        assert_busy(
            install_package(&fresh_src, packages.path(), Some(state.path()), None, false).await,
        );
        assert_eq!(
            before,
            package_tree(packages.path()),
            "retrying a busy install must still change nothing"
        );

        assert_busy(
            uninstall_with_consent("busyun", packages.path(), Some(state.path()), None).await,
        );
        assert_eq!(
            before,
            package_tree(packages.path()),
            "a busy uninstall must not remove or rewrite any package entry"
        );
        let retry =
            uninstall_with_consent("busyun", packages.path(), Some(state.path()), None).await;
        assert_busy(retry);
        assert_eq!(
            before,
            package_tree(packages.path()),
            "retrying a busy uninstall must stay busy and leave the package in place"
        );
    }

    #[tokio::test]
    async fn missing_database_consent_export_and_delete_succeed_without_creating_files() {
        let dir = tempfile::tempdir().unwrap();
        let absent = db_snapshot(dir.path());
        invalidate_module_consents_in(Some(dir.path()), "consent-mod")
            .await
            .unwrap();
        cmd_decide_in(
            dir.path(),
            DecideAction::Export {
                jsonl: true,
                point: None,
                since: None,
            },
        )
        .await
        .unwrap();
        cmd_decide_in(
            dir.path(),
            DecideAction::Delete {
                action: DecideDeleteAction::Id {
                    decision_id: "missing".to_owned(),
                },
            },
        )
        .await
        .unwrap();
        cmd_decide_in(
            dir.path(),
            DecideAction::Delete {
                action: DecideDeleteAction::Point {
                    point: "retain.intent".to_owned(),
                },
            },
        )
        .await
        .unwrap();
        cmd_decide_in(
            dir.path(),
            DecideAction::Delete {
                action: DecideDeleteAction::All { confirm: true },
            },
        )
        .await
        .unwrap();
        assert_eq!(
            absent,
            db_snapshot(dir.path()),
            "a missing database has nothing to revoke, export, or delete, so no file is created"
        );
    }

    // ── D0-2 `agent24 decide` guards (pre-pr-check T2) ──────────────────────

    /// Removing the `require_jsonl` call from `cmd_decide` (or short-circuiting
    /// it to always `Ok(())`) makes this test red: `jsonl: false` must be
    /// rejected, not silently treated as "export anyway".
    #[test]
    fn jsonl_flag_is_required_and_checked_before_touching_the_store() {
        assert!(require_jsonl(false).is_err());
        assert!(require_jsonl(true).is_ok());
    }

    /// Same for `delete all`'s `--confirm`: removing `require_confirm`'s call
    /// in `cmd_decide_delete` (or inlining `confirm` as always-true) makes
    /// this red.
    #[test]
    fn confirm_flag_is_required_for_delete_all() {
        assert!(require_confirm(false).is_err());
        assert!(require_confirm(true).is_ok());
    }

    /// S3: both guards are evaluated by `cmd_decide`/`cmd_decide_delete`
    /// themselves, at the point the action would actually run (export's
    /// query, delete's `DELETE`) — not once at CLI entry/arg-parsing time
    /// and then trusted for the rest of the call. There is no separate
    /// "validate the whole `Cli` up front" pass whose result could go stale
    /// between parsing and execution: `require_jsonl`/`require_confirm` are
    /// called with the SAME `bool` clap just parsed, in the same function
    /// that performs the action, on every invocation (a fresh CLI process
    /// each time — there is no cached/startup-time decision to go stale).
    #[tokio::test]
    async fn delete_all_without_confirm_is_rejected_and_deletes_nothing() {
        let store = agent24_store::Store::open_memory().await.unwrap();
        store
            .insert_decision_log(&agent24_store::NewDecisionLogEntry {
                decision_id: "d1".to_owned(),
                ts: "2026-10-07T00:00:00Z".to_owned(),
                schema_version: 1,
                point: "retain.intent".to_owned(),
                input: Some("记住我对花生过敏".to_owned()),
                context_json: Some("{}".to_owned()),
                question_json: "[]".to_owned(),
                layers_json: "[]".to_owned(),
                final_action: "execute".to_owned(),
                hw_tier: None,
            })
            .await
            .unwrap();

        let result = cmd_decide_delete(&store, DecideDeleteAction::All { confirm: false }).await;
        assert!(result.is_err());

        let remaining = store.export_decision_log(None, None).await.unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "a rejected --confirm must not delete anything"
        );
    }

    #[test]
    fn decision_log_export_line_uses_the_key_final_not_final_action_and_nests_json() {
        let row = agent24_store::DecisionLogExportRow {
            log: agent24_store::DecisionLogRow {
                decision_id: "d1".to_owned(),
                ts: "2026-10-07T00:00:00Z".to_owned(),
                schema_version: 1,
                point: "retain.intent".to_owned(),
                input: Some("记住我对花生过敏".to_owned()),
                context_json: Some(r#"{"turn":1}"#.to_owned()),
                question_json: r#"[{"kind":"noul","id":"q1"}]"#.to_owned(),
                layers_json: r#"[{"backend":"rule"}]"#.to_owned(),
                final_action: "execute".to_owned(),
                hw_tier: Some("t2".to_owned()),
                scrubbed_at: None,
            },
            outcomes: vec![agent24_store::DecisionOutcomeRow {
                ts: "2026-10-07T00:01:00Z".to_owned(),
                signal: "clarify_answer".to_owned(),
                label_json: r#"{"answer":true}"#.to_owned(),
                quality: "high".to_owned(),
            }],
        };
        let line = decision_log_export_line(&row).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["final"], "execute");
        assert!(v.get("final_action").is_none());
        assert_eq!(
            v["context"]["turn"], 1,
            "context must be nested JSON, not a string"
        );
        assert_eq!(v["outcomes"][0]["label"]["answer"], true);
    }

    #[test]
    fn daemon_args_enrollable_cli_opens_enrolment() {
        assert_eq!(
            daemon_args(false, || true),
            [
                "serve",
                "--port",
                "0",
                "--auth-mode",
                "capabilities",
                "--enroll-endpoint"
            ]
        );
    }

    #[test]
    fn daemon_args_unenrollable_cli_explicitly_uses_legacy() {
        assert_eq!(
            daemon_args(false, || false),
            ["serve", "--port", "0", "--auth-mode", "legacy-single-token"]
        );
    }

    #[test]
    fn daemon_args_ephemeral_skips_identity_and_never_enrolls() {
        assert_eq!(
            daemon_args(true, || panic!(
                "ephemeral startup must skip identity checks"
            )),
            [
                "serve",
                "--port",
                "0",
                "--auth-mode",
                "legacy-single-token",
                "--ephemeral"
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ready_timeout_reaps_the_unready_daemon() {
        let mut child = tokio::process::Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = wait_daemon_ready(&mut child, Duration::ZERO).await;
        let reaped = child.try_wait().unwrap().is_some();
        // Clean up the negative control before asserting, too.
        let _ = child.kill().await;
        assert_eq!(
            result.unwrap_err().message,
            "agent24d did not become ready within 15s"
        );
        assert!(
            reaped,
            "a failed startup must reap its child before returning"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ready_handshake_preserves_success_and_reaps_invalid_ready() {
        use tokio::io::AsyncWriteExt;

        for port in [0, 8080] {
            let mut child = tokio::process::Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let line = format!("{{\"type\":\"ready\",\"port\":{port},\"token\":\"legacy\"}}\n");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(line.as_bytes())
                .await
                .unwrap();
            let result = wait_daemon_ready(&mut child, Duration::from_secs(15)).await;
            let reaped = child.try_wait().unwrap().is_some();
            let _ = child.kill().await;
            if port == 0 {
                assert_eq!(result.unwrap_err().message, "ready line has invalid port");
                assert!(reaped, "invalid readiness must not leave a daemon behind");
            } else {
                assert_eq!(result.unwrap().port, port);
                assert!(
                    !reaped,
                    "successful readiness transfers the live child to the caller"
                );
            }
        }
    }

    #[test]
    fn old_ready_line_requires_and_keeps_legacy_token() {
        let ready = serde_json::json!({
            "type": "ready", "port": 8080, "token": "legacy", "version": "v"
        });
        let state = parse_ready_state(&ready, 7).unwrap();
        assert_eq!(
            state.auth_mode,
            agent24_protocol::state_file::AuthMode::LegacySingleToken
        );
        assert_eq!(host_token(&state), Ok("legacy"));
    }

    /// Codex 挑战（B 端 gpt-6-astra）Medium：`send` 返回 502 partial 时，CLI
    /// 必须把 event_id、relay 接受情况（`published_to`）和记账异常
    /// （`audit_error`）打出来，不能只剩 `error`/`message` 两行字。
    #[test]
    fn format_comm_error_includes_partial_event_id_and_audit_error() {
        let body = serde_json::json!({
            "ok": false,
            "error": "partial",
            "message": "hyphae reported a partial result",
            "data": {
                "event_id": "e9",
                "published_to": 1,
                "history_stored": true,
                "audit_error": "permission denied"
            }
        });
        let out = format_comm_error(&body);
        assert!(out.contains("partial"), "{out}");
        assert!(out.contains("e9"), "{out}");
        assert!(out.contains("published_to"), "{out}");
        assert!(out.contains("permission denied"), "{out}");
    }

    /// Same bug, `outbox retry`'s `write_conflict`: `sent`/`superseded` and
    /// the retried event_id must show up too.
    #[test]
    fn format_comm_error_includes_conflict_sent_and_superseded() {
        let body = serde_json::json!({
            "ok": false,
            "error": "conflict",
            "message": "queue entry superseded",
            "data": {"event_id": "e2", "sent": true, "superseded": true}
        });
        let out = format_comm_error(&body);
        assert!(out.contains("e2"), "{out}");
        assert!(out.contains("\"sent\": true"), "{out}");
        assert!(out.contains("\"superseded\": true"), "{out}");
    }

    /// Routes with no `data` (identity/contact/relay/…) must keep the exact
    /// old one-line shape — no empty `data:` section appended.
    #[test]
    fn format_comm_error_without_data_is_unchanged() {
        let body = serde_json::json!({
            "ok": false,
            "error": "not_configured",
            "message": "no default identity"
        });
        let out = format_comm_error(&body);
        assert_eq!(out, "comm: not_configured — no default identity");
    }

    #[test]
    fn comm_install_has_json_mode_and_no_url_or_hash_overrides() {
        let cli = Cli::try_parse_from(["agent24", "comm", "install", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Comm {
                action: CommAction::Install { json: true },
                ..
            }
        ));
        assert!(
            Cli::try_parse_from([
                "agent24",
                "comm",
                "install",
                "--url",
                "https://evil.invalid"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agent24", "comm", "install", "--sha256", "abc"]).is_err());
    }

    #[test]
    fn comm_unlock_has_only_the_remember_flag() {
        let cli = Cli::try_parse_from(["agent24", "comm", "unlock", "--remember"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Comm {
                action: CommAction::Unlock { remember: true },
                ..
            }
        ));
    }

    #[test]
    fn chat_uses_the_supplied_session_or_creates_a_fresh_one() {
        let request = |args: &[&str]| {
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Chat {
                message,
                model,
                session,
                confirm_headroom,
                stream,
            } = cli.command
            else {
                panic!("not a chat");
            };
            serde_json::to_value(chat_request(
                message,
                model,
                session,
                confirm_headroom,
                stream,
            ))
            .unwrap()
        };
        let body = request(&["agent24", "chat", "hi", "--session", "chat_1"]);
        assert_eq!(body["session_id"], "chat_1", "{body}");
        assert_eq!(body["messages"][0]["content"], "hi", "{body}");
        assert!(body.get("stream").is_none(), "{body}");
        let body = request(&["agent24", "chat", "hi"]);
        let id = body["session_id"].as_str().unwrap();
        assert!(id.starts_with("chat_"), "{body}");
        assert_eq!(body["persist"], true);
        let body = request(&["agent24", "chat", "hi", "--stream"]);
        let stream_id = body["session_id"].as_str().unwrap();
        assert!(stream_id.starts_with("chat_"), "{body}");
        assert_ne!(id, stream_id);
        assert_eq!(body["stream"], true, "{body}");
    }

    #[test]
    fn a_remember_receipt_says_what_the_daemon_did() {
        use agent24_protocol::MemoryReceipt::{Failed, PausedNotSaved, Saved};
        assert_eq!(receipt_line(Saved), "remembered");
        assert!(receipt_line(PausedNotSaved).contains("paused"));
        assert!(receipt_line(Failed).contains("failed"));
    }

    #[test]
    fn password_line_removes_only_one_lf_or_crlf_and_keeps_spaces() {
        assert_eq!(strip_one_password_line_ending(b" pass \n"), b" pass ");
        assert_eq!(strip_one_password_line_ending(b"pass\r\n"), b"pass");
        assert_eq!(strip_one_password_line_ending(b"pass\r"), b"pass\r");
        assert_eq!(strip_one_password_line_ending(b"pass\r\r\n"), b"pass\r");
        assert_eq!(strip_one_password_line_ending(b"no-newline"), b"no-newline");
    }

    #[test]
    fn password_line_enforces_utf8_byte_limit_and_reads_bounded_without_newline() {
        use std::io::Cursor;

        let max_utf8 = "é".repeat(2048);
        let mut valid = Cursor::new(max_utf8.as_bytes());
        assert_eq!(read_password_line(&mut valid).unwrap().len(), 4096);

        let too_many_utf8 = "é".repeat(2049);
        let mut over = Cursor::new(too_many_utf8.as_bytes());
        assert!(read_password_line(&mut over).is_err());

        let long_without_newline = vec![b'x'; 100_000];
        let mut bounded = Cursor::new(long_without_newline);
        assert!(read_password_line(&mut bounded).is_err());
        assert_eq!(bounded.position(), (PASSWORD_MAX_BYTES + 3) as u64);
    }

    #[test]
    fn echo_guard_restores_terminal_after_early_error() {
        fn fail_with_echo_disabled(slave: &std::fs::File) -> Result<(), ()> {
            let _guard = EchoGuard::disable_fd(slave).unwrap();
            assert!(
                !rustix::termios::tcgetattr(slave)
                    .unwrap()
                    .local_modes
                    .contains(rustix::termios::LocalModes::ECHO)
            );
            Err(())
        }

        let master =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
                .unwrap();
        rustix::pty::grantpt(&master).unwrap();
        rustix::pty::unlockpt(&master).unwrap();
        let slave_name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
        let slave = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slave_name.to_str().unwrap())
            .unwrap();
        let initially_echo = rustix::termios::tcgetattr(&slave)
            .unwrap()
            .local_modes
            .contains(rustix::termios::LocalModes::ECHO);
        let result = fail_with_echo_disabled(&slave);
        assert!(result.is_err());
        assert_eq!(
            rustix::termios::tcgetattr(&slave)
                .unwrap()
                .local_modes
                .contains(rustix::termios::LocalModes::ECHO),
            initially_echo
        );
    }

    #[test]
    fn comm_request_body_zeroizes_password_field() {
        let mut body = CommRequestBody(Some(serde_json::json!({"password":"secret"})));
        body.zeroize_password();
        assert_eq!(body.0.as_ref().unwrap()["password"], "");
    }

    #[test]
    fn capability_ready_line_never_mints_a_host_token() {
        let ready = serde_json::json!({
            "type": "ready", "port": 8080, "version": "v",
            "auth_mode": "capabilities", "generation": "gen-1",
            "enroll_endpoint": "/d/enroll.sock"
        });
        let state = parse_ready_state(&ready, 7).unwrap();
        assert_eq!(state.enroll_endpoint.as_deref(), Some("/d/enroll.sock"));
        assert_eq!(state.generation, "gen-1");
        assert!(state.token.is_empty());
        assert_eq!(
            host_token(&state),
            Err(HOST_AUTHORITY_UNAVAILABLE.to_owned())
        );
    }

    #[test]
    fn capability_ready_line_with_token_fails_closed() {
        let ready = serde_json::json!({
            "type": "ready", "port": 8080, "token": "must-not-be-here",
            "auth_mode": "capabilities", "generation": "gen-1"
        });
        let err = parse_ready_state(&ready, 7).unwrap_err();
        assert!(err.contains("must not contain a token"), "{err}");
    }

    /// `daemon status` says what the shutdown report says, and names the knob
    /// for each module found too slow (SHUT-1c).
    #[test]
    fn the_status_names_the_knob_for_each_slow_module() {
        let r = agent24_protocol::ShutdownReport {
            ephemeral: false,
            evidence_dir: Some("/h/.agent24/run".into()),
            drain_ms: 800,
            stop_grace_ms: 500,
            exit_bound_ms: 2000,
            config_warnings: vec!["A24_MODULE_DRAIN_MS=\"x\" … using the default".into()],
            previous: "clean".into(),
            previous_detail: None,
            last_shutdown: Some(agent24_protocol::LastShutdown {
                stop_result: "clean".into(),
                began_at_ms: 0,
                took_ms: 1120,
                killed_after_grace: vec!["slow".into()],
                cut_requests: vec!["busy (3)".into()],
                omitted_records: 0,
            }),
        };
        let lines = shutdown_lines(&r).join("\n");
        assert!(lines.contains("drain 800ms · stop grace 500ms · exits within 2000ms of SIGTERM"));
        assert!(lines.contains("! A24_MODULE_DRAIN_MS"));
        assert!(lines.contains("previous shutdown: clean (1120ms)"));
        assert!(lines.contains("slow — raise A24_COMPONENT_STOP_GRACE_MS"));
        assert!(lines.contains("busy (3) — raise A24_MODULE_DRAIN_MS"));

        let unconfirmed = agent24_protocol::ShutdownReport {
            previous: "unconfirmed".into(),
            previous_detail: Some("did not confirm a clean shutdown".into()),
            last_shutdown: None,
            config_warnings: vec![],
            ..r
        };
        let lines = shutdown_lines(&unconfirmed).join("\n");
        assert!(
            lines.contains("previous shutdown: unconfirmed — did not confirm"),
            "{lines}"
        );
    }

    #[test]
    fn the_offline_hint_never_tells_you_to_replace_the_whole_file() {
        // The regression that matters: a user with an allow-list who follows this
        // literally must not end up with every module enabled. The old text was a
        // complete `os.json` after the words "edit this file directly".
        let h = offline_hint(
            "/home/u/.agent24/os.json",
            &OsAction::Disable {
                name: "sin90".to_owned(),
            },
        );
        assert!(h.contains("\"sin90\": {\"enabled\": false}"), "{h}");
        assert!(
            h.contains("add this ONE entry") && h.contains("keep everything else"),
            "it must say ADD, and say the rest is to be kept: {h}"
        );
        assert!(
            !h.contains("\"domainOs\": {\"sin90\""),
            "it must not print a whole document a user could paste over theirs: {h}"
        );
        assert!(h.contains("/home/u/.agent24/os.json"), "{h}");

        let h = offline_hint("/p/os.json", &OsAction::Enable { name: "c".into() });
        assert!(h.contains("\"c\": {\"enabled\": true}"), "{h}");
    }

    #[test]
    fn the_offline_hint_escapes_a_name_the_daemon_never_got_to_reject() {
        // This path runs precisely because the daemon is unreachable, so the name
        // has NOT been through its validation. Interpolating it raw produced
        // invalid JSON for the user to paste.
        let h = offline_hint(
            "/p/os.json",
            &OsAction::Disable {
                name: r#"a"b\c"#.to_owned(),
            },
        );
        // The suggested ENTRY is everything after the last ": " separator; wrapping
        // it in braces must give a parseable object with that exact key. Parsing
        // is the assertion — eyeballing the escapes is how the bug got in.
        let entry = h
            .rsplit_once("there): ")
            .expect("the hint must end with the entry to add")
            .1;
        let v: serde_json::Value = serde_json::from_str(&format!("{{{entry}}}"))
            .unwrap_or_else(|e| panic!("the suggested entry is not valid JSON: {e}\n{entry}"));
        assert_eq!(v[r#"a"b\c"#]["enabled"], serde_json::json!(false));
    }

    #[test]
    fn the_list_hint_only_suggests_reading() {
        let h = offline_hint("/p/os.json", &OsAction::List { json: false });
        assert!(h.contains("read /p/os.json"), "{h}");
        assert!(
            !h.contains("enabled"),
            "listing must not suggest an edit: {h}"
        );
    }

    #[test]
    fn late_package_hints_do_not_offer_a_path_or_an_os_json_edit() {
        for action in [
            OsAction::Adopt {
                name: "sin90".to_owned(),
            },
            OsAction::BundledInstall {
                name: "documents".to_owned(),
            },
        ] {
            let hint = offline_hint("/p/os.json", &action);
            assert!(hint.contains("start the daemon"), "{hint}");
            assert!(!hint.contains("domainOs"), "{hint}");
            assert!(!hint.contains("add this ONE entry"), "{hint}");
            assert!(!hint.contains("/p/os.json"), "{hint}");
        }
        let quoted = offline_hint(
            "/p/os.json",
            &OsAction::Adopt {
                name: r#"a"b"#.to_owned(),
            },
        );
        assert!(quoted.contains(r#"`agent24 os adopt "a\"b"`"#), "{quoted}");
    }

    // ── FU-74: the daemon-facing `client()` must not honour HTTP_PROXY ─────
    //
    // Same shape as agent24-models' `from_env_local_providers_ignore_http_proxy`
    // and the FU-74 proxy-env tests in the other crates: a child process
    // gets HTTP_PROXY/ALL_PROXY pointed at a proxy stub and no NO_PROXY, then
    // makes one request; the proxy stub's connection count tells us whether the
    // client obeyed the proxy env. A positive control (plain
    // `reqwest::Client::builder()...build()`, no `no_proxy()`) proves the env
    // was actually in effect for the child.
    //
    // `apps/agent24-cli` is NOT scanned by
    // `passthrough_list_matches_what_the_daemon_actually_reads` (that scanner
    // only walks `apps/agent24d/src` and `crates/`), so the child's target-port
    // env var can use an ordinary SCREAMING_SNAKE_CASE name without tripping it.

    /// A blocking stub on its own thread: counts connections, answers `reply`.
    fn thread_stub(reply: String) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n2 = n.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
                let mut buf = [0u8; 65536];
                let _ = s.read(&mut buf);
                let _ = s.write_all(reply.as_bytes());
            }
        });
        (port, n)
    }

    fn health_ok_reply() -> String {
        let body = r#"{"status":"ok"}"#;
        json_reply(body)
    }

    fn json_reply(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn connect_refuses_a_daemon_on_a_different_protocol_version() {
        let body = r#"{"status":"ok","version":"9.9.9","backend":"rust","protocol_version":2,"migrations":{"store":1,"memory":1}}"#;
        let (port, _) = thread_stub(json_reply(body));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "9.9.9", "gen").unwrap();
        let DiscoveredAttach::Incompatible(err) = attach_discovered(&state).await else {
            panic!("connect must refuse a daemon on another protocol version");
        };
        assert!(err.contains("协议版本不兼容"), "{err}");
        assert!(err.contains("daemon 协议版本 2"), "{err}");
        assert!(
            err.contains(&format!(
                "客户端协议版本 {}",
                agent24_protocol::PROTOCOL_VERSION
            )),
            "{err}"
        );
        assert!(err.contains("agent24 daemon start"), "{err}");
        assert!(
            err.contains("先 agent24 daemon stop 再 agent24 daemon start（或 service install）"),
            "{err}"
        );
        assert!(
            err.contains(&format!(
                "daemon.json 记录的协议版本为 {}",
                agent24_protocol::PROTOCOL_VERSION
            )),
            "{err}"
        );
        assert!(err.contains("升级"), "{err}");
    }

    #[tokio::test]
    async fn connect_refuses_an_old_health_body_without_protocol_version() {
        let body = r#"{"status":"ok","version":"0.4.0","backend":"rust"}"#;
        let (port, _) = thread_stub(json_reply(body));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "0.4.0", "gen").unwrap();
        let DiscoveredAttach::Incompatible(err) = attach_discovered(&state).await else {
            panic!("connect must refuse an old daemon whose /health has no protocol_version");
        };
        assert!(err.contains("daemon 版本过旧，请升级"), "{err}");
        assert!(err.contains("daemon 协议版本 未知"), "{err}");
        assert!(
            err.contains(&format!(
                "客户端协议版本 {}",
                agent24_protocol::PROTOCOL_VERSION
            )),
            "{err}"
        );
        assert!(
            err.contains("先 agent24 daemon stop 再 agent24 daemon start（或 service install）"),
            "{err}"
        );
        assert!(
            err.contains(&format!(
                "daemon.json 记录的协议版本为 {}",
                agent24_protocol::PROTOCOL_VERSION
            )),
            "{err}"
        );
    }

    /// An old `daemon.json` (no `protocol_version`) whose port is dead is
    /// absent. Judging the record before the probe used to refuse forever
    /// and skip the spawn `connect` is allowed to do.
    #[tokio::test]
    async fn connect_treats_an_old_daemon_json_on_a_dead_port_as_unreachable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut state = DaemonState::new_legacy(port, "tok", 4242, "0.4.0", "gen").unwrap();
        state.protocol_version = None;
        match attach_discovered(&state).await {
            DiscoveredAttach::Unreachable => {}
            DiscoveredAttach::Incompatible(err) => {
                panic!("a dead port must be unreachable, not incompatible: {err}")
            }
            DiscoveredAttach::Ready(_) | DiscoveredAttach::EnrollFailed(_) => {
                panic!("a dead port must not attach")
            }
        }
    }

    /// The live `/health` advertisement wins. A missing or stale record is
    /// only extra text on a refusal, not a reason to skip the probe.
    #[tokio::test]
    async fn connect_attaches_when_an_old_daemon_json_health_matches() {
        let body = format!(
            r#"{{"status":"ok","version":"0.5.1","backend":"rust","protocol_version":{},"migrations":{{"store":1,"memory":1}}}}"#,
            agent24_protocol::PROTOCOL_VERSION
        );
        let (port, hits) = thread_stub(json_reply(&body));
        let mut state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "0.4.0", "gen").unwrap();
        state.protocol_version = None;
        let DiscoveredAttach::Ready(endpoint) = attach_discovered(&state).await else {
            panic!(
                "a live matching /health must attach even when daemon.json has no protocol_version"
            );
        };
        assert!(
            hits.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the probe has to run before the record is judged"
        );
        assert_eq!(endpoint.base, format!("http://127.0.0.1:{port}"));
        assert_eq!(endpoint.token, "tok");
    }

    #[tokio::test]
    async fn connect_attaches_when_recorded_version_disagrees_but_health_matches() {
        let body = format!(
            r#"{{"status":"ok","version":"0.5.1","backend":"rust","protocol_version":{},"migrations":{{"store":1,"memory":1}}}}"#,
            agent24_protocol::PROTOCOL_VERSION
        );
        let (port, _) = thread_stub(json_reply(&body));
        let mut state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "9.9.9", "gen").unwrap();
        state.protocol_version = Some(9);
        let DiscoveredAttach::Ready(endpoint) = attach_discovered(&state).await else {
            panic!("the recorded version must not override a compatible /health");
        };
        assert_eq!(endpoint.token, "tok");
    }

    #[tokio::test]
    async fn connect_names_the_recorded_version_only_after_a_live_probe() {
        let body = r#"{"status":"ok","version":"9.9.9","backend":"rust","protocol_version":2,"migrations":{"store":1,"memory":1}}"#;
        let (port, hits) = thread_stub(json_reply(body));
        let mut state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "9.9.9", "gen").unwrap();
        state.protocol_version = Some(9);
        let DiscoveredAttach::Incompatible(err) = attach_discovered(&state).await else {
            panic!("live protocol 2 must still be refused");
        };
        assert!(
            hits.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "must probe before judging the record"
        );
        assert!(err.contains("daemon 协议版本 2"), "{err}");
        assert!(err.contains("daemon.json 记录的协议版本为 9"), "{err}");
        assert!(
            !err.contains("daemon 协议版本 9，"),
            "the refusal must follow the live version, not the record: {err}"
        );
    }

    #[tokio::test]
    async fn connect_refuses_a_200_whose_body_is_not_json() {
        let (port, _) = thread_stub(json_reply("not-json"));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "9.9.9", "gen").unwrap();
        match attach_discovered(&state).await {
            DiscoveredAttach::Incompatible(err) => {
                assert!(err.contains("daemon 版本过旧，请升级"), "{err}");
                assert!(err.contains("daemon 协议版本 未知"), "{err}");
            }
            DiscoveredAttach::Unreachable => {
                panic!("a 200 is a live peer, not an absent daemon")
            }
            DiscoveredAttach::Ready(_) | DiscoveredAttach::EnrollFailed(_) => {
                panic!("a non-JSON 200 must not be attached")
            }
        }
    }

    #[tokio::test]
    async fn connect_attaches_when_health_protocol_matches() {
        let body = format!(
            r#"{{"status":"ok","version":"0.5.1","backend":"rust","protocol_version":{},"migrations":{{"store":1,"memory":1}}}}"#,
            agent24_protocol::PROTOCOL_VERSION
        );
        let (port, _) = thread_stub(json_reply(&body));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "0.5.1", "gen").unwrap();
        let DiscoveredAttach::Ready(endpoint) = attach_discovered(&state).await else {
            panic!("a matching protocol version must still attach");
        };
        assert_eq!(endpoint.base, format!("http://127.0.0.1:{port}"));
        assert_eq!(endpoint.token, "tok");
        assert!(endpoint.child.is_none());
    }

    #[tokio::test]
    async fn attach_only_refuses_an_incompatible_daemon_and_keeps_the_error() {
        let body = r#"{"status":"ok","version":"9.9.9","backend":"rust","protocol_version":2,"migrations":{"store":1,"memory":1}}"#;
        let (port, _) = thread_stub(json_reply(body));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "9.9.9", "gen").unwrap();
        match attach_only_from(&state, false).await {
            Err(err) => {
                assert!(err.contains("协议版本不兼容"), "{err}");
                assert!(err.contains("daemon 协议版本 2"), "{err}");
                assert!(err.contains("升级"), "{err}");
            }
            Ok(Some(_)) => panic!(
                "attach_only handed back an endpoint; os enable/disable and uninstall hot-stop would send to this daemon"
            ),
            Ok(None) => {
                panic!("attach_only swallowed the incompatible daemon as if none were running")
            }
        }
    }

    #[tokio::test]
    async fn attach_only_still_attaches_when_the_protocol_matches() {
        let body = format!(
            r#"{{"status":"ok","version":"0.5.1","backend":"rust","protocol_version":{},"migrations":{{"store":1,"memory":1}}}}"#,
            agent24_protocol::PROTOCOL_VERSION
        );
        let (port, _) = thread_stub(json_reply(&body));
        let state =
            DaemonState::new_legacy(port, "tok", std::process::id(), "0.5.1", "gen").unwrap();
        let endpoint = attach_only_from(&state, false)
            .await
            .expect("a matching daemon is not an error")
            .expect("a matching daemon is attached");
        assert_eq!(endpoint.base, format!("http://127.0.0.1:{port}"));
        assert_eq!(endpoint.token, "tok");
    }

    #[test]
    fn daemon_status_of_an_old_health_body_says_the_daemon_is_too_old() {
        let current = format!(
            r#"{{"status":"ok","version":"0.5.1","backend":"rust","protocol_version":{},"migrations":{{"store":1,"memory":1}}}}"#,
            agent24_protocol::PROTOCOL_VERSION
        );
        let current_report = daemon_status_summary(7, 4321, &current).unwrap();
        assert!(
            current_report.contains("running · pid 7 · port 4321 · backend rust · v0.5.1"),
            "{current_report}"
        );
        assert!(!current_report.contains("版本过旧"), "{current_report}");

        let old = r#"{"status":"ok","version":"0.4.0","backend":"rust","migrations":{"store":1,"memory":1}}"#;
        let report = daemon_status_summary(7, 4321, old)
            .unwrap_or_else(|err| panic!("old daemon must not surface a parse error: {err}"));
        assert!(report.contains("daemon 版本过旧"), "{report}");
        assert!(
            report.contains("running · pid 7 · port 4321 · backend rust · v0.4.0"),
            "{report}"
        );
        assert!(!report.contains("missing field"), "{report}");
    }

    fn target_port() -> u16 {
        std::env::var("AGENT24_CLI_TEST_TARGET_PORT")
            .expect("run_child must set AGENT24_CLI_TEST_TARGET_PORT")
            .parse()
            .expect("AGENT24_CLI_TEST_TARGET_PORT must be a u16")
    }

    /// Child: the production path — `client()` must be loopback-only.
    #[tokio::test]
    #[ignore = "child process of cli_client_ignores_http_proxy"]
    async fn proxy_child_cli_client() {
        let url = format!("http://127.0.0.1:{}/api/v1/health", target_port());
        let _ = client()
            .get(url)
            .timeout(Duration::from_millis(500))
            .send()
            .await;
    }

    /// Child: positive control — the bare default client, same URL, same env.
    #[tokio::test]
    #[ignore = "child process of cli_client_ignores_http_proxy"]
    async fn proxy_child_default_client() {
        let url = format!("http://127.0.0.1:{}/api/v1/health", target_port());
        let raw_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(500))
            .build()
            .unwrap();
        let _ = raw_client
            .get(url)
            .timeout(Duration::from_millis(500))
            .send()
            .await;
    }

    fn run_child(test: &str, target: u16, proxy: u16) {
        let exe = std::env::current_exe().unwrap();
        let proxy_url = format!("http://127.0.0.1:{proxy}");
        let status = std::process::Command::new(exe)
            .args(["--exact", test, "--ignored", "--nocapture"])
            .env("AGENT24_CLI_TEST_TARGET_PORT", target.to_string())
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn cli_client_ignores_http_proxy() {
        let (tp, target) = thread_stub(health_ok_reply());
        let (pp, proxy) = thread_stub(health_ok_reply());
        run_child("tests::proxy_child_cli_client", tp, pp);
        assert_eq!(
            proxy.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the proxy saw the CLI daemon client's request"
        );
        assert_eq!(target.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Positive control: the default client under the same env goes through
        // the proxy — proves HTTP_PROXY was actually live for the child.
        let (tp2, target2) = thread_stub(health_ok_reply());
        let (pp2, proxy2) = thread_stub(health_ok_reply());
        run_child("tests::proxy_child_default_client", tp2, pp2);
        assert_eq!(
            proxy2.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "measuring instrument: proxy env must take effect"
        );
        assert_eq!(target2.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
