//! Fixed product routes → Operation → assurance level.
//!
//! Templates are axum `MatchedPath` values, including the `/api/v1` prefix.
//! §3 of the enroll design omits that prefix; the rows are otherwise the same
//! table. Module routes are not listed here: [`decide`] maps them only when
//! axum matched a non-fixed route, or the path sits under a namespace that was
//! actually mounted. Delegation records are 2b (R1); this slice only classifies.

use std::collections::BTreeSet;
use std::sync::Arc;

use agent24_domain::operation::{ModuleOperation, OperationAccess};
use axum::http::Method;

use super::Operation;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssuranceLevel {
    /// Explicit unauthenticated exception. Health is the only one.
    Public,
    /// 日常.
    Everyday,
    /// 提升.
    Elevated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RoutePolicy {
    pub method: &'static str,
    pub template: &'static str,
    pub operation: Operation,
    pub level: AssuranceLevel,
    /// 旧令牌（legacy）模式下的处理。只有 Elevated 行带它，其余为 `None`。
    pub legacy: Option<LegacyElevation>,
}

/// 旧令牌不能证明在场，每条 Elevated 路由必须在登记时写明处理方式
/// （[`elevated`] 的必填参数）。运行时缺省按 `Unavailable` 拒绝。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyElevation {
    /// 拒绝，返回 `elevation_unavailable`（#2353 的五项：旧令牌没有桌面确认通道）。
    Unavailable,
    /// 拒绝，由中间件返回 `forbidden`（原有中间件拒绝）。
    Forbidden,
    /// 放行到处理器，由处理器按原校验顺序拒绝（403、404、409 等）。
    Downstream,
    /// 历史放行（待裁决）。这仅记录历史行为，不代表认可。
    /// 作者 2026-12-28 已裁决：无桌面时改用系统认证确认，落地后统一收口。
    Historical,
    /// 明确保留的豁免：CLI 停机、卸载和 Comm 维护。
    Exempt,
}

