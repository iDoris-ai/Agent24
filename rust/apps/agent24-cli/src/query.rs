//! TUI-2a / TUI-2a2：daemon 的只读 GET。
//! session / run / memory / schedule / usage，以及 timings、consent、
//! approval、tools、decide profile。
//! 管理操作通过驻留 daemon 请求提权。`run` 的 list/show/cancel
//! 与 `schedule` 的 create/update/delete/run-now：它们来自内核的 `crate::runs`、
//! `crate::schedules`，作为 `Ops` 并进这里的子命令。
//!
//! 路径字面量必须写在 `Method::GET` 元组里，`scripts/tui-coverage.mjs` 才认。

use std::time::Duration;

use serde_json::{Value, json};

const JSON_HELP: &str = "原样输出 JSON 响应";

#[derive(clap::Subcommand)]
pub enum SessionAction {
    #[command(about = "导入一份桌面版 v3 对话记录")]
    Import { file: std::path::PathBuf },
    #[command(about = "向会话追加一条不调用模型的消息")]
    Append {
        id: String,
        #[arg(value_parser = ["user", "assistant"])]
        role: String,
        content: String,
    },
    /// 列出会话
    List {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 读取一条会话
    Get {
        id: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "查看会话及指定运行的最严格来源分级")]
    SourceFloor {
        id: String,
        #[arg(long = "run-id", help = "可重复指定运行 ID")]
        runs: Vec<String>,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "永久删除主对话会话及其消息和运行记录")]
    Delete {
        id: String,
        #[arg(long, help = "跳过确认直接永久删除（非交互环境必须带）")]
        yes: bool,
    },
    /// 改标题
    Rename { id: String, title: String },
    /// 归档；`--undo` 取消归档
    Archive {
        id: String,
        /// 取消归档
        #[arg(long)]
        undo: bool,
    },
    #[command(about = "按时间顺序读取会话消息")]
    Messages {
        id: String,
        #[arg(long, help = "只读取指定消息 ID 之前的消息")]
        before: Option<String>,
        #[arg(long, help = "最多返回最近的指定条数")]
        limit: Option<u32>,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
pub enum RunAction {
    /// 列出可向 peer 转发的脱敏 run
    Peers {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 读取一条 run
    Get {
        id: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// list、show、cancel：桌面端 Runs 页的操作（`crate::runs`）
    #[command(flatten)]
    Ops(crate::runs::RunsAction),
}

#[derive(clap::Subcommand)]
pub enum MemoryAction {
    /// 列出或检索个人记忆断言
    List {
        /// 全文检索；省略则按记录时间倒序
        #[arg(long)]
        q: Option<String>,
        /// 条数。daemon 默认 20，最大 200
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "遗忘一条个人记忆断言，保留原始对话")]
    Forget { id: String },
    /// 读取或设置个人记忆开关
    Settings {
        #[command(subcommand)]
        action: Option<MemorySettingsAction>,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
pub enum MemorySettingsAction {
    /// 开启或暂停记忆写入和跨会话召回
    Set {
        #[arg(long, required = true, action = clap::ArgAction::Set)]
        enabled: bool,
    },
}

#[derive(clap::Subcommand)]
pub enum GrantAction {
    /// 按授权 ID 撤销长期授权
    Revoke { id: String },
}

#[derive(clap::Subcommand)]
pub enum ToolOverrideAction {
    /// 新增或替换一条工具风险覆盖规则
    Set {
        pattern: String,
        #[arg(value_parser = ["read", "write_local", "exec", "external"])]
        risk_class: String,
    },
    /// 删除一条工具风险覆盖规则
    Delete { pattern: String },
}

#[derive(clap::Subcommand)]
pub enum ScheduleAction {
    /// 列出定时任务
    List {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 读取一条定时任务
    Get {
        id: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// create、update、delete、run-now、suspend：桌面端 Schedules 页的写操作（`crate::schedules`）
    #[command(flatten)]
    Ops(crate::schedules::SchedulesAction),
}

#[derive(clap::Subcommand)]
pub enum ConsentAction {
    /// 列出模块工具授权
    List {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 原样导出模块工具授权（始终输出完整 JSON，含作用域/版本/有效期；
    /// 用于备份或迁移，可直接 `> backup.json`，没有表格视图）
    Export,
}

#[derive(clap::Subcommand)]
pub enum ApprovalAction {
    #[command(about = "列出待处理的运行审批")]
    List {
        #[arg(long, help = "只显示已休眠的待确认草稿")]
        dormant: bool,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "批准或退回待处理的审批")]
    Decide {
        id: String,
        #[arg(value_parser = ["approve", "deny"])]
        decision: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 读取一条 run 审批（run 审批队列，非模块审批）
    Get {
        id: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 模块审批（gate / advise），与 run 审批队列分开
    Module {
        #[command(subcommand)]
        action: ModuleApprovalAction,
    },
}

#[derive(clap::Subcommand)]
pub enum ModuleApprovalAction {
    /// 列出模块审批
    List {
        /// pending、approved、denied 或 timed_out
        #[arg(long)]
        decision: Option<String>,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 读取一条模块审批
    Get {
        id: String,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// Approve or deny a pending module approval
    Decide {
        id: String,
        #[arg(value_enum)]
        decision: ModuleApprovalDecision,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ModuleApprovalDecision {
    Approved,
    Denied,
}

#[derive(clap::Subcommand)]
pub enum ToolsAction {
    /// 列出已注册工具
    List {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 列出目标级长期授权
    Grants {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    /// 列出本地风险覆盖
    Overrides {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum InboundAction {
    #[command(about = "查看入站允许名单")]
    Allowlist,
    #[command(about = "查看入站接受模式")]
    Policy,
    #[command(about = "查看入站事件摘要，使用 --json 获取下一页游标")]
    Events {
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        before_at: Option<String>,
        #[arg(long)]
        before_id: Option<String>,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum MigrationAction {
    #[command(about = "查看迁移失败详情")]
    Diagnostics,
    #[command(about = "查看快照元数据和恢复进度")]
    Snapshots,
    #[command(about = "查看迁移时的磁盘空间检查结果")]
    Space,
}

#[derive(clap::Subcommand)]
pub enum BriefingAction {
    #[command(about = "查看最近一次简报生成进度")]
    Progress {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(Debug)]
enum Read {
    Inbound(InboundAction),
    Migration(MigrationAction),
    BriefingProgress,
    SourceFloor {
        id: String,
        runs: Vec<String>,
    },
    PeerRuns,
    Sessions,
    Session {
        id: String,
    },
    SessionMessages {
        id: String,
        before: Option<String>,
        limit: Option<u32>,
    },
    Run {
        id: String,
    },
    Usage,
    Memory {
        q: Option<String>,
        limit: Option<u32>,
    },
    MemorySettings,
    Schedules,
    Schedule {
        id: String,
    },
    Timings {
        summary: bool,
        source: Option<String>,
        since: Option<String>,
        limit: Option<u32>,
    },
    Consents,
    ConsentExport,
    Approvals {
        dormant: bool,
    },
    Approval {
        id: String,
    },
    ModuleApprovals {
        decision: Option<String>,
    },
    ModuleApproval {
        id: String,
    },
    Tools,
    StandingGrants,
    ToolOverrides,
    DecideProfile,
}

#[derive(Clone, Copy, Debug)]
struct View {
    list_key: Option<&'static str>,
    fields: &'static [&'static str],
    /// A boolean field and the words appended to a row where it is true.
    mark: Option<(&'static str, &'static str)>,
}

/// Shown on a standing grant or a risk override that no longer applies
/// because the tool's definition is not the one it was given for.
const STALE_MARK: (&str, &str) = ("stale", "[定义已变，已失效]");

impl View {
    const fn rows(key: &'static str, fields: &'static [&'static str]) -> Self {
        Self {
            list_key: Some(key),
            fields,
            mark: None,
        }
    }
    const fn one(fields: &'static [&'static str]) -> Self {
        Self {
            list_key: None,
            fields,
            mark: None,
        }
    }
    const fn marking(mut self, mark: (&'static str, &'static str)) -> Self {
        self.mark = Some(mark);
        self
    }
}

pub async fn session(action: SessionAction) -> Result<(), String> {
    match action {
        SessionAction::Import { file } => {
            let bytes = std::fs::read(&file).map_err(|e| format!("读取对话文件失败：{e}"))?;
            let body = serde_json::from_slice(&bytes)
                .map_err(|e| format!("对话文件不是有效的 JSON：{e}"))?;
            let ep = super::connect().await?;
            let result = super::send_elevating_json(
                &ep,
                reqwest::Method::POST,
                "/api/v1/sessions/import",
                body,
                false,
            )
            .await;
            super::finish(ep).await;
            println!("{}", result?);
            Ok(())
        }
        SessionAction::List { json } => run(Read::Sessions, json).await,
        SessionAction::Get { id, json } => run(Read::Session { id }, json).await,
        SessionAction::Messages {
            id,
            before,
            limit,
            json,
        } => run(Read::SessionMessages { id, before, limit }, json).await,
        SessionAction::SourceFloor { id, runs, json } => {
            run(Read::SourceFloor { id, runs }, json).await
        }
        SessionAction::Append { id, role, content } => {
            reject_blank(&id)?;
            let ep = super::connect().await?;
            let request = super::client()
                .post(format!(
                    "{}/api/v1/sessions/{}/messages",
                    ep.base,
                    super::qs_encode(&id)
                ))
                .json(&json!({"role":role, "content":content}));
            let result = super::runs::send(super::bearer(&ep, request)).await;
            super::finish(ep).await;
            result?;
            println!("已追加会话消息 {id}");
            Ok(())
        }
        SessionAction::Delete { id, yes } => {
            delete_flow(
                &id,
                yes,
                std::io::IsTerminal::is_terminal(&std::io::stdin()),
                &mut std::io::stdin().lock(),
                super::connect,
            )
            .await?;
            println!("已删除会话 {id}");
            Ok(())
        }
        SessionAction::Rename { id, title } => {
            patch_session(&id, serde_json::json!({ "title": title })).await
        }
        SessionAction::Archive { id, undo } => {
            patch_session(&id, serde_json::json!({ "archived": !undo })).await
        }
    }
}

const DELETE_PHRASE: &str = "我确认删除";

/// 永久删除前的确认（架构 v2.0 §10 第 1 条）。`--yes` 跳过；非交互且无
/// `--yes` 直接拒绝，不发请求。
fn confirm_delete(
    id: &str,
    yes: bool,
    interactive: bool,
    input: &mut impl std::io::BufRead,
) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    if !interactive {
        return Err("永久删除会话需要确认：非交互环境请加 --yes".to_owned());
    }
    eprintln!("将永久删除会话 {id} 及其消息、运行记录和会话记忆，无法恢复。");
    eprint!("请输入「{DELETE_PHRASE}」继续：");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| format!("读取确认失败：{e}"))?;
    if answer.trim() == DELETE_PHRASE {
        Ok(())
    } else {
        Err("未确认，已取消，未删除任何内容".to_owned())
    }
}

/// 删除前的门：空 id 与确认都在这里，先于任何连接或请求。
fn gate_delete(
    id: &str,
    yes: bool,
    interactive: bool,
    input: &mut impl std::io::BufRead,
) -> Result<(), String> {
    reject_blank(id)?;
    confirm_delete(id, yes, interactive, input)
}

/// `session delete` 的完整流程；`connect` 由调用方注入，门没过就不会被调用。
async fn delete_flow<F, Fut>(
    id: &str,
    yes: bool,
    interactive: bool,
    input: &mut impl std::io::BufRead,
    connect: F,
) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<crate::Endpoint, String>>,
{
    gate_delete(id, yes, interactive, input)?;
    let ep = connect().await?;
    let result = delete_session(&ep, id).await;
    super::finish(ep).await;
    result
}

async fn delete_session(ep: &crate::Endpoint, id: &str) -> Result<(), String> {
    reject_blank(id)?;
    let request = super::client().delete(format!(
        "{}/api/v1/sessions/{}",
        ep.base,
        super::qs_encode(id)
    ));
    super::runs::send(super::bearer(ep, request)).await?;
    Ok(())
}

async fn patch_session(id: &str, body: Value) -> Result<(), String> {
    reject_blank(id)?;
    let ep = super::connect().await?;
    let result = async {
        let response = super::bearer(
            &ep,
            super::client()
                .patch(format!(
                    "{}/api/v1/sessions/{}",
                    ep.base,
                    super::qs_encode(id)
                ))
                .json(&body),
        )
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| e.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("daemon returned {status}: {text}"));
        }
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| format!("daemon returned {status} but the body is not JSON: {e}"))?;
        render(
            &parsed,
            View::one(&[
                "id",
                "title",
                "channel",
                "workspace_id",
                "created_at",
                "updated_at",
                "archived_at",
            ]),
        )
    }
    .await;
    super::finish(ep).await;
    println!("{}", result?);
    Ok(())
}

pub async fn run_cmd(action: RunAction) -> Result<(), String> {
    match action {
        RunAction::Get { id, json } => run(Read::Run { id }, json).await,
        RunAction::Peers { json } => run(Read::PeerRuns, json).await,
        RunAction::Ops(action) => crate::runs::cmd_runs(action).await,
    }
}

pub async fn grant(GrantAction::Revoke { id }: GrantAction) -> Result<(), String> {
    let id = crate::runs::segment(&id)?;
    elevated_write(
        reqwest::Method::DELETE,
        &format!("/api/v1/standing-grants/{id}"),
        None,
    )
    .await
}

pub async fn tool_override(action: ToolOverrideAction) -> Result<(), String> {
    let encode = |raw: &str| match raw.trim() {
        "" | "." | ".." => Err("无效的工具模式"),
        pattern => Ok(super::qs_encode(pattern)),
    };
    match action {
        ToolOverrideAction::Set {
            pattern,
            risk_class,
        } => {
            elevated_write(
                reqwest::Method::PUT,
                &format!("/api/v1/tool-overrides/{}", encode(&pattern)?),
                Some(json!({"risk_class": risk_class, "source": "cli"})),
            )
            .await
        }
        ToolOverrideAction::Delete { pattern } => {
            elevated_write(
                reqwest::Method::DELETE,
                &format!("/api/v1/tool-overrides/{}", encode(&pattern)?),
                None,
            )
            .await
        }
    }
}

pub(super) async fn elevated_write(
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<(), String> {
    // #2353: these five writes require enrollment. Reject legacy even before
    // the health probe, using the same discovery record for the connection.
    let unavailable = "daemon not running; start it with `agent24 daemon start`";
    let state = super::state_file::read_live().ok_or(unavailable)?;
    if !state.auth_mode.is_capabilities() {
        return Err(super::ELEVATION_UNAVAILABLE.to_owned());
    }
    let ep = super::attach_only_from(&state, true)
        .await?
        .ok_or(unavailable)?;
    let result = super::send_elevating(
        &ep,
        method,
        path,
        body.map(|v| v.to_string().into_bytes()),
        Duration::from_secs(30),
        true,
    )
    .await;
    super::finish(ep).await;
    let reply = result.map_err(|e| e.parts().1)?;
    let status = reply.status;
    if status == reqwest::StatusCode::NO_CONTENT {
        println!("已删除");
    } else if status.is_success() {
        println!("{}", crate::runs::pretty(&reply.json().await?));
    } else {
        return Err(format!(
            "daemon returned {status}: {}",
            super::daemon_error_line(&reply.json_value().await)
        ));
    }
    Ok(())
}

pub async fn memory(action: MemoryAction) -> Result<(), String> {
    let (read, json) = match action {
        MemoryAction::List { q, limit, json } => (Read::Memory { q, limit }, json),
        MemoryAction::Settings { action: None, json } => (Read::MemorySettings, json),
        MemoryAction::Settings {
            action: Some(MemorySettingsAction::Set { enabled }),
            ..
        } => {
            return elevated_write(
                reqwest::Method::PUT,
                "/api/v1/memory/settings",
                Some(json!({ "enabled": enabled })),
            )
            .await;
        }
        MemoryAction::Forget { id } => {
            let id = crate::runs::segment(&id)?;
            let ep = resident(false).await?;
            let req = super::client().delete(format!("{}/api/v1/memory/assertions/{id}", ep.base));
            crate::runs::send(super::bearer(&ep, req)).await?;
            println!("已遗忘记忆断言 {id}");
            return Ok(());
        }
    };
    run(read, json).await
}

pub async fn schedule(action: ScheduleAction) -> Result<(), String> {
    let (read, json) = match action {
        ScheduleAction::List { json } => (Read::Schedules, json),
        ScheduleAction::Get { id, json } => (Read::Schedule { id }, json),
        ScheduleAction::Ops(action) => return crate::schedules::cmd_schedules(action).await,
    };
    run(read, json).await
}

pub async fn usage(json: bool) -> Result<(), String> {
    run(Read::Usage, json).await
}

pub async fn timings(
    summary: bool,
    source: Option<String>,
    since: Option<String>,
    limit: Option<u32>,
    json: bool,
) -> Result<(), String> {
    run(
        Read::Timings {
            summary,
            source,
            since,
            limit,
        },
        json,
    )
    .await
}

pub async fn consent(action: ConsentAction) -> Result<(), String> {
    let (read, json) = match action {
        ConsentAction::List { json } => (Read::Consents, json),
        ConsentAction::Export => (Read::ConsentExport, true),
    };
    run(read, json).await
}

pub async fn approval(action: ApprovalAction) -> Result<(), String> {
    match action {
        ApprovalAction::List { dormant, json } => run(Read::Approvals { dormant }, json).await,
        ApprovalAction::Decide { id, decision, json } => {
            reject_blank(&id)?;
            let ep = super::connect().await?;
            let result = decide_approval(&ep, &id, &decision, json).await;
            super::finish(ep).await;
            println!("{}", result?);
            Ok(())
        }
        ApprovalAction::Get { id, json } => run(Read::Approval { id }, json).await,
        ApprovalAction::Module { action } => match action {
            ModuleApprovalAction::List { decision, json } => {
                run(Read::ModuleApprovals { decision }, json).await
            }
            ModuleApprovalAction::Get { id, json } => run(Read::ModuleApproval { id }, json).await,
            ModuleApprovalAction::Decide { id, decision, json } => {
                let ep = super::connect().await?;
                let result = decide_module_approval(&ep, &id, decision, json).await;
                super::finish(ep).await;
                println!("{}", result?);
                Ok(())
            }
        },
    }
}

async fn decide_approval(
    ep: &crate::Endpoint,
    id: &str,
    decision: &str,
    json: bool,
) -> Result<String, String> {
    let mut body = json!({ "type": decision });
    if decision == "deny" {
        body["reason"] = json!("用户退回了这项审批。");
    }
    super::send_elevating_json(
        ep,
        reqwest::Method::POST,
        &format!("/api/v1/approvals/{}", super::qs_encode(id)),
        body,
        json,
    )
    .await
}

pub(crate) async fn decide_module_approval(
    ep: &crate::Endpoint,
    id: &str,
    decision: ModuleApprovalDecision,
    json: bool,
) -> Result<String, String> {
    reject_blank(id)?;
    let decision = match decision {
        ModuleApprovalDecision::Approved => "approved",
        ModuleApprovalDecision::Denied => "denied",
    };
    super::send_elevating_json(
        ep,
        reqwest::Method::POST,
        &format!("/api/v1/module-approvals/{}", super::qs_encode(id)),
        json!({ "decision": decision }),
        json,
    )
    .await
}

pub async fn tools(action: ToolsAction) -> Result<(), String> {
    let (read, json) = match action {
        ToolsAction::List { json } => (Read::Tools, json),
        ToolsAction::Grants { json } => (Read::StandingGrants, json),
        ToolsAction::Overrides { json } => (Read::ToolOverrides, json),
    };
    run(read, json).await
}

pub async fn decide_profile(json: bool) -> Result<(), String> {
    run(Read::DecideProfile, json).await
}

pub async fn inbound(action: InboundAction, json: bool) -> Result<(), String> {
    run(Read::Inbound(action), json).await
}

pub async fn migration(action: MigrationAction, json: bool) -> Result<(), String> {
    run(Read::Migration(action), json).await
}

pub async fn briefing_progress(json: bool) -> Result<(), String> {
    run(Read::BriefingProgress, json).await
}

async fn resident(diagnostics: bool) -> Result<crate::Endpoint, String> {
    if let Some(ep) = super::attach_only_with_enrollment(true).await? {
        return Ok(ep);
    }
    let unavailable = "daemon not running; start it with `agent24 daemon start`";
    if !diagnostics {
        return Err(unavailable.into());
    }
    // Only migration diagnostics can use a docked daemon's 503 health response.
    let state = super::state_file::read_live().ok_or(unavailable)?;
    let base = format!("http://127.0.0.1:{}", state.port);
    let res = super::client()
        .get(format!("{base}/api/v1/health"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let health: Value = res.json().await.map_err(|e| e.to_string())?;
    if status != reqwest::StatusCode::SERVICE_UNAVAILABLE
        || health["status"] != "migration_failed"
        || health["startup_state"] != "docked"
    {
        return Err("daemon 未进入迁移停靠状态".into());
    }
    let version = serde_json::from_value(health["protocol_version"].clone()).ok();
    match super::attach_probed(&state, base, version, true, None).await {
        super::DiscoveredAttach::Ready(ep) => Ok(ep),
        super::DiscoveredAttach::Incompatible(err) => Err(err),
        super::DiscoveredAttach::EnrollFailed(err) => Err(err.message),
        super::DiscoveredAttach::Unreachable => Err(unavailable.into()),
    }
}

async fn run(read: Read, json: bool) -> Result<(), String> {
    let ep = match read {
        Read::Migration(_) => resident(true).await?,
        Read::Inbound(_) | Read::SourceFloor { .. } | Read::BriefingProgress => {
            resident(false).await?
        }
        _ => super::connect().await?,
    };
    let result = execute(&ep, &read, json).await;
    super::finish(ep).await;
    println!("{}", result?);
    Ok(())
}

fn reject_blank(id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        Err("id must not be blank".to_owned())
    } else {
        Ok(())
    }
}

fn with_query(path: &str, pairs: &[(&str, Option<&str>)]) -> String {
    let mut out = String::from(path);
    let mut first = true;
    for (key, value) in pairs {
        let Some(value) = value else { continue };
        out.push(if first { '?' } else { '&' });
        first = false;
        out.push_str(key);
        out.push('=');
        out.push_str(&super::qs_encode(value));
    }
    out
}

fn request(read: &Read) -> Result<(reqwest::Method, String, View), String> {
    if let Read::Session { id }
    | Read::SessionMessages { id, .. }
    | Read::Run { id }
    | Read::Schedule { id }
    | Read::Approval { id }
    | Read::ModuleApproval { id } = read
    {
        reject_blank(id)?;
    }
    Ok(match read {
        Read::Inbound(InboundAction::Allowlist) => (
            reqwest::Method::GET,
            "/api/v1/inbound/allowlist".into(),
            View::rows("entries", &["source", "actor", "added_at"]),
        ),
        Read::Inbound(InboundAction::Policy) => (
            reqwest::Method::GET,
            "/api/v1/inbound/policy".into(),
            View::one(&["accept_mode", "policy_version"]),
        ),
        Read::Inbound(InboundAction::Events {
            limit,
            before_at,
            before_id,
        }) => (
            reqwest::Method::GET,
            with_query(
                "/api/v1/inbound/events",
                &[
                    ("limit", limit.map(|n| n.to_string()).as_deref()),
                    ("before_at", before_at.as_deref()),
                    ("before_id", before_id.as_deref()),
                ],
            ),
            View::rows(
                "events",
                &["at", "id", "source", "disposition", "text_preview"],
            ),
        ),
        Read::Migration(MigrationAction::Diagnostics) => (
            reqwest::Method::GET,
            "/api/v1/diagnostics/migration".into(),
            View::one(&[
                "attempt_id",
                "failed_version",
                "database",
                "phase",
                "code",
                "rollback",
                "error_summary",
            ]),
        ),
        Read::Migration(MigrationAction::Snapshots) => (
            reqwest::Method::GET,
            "/api/v1/diagnostics/migration/snapshots".into(),
            View::one(&["snapshot_id", "restore", "files"]),
        ),
        Read::Migration(MigrationAction::Space) => (
            reqwest::Method::GET,
            "/api/v1/diagnostics/migration/space".into(),
            View::one(&["available_bytes", "budget_bytes", "failures"]),
        ),
        Read::BriefingProgress => (
            reqwest::Method::GET,
            "/api/v1/briefings/progress".into(),
            View::one(&["progress"]),
        ),
        Read::SourceFloor { id, runs } => {
            let id = crate::runs::segment(id)?;
            let pairs: Vec<_> = runs.iter().map(|r| ("run_id", Some(r.as_str()))).collect();
            (
                reqwest::Method::GET,
                with_query(&format!("/api/v1/sessions/{id}/source-floor"), &pairs),
                View::one(&["classification"]),
            )
        }
        Read::PeerRuns => (
            reqwest::Method::GET,
            "/api/v1/peer/runs".to_owned(),
            View::rows("runs", &["id", "status"]),
        ),
        Read::Sessions => (
            reqwest::Method::GET,
            "/api/v1/sessions".to_owned(),
            View::rows("sessions", &["id", "title", "channel", "updated_at"]),
        ),
        Read::Session { id } => (
            reqwest::Method::GET,
            format!("/api/v1/sessions/{}", super::qs_encode(id)),
            View::one(&[
                "id",
                "title",
                "channel",
                "workspace_id",
                "created_at",
                "updated_at",
                "archived_at",
            ]),
        ),
        Read::SessionMessages { id, before, limit } => {
            let limit = limit.map(|n| n.to_string());
            (
                reqwest::Method::GET,
                with_query(
                    &format!("/api/v1/sessions/{}/messages", super::qs_encode(id)),
                    &[("before", before.as_deref()), ("limit", limit.as_deref())],
                ),
                View::rows(
                    "messages",
                    &["id", "role", "content", "tool_name", "status"],
                ),
            )
        }
        Read::Run { id } => (
            reqwest::Method::GET,
            format!("/api/v1/runs/{}", super::qs_encode(id)),
            View::one(&["id", "status", "session_id", "schedule_id", "created_at"]),
        ),
        Read::Usage => (
            reqwest::Method::GET,
            "/api/v1/usage".to_owned(),
            View::one(&[
                "prompt_tokens",
                "completion_tokens",
                "total_tokens",
                "cost_usd",
            ]),
        ),
        Read::Memory { q, limit } => {
            let limit = limit.map(|n| n.to_string());
            (
                reqwest::Method::GET,
                with_query(
                    "/api/v1/memory/assertions",
                    &[("q", q.as_deref()), ("limit", limit.as_deref())],
                ),
                View::rows("assertions", &["id", "text", "status", "recorded_at"]),
            )
        }
        Read::MemorySettings => (
            reqwest::Method::GET,
            "/api/v1/memory/settings".to_owned(),
            View::one(&["enabled"]),
        ),
        Read::Schedules => (
            reqwest::Method::GET,
            "/api/v1/schedules".to_owned(),
            View::rows(
                "schedules",
                &["id", "name", "enabled", "effective_enabled", "next_run_at"],
            ),
        ),
        Read::Schedule { id } => (
            reqwest::Method::GET,
            format!("/api/v1/schedules/{}", super::qs_encode(id)),
            View::one(&[
                "id",
                "name",
                "enabled",
                "effective_enabled",
                "next_run_at",
                "last_run_at",
            ]),
        ),
        Read::Timings {
            summary: true,
            since,
            source,
            limit,
        } => {
            if source.is_some() || limit.is_some() {
                return Err("--source and --limit apply to the list, not --summary".to_owned());
            }
            (
                reqwest::Method::GET,
                with_query("/api/v1/timings/summary", &[("since", since.as_deref())]),
                View::rows(
                    "summary",
                    &[
                        "source", "model_id", "step", "count", "p50_ms", "p95_ms", "max_ms",
                    ],
                ),
            )
        }
        Read::Timings {
            summary: false,
            source,
            since,
            limit,
        } => {
            let limit = limit.map(|n| n.to_string());
            (
                reqwest::Method::GET,
                with_query(
                    "/api/v1/timings",
                    &[
                        ("source", source.as_deref()),
                        ("since", since.as_deref()),
                        ("limit", limit.as_deref()),
                    ],
                ),
                View::rows(
                    "timings",
                    &["id", "source", "model_id", "step", "total_ms", "ok"],
                ),
            )
        }
        Read::Consents => (
            reqwest::Method::GET,
            "/api/v1/module-consents".to_owned(),
            View::rows("authorizations", &["module", "tool", "host_risk", "status"]),
        ),
        Read::ConsentExport => (
            reqwest::Method::GET,
            "/api/v1/module-consents/export".to_owned(),
            View::rows("authorizations", &["module", "tool", "host_risk", "status"]),
        ),
        Read::Approvals { dormant } => (
            reqwest::Method::GET,
            with_query(
                "/api/v1/approvals",
                &[if *dormant {
                    ("dormant", Some("true"))
                } else {
                    ("status", Some("pending"))
                }],
            ),
            View::rows("approvals", &["id", "summary", "payload"]),
        ),
        Read::Approval { id } => (
            reqwest::Method::GET,
            format!("/api/v1/approvals/{}", super::qs_encode(id)),
            View::one(&["id", "run_id", "kind", "summary", "status"]),
        ),
        Read::ModuleApprovals { decision } => (
            reqwest::Method::GET,
            with_query(
                "/api/v1/module-approvals",
                &[("decision", decision.as_deref())],
            ),
            View::rows("module_approvals", &["id", "module", "action", "decision"]),
        ),
        Read::ModuleApproval { id } => (
            reqwest::Method::GET,
            format!("/api/v1/module-approvals/{}", super::qs_encode(id)),
            View::one(&["id", "module", "kind", "action", "decision", "target"]),
        ),
        Read::Tools => (
            reqwest::Method::GET,
            "/api/v1/tools".to_owned(),
            View::rows("tools", &["name", "source", "risk_class"]),
        ),
        Read::StandingGrants => (
            reqwest::Method::GET,
            "/api/v1/standing-grants".to_owned(),
            View::rows("standing_grants", &["id", "scope_kind", "tool", "target"])
                .marking(STALE_MARK),
        ),
        Read::ToolOverrides => (
            reqwest::Method::GET,
            "/api/v1/tool-overrides".to_owned(),
            View::rows("overrides", &["pattern", "risk_class", "source"]).marking(STALE_MARK),
        ),
        Read::DecideProfile => (
            reqwest::Method::GET,
            "/api/v1/decide/profile".to_owned(),
            View::one(&["hardware_tier", "effective_tier", "reasons"]),
        ),
    })
}

async fn execute(ep: &crate::Endpoint, read: &Read, json: bool) -> Result<String, String> {
    let (method, path, view) = request(read)?;
    let response = super::bearer(
        ep,
        super::client().request(method, format!("{}{path}", ep.base)),
    )
    .timeout(Duration::from_secs(15))
    .send()
    .await
    .map_err(|e| e.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("daemon returned {status}: {text}"));
    }
    let body: Value = serde_json::from_str(&text)
        .map_err(|e| format!("daemon returned {status} but the body is not JSON: {e}"))?;
    // `consent export` is a backup/migration artifact: always the daemon's
    // JSON, byte for byte, never a lossy table.
    if json || matches!(read, Read::ConsentExport) {
        Ok(text)
    } else {
        render(&body, view)
    }
}

fn render(body: &Value, view: View) -> Result<String, String> {
    let text = if let Some(key) = view.list_key {
        let items = body
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("response has no `{key}` array"))?;
        if items.is_empty() {
            "(none)".to_owned()
        } else {
            items
                .iter()
                .map(|item| {
                    let line = row(item, view.fields);
                    match view.mark {
                        Some((key, words))
                            if item.get(key).and_then(Value::as_bool) == Some(true) =>
                        {
                            format!("{line}  {words}")
                        }
                        _ => line,
                    }
                })
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
    } else {
        view.fields
            .iter()
            .filter_map(|key| field(body, key))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if text.is_empty() {
        serde_json::to_string_pretty(body).map_err(|e| e.to_string())
    } else {
        Ok(text)
    }
}

fn field(body: &Value, key: &str) -> Option<String> {
    scalar(body.get(key)?).map(|value| format!("{key}: {value}"))
}

fn row(item: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .filter_map(|key| scalar(item.get(key)?))
        .collect::<Vec<_>>()
        .join("  ")
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use clap::Parser;

    fn endpoint(port: u16) -> crate::Endpoint {
        crate::Endpoint {
            base: format!("http://127.0.0.1:{port}"),
            token: "tok".to_owned(),
            child: None,
            session: None,
        }
    }

    fn stub(status: &str, body: &str) -> (u16, std::sync::Arc<std::sync::Mutex<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hit = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let hit2 = hit.clone();
        let status = status.to_owned();
        let body = body.to_owned();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            loop {
                match sock.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            *hit2.lock().unwrap() = String::from_utf8_lossy(&buf).into_owned();
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes());
        });
        (port, hit)
    }

    async fn assert_roundtrip(read: Read, request_line: &str, body: &str, needle: &str) {
        let (port, hit) = stub("200 OK", body);
        let out = execute(&endpoint(port), &read, true).await.unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed, serde_json::from_str::<Value>(body).unwrap());
        let (_, _, view) = request(&read).unwrap();
        assert!(render(&parsed, view).unwrap().contains(needle), "{needle}");
        let raw = hit.lock().unwrap().clone();
        assert_eq!(
            raw.lines().next().unwrap_or("").trim_end_matches('\r'),
            request_line,
            "{raw}"
        );
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer tok"),
            "{raw}"
        );
    }

    #[tokio::test]
    async fn peers_parses_and_calls_the_peer_projection() {
        let cli = crate::Cli::try_parse_from(["agent24", "runs", "peers", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            crate::Command::Run {
                action: RunAction::Peers { json: true }
            }
        ));
        assert_roundtrip(
            Read::PeerRuns,
            "GET /api/v1/peer/runs HTTP/1.1",
            r#"{"runs":[{"id":"p1","status":"completed","notice":"withheld"}]}"#,
            "p1",
        )
        .await;
    }

    macro_rules! case {
        ($name:ident, $read:expr, $line:expr, $body:expr, $needle:expr) => {
            #[tokio::test]
            async fn $name() {
                assert_roundtrip($read, $line, $body, $needle).await;
            }
        };
    }

    #[test]
    fn delete_confirmation_gates_the_request() {
        let mut empty = std::io::Cursor::new(Vec::new());
        // 非交互且无 --yes：拒绝。
        assert!(confirm_delete("s1", false, false, &mut empty).is_err());
        // --yes：直接放行。
        assert!(confirm_delete("s1", true, false, &mut empty).is_ok());
        // 交互：否定 / 空输入拒绝，短语放行。
        let mut no = std::io::Cursor::new(b"n\n".to_vec());
        assert!(confirm_delete("s1", false, true, &mut no).is_err());
        let mut eof = std::io::Cursor::new(Vec::new());
        assert!(confirm_delete("s1", false, true, &mut eof).is_err());
        let mut ok = std::io::Cursor::new("我确认删除\n".as_bytes().to_vec());
        assert!(confirm_delete("s1", false, true, &mut ok).is_ok());
    }

    #[tokio::test]
    async fn session_delete_sends_one_encoded_id_and_reports_conflicts() {
        let (port, hit) = stub("204 No Content", "");
        delete_session(&endpoint(port), "a/b").await.unwrap();
        assert!(
            hit.lock()
                .unwrap()
                .starts_with("DELETE /api/v1/sessions/a%2Fb HTTP/1.1")
        );
        let (port, _) = stub(
            "409 Conflict",
            r#"{"error":{"code":"conflict","message":"session has an active run"}}"#,
        );
        let err = delete_session(&endpoint(port), "chat_x").await.unwrap_err();
        assert!(err.contains("active run"), "{err}");
    }

    #[tokio::test]
    async fn session_delete_rejects_blank_id() {
        let result = delete_session(&endpoint(0), " ").await;
        assert_eq!(result.unwrap_err(), "id must not be blank");
    }

    #[test]
    fn session_append_parses() {
        crate::Cli::try_parse_from(["agent24", "session", "append", "chat_x", "user", "你好"])
            .unwrap();
    }

    #[test]
    fn session_delete_parses() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["agent24", "session", "delete", "chat_x"];
            argv.extend_from_slice(args);
            match crate::Cli::try_parse_from(argv).unwrap().command {
                crate::Command::Session {
                    action: SessionAction::Delete { yes, .. },
                } => yes,
                _ => panic!("not session delete"),
            }
        };
        assert!(!parse(&[]));
        assert!(parse(&["--yes"]));
    }

    #[test]
    fn gate_delete_refuses_non_interactive_without_yes() {
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(gate_delete("s1", false, false, &mut empty).is_err());
        assert!(gate_delete("s1", true, false, &mut empty).is_ok());
        assert!(gate_delete("  ", true, false, &mut empty).is_err());
    }

    #[tokio::test]
    async fn delete_flow_sends_no_request_without_confirmation() {
        let (port, hit) = stub("204 No Content", "");
        let mut empty = std::io::Cursor::new(Vec::new());
        let err = delete_flow("chat_x", false, false, &mut empty, || async move {
            Ok(endpoint(port))
        })
        .await
        .unwrap_err();
        assert!(err.contains("--yes"), "{err}");
        assert!(hit.lock().unwrap().is_empty(), "request was sent");
        let mut no = std::io::Cursor::new(b"n\n".to_vec());
        assert!(
            delete_flow("chat_x", false, true, &mut no, || async move {
                Ok(endpoint(port))
            })
            .await
            .is_err()
        );
        assert!(hit.lock().unwrap().is_empty(), "request was sent");
        delete_flow("chat_x", true, false, &mut empty, || async move {
            Ok(endpoint(port))
        })
        .await
        .unwrap();
        assert!(
            hit.lock()
                .unwrap()
                .starts_with("DELETE /api/v1/sessions/chat_x HTTP/1.1")
        );
    }

    #[test]
    fn session_import_parses() {
        crate::Cli::try_parse_from(["agent24", "session", "import", "chat_a.json"]).unwrap();
    }

    #[test]
    fn session_messages_parses() {
        crate::Cli::try_parse_from(["agent24", "session", "messages", "s1"]).unwrap();
    }

    case!(
        session_messages_gets_older_messages,
        Read::SessionMessages {
            id: "s1".into(),
            before: Some("r:2".into()),
            limit: Some(1)
        },
        "GET /api/v1/sessions/s1/messages?before=r%3A2&limit=1 HTTP/1.1",
        r#"{"messages":[{"id":"r:1","run_id":"r","created_at":"2026-12-01T00:00:00Z","role":"tool","content":null,"tool_name":"lookup","status":"completed"}]}"#,
        "lookup  completed"
    );

    case!(
        session_list_gets_sessions,
        Read::Sessions,
        "GET /api/v1/sessions HTTP/1.1",
        r#"{"sessions":[{"id":"s1","title":"hello title","channel":"cli","workspace_id":null,"created_at":"2026-10-26T01:00:00Z","updated_at":"2026-10-26T02:00:00Z"}]}"#,
        "hello title"
    );
    case!(
        session_get_encodes_the_path_segment,
        Read::Session { id: "a/b c".into() },
        "GET /api/v1/sessions/a%2Fb%20c HTTP/1.1",
        r#"{"id":"a/b c","title":"hello title","channel":"cli","workspace_id":null,"created_at":"2026-10-26T01:00:00Z","updated_at":"2026-10-26T02:00:00Z"}"#,
        "hello title"
    );
    case!(
        run_get_gets_one_run,
        Read::Run { id: "run_1".into() },
        "GET /api/v1/runs/run_1 HTTP/1.1",
        r#"{"id":"run_1","session_id":"s1","workspace_id":null,"status":"completed","input":{"text":"hi"},"output":{"text":"done"},"error":null,"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,"cost_usd":0.0},"schedule_id":"sch_9","created_at":"2026-10-26T01:00:00Z","started_at":null,"ended_at":null}"#,
        "sch_9"
    );
    case!(
        memory_list_sends_q_and_limit,
        Read::Memory {
            q: Some("hello world".into()),
            limit: Some(3)
        },
        "GET /api/v1/memory/assertions?q=hello%20world&limit=3 HTTP/1.1",
        r#"{"assertions":[{"id":"m1","text":"我对花生过敏","recorded_at":"2026-10-26T01:00:00Z","status":"active","evidence":["ev1"],"session":null}]}"#,
        "我对花生过敏"
    );
    case!(
        memory_settings_gets_the_pause_switch,
        Read::MemorySettings,
        "GET /api/v1/memory/settings HTTP/1.1",
        r#"{"enabled":true}"#,
        "enabled: true"
    );
    case!(
        schedule_list_gets_schedules,
        Read::Schedules,
        "GET /api/v1/schedules HTTP/1.1",
        r#"{"schedules":[{"id":"sch_1","name":"daily digest","enabled":true,"spec":{"kind":"interval","every_seconds":60},"action":null,"delivery":[],"last_run_at":null,"next_run_at":"2026-10-27T00:00:00Z","consecutive_failures":0,"owner":null,"user_suspended":false,"system_disabled_reason":null,"effective_enabled":true,"disabled_by":null}]}"#,
        "daily digest"
    );
    case!(
        schedule_get_gets_one_schedule,
        Read::Schedule { id: "sch_1".into() },
        "GET /api/v1/schedules/sch_1 HTTP/1.1",
        r#"{"id":"sch_1","name":"daily digest","enabled":false,"spec":{"kind":"interval","every_seconds":60},"action":null,"delivery":[],"last_run_at":"2026-10-26T00:00:00Z","next_run_at":null,"consecutive_failures":0,"owner":null,"user_suspended":false,"system_disabled_reason":null,"effective_enabled":false,"disabled_by":"user"}"#,
        "daily digest"
    );
    case!(
        usage_gets_token_totals,
        Read::Usage,
        "GET /api/v1/usage HTTP/1.1",
        r#"{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7,"cost_usd":0.1}"#,
        "total_tokens: 7"
    );
    case!(
        timings_list_sends_source_since_and_limit,
        Read::Timings {
            summary: false,
            source: Some("chat".into()),
            since: Some("2026-01-01T00:00:00Z".into()),
            limit: Some(2),
        },
        "GET /api/v1/timings?source=chat&since=2026-01-01T00%3A00%3A00Z&limit=2 HTTP/1.1",
        r#"{"timings":[{"id":1,"ts":"2026-10-26T01:00:00Z","source":"chat-src","model_id":"m","tier":null,"served_by":"local","ok":true,"error_kind":null,"step":"llm","session_id":null,"seq":null,"first_token_ms":5,"total_ms":12,"prompt_tokens":3,"completion_tokens":4}]}"#,
        "chat-src"
    );
    case!(
        timings_summary_sends_since,
        Read::Timings {
            summary: true,
            source: None,
            since: Some("t0".into()),
            limit: None,
        },
        "GET /api/v1/timings/summary?since=t0 HTTP/1.1",
        r#"{"summary":[{"source":"chat-src","model_id":"m","step":"llm","count":2,"p50_ms":10,"p95_ms":20,"max_ms":30}]}"#,
        "chat-src"
    );
    case!(
        consent_list_gets_authorizations,
        Read::Consents,
        "GET /api/v1/module-consents HTTP/1.1",
        r#"{"authorizations":[{"module":"sin90","tool":"fs","module_version":"1.0.0","scope_summary":{"readable":null,"writable":null,"external":null},"host_risk":"low","source":"first_party","decided_at":"2026-10-26T01:00:00Z","expires_at":"2026-11-26T01:00:00Z","status":"granted"}]}"#,
        "sin90"
    );
    case!(
        consent_export_gets_the_export,
        Read::ConsentExport,
        "GET /api/v1/module-consents/export HTTP/1.1",
        r#"{"authorizations":[{"module":"sin90","tool":"fs","module_version":"1.0.0","scope_summary":{"readable":"a","writable":null,"external":null},"host_risk":"high","source":"manual_install","decided_at":"2026-10-26T01:00:00Z","expires_at":"2026-11-26T01:00:00Z","status":"revoked"}]}"#,
        "revoked"
    );
    #[tokio::test]
    async fn approval_list_dormant_shows_the_draft() {
        let cli = crate::Cli::try_parse_from(["agent24", "approval", "list", "--dormant"]).unwrap();
        let crate::Command::Approval {
            action:
                ApprovalAction::List {
                    dormant,
                    json: false,
                },
        } = cli.command
        else {
            panic!()
        };
        assert_roundtrip(
            Read::Approvals { dormant },
            "GET /api/v1/approvals?dormant=true HTTP/1.1",
            r#"{"approvals":[{"id":"apr_a","summary":"mail.send: ...","payload":{"to":"运营组","body":"周报正文"}}]}"#,
            "周报正文",
        ).await;
    }

    #[test]
    fn draft_decision_rejects_standing_approval() {
        let args = [
            "agent24",
            "approval",
            "decide",
            "apr_a",
            "approve_for_session",
        ];
        assert!(crate::Cli::try_parse_from(args).is_err());
    }

    #[tokio::test]
    async fn draft_decisions_use_the_approval_endpoint() {
        for choice in ["approve", "deny"] {
            let cli =
                crate::Cli::try_parse_from(["agent24", "approval", "decide", "apr_a", choice])
                    .unwrap();
            let crate::Command::Approval {
                action: ApprovalAction::Decide { id, decision, json },
            } = cli.command
            else {
                panic!()
            };
            let (port, hit) = stub("200 OK", "{}");
            decide_approval(&endpoint(port), &id, &decision, json)
                .await
                .unwrap();
            let request = hit.lock().unwrap();
            assert!(request.starts_with("POST /api/v1/approvals/apr_a HTTP/1.1"));
            let body: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["type"], choice);
            if choice == "deny" {
                assert!(!body["reason"].as_str().unwrap().is_empty());
            }
        }
    }

    case!(
        approval_get_encodes_the_path_segment,
        Read::Approval { id: "a/b".into() },
        "GET /api/v1/approvals/a%2Fb HTTP/1.1",
        r#"{"id":"a/b","run_id":"r1","tool_call_id":"t1","kind":"exec","summary":"run ls","payload":{},"available_decisions":["approve","deny"],"status":"pending","decision":null,"expires_at":"2026-10-26T02:00:00Z","created_at":"2026-10-26T01:00:00Z","decided_at":null}"#,
        "run ls"
    );
    case!(
        module_approval_list_sends_decision,
        Read::ModuleApprovals {
            decision: Some("pending".into())
        },
        "GET /api/v1/module-approvals?decision=pending HTTP/1.1",
        r#"{"module_approvals":[{"id":"a1","module":"sin90","request_id":"r1","kind":"gate","binding":true,"action":"write","target":null,"payload":{},"payload_digest":"d","decision":"pending","created_at":"2026-10-26T01:00:00Z","decided_at":null,"expires_at":"2026-10-26T02:00:00Z","executed_at":null}]}"#,
        "sin90"
    );
    case!(
        module_approval_get_encodes_the_path_segment,
        Read::ModuleApproval { id: "a/b".into() },
        "GET /api/v1/module-approvals/a%2Fb HTTP/1.1",
        r#"{"id":"a/b","module":"sin90","request_id":"r1","kind":"advise","binding":false,"action":"write","target":null,"payload":{},"payload_digest":"d","decision":"pending","created_at":"2026-10-26T01:00:00Z","decided_at":null,"expires_at":"2026-10-26T02:00:00Z","executed_at":null}"#,
        "advise"
    );
    case!(
        tools_list_gets_tools,
        Read::Tools,
        "GET /api/v1/tools HTTP/1.1",
        r#"{"tools":[{"name":"fs_read","source":"builtin","description":"read a file","risk_class":"read","requires_approval":false}]}"#,
        "fs_read"
    );
    case!(
        standing_grants_lists_grants,
        Read::StandingGrants,
        "GET /api/v1/standing-grants HTTP/1.1",
        r#"{"standing_grants":[{"id":"g1","scope_kind":"session","scope_id":"s1","tool":"http","target":"ops-alerts","created_at":"2026-10-26T01:00:00Z"}]}"#,
        "ops-alerts"
    );
    case!(
        standing_grants_marks_a_grant_whose_tool_definition_changed,
        Read::StandingGrants,
        "GET /api/v1/standing-grants HTTP/1.1",
        r#"{"standing_grants":[{"id":"g1","scope_kind":"session","scope_id":"s1","tool":"mcp_slack_post","target":"ops-alerts","created_at":"2026-10-26T01:00:00Z","stale":true}]}"#,
        "ops-alerts  [定义已变，已失效]"
    );
    case!(
        tool_overrides_marks_a_rule_whose_tool_definition_changed,
        Read::ToolOverrides,
        "GET /api/v1/tool-overrides HTTP/1.1",
        r#"{"overrides":[{"pattern":"mcp_fs_*","risk_class":"read","source":"cli","created_at":"2026-10-26T01:00:00Z","stale":true}]}"#,
        "cli  [定义已变，已失效]"
    );
    case!(
        tool_overrides_lists_overrides,
        Read::ToolOverrides,
        "GET /api/v1/tool-overrides HTTP/1.1",
        r#"{"overrides":[{"pattern":"mcp_fs_*","risk_class":"read","source":"cli","created_at":"2026-10-26T01:00:00Z"}]}"#,
        "mcp_fs_*"
    );
    case!(
        decide_profile_gets_tiers,
        Read::DecideProfile,
        "GET /api/v1/decide/profile HTTP/1.1",
        r#"{"profile":{"total_mem_bytes":1,"avail_mem_bytes":1,"arch":"aarch64","cpu_cores":8,"accelerator":"none","os":"macos","free_disk_bytes":1},"hardware_tier":"t2","effective_tier":"t1","reasons":["ram"]}"#,
        "effective_tier: t1"
    );

    /// Minimal text extraction from `protocol/openapi.yaml` (no YAML
    /// dependency): the `required:` list and the property names (8-space
    /// indent) of one `components.schemas` entry.
    fn schema_fields(name: &str) -> (Vec<String>, Vec<String>) {
        const YAML: &str = include_str!("../../../../protocol/openapi.yaml");
        let head = format!("    {name}:");
        let mut lines = YAML.lines().skip_while(|l| *l != head).skip(1);
        let mut block = Vec::new();
        for l in lines.by_ref() {
            if !l.trim().is_empty() && !l.starts_with("     ") {
                break;
            }
            block.push(l);
        }
        assert!(!block.is_empty(), "schema {name} not found");
        let props = block
            .iter()
            .filter(|l| l.starts_with("        ") && !l.starts_with("         "))
            .filter_map(|l| {
                let key = l.trim().split_once(':')?.0;
                (!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                    .then(|| key.to_owned())
            })
            .collect();
        let at = block
            .iter()
            .position(|l| l.trim_start().starts_with("required:"));
        let mut required = Vec::new();
        if let Some(at) = at {
            required.extend(
                block[at + 1..]
                    .iter()
                    .map_while(|l| l.strip_prefix("        - ").map(str::to_owned)),
            );
            if !required.is_empty() {
                return (required, props);
            }
            let mut text = String::new();
            for l in &block[at..] {
                text.push_str(l);
                text.push(' ');
                if l.contains(']') {
                    break;
                }
            }
            let inner = text.split_once('[').map(|x| x.1).unwrap_or("");
            let inner = inner.split(']').next().unwrap_or("");
            required = inner
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
        }
        (required, props)
    }

    /// The 200 response of `operation_id` must wrap its list in `key`
    /// (`required: [key]` between this operationId and the next).
    fn wrapper_requires(operation_id: &str, key: &str) -> bool {
        const YAML: &str = include_str!("../../../../protocol/openapi.yaml");
        let tag = format!("operationId: {operation_id}");
        let Some(start) = YAML.find(&tag) else {
            return false;
        };
        let rest = &YAML[start + tag.len()..];
        let end = rest.find("operationId:").unwrap_or(rest.len());
        rest[..end].contains(&format!("required: [{key}]"))
    }

    /// How a list endpoint wraps its rows in the contract.
    #[derive(Clone, Copy)]
    enum Wrap {
        /// Not a list.
        None,
        /// Inline `{ type: object, required: [key] }` under this operationId.
        Inline(&'static str),
        /// A named list schema (required: [key]) referenced by this operationId.
        Named(&'static str, &'static str),
    }

    /// Exhaustive on purpose (no wildcard): adding a `Read` variant is a
    /// compile error here until its contract is declared. Returns a stable
    /// variant id (0..VARIANTS) used by the completeness check below.
    const VARIANTS: usize = 29;
    fn variant_id(read: &Read) -> usize {
        match read {
            Read::Sessions => 0,
            Read::Session { .. } => 1,
            Read::Run { .. } => 2,
            Read::Usage => 3,
            Read::Memory { .. } => 4,
            Read::MemorySettings => 5,
            Read::Schedules => 6,
            Read::Schedule { .. } => 7,
            Read::Timings { .. } => 8,
            Read::Consents => 9,
            Read::ConsentExport => 10,
            Read::ModuleApprovals { .. } => 11,
            Read::ModuleApproval { .. } => 12,
            Read::Tools => 13,
            Read::StandingGrants => 14,
            Read::ToolOverrides => 15,
            Read::DecideProfile => 16,
            Read::PeerRuns => 17,
            Read::Approval { .. } => 18,
            Read::SessionMessages { .. } => 19,
            Read::Inbound(InboundAction::Allowlist) => 20,
            Read::Inbound(InboundAction::Policy) => 21,
            Read::Inbound(InboundAction::Events { .. }) => 22,
            Read::Migration(MigrationAction::Diagnostics) => 23,
            Read::Migration(MigrationAction::Snapshots) => 24,
            Read::Migration(MigrationAction::Space) => 25,
            Read::BriefingProgress => 26,
            Read::SourceFloor { .. } => 27,
            Read::Approvals { .. } => 28,
        }
    }

    /// One sample of every Read (both Timings modes), with the schema of one
    /// row/object in its 200 response and how the list is wrapped. Every
    /// response here has a named schema in openapi.yaml (the list wrappers
    /// are inline objects or `ModuleAuthorizationList`), so no response needed
    /// a manual-check exemption; the parser was extended to read inline
    /// `name: { ... }` property lines (Timing/TimingSummary).
    fn contract_table() -> Vec<(Read, &'static str, Wrap)> {
        let id = || "x".to_owned();
        let timings = |summary| Read::Timings {
            summary,
            source: None,
            since: None,
            limit: None,
        };
        vec![
            (Read::Sessions, "Session", Wrap::Inline("listSessions")),
            (Read::Session { id: id() }, "Session", Wrap::None),
            (
                Read::SessionMessages {
                    id: id(),
                    before: None,
                    limit: None,
                },
                "SessionMessage",
                Wrap::Inline("getSessionMessages"),
            ),
            (Read::Run { id: id() }, "Run", Wrap::None),
            (Read::PeerRuns, "PeerRun", Wrap::Inline("listPeerRuns")),
            (Read::Usage, "Usage", Wrap::None),
            (
                Read::Memory {
                    q: None,
                    limit: None,
                },
                "MemoryAssertion",
                Wrap::Inline("listMemoryAssertions"),
            ),
            (Read::MemorySettings, "MemorySettings", Wrap::None),
            (Read::Schedules, "Schedule", Wrap::Inline("listSchedules")),
            (Read::Schedule { id: id() }, "Schedule", Wrap::None),
            (timings(false), "Timing", Wrap::Inline("listTimings")),
            (
                timings(true),
                "TimingSummary",
                Wrap::Inline("summarizeTimings"),
            ),
            (
                Read::Consents,
                "ModuleAuthorization",
                Wrap::Named("ModuleAuthorizationList", "listModuleConsents"),
            ),
            (
                Read::ConsentExport,
                "ModuleAuthorization",
                Wrap::Named("ModuleAuthorizationList", "exportModuleConsents"),
            ),
            (
                Read::Approvals { dormant: true },
                "Approval",
                Wrap::Inline("listApprovals"),
            ),
            (Read::Approval { id: id() }, "Approval", Wrap::None),
            (
                Read::ModuleApprovals { decision: None },
                "ModuleApproval",
                Wrap::Inline("listModuleApprovals"),
            ),
            (
                Read::ModuleApproval { id: id() },
                "ModuleApproval",
                Wrap::None,
            ),
            (Read::Tools, "ToolInfo", Wrap::Inline("listTools")),
            (
                Read::StandingGrants,
                "StandingGrant",
                Wrap::Inline("listStandingGrants"),
            ),
            (
                Read::ToolOverrides,
                "RiskOverride",
                Wrap::Inline("listToolOverrides"),
            ),
            (Read::DecideProfile, "DecideProfile", Wrap::None),
            (
                Read::Inbound(InboundAction::Allowlist),
                "InboundAllowEntry",
                Wrap::Named("InboundAllowlist", "getInboundAllowlist"),
            ),
            (
                Read::Inbound(InboundAction::Policy),
                "InboundPolicy",
                Wrap::None,
            ),
            (
                Read::Inbound(InboundAction::Events {
                    limit: None,
                    before_at: None,
                    before_id: None,
                }),
                "InboundEventSummary",
                Wrap::Named("InboundEventPage", "listInboundEvents"),
            ),
            (
                Read::Migration(MigrationAction::Diagnostics),
                "MigrationDiagnostics",
                Wrap::None,
            ),
            (
                Read::Migration(MigrationAction::Snapshots),
                "SnapshotDiagnostics",
                Wrap::None,
            ),
            (
                Read::Migration(MigrationAction::Space),
                "SpaceDiagnostics",
                Wrap::None,
            ),
            (
                Read::BriefingProgress,
                "BriefingProgressResponse",
                Wrap::None,
            ),
            (
                Read::SourceFloor {
                    id: id(),
                    runs: vec![],
                },
                "SessionSourceFloor",
                Wrap::None,
            ),
        ]
    }

    const OPENAPI: &str = include_str!("../../../../protocol/openapi.yaml");

    /// Schema name of the first `$ref` in `text`.
    fn first_ref(text: &str) -> Option<String> {
        let rest = text.split_once("#/components/schemas/")?.1;
        Some(
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect(),
        )
    }

    fn op_segment<'a>(yaml: &'a str, operation_id: &str) -> &'a str {
        let tag = format!("operationId: {operation_id}");
        let rest = &yaml[yaml.find(&tag).expect("operationId") + tag.len()..];
        &rest[..rest.find("operationId:").unwrap_or(rest.len())]
    }

    /// What the operation's 200 response `$ref`s directly (named list schema).
    fn op_200_ref(yaml: &str, operation_id: &str) -> Option<String> {
        first_ref(op_segment(yaml, operation_id).split_once("\"200\":")?.1)
    }

    /// Item schema of `key` in an inline wrapper under the operation's 200.
    fn inline_items_ref(yaml: &str, operation_id: &str, key: &str) -> Option<String> {
        let seg = op_segment(yaml, operation_id).split_once("properties:")?.1;
        first_ref(seg.split_once(&format!("{key}:"))?.1)
    }

    /// Item schema of `key` in the named list schema `list`.
    fn named_items_ref(yaml: &str, list: &str, key: &str) -> Option<String> {
        let head = format!("    {list}:");
        let block: String = yaml
            .lines()
            .skip_while(|l| *l != head)
            .skip(1)
            .take_while(|l| l.trim().is_empty() || l.starts_with("     "))
            .collect::<Vec<_>>()
            .join("\n");
        first_ref(
            block
                .split_once("properties:")?
                .1
                .split_once(&format!("{key}:"))?
                .1,
        )
    }

    /// The table must cover every `Read` variant (so a new command cannot
    /// skip the contract check) and both Timings modes.
    #[test]
    fn contract_table_covers_every_read_variant() {
        let table = contract_table();
        let mut seen = [false; VARIANTS];
        for (read, _, _) in &table {
            seen[variant_id(read)] = true;
        }
        let missing: Vec<usize> = (0..VARIANTS).filter(|i| !seen[*i]).collect();
        assert!(
            missing.is_empty(),
            "Read variants without a contract row: {missing:?}"
        );
        assert!(
            table
                .iter()
                .any(|(r, _, _)| matches!(r, Read::Timings { summary: true, .. }))
                && table
                    .iter()
                    .any(|(r, _, _)| matches!(r, Read::Timings { summary: false, .. }))
        );
    }

    /// Mechanical contract check: every field a View reads is a documented
    /// property of the schema its endpoint returns, and (except the listed
    /// documented optionals) is `required` so it is always on the wire.
    #[test]
    fn views_only_read_fields_the_contract_defines() {
        // Usage.cost_usd has a default; ToolInfo.risk_class is omitted by a
        // pre-H1 daemon (current daemons always send it: ToolInfo has no
        // skip_serializing).
        let optional = [
            ("Usage", "cost_usd"),
            ("ToolInfo", "risk_class"),
            ("InboundEventSummary", "text_preview"),
        ];
        for (read, schema, wrap) in contract_table() {
            let (_, _, view) = request(&read).unwrap();
            let (required, props) = schema_fields(schema);
            assert!(!props.is_empty(), "{schema}: no properties parsed");
            assert!(!view.fields.is_empty());
            for f in view.fields {
                assert!(
                    props.iter().any(|p| p == f),
                    "{schema} has no property `{f}`"
                );
                assert!(
                    required.iter().any(|r| r == f) || optional.contains(&(schema, *f)),
                    "{schema}.{f} is not required"
                );
            }
            match (view.list_key, wrap) {
                (Some(key), Wrap::Inline(op)) => {
                    assert!(wrapper_requires(op, key), "{op} does not wrap in `{key}`");
                    assert_eq!(
                        inline_items_ref(OPENAPI, op, key).as_deref(),
                        Some(schema),
                        "{op}.{key} items point at the wrong schema"
                    );
                }
                (Some(key), Wrap::Named(list, op)) => {
                    assert!(
                        schema_fields(list).0.iter().any(|r| r == key),
                        "{list} does not require `{key}`"
                    );
                    assert_eq!(
                        op_200_ref(OPENAPI, op).as_deref(),
                        Some(list),
                        "{op} does not return {list}"
                    );
                    assert_eq!(
                        named_items_ref(OPENAPI, list, key).as_deref(),
                        Some(schema),
                        "{list}.{key} items point at the wrong schema"
                    );
                }
                (None, Wrap::None) => {}
                _ => panic!("list/wrapper mismatch for {schema}"),
            }
        }
    }

    /// Counter-examples: a wrong `$ref` in the contract must be visible to
    /// the resolvers (so the check above cannot pass vacuously).
    #[test]
    fn ref_resolvers_catch_a_wrong_reference() {
        assert_eq!(
            named_items_ref(OPENAPI, "ModuleAuthorizationList", "authorizations").as_deref(),
            Some("ModuleAuthorization")
        );
        let wrong = OPENAPI.replace(
            r##"items: { $ref: "#/components/schemas/ModuleAuthorization" }"##,
            r##"items: { $ref: "#/components/schemas/Timing" }"##,
        );
        assert_ne!(wrong, OPENAPI, "mutation did not apply");
        assert_eq!(
            named_items_ref(&wrong, "ModuleAuthorizationList", "authorizations").as_deref(),
            Some("Timing")
        );
        let wrong_op = OPENAPI.replacen(
            r##"$ref: "#/components/schemas/ModuleAuthorizationList""##,
            r##"$ref: "#/components/schemas/Timing""##,
            1,
        );
        assert_eq!(
            op_200_ref(&wrong_op, "listModuleConsents").as_deref(),
            Some("Timing")
        );
        assert_eq!(
            inline_items_ref(OPENAPI, "listTimings", "timings").as_deref(),
            Some("Timing")
        );
    }

    #[tokio::test]
    async fn consent_export_is_always_the_raw_json_backup() {
        let body = r#"{"authorizations":[{"module":"sin90","tool":"fs","module_version":"1.0.0","scope_summary":{"readable":"a","writable":null,"external":"c"},"host_risk":"high","source":"manual_install","decided_at":"2026-10-26T01:00:00Z","expires_at":"2026-11-26T01:00:00Z","status":"revoked","stop":"confirmed"}]}"#;
        let (port, _) = stub("200 OK", body);
        // json=false: the default must still be the raw JSON.
        let out = execute(&endpoint(port), &Read::ConsentExport, false)
            .await
            .unwrap();
        assert_eq!(out, body);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed, serde_json::from_str::<Value>(body).unwrap());
        let (required, _) = schema_fields("ModuleAuthorization");
        let item = &parsed["authorizations"][0];
        for f in &required {
            assert!(item.get(f).is_some(), "export lost `{f}`");
        }
        for f in schema_fields("ModuleAuthorization").1 {
            assert!(item.get(&f).is_some(), "export lost `{f}`");
        }
        for f in ["readable", "writable", "external"] {
            assert!(item["scope_summary"].get(f).is_some(), "lost scope `{f}`");
        }
    }

    #[test]
    fn schema_parser_has_a_positive_control() {
        let (required, props) = schema_fields("MemoryAssertion");
        assert!(required.iter().any(|r| r == "text"));
        assert!(props.iter().any(|p| p == "recorded_at"));
        assert!(!props.iter().any(|p| p == "subject"));
        assert!(wrapper_requires("listMemoryAssertions", "assertions"));
        assert!(!wrapper_requires("listMemoryAssertions", "items"));
    }

    #[test]
    fn blank_id_is_rejected() {
        for read in [
            Read::Session { id: "  ".into() },
            Read::Approval { id: " ".into() },
            Read::ModuleApproval { id: " ".into() },
        ] {
            let err = request(&read).unwrap_err();
            assert!(err.contains("blank"), "{err}");
        }
    }

    #[test]
    fn timings_summary_rejects_list_only_filters() {
        let err = request(&Read::Timings {
            summary: true,
            source: Some("chat".into()),
            since: None,
            limit: None,
        })
        .unwrap_err();
        assert!(err.contains("--summary"), "{err}");
        let err = request(&Read::Timings {
            summary: true,
            source: None,
            since: None,
            limit: Some(1),
        })
        .unwrap_err();
        assert!(err.contains("--summary"), "{err}");
    }

    #[tokio::test]
    async fn daemon_error_status_is_returned_with_the_body() {
        let (port, _) = stub("404 Not Found", r#"{"error":"not_found"}"#);
        let err = execute(&endpoint(port), &Read::Usage, true)
            .await
            .unwrap_err();
        assert!(err.contains("404"), "{err}");
        assert!(err.contains("not_found"), "{err}");
    }
}