impl LegacyElevation {
    /// 是否属于「拒绝」类（含交给处理器拒绝的一类）。
    pub const fn is_denied(self) -> bool {
        matches!(self, Self::Unavailable | Self::Forbidden | Self::Downstream)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RouteDecision {
    Mapped(RoutePolicy),
    /// Mounted module namespace. Level is everyday; 2a does not enforce delegation.
    Module {
        operation: Operation,
        level: AssuranceLevel,
    },
    /// A module that declares `operations`, and the entry this request matched
    /// (COMPONENT-SPEC-v1 甲.6 #8).
    ModuleOperation {
        operation: Operation,
        level: AssuranceLevel,
        declared: DeclaredOperation,
    },
    /// A module that declares `operations`, and a request none of them matches.
    OperationNotDeclared,
    UnknownPath,
    MethodNotAllowed,
}

/// The declared operations of the module that owns a namespace.
#[derive(Clone, Debug)]
pub struct ModuleOperations {
    pub module: String,
    pub namespace: String,
    pub table: Arc<[ModuleOperation]>,
}

/// The declared entry one request matched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeclaredOperation {
    pub module: String,
    pub name: String,
    pub access: OperationAccess,
    pub method: String,
    /// Namespace plus the declared path, e.g. `/api/v1/notes/items/{id}`.
    pub template: String,
    pub summary: Option<String>,
}

const MODULE_LEVEL: AssuranceLevel = AssuranceLevel::Everyday;

/// Public 或 Everyday 行。Elevated 必须走 [`elevated`]；在 const 求值里
/// 用 `row` 写 Elevated 会编译失败。
const fn row(
    method: &'static str,
    template: &'static str,
    operation: Operation,
    level: AssuranceLevel,
) -> RoutePolicy {
    assert!(
        !matches!(level, AssuranceLevel::Elevated),
        "Elevated 行必须用 elevated() 并写明旧令牌处理"
    );
    RoutePolicy {
        method,
        template,
        operation,
        level,
        legacy: None,
    }
}

const fn elevated(
    method: &'static str,
    template: &'static str,
    operation: Operation,
    legacy: LegacyElevation,
) -> RoutePolicy {
    RoutePolicy {
        method,
        template,
        operation,
        level: AssuranceLevel::Elevated,
        legacy: Some(legacy),
    }
}

#[rustfmt::skip]
const POLICIES: &[RoutePolicy] = &[
    row("GET", "/api/v1/health", Operation::HealthRead, AssuranceLevel::Public),
    row("GET", "/api/v1/diagnostics/migration", Operation::DiagnosticRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/diagnostics/migration/snapshots", Operation::DiagnosticRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/diagnostics/migration/space", Operation::DiagnosticRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/components", Operation::ComponentsRead, AssuranceLevel::Everyday),
    row("POST", "/api/v1/components/{id}/report", Operation::ComponentsReport, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/components/{id}/install", Operation::ComponentInstall, LegacyElevation::Historical),
    elevated("POST", "/api/v1/components/{id}/start", Operation::ComponentInstall, LegacyElevation::Historical),
    elevated("POST", "/api/v1/components/{id}/stop", Operation::ComponentInstall, LegacyElevation::Historical),
    // Ensure takes a component id and a lease id, nothing else. It starts only an
    // installed component from its embedded lock; installing stays elevated.
    row("POST", "/api/v1/components/{id}/ensure", Operation::ComponentEnsure, AssuranceLevel::Everyday),
    // D③-S3: re-runs what the daemon does unasked at boot for a server the user
    // already configured in mcp.json (start it, tools/list). Takes only the
    // component id; nothing is installed and no configuration changes.
    row("POST", "/api/v1/components/{id}/discover", Operation::ComponentEnsure, AssuranceLevel::Everyday),
    row("GET", "/api/v1/components/{id}/content", Operation::ComponentsRead, AssuranceLevel::Everyday),
    // Download and cancel accept only a component id and a content id, never a URL.
    // The component's lock fixes the source URL and filename, and writes stay in
    // the component's content directory and its staging directory (.dl). Removal
    // stays on the elevated install operation.
    row("POST", "/api/v1/components/{id}/content/{item}/download", Operation::ComponentContentDownload, AssuranceLevel::Everyday),
    row("POST", "/api/v1/components/{id}/content/{item}/cancel", Operation::ComponentContentDownload, AssuranceLevel::Everyday),
    elevated("DELETE", "/api/v1/components/{id}/content/{item}", Operation::ComponentInstall, LegacyElevation::Historical),
    row("GET", "/api/v1/idoris/status", Operation::IdorisRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/idoris/engines", Operation::IdorisRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/idoris/install", Operation::IdorisLifecycle, LegacyElevation::Historical),
    elevated("POST", "/api/v1/idoris/connect", Operation::IdorisLifecycle, LegacyElevation::Historical),
    elevated("GET", "/api/v1/idoris/omlx/candidates", Operation::IdorisLifecycle, LegacyElevation::Historical),
    elevated("POST", "/api/v1/idoris/start", Operation::IdorisLifecycle, LegacyElevation::Historical),
    elevated("POST", "/api/v1/idoris/stop", Operation::IdorisLifecycle, LegacyElevation::Historical),
    row("GET", "/api/v1/idoris/operations/{id}", Operation::IdorisRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/idoris/operations/{id}/cancel", Operation::IdorisLifecycle, LegacyElevation::Historical),
    row("POST", "/api/v1/idoris/lite-embedding", Operation::IdorisLiteEmbedding, AssuranceLevel::Everyday),
    row("POST", "/api/v1/chat", Operation::ChatCreate, AssuranceLevel::Everyday),
    row("GET", "/api/v1/models", Operation::ModelsRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/models/recommendation", Operation::ModelsRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/models/local", Operation::ModelsRead, AssuranceLevel::Everyday),
    // Elevated: ProductHost writes it directly. A service-mode shell token
    // holds `ModelsAdmin` and must confirm presence. The legacy shared token
    // cannot elevate, so the legacy gate refuses it.
    elevated("PUT", "/api/v1/models/default", Operation::ModelsAdmin, LegacyElevation::Forbidden),
    row("GET", "/api/v1/decide/profile", Operation::ConfigRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/capabilities/creative", Operation::CapabilityMint, LegacyElevation::Downstream),
    elevated("POST", "/api/v1/capabilities/bridge", Operation::CapabilityMint, LegacyElevation::Downstream),
    elevated("POST", "/api/v1/capabilities/{capability_id}/revoke", Operation::CapabilityRevoke, LegacyElevation::Downstream),
    row("GET", "/api/v1/usage", Operation::UsageRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/timings", Operation::UsageRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/timings/summary", Operation::UsageRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/tools", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/module-consents", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/module-consents/export", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("DELETE", "/api/v1/module-consents/modules/{module}", Operation::ConsentRevoke, AssuranceLevel::Everyday),
    row("DELETE", "/api/v1/module-consents/modules/{module}/tools/{tool}", Operation::ConsentRevoke, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/module-consents/modules/{module}/tools/{tool}", Operation::ApprovalDecision, LegacyElevation::Historical),
    // A1 (Loop 4): several tools of one module granted with one confirmation.
    elevated("POST", "/api/v1/module-consents/modules/{module}/tools", Operation::ApprovalDecision, LegacyElevation::Historical),
    row("GET", "/api/v1/module-consents/modules/{module}/tools/{tool}/card", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/tool-overrides", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/standing-grants", Operation::ConfigRead, AssuranceLevel::Everyday),
    elevated("DELETE", "/api/v1/standing-grants/{id}", Operation::GrantManage, LegacyElevation::Unavailable),
    elevated("PUT", "/api/v1/tool-overrides/{pattern}", Operation::OverrideManage, LegacyElevation::Unavailable),
    elevated("DELETE", "/api/v1/tool-overrides/{pattern}", Operation::OverrideManage, LegacyElevation::Unavailable),
    row("GET", "/api/v1/memory/assertions", Operation::MemoryRead, AssuranceLevel::Everyday),
    row("DELETE", "/api/v1/memory/assertions/{id}", Operation::MemoryForget, AssuranceLevel::Everyday),
    row("GET", "/api/v1/memory/settings", Operation::MemoryRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/memory/settings", Operation::MemorySettingsWrite, LegacyElevation::Unavailable),
    row("GET", "/api/v1/approvals", Operation::ApprovalStatusRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/approvals/{id}", Operation::ApprovalStatusRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/approvals/{id}", Operation::ApprovalDecision, LegacyElevation::Historical),
    row("GET", "/api/v1/module-approvals", Operation::ApprovalStatusRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/module-approvals/{id}", Operation::ApprovalStatusRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/module-approvals/{id}", Operation::ApprovalDecision, LegacyElevation::Historical),
    row("GET", "/api/v1/schedules", Operation::ScheduleRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/schedules", Operation::ScheduleManage, LegacyElevation::Historical),
    row("GET", "/api/v1/schedules/{id}", Operation::ScheduleRead, AssuranceLevel::Everyday),
    elevated("PATCH", "/api/v1/schedules/{id}", Operation::ScheduleManage, LegacyElevation::Historical),
    elevated("DELETE", "/api/v1/schedules/{id}", Operation::ScheduleManage, LegacyElevation::Historical),
    elevated("POST", "/api/v1/schedules/{id}/run_now", Operation::ScheduleManage, LegacyElevation::Historical),
    elevated("POST", "/api/v1/schedules/{id}/suspend", Operation::ScheduleManage, LegacyElevation::Historical),
    elevated("POST", "/api/v1/schedules/{id}/resume", Operation::ScheduleManage, LegacyElevation::Historical),
    row("GET", "/api/v1/events", Operation::EventsRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/attached", Operation::ModuleAdmin, LegacyElevation::Historical),
    row("GET", "/api/v1/attached", Operation::ModuleRead, AssuranceLevel::Everyday),
    elevated("DELETE", "/api/v1/attached/{name}", Operation::ModuleAdmin, LegacyElevation::Historical),
    elevated("PATCH", "/api/v1/attached/{name}", Operation::ModuleAdmin, LegacyElevation::Historical),
    row("GET", "/api/v1/os/trusted-teams", Operation::ModuleRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/os/trusted-teams/{team}", Operation::ModuleAdmin, LegacyElevation::Historical),
    elevated("DELETE", "/api/v1/os/trusted-teams/{team}", Operation::ModuleAdmin, LegacyElevation::Historical),
    row("GET", "/api/v1/modules/{name}/read-dir", Operation::ModuleRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/modules/{name}/read-dir", Operation::ModuleAdmin, LegacyElevation::Forbidden),
    elevated("DELETE", "/api/v1/modules/{name}/read-dir", Operation::ModuleAdmin, LegacyElevation::Forbidden),
    row("GET", "/api/v1/os", Operation::ModuleRead, AssuranceLevel::Everyday),
    elevated("PATCH", "/api/v1/os/{name}", Operation::ModuleAdmin, LegacyElevation::Historical),
    elevated("POST", "/api/v1/os/{name}/delegation", Operation::ModuleAdmin, LegacyElevation::Downstream),
    row("GET", "/api/v1/os/{name}/kernel-consent", Operation::ModuleRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/os/{name}/kernel-consent", Operation::ModuleAdmin, LegacyElevation::Downstream),
    row("DELETE", "/api/v1/os/{name}/kernel-consent", Operation::ConsentRevoke, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/os/{name}/stop", Operation::ModuleAdmin, LegacyElevation::Exempt),
    elevated("POST", "/api/v1/os/{name}/adopt", Operation::ModuleAdmin, LegacyElevation::Historical),
    elevated("POST", "/api/v1/os/{name}/bundled-install", Operation::ModuleAdmin, LegacyElevation::Downstream),
    elevated("POST", "/api/v1/os/{name}/commands/{command}", Operation::ModuleAdmin, LegacyElevation::Unavailable),
    elevated("POST", "/api/v1/shutdown", Operation::Shutdown, LegacyElevation::Exempt),
    elevated("PUT", "/api/v1/host/knowledge/bindings/{binding_id}", Operation::KnowledgeHost, LegacyElevation::Downstream),
    elevated("DELETE", "/api/v1/host/knowledge/bindings/{binding_id}", Operation::KnowledgeHost, LegacyElevation::Downstream),
    elevated("PUT", "/api/v1/host/knowledge/bindings/{binding_id}/credential", Operation::KnowledgeHost, LegacyElevation::Downstream),
    elevated("DELETE", "/api/v1/host/knowledge/bindings/{binding_id}/credential", Operation::KnowledgeHost, LegacyElevation::Downstream),
    row("GET", "/api/v1/presence/challenges/next", Operation::PresenceRead, AssuranceLevel::Everyday),
    row("POST", "/api/v1/presence/challenges/{id}", Operation::PresenceDecide, AssuranceLevel::Everyday),
    row("GET", "/api/v1/shutdown", Operation::ConfigRead, AssuranceLevel::Everyday),
    row("POST", "/api/v1/sessions/import", Operation::SessionCreate, AssuranceLevel::Everyday),
    row("POST", "/api/v1/sessions", Operation::SessionCreate, AssuranceLevel::Everyday),
    row("GET", "/api/v1/sessions", Operation::SessionRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/sessions/{id}", Operation::SessionRead, AssuranceLevel::Everyday),
    // Same everyday write as creating a session.
    row("PATCH", "/api/v1/sessions/{id}", Operation::SessionCreate, AssuranceLevel::Everyday),
    row("DELETE", "/api/v1/sessions/{id}", Operation::SessionDelete, AssuranceLevel::Everyday),
    row("POST", "/api/v1/sessions/{id}/messages", Operation::SessionAppend, AssuranceLevel::Everyday),
    row("GET", "/api/v1/sessions/{id}/messages", Operation::SessionRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/sessions/{id}/source-floor", Operation::SessionRead, AssuranceLevel::Everyday),
    row("POST", "/api/v1/runs", Operation::RunCreate, AssuranceLevel::Everyday),
    row("GET", "/api/v1/runs", Operation::RunRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/runs/{id}", Operation::RunRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/runs/{id}/outcome", Operation::RunRead, AssuranceLevel::Everyday),
    row("PUT", "/api/v1/runs/{id}/outcome", Operation::RunOutcomeWrite, AssuranceLevel::Everyday),
    row("GET", "/api/v1/runs/{id}/trajectory", Operation::RunTrajectoryRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/peer/runs", Operation::RunRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/peer/runs/{id}", Operation::RunRead, AssuranceLevel::Everyday),
    row("POST", "/api/v1/runs/{id}/cancel", Operation::RunCancel, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/install", Operation::ComponentInstall, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/identity", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/identity", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/identity/default", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/identity/export", Operation::CommWrite, LegacyElevation::Forbidden),
    elevated("POST", "/api/v1/comm/identity/import", Operation::CommWrite, LegacyElevation::Forbidden),
    elevated("POST", "/api/v1/comm/unlock", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/contact", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/contact", Operation::CommWrite, LegacyElevation::Historical),
    elevated("PATCH", "/api/v1/comm/contact/{name}", Operation::CommWrite, LegacyElevation::Historical),
    elevated("DELETE", "/api/v1/comm/contact/{name}", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/relay", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/comm/relay", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/relay/probe", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/import", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/daemon", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/daemon/start", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/daemon/stop", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/send", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/history", Operation::CommRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/comm/history/conversation", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/inbox/pull", Operation::CommWrite, LegacyElevation::Exempt),
    row("GET", "/api/v1/comm/outbox", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/outbox/{event_id}/retry", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/outbox/clear", Operation::CommWrite, LegacyElevation::Exempt),
    row("GET", "/api/v1/comm/groupchat", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/groupchat", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/groupchat/{group_id}/members", Operation::CommRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/comm/groupchat/{group_id}/invites", Operation::CommRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/comm/groupchat/{group_id}/messages", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/groupchat/{group_id}/messages", Operation::CommWrite, LegacyElevation::Historical),
    row("GET", "/api/v1/comm/groupchat/{group_id}/messages/{logical_id}", Operation::CommRead, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/comm/groupchat/{group_id}/messages/{logical_id}/retry", Operation::CommWrite, LegacyElevation::Historical),
    elevated("POST", "/api/v1/comm/groupchat/invites/{invite_id}/accept", Operation::CommWrite, LegacyElevation::Historical),
    // X11-2f. Read and write are two operations: a shared one would mix
    // Everyday and Elevated, and assurance_level() would return None.
    row("GET", "/api/v1/inbound/allowlist", Operation::InboundRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/inbound/allowlist", Operation::InboundWrite, LegacyElevation::Forbidden),
    row("GET", "/api/v1/inbound/policy", Operation::InboundRead, AssuranceLevel::Everyday),
    elevated("PUT", "/api/v1/inbound/policy", Operation::InboundWrite, LegacyElevation::Forbidden),
    row("GET", "/api/v1/inbound/events", Operation::InboundRead, AssuranceLevel::Everyday),
    // C9-B. Everyday `inbound.ingest`. The component token's route list is
    // [`component_route_permitted`], not "every row with this operation".
    // Without `A24_DEV_TOOL=1` the middleware answers 404.
    row("POST", "/api/v1/inbound/events", Operation::InboundIngest, AssuranceLevel::Everyday),
    // Skill loader SL-3 and SL-4. These rows stay out of
    // creative_route_permitted. Activate is Elevated and is not proxied.
    row("GET", "/api/v1/skills", Operation::SkillsRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/skills/{id}", Operation::SkillsRead, AssuranceLevel::Everyday),
    row("GET", "/api/v1/skills/{id}/trajectory-consent", Operation::SkillsRead, AssuranceLevel::Everyday),
    // Granting the standing consent is Elevated (ARCHITECTURE-v2.0 §10.2).
    // Revoking stays Everyday, so it is the separate consent-revoke operation:
    // one operation at two levels would make assurance_level() return None.
    // The legacy shared token cannot prove presence, so it cannot grant.
    elevated("PUT", "/api/v1/skills/{id}/trajectory-consent", Operation::SkillTrajectoryConsent, LegacyElevation::Unavailable),
    row("DELETE", "/api/v1/skills/{id}/trajectory-consent", Operation::ConsentRevoke, AssuranceLevel::Everyday),
    row("POST", "/api/v1/skills", Operation::SkillsInstall, AssuranceLevel::Everyday),
    row("POST", "/api/v1/skills/scans", Operation::SkillsInstall, AssuranceLevel::Everyday),
    elevated("POST", "/api/v1/skills/{id}/activate", Operation::SkillsActivate, LegacyElevation::Forbidden),
    // Today's briefing. Everyday, like chat and skill install: a shell calls it
    // without elevation. The feed fetch and the Sin90 call happen in the daemon.
    // A kernel route, so the module-delegation check for `/api/v1/sin90/*` does
    // not run here; Sin90 itself refuses the write without the human actor key.
    row("POST", "/api/v1/briefings/generate", Operation::BriefingGenerate, AssuranceLevel::Everyday),
    // Same everyday operation as generate: the shell reads the in-memory stage.
    row("GET", "/api/v1/briefings/progress", Operation::BriefingGenerate, AssuranceLevel::Everyday),
];

pub fn policies() -> &'static [RoutePolicy] {
    POLICIES
}

pub fn assurance_level(operation: Operation) -> Option<AssuranceLevel> {
    if operation == Operation::ModuleRoute {
        return Some(MODULE_LEVEL);
    }
    if operation == Operation::ModuleConfirm {
        return Some(AssuranceLevel::Elevated);
    }
    let mut level = None;
    for policy in POLICIES {
        if policy.operation != operation {
            continue;
        }
        match level {
            None => level = Some(policy.level),
            Some(prev) if prev == policy.level => {}
            Some(_) => return None,
        }
    }
    level
}

/// Table lookup by method and matched template. HEAD uses the GET row.
/// `None` if this method is not on the fixed table (module fallback is [`decide`]).
pub fn required_operation(method: &Method, matched_route_template: &str) -> Option<Operation> {
    find_policy(method, matched_route_template).map(|policy| policy.operation)
}

/// Creative may still call only the route it could call before this mapping.
/// Newly mapped routes stay closed even when their Operation is already on
/// [`Operation::creative_allowlist`] (CORE-2 R5). HEAD is a different request:
/// base answered `HEAD /api/v1/models` with 403, so a live Creative token still
/// stops here after the bearer check.
pub fn creative_route_permitted(method: &Method, template: &str) -> bool {
    method == Method::GET && template == "/api/v1/models"
}

/// Component-runtime tokens may call only this list. A new route mapped to
/// [`Operation::InboundIngest`] is not admitted: this function does not read
/// the catalog. `ModuleRoute` and host-only routes are not on the list.
pub fn component_route_permitted(method: &Method, template: &str) -> bool {
    method == Method::POST && template == "/api/v1/inbound/events"
}

pub fn decide(
    method: &Method,
    matched_template: Option<&str>,
    uri_path: &str,
    module_namespaces: &BTreeSet<String>,
) -> RouteDecision {
    if let Some(template) = matched_template {
        if let Some(policy) = find_policy(method, template) {
            let operation = required_operation(method, template).unwrap_or(policy.operation);
            return RouteDecision::Mapped(RoutePolicy {
                operation,
                ..*policy
            });
        }
        if template_known(template) {
            return RouteDecision::MethodNotAllowed;
        }
        return module_decision();
    }
    if mounted_namespace(uri_path, module_namespaces) {
        return module_decision();
    }
    RouteDecision::UnknownPath
}

/// [`decide`], then the module's declared operations when it has them. A
/// module without a table keeps the open namespace. `/_a24/*` is the kernel's
/// own prefix and stays on the old decision (the proxy refuses it).
pub fn decide_with_operations(
    method: &Method,
    matched_template: Option<&str>,
    uri_path: &str,
    module_namespaces: &BTreeSet<String>,
    operations: Option<&ModuleOperations>,
) -> RouteDecision {
    let decision = decide(method, matched_template, uri_path, module_namespaces);
    let (RouteDecision::Module { .. }, Some(ops)) = (&decision, operations) else {
        return decision;
    };
    let Some(relative) = uri_path
        .strip_prefix(ops.namespace.as_str())
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    else {
        return decision;
    };
    if agent24_domain::operation::is_reserved_path(relative) {
        return decision;
    }
    let Some(op) = agent24_domain::operation::find_operation(&ops.table, method.as_str(), relative)
    else {
        return RouteDecision::OperationNotDeclared;
    };
    let (operation, level) = match op.access() {
        OperationAccess::Confirm => (Operation::ModuleConfirm, AssuranceLevel::Elevated),
        OperationAccess::Read | OperationAccess::Write => (Operation::ModuleRoute, MODULE_LEVEL),
    };
    RouteDecision::ModuleOperation {
        operation,
        level,
        declared: DeclaredOperation {
            module: ops.module.clone(),
            name: op.name().to_owned(),
            access: op.access(),
            method: op.method().to_owned(),
            template: format!("{}{}", ops.namespace, op.path()),
            summary: op.summary().map(str::to_owned),
        },
    }
}

fn module_decision() -> RouteDecision {
    RouteDecision::Module {
        operation: Operation::ModuleRoute,
        level: MODULE_LEVEL,
    }
}

pub(super) fn find_policy(method: &Method, template: &str) -> Option<&'static RoutePolicy> {
    let name = method.as_str();
    POLICIES
        .iter()
        .find(|policy| policy.template == template && policy.method == name)
        .or_else(|| {
            if name == "HEAD" {
                POLICIES
                    .iter()
                    .find(|policy| policy.template == template && policy.method == "GET")
            } else {
                None
            }
        })
}

fn template_known(template: &str) -> bool {
    POLICIES.iter().any(|policy| policy.template == template)
}

fn mounted_namespace(path: &str, namespaces: &BTreeSet<String>) -> bool {
    namespaces.iter().any(|namespace| {
        path.strip_prefix(namespace.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}
