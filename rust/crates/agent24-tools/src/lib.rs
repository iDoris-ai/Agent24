//! Agent24 tool system (C3 scope).
//!
//! `Tool` trait + registry with a fixed dispatch pipeline:
//! normalize → capability whitelist → approval gate → timeout-wrapped execute.
//!
//! The approval gate is a **fail-closed stub** until C4 lands: any tool whose
//! `ToolInfo.requires_approval` is true (`shell_exec`, `fs_write`) is
//! auto-DENIED at dispatch — never silently executed. Only `http_fetch` and
//! `fs_read` run automatically in C3. Callers are expected to audit-log every
//! denial (the agent loop does).

pub mod env_whitelist;
mod local;
mod net;

pub use local::{FsReadTool, FsWriteTool, ShellExecTool};
pub use net::HttpFetchTool;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agent24_domain::tool::{ModuleToolCallError, ModuleToolErrorCode, ModuleToolResult};
use agent24_domain::{EgressDestination, EgressGate, EgressPurpose, EgressRequest, EgressResource};
use agent24_protocol::{Decision, RiskClass, ToolInfo};
use agent24_store::{
    ActorRef, AttemptId, AuditTimestamp, AuthorizationRef, DurationMs, ModuleId,
    ModuleToolAuditEvent, ModuleToolAuditRelation, ModuleToolResultCode, OperationId, ResourceRef,
    RunId, SessionRef, Store, ToolCallId,
};
use agent24_workspace::WorkspaceRunAuthority;
use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

/// Directory opened before the approval gate. Writes use this handle, not a
/// later lookup of the same path name.
#[derive(Clone)]
pub struct PinnedOutsideDir {
    pub(crate) path: std::path::PathBuf,
    pub(crate) dir: std::sync::Arc<cap_std::fs::Dir>,
    pub(crate) dev: u64,
    pub(crate) ino: u64,
}

impl PinnedOutsideDir {
    pub(crate) fn dir(&self) -> &cap_std::fs::Dir {
        &self.dir
    }

    pub(crate) fn dev(&self) -> u64 {
        self.dev
    }

    pub(crate) fn ino(&self) -> u64 {
        self.ino
    }
}

/// Returned, before any approval is asked, for a call the run's source
/// policy is certain to refuse (scene-1 S1). Read by the model, which is to
/// relay it to the user in plain words.
pub const RESTRICTED_SOURCES_DENIAL: &str = "本对话用到了来源受限的资料（例如知识库、命令输出或部分记忆），为防止资料外传，联网、运行命令等会把内容送出本机的工具在本对话里已停用，批准了也不会执行。请如实告诉用户这个原因，不要换别的工具重试，也不要编造结果。";

/// Per-call execution context.
#[derive(Clone)]
pub struct ToolContext {
    run_id: String,
    /// The session the run belongs to (scopes approve_for_session grants)
    session_id: Option<String>,
    /// The schedule that fired this run, when one did. A standing grant minted
    /// here belongs to the SCHEDULE rather than the session (H4): an unattended
    /// automation is the thing the user was consenting to, so revoking or
    /// deleting that automation must take its grants with it.
    schedule_id: Option<String>,
    /// The persisted tool-call row this execution belongs to
    tool_call_id: String,
    workspace: WorkspaceAuthority,
    egress: Option<Arc<dyn EgressGate>>,
    egress_resources: Vec<EgressResource>,
    egress_policy_unavailable: bool,
    authorization_generation: u64,
    confirmed_write_root: Option<std::path::PathBuf>,
    approved_outside_directory: Option<std::sync::Arc<PinnedOutsideDir>>,
    /// Asked again right before the tool runs, after any approval wait.
    execution_guard: Option<Arc<dyn ExecutionGuard>>,
}

/// A last check the host runs right before a tool executes, after any wait
/// for approval, so a context built before the wait cannot carry a stale
/// answer into the call (SL-5: a pinned skill whose source label is gone).
#[async_trait::async_trait]
pub trait ExecutionGuard: Send + Sync {
    /// `Err(reason)` stops the call: it is not executed.
    async fn permit(&self) -> Result<(), String>;
}

/// What the approval gate bound this call to (K1-6a-G §2.3). It travels on
/// the [`ToolInvocation`] the registry mints, never on the `ToolContext`, so
/// a context an adapter kept carries no approval into a later call.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ApprovalBinding {
    /// The gate was not consulted for this call.
    NotAsked,
    /// Approved while the tool's grant had this `authorization_ref`.
    Bound(String),
    /// Approved out of band (durable resume): which grant the human saw is
    /// not known, so the approval cannot be held to one.
    Unbound,
}

#[derive(Clone)]
enum WorkspaceAuthority {
    Legacy,
    Bound(Arc<WorkspaceRunAuthority>),
}

impl ToolContext {
    #[must_use]
    pub fn legacy(
        run_id: impl Into<String>,
        session_id: Option<String>,
        schedule_id: Option<String>,
        tool_call_id: impl Into<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            session_id,
            schedule_id,
            tool_call_id: tool_call_id.into(),
            workspace: WorkspaceAuthority::Legacy,
            egress: None,
            egress_resources: Vec::new(),
            egress_policy_unavailable: false,
            authorization_generation: 0,
            confirmed_write_root: None,
            approved_outside_directory: None,
            execution_guard: None,
        }
    }

    /// Bind the host's current source policy and live authorization checker to this call.
    #[must_use]
    pub fn with_egress_policy(
        mut self,
        gate: Arc<dyn EgressGate>,
        resources: Vec<EgressResource>,
        generation: u64,
    ) -> Self {
        self.egress = Some(gate);
        self.egress_resources = resources;
        self.authorization_generation = generation;
        self
    }

    /// Bind the run's source resources when no live host gate is available.
    /// Restricted resources are then denied at the tool's egress boundary.
    #[must_use]
    pub fn with_egress_resources(mut self, resources: Vec<EgressResource>) -> Self {
        self.egress_resources = resources;
        self
    }

    /// Ask `guard` right before this call executes, every time.
    #[must_use]
    pub fn with_execution_guard(mut self, guard: Arc<dyn ExecutionGuard>) -> Self {
        self.execution_guard = Some(guard);
        self
    }

    /// Mark the source-policy lookup as unavailable. Per-run egress consumers
    /// fail closed when this marker is present, while ordinary runs with no
    /// restricted resources retain their pre-egress behavior.
    #[must_use]
    pub fn with_egress_policy_unavailable(mut self) -> Self {
        self.egress_policy_unavailable = true;
        self
    }

    /// Apply the live egress gate only when this run has restricted or
    /// explicitly authorized source resources. An empty resource set means
    /// this run carries no source material governed by ADR-K1-02 §2.4.
    pub async fn authorize_egress_if_restricted(
        &self,
        purpose: EgressPurpose,
        destination: EgressDestination,
    ) -> Result<(), ToolError> {
        if self.egress_policy_unavailable {
            return Err(ToolError::Denied("outbound policy unavailable".into()));
        }
        if self.egress_resources.is_empty() {
            return Ok(());
        }
        self.authorize_egress(purpose, destination).await
    }

    /// Whether this run carries anything the source policy restricts: a
    /// non-Ordinary source, or a policy that could not be read. A tool whose
    /// destination cannot be bounded (shell_exec) is refused whenever this
    /// holds (scene-1 S1).
    #[must_use]
    pub fn egress_restricted(&self) -> bool {
        self.egress_policy_unavailable || !self.egress_resources.is_empty()
    }

    /// Whether [`Self::authorize_egress_if_restricted`] is certain to refuse
    /// on this context, whatever the purpose and destination: the policy is
    /// unavailable, or the run is restricted and no live gate is bound. With
    /// a gate bound the answer is the gate's, so this is `false` (scene-1 S1).
    #[must_use]
    pub fn egress_certainly_refused(&self) -> bool {
        self.egress_policy_unavailable
            || (!self.egress_resources.is_empty() && self.egress.is_none())
    }

    /// This context without the results `module` itself returned.
    fn without_results_of_module(&self, module: &str) -> Self {
        self.without_results_from(&[&format!("module:{module}")])
    }

    /// This context without the results that came from `origins`, named as
    /// [`ToolResultSource::origin`] names them (`module:{id}`, `tool:{name}`):
    /// the same-source exception (ADR-K1-02 §2.1.1 item 6) for a caller that
    /// sends only back to where those results came from. Their ids are
    /// host-written ([`agent24_store::SourceRef::tool_result`]), in a run and
    /// across a session's turns alike, so a source from anywhere else never
    /// matches.
    #[must_use]
    pub fn without_results_from(&self, origins: &[&str]) -> Self {
        let own: Vec<String> = origins
            .iter()
            .map(|origin| format!("{}{origin}:", agent24_store::TOOL_RESULT_PREFIX))
            .collect();
        let mut ctx = self.clone();
        ctx.egress_resources.retain(|resource| {
            !own.iter()
                .any(|prefix| resource.resource_id.starts_with(prefix))
        });
        ctx
    }

    fn with_egress_gate(mut self, gate: Arc<dyn EgressGate>) -> Self {
        self.egress = Some(gate);
        self
    }

    /// A missing policy service or destination is denied. Call immediately before network I/O.
    pub async fn authorize_egress(
        &self,
        purpose: EgressPurpose,
        destination: EgressDestination,
    ) -> Result<(), ToolError> {
        let gate = self
            .egress
            .as_ref()
            .ok_or_else(|| ToolError::Denied("outbound policy unavailable".into()))?;
        let request = EgressRequest::remote(
            self.egress_resources.clone(),
            purpose,
            destination,
            self.authorization_generation,
        );
        request
            .authorize(gate.as_ref())
            .await
            .map_err(|_| ToolError::Denied("outbound request denied".into()))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn workspace_bound(
        run_id: impl Into<String>,
        session_id: Option<String>,
        schedule_id: Option<String>,
        tool_call_id: impl Into<String>,
        authority: Arc<WorkspaceRunAuthority>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            session_id,
            schedule_id,
            tool_call_id: tool_call_id.into(),
            workspace: WorkspaceAuthority::Bound(authority),
            egress: None,
            egress_resources: Vec::new(),
            egress_policy_unavailable: false,
            authorization_generation: 0,
            confirmed_write_root: None,
            approved_outside_directory: None,
            execution_guard: None,
        }
    }

    #[must_use]
    pub fn with_confirmed_write_root(mut self, root: std::path::PathBuf) -> Self {
        self.confirmed_write_root = Some(root);
        self
    }

    #[must_use]
    pub fn confirmed_write_root(&self) -> Option<&std::path::Path> {
        self.confirmed_write_root.as_deref()
    }

    #[must_use]
    pub fn with_approved_outside_directory(
        mut self,
        directory: std::sync::Arc<PinnedOutsideDir>,
    ) -> Self {
        self.approved_outside_directory = Some(directory);
        self
    }

    #[must_use]
    pub fn approved_outside_directory(&self) -> Option<&std::path::Path> {
        self.approved_outside_directory
            .as_ref()
            .map(|pin| pin.path.as_path())
    }

    pub(crate) fn pinned_outside_directory(&self) -> Option<&std::sync::Arc<PinnedOutsideDir>> {
        self.approved_outside_directory.as_ref()
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    #[must_use]
    pub fn schedule_id(&self) -> Option<&str> {
        self.schedule_id.as_deref()
    }

    #[must_use]
    pub fn tool_call_id(&self) -> &str {
        &self.tool_call_id
    }

    #[doc(hidden)]
    #[must_use]
    pub fn workspace_authority(&self) -> Option<&Arc<WorkspaceRunAuthority>> {
        match &self.workspace {
            WorkspaceAuthority::Legacy => None,
            WorkspaceAuthority::Bound(authority) => Some(authority),
        }
    }

    /// Derive a child call context while preserving workspace authority.
    #[must_use]
    pub fn derived(
        &self,
        session_id: Option<String>,
        schedule_id: Option<String>,
        tool_call_id: impl Into<String>,
    ) -> Self {
        Self {
            run_id: self.run_id.clone(),
            session_id,
            schedule_id,
            tool_call_id: tool_call_id.into(),
            workspace: self.workspace.clone(),
            egress: self.egress.clone(),
            egress_resources: self.egress_resources.clone(),
            egress_policy_unavailable: self.egress_policy_unavailable,
            authorization_generation: self.authorization_generation,
            confirmed_write_root: self.confirmed_write_root.clone(),
            approved_outside_directory: self.approved_outside_directory.clone(),
            execution_guard: self.execution_guard.clone(),
        }
    }
}

fn fresh_attempt_id() -> Result<AttemptId, ToolError> {
    static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| ToolError::Failed("could not create invocation identity".into()))?
        .as_nanos();
    AttemptId::new(format!(
        "attempt-{}-{nanos}-{}",
        std::process::id(),
        NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed)
    ))
    .map_err(|_| ToolError::Failed("could not create invocation identity".into()))
}

#[derive(Clone)]
struct ModuleToolOwnerToken(Arc<()>);

impl ModuleToolOwnerToken {
    fn new() -> Self {
        Self(Arc::new(()))
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InvocationLifecycle {
    Fresh,
    Active,
    Interrupted,
    Completed,
    Settled,
}

struct InvocationState {
    lifecycle: InvocationLifecycle,
    relation: Option<ModuleToolAuditRelation>,
}

struct ModuleInvocationCapability {
    owner_token: ModuleToolOwnerToken,
    attempt_id: AttemptId,
    state: std::sync::Mutex<InvocationState>,
}

struct InvocationExecutionGuard {
    capability: Arc<ModuleInvocationCapability>,
    completed: bool,
}

impl InvocationExecutionGuard {
    fn mark_completed(&mut self) {
        self.completed = true;
        if let Ok(mut state) = self.capability.state.lock() {
            state.lifecycle = InvocationLifecycle::Completed;
        }
    }
}

impl Drop for InvocationExecutionGuard {
    fn drop(&mut self) {
        if !self.completed {
            match self.capability.state.lock() {
                Ok(mut state) if state.lifecycle == InvocationLifecycle::Active => {
                    state.lifecycle = InvocationLifecycle::Interrupted;
                }
                _ => {}
            }
        }
    }
}

impl ModuleInvocationCapability {
    fn claim_for_execution(self: &Arc<Self>) -> Result<InvocationExecutionGuard, ToolError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| unknown_module_outcome("result_unknown"))?;
        if state.lifecycle != InvocationLifecycle::Fresh {
            return Err(unknown_module_outcome("result_unknown"));
        }
        state.lifecycle = InvocationLifecycle::Active;
        Ok(InvocationExecutionGuard {
            capability: Arc::clone(self),
            completed: false,
        })
    }
}

/// Opaque invocation-only settlement authority. Authorization adapters receive
/// only `ToolContext`, so cloning it cannot copy this capability.
pub struct ToolInvocation {
    module: Option<Arc<ModuleInvocationCapability>>,
    approval: ApprovalBinding,
    /// D③-S2: the definition fingerprint the decision to run this call was
    /// made on (the gate's, an override's, or a durable approval's). `None`
    /// when the registry did not record one.
    decided_definition: Option<String>,
}

impl ToolInvocation {
    fn unbound() -> Self {
        Self {
            module: None,
            approval: ApprovalBinding::NotAsked,
            decided_definition: None,
        }
    }

    /// The definition fingerprint this call was approved or allowed under,
    /// when the registry recorded one. A tool whose definition can change
    /// while the call waits compares it with its definition right before it
    /// runs, and refuses on a difference.
    #[must_use]
    pub fn decided_definition(&self) -> Option<&str> {
        self.decided_definition.as_deref()
    }

    fn module(owner_token: ModuleToolOwnerToken) -> Result<Self, ToolError> {
        Ok(Self {
            approval: ApprovalBinding::NotAsked,
            decided_definition: None,
            module: Some(Arc::new(ModuleInvocationCapability {
                owner_token,
                attempt_id: fresh_attempt_id()?,
                state: std::sync::Mutex::new(InvocationState {
                    lifecycle: InvocationLifecycle::Fresh,
                    relation: None,
                }),
            })),
        })
    }
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolContext")
            .field("run_id", &self.run_id)
            .field("session_id", &self.session_id)
            .field("schedule_id", &self.schedule_id)
            .field("tool_call_id", &self.tool_call_id)
            .field("egress_bound", &self.egress.is_some())
            .field(
                "workspace",
                &match self.workspace {
                    WorkspaceAuthority::Legacy => "legacy",
                    WorkspaceAuthority::Bound(_) => "bound",
                },
            )
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Bad input / unknown tool — the model gets the message and may retry
    #[error("invalid: {0}")]
    Invalid(String),
    /// Blocked by policy (capability whitelist or approval gate) — fail-closed
    #[error("denied: {0}")]
    Denied(String),
    /// The tool ran and failed
    #[error("failed: {0}")]
    Failed(String),
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    #[error("cancelled")]
    Cancelled,
    /// The approval gate decided the whole run must stop (user chose abort)
    #[error("run aborted: {0}")]
    AbortRun(String),
    /// The approval was given under a grant that is no longer current, or
    /// names none (K1-6a-G §2.3). `dispatch` asks again; from
    /// `execute_preapproved` the caller must ask again through `dispatch`.
    #[error(
        "the approval no longer matches the current grant; call the tool again to be asked anew"
    )]
    ApprovalStale,
    #[error("scheduled send needs confirmation")]
    DraftRequired(Option<String>),
}

/// How many times `dispatch` asks for one call whose grant keeps changing
/// between approval and dispatch before it gives up.
const MAX_APPROVAL_ROUNDS: usize = 3;

/// What the approval gate says about one requires-approval dispatch.
pub enum GateDecision {
    Allow,
    Deny(String),
    /// Deny this call AND cancel the whole run
    AbortRun(String),
}

/// The policy hook consulted for every `requires_approval` tool. C3 ships the
/// fail-closed [`DenyAllGate`]; C4 installs an interactive broker-backed gate.
#[async_trait]
pub trait ApprovalGate: Send + Sync {
    /// `standing_target` is this call's value for the tool's declared target
    /// argument, when it has one and the call filled it — the only thing a
    /// target-scoped standing grant (H4) may ever be bound to. `None` means no
    /// such grant can be offered for this call.
    async fn check(
        &self,
        info: &ToolInfo,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        standing_target: Option<&str>,
        cancel: &CancellationToken,
    ) -> GateDecision;

    /// H8 plan-mode approval. A submitted plan unlocks the full tool set for the
    /// rest of the run, so this ALWAYS asks a human — there is deliberately no
    /// auto-approval path (unlike [`check`], which a Guardian may fast-path).
    /// Default is fail-closed: with no interactive channel installed a plan can
    /// never proceed, exactly as `DenyAllGate` denies every gated tool.
    async fn check_plan(
        &self,
        _run_id: &str,
        _session_id: Option<&str>,
        _tool_call_id: &str,
        _summary: String,
        _payload: Map<String, Value>,
        _cancel: &CancellationToken,
    ) -> GateDecision {
        GateDecision::Deny(
            "plan mode requires an interactive approval channel (fail-closed)".to_owned(),
        )
    }

    /// Re-apply only the grant side-effect of a durable approval after restart.
    /// The one approved call is executed separately by `execute_preapproved`.
    async fn settle_resumed(
        &self,
        _approval_id: &str,
        _decision: &Decision,
        _info: &ToolInfo,
        _ctx: &ToolContext,
        _standing_target: Option<&str>,
    ) {
    }
}

/// A user's local adjustment of a tool's declared [`RiskClass`] (H2).
///
/// **Inviolable rule: this is USER-LOCAL and is never written by a module,
/// persona, or MCP server.** A package may *declare* what tools it wants; only
/// the person who owns the machine decides how far to trust them. If an
/// installer could write here, a marketplace entry would ship its own
/// exemption, and the conservative default for third-party code would be
/// worth nothing. Module tool risk is also host-computed and may be tightened,
/// but never relaxed below its configured class, so L-APPR-5 cannot be skipped.
pub trait RiskOverrides: Send + Sync {
    /// The user's class for `tool_name`, or `None` to keep the declared one.
    ///
    /// `definition_fingerprint` is the tool's [`Tool::definition_fingerprint`]
    /// (D③-S1). For a tool that has one, a rule applies only if the user
    /// confirmed it for this tool at this fingerprint; a rule that matches
    /// the name alone must answer `None`.
    fn resolve(&self, tool_name: &str, definition_fingerprint: Option<&str>) -> Option<RiskClass>;
}

/// Fail-closed default: everything needing approval is denied.
pub struct DenyAllGate;

#[async_trait]
impl ApprovalGate for DenyAllGate {
    async fn check(
        &self,
        info: &ToolInfo,
        _ctx: &ToolContext,
        _input: &Map<String, Value>,
        _standing_target: Option<&str>,
        _cancel: &CancellationToken,
    ) -> GateDecision {
        GateDecision::Deny(format!(
            "tool {} requires approval and no approval channel is installed (fail-closed)",
            info.name
        ))
    }
}

/// Where a tool's result came from and how the host classifies it
/// (K1-6b.5f, ADR-K1-02 §2.1). Decided by the host's code for each kind of
/// tool, so an MCP server or a module process cannot change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultSource {
    /// `module:{id}` for a module tool, `tool:{name}` otherwise.
    pub origin: String,
    pub classification: agent24_store::SourceClassification,
}

impl ToolResultSource {
    #[must_use]
    pub fn ordinary(tool: &str) -> Self {
        Self {
            origin: format!("tool:{tool}"),
            classification: agent24_store::SourceClassification::Ordinary,
        }
    }

    #[must_use]
    pub fn unknown(tool: &str) -> Self {
        Self {
            origin: format!("tool:{tool}"),
            classification: agent24_store::SourceClassification::Unknown,
        }
    }
}

/// One callable tool. `parameters` is the JSON Schema advertised to the model;
/// `call` returns the string handed back as the tool result message.
#[async_trait]
pub trait Tool: Send + Sync {
    fn info(&self) -> ToolInfo;

    fn external_effect(&self) -> bool {
        false
    }

    /// How the host classifies what this tool returns (David 2026-10-26):
    /// Unknown unless the host can trace it, which only the builtin file
    /// read, public fetch and receipt-only tools override.
    fn result_source(&self) -> ToolResultSource {
        ToolResultSource::unknown(&self.info().name)
    }

    /// Whether this tool always needs a registry-bound egress gate, regardless
    /// of per-run source provenance. Source-aware tools enforce the gate at
    /// their actual boundary using `ToolContext::authorize_egress_if_restricted`.
    fn requires_outbound_policy(&self) -> bool {
        true
    }

    async fn advertisable(&self) -> bool {
        true
    }

    /// Whether this call is certain to be refused by the run's source policy
    /// at the tool's own egress boundary (scene-1 S1). `ctx` is the context
    /// the call would run with, the registry's live gate already bound.
    /// The registry neither advertises such a tool nor asks the user to
    /// approve it. This is a prediction only: the check inside `call` stays
    /// and remains the boundary. Default `false` (the tool sends nothing out).
    fn refused_by_sources(&self, _ctx: &ToolContext) -> bool {
        false
    }

    /// JSON Schema for the input object
    fn parameters(&self) -> Value;

    /// The input field naming *where this call sends things* — the channel
    /// address, the recipient, the repository. `None` (the default) means the
    /// tool is not eligible for a target-scoped standing grant (H4) at all.
    ///
    /// Declared rather than guessed. A heuristic over parameter names would
    /// eventually bind a grant to the wrong field, and the failure mode of that
    /// mistake is a standing authorisation the user never meant to give.
    fn target_arg(&self) -> Option<String> {
        None
    }

    /// A digest of everything that defines this tool for the person who
    /// authorises it (D③-S1), for a tool whose definition is supplied from
    /// outside and can change between starts. A standing grant, a risk
    /// override and a parked approval given to such a tool hold only while
    /// this stays the same. `None` (the default) for tools the host defines:
    /// their authorisations are matched as they always were.
    fn definition_fingerprint(&self) -> Option<String> {
        None
    }

    /// Whether only a run that names a Knowledge binding is offered this tool
    /// (KB-HOST-01 PR-D). Declared, like [`Tool::target_arg`]: the registry
    /// leaves such a tool out of every advert set for a run without a binding.
    /// Not advertising it is not the refusal; a call that comes anyway is
    /// refused by the tool itself.
    fn needs_knowledge_binding(&self) -> bool {
        false
    }

    /// Per-tool execution budget, enforced by the registry
    fn timeout(&self) -> Duration {
        Duration::from_secs(30)
    }

    fn isolates_cancellation(&self) -> bool {
        false
    }

    async fn call(
        &self,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError>;

    /// Prepare invocation-only state. Defaults preserve custom Tool source
    /// compatibility and carry no module settlement authority.
    #[doc(hidden)]
    fn prepare_invocation(&self, _ctx: &ToolContext) -> Result<ToolInvocation, ToolError> {
        Ok(ToolInvocation::unbound())
    }

    /// Registry call path for tools that need settlement state kept separate
    /// from the reusable context visible to external adapters.
    #[doc(hidden)]
    async fn call_with_invocation(
        &self,
        ctx: &ToolContext,
        _invocation: &ToolInvocation,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        self.call(ctx, input, cancel).await
    }

    /// Before an approval card is shown: refuse (and audit) a call that could
    /// never run, rather than ask a human for nothing, and name the grant the
    /// approval will be bound to. Ordinary tools have none: `Ok(None)`.
    async fn approval_binding(
        &self,
        _ctx: &ToolContext,
        _cancel: &CancellationToken,
    ) -> Result<Option<String>, ToolError> {
        Ok(None)
    }

    /// Record a kernel-side refusal that happens before `call` (for example,
    /// a capability or approval-gate denial). Ordinary tools have no module
    /// audit stream, so their default is a no-op.
    async fn audit_denied(&self, _ctx: &ToolContext) -> Result<(), ToolError> {
        Ok(())
    }

    /// Preserve a typed terminal if a cancellation grace period expires and
    /// the call future must finally be dropped.
    async fn audit_interrupted(
        &self,
        _ctx: &ToolContext,
    ) -> std::result::Result<Option<Result<String, ToolError>>, ToolError> {
        Ok(None)
    }

    #[doc(hidden)]
    async fn audit_interrupted_with_invocation(
        &self,
        ctx: &ToolContext,
        _invocation: &ToolInvocation,
    ) -> std::result::Result<Option<Result<String, ToolError>>, ToolError> {
        self.audit_interrupted(ctx).await
    }
}

#[derive(serde::Serialize)]
pub struct ModuleToolContext {
    pub run_id: String,
    pub session_id: Option<String>,
    pub tool_call_id: String,
    pub module_id: String,
    pub operation: String,
    pub authorized_resources: Vec<String>,
    pub authorization_ref: String,
    /// The package the grant was given for (K1-6a-G §2.2), for the runtime
    /// to hold the run it sends to against. Never sent to the module.
    #[serde(skip)]
    pub expected_artifact: Option<String>,
    /// The run the grant was last checked under (K1-6a-G §2.5.1), for the
    /// runtime to send to no other. Never sent to the module.
    #[serde(skip)]
    pub run: Option<ModuleRun>,
}

/// One run of a module, as a runtime knows it: the same run only while it
/// is the same allocation, which this handle keeps alive.
#[derive(Clone)]
pub struct ModuleRun(Arc<dyn std::any::Any + Send + Sync>);

impl ModuleRun {
    pub fn new<T: std::any::Any + Send + Sync>(run: Arc<T>) -> Self {
        Self(run)
    }

    /// Whether this is `run`.
    #[must_use]
    pub fn is<T: std::any::Any + Send + Sync>(&self, run: &Arc<T>) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(run))
    }
}

#[async_trait]
pub trait ModuleToolAuthorization: Send + Sync {
    async fn authorize(
        &self,
        module: &str,
        operation: &str,
        ctx: &ToolContext,
    ) -> Result<ModuleToolGrantContext, ModuleToolCallError>;

    async fn has_current_consent(&self, _module: &str, _operation: &str) -> bool {
        false
    }

    /// Every committed grant, refusal and revocation (K1-6a-G §2.5), taken
    /// BEFORE [`Self::authorize`] so nothing between the two is missed.
    /// `None`: no feed, and an in-flight call is bounded only by
    /// [`ModuleToolGrantContext::valid_for`] and the check after it returns.
    fn consent_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<agent24_store::ModuleConsentChange>> {
        None
    }

    /// Whether `authorization_ref` is still the current grant for this tool:
    /// a full lookup, not only revocation. Any failure is `false`.
    async fn still_current(
        &self,
        module: &str,
        operation: &str,
        ctx: &ToolContext,
        authorization_ref: &str,
    ) -> bool {
        matches!(
            self.authorize(module, operation, ctx).await,
            Ok(grant) if grant.authorization_ref == authorization_ref
        )
    }
}

#[derive(Debug, Clone)]
pub struct ModuleToolGrantContext {
    pub authorized_resources: Vec<String>,
    pub authorization_ref: String,
    pub per_call_approval: bool,
    /// How long the grant stays valid from the moment it was looked up, by
    /// the authorization's own clock (K1-6a-G §2.5: a call ends at
    /// `min(timeout, expires_at)`). `None`: no expiry known.
    pub valid_for: Option<Duration>,
    /// The artifact identity the grant was given for (K1-6a-G §2.2): the
    /// runtime sends the call only to a run of that same package.
    pub artifact: Option<String>,
}

/// What can end a grant while a call runs (K1-6a-G §2.5): its expiry, and
/// any change to this tool's consent that makes its reference no longer
/// current.
struct GrantWatch {
    changes: Option<tokio::sync::broadcast::Receiver<agent24_store::ModuleConsentChange>>,
    deadline: Option<tokio::time::Instant>,
    /// A change was taken from `changes` and the grant not yet re-read: set
    /// before the re-read, cleared only once it says current, so a wait
    /// dropped midway leaves it for the next.
    recheck: bool,
}

impl GrantWatch {
    fn new(
        changes: Option<tokio::sync::broadcast::Receiver<agent24_store::ModuleConsentChange>>,
        valid_for: Option<Duration>,
        looked_up: tokio::time::Instant,
    ) -> Self {
        Self {
            changes,
            // Too far off to represent: no deadline, the grant is still
            // re-checked on every change and after the call returns.
            deadline: valid_for.and_then(|valid_for| looked_up.checked_add(valid_for)),
            recheck: false,
        }
    }
}
pub struct DenyModuleToolAuthorization;

/// Whether a grant's resource set may go to the module as it is (resource
/// contract §2.1): at most [`agent24_store::MAX_GRANT_RESOURCES`] elements,
/// each one [`agent24_store::is_resource_element`].
fn dispatchable_resources(resources: &[String]) -> bool {
    resources.len() <= agent24_store::MAX_GRANT_RESOURCES
        && resources
            .iter()
            .all(|element| agent24_store::is_resource_element(element))
}

fn permission_denied() -> ModuleToolCallError {
    ModuleToolCallError::Module {
        code: ModuleToolErrorCode::PermissionDenied,
        retryable: false,
        details: None,
        unknown_code: None,
    }
}

#[async_trait]
impl ModuleToolAuthorization for DenyModuleToolAuthorization {
    async fn authorize(
        &self,
        _: &str,
        _: &str,
        _: &ToolContext,
    ) -> Result<ModuleToolGrantContext, ModuleToolCallError> {
        Err(permission_denied())
    }

    async fn has_current_consent(&self, _: &str, _: &str) -> bool {
        false
    }
}

#[async_trait]
pub trait ModuleToolRuntime: Send + Sync {
    /// Whether checking availability can start a previously dormant process.
    fn needs_activation(&self, _module: &str) -> bool {
        false
    }

    /// `module`'s run now, which a call is then bound to (K1-6a-G §2.5.1);
    /// `None`: no run, or a runtime that binds none.
    fn current_run(&self, _module: &str) -> Option<ModuleRun> {
        None
    }
    async fn check_available(
        &self,
        module: &str,
        operation: &str,
    ) -> Result<(), ModuleToolCallError>;
    async fn invoke(
        &self,
        context: ModuleToolContext,
        arguments: Map<String, Value>,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<ModuleToolResult, ModuleToolCallError>;
}

pub struct ModuleTool {
    owner_token: ModuleToolOwnerToken,
    module: String,
    operation: String,
    name: String,
    description: String,
    schema: Value,
    timeout: Duration,
    inline_wait: Duration,
    risk: RiskClass,
    advert_view: Arc<dyn agent24_domain::tool::ModuleToolAdvertView>,
    authorization: Arc<dyn ModuleToolAuthorization>,
    runtime: Arc<dyn ModuleToolRuntime>,
    audit_store: Store,
    audit_actor: String,
    /// Whether the manifest says this operation may act or send outside the
    /// device. Only ever withholds the same-source exception, so a module
    /// that misstates it gains nothing it did not already hold. True until
    /// the host says otherwise.
    declared_outbound: bool,
    external_effect: bool,
}

impl ModuleTool {
    fn audit_relation(
        &self,
        ctx: &ToolContext,
        authorization_ref: &str,
        resource_ref: Option<&str>,
        attempt_id: &AttemptId,
    ) -> Result<ModuleToolAuditRelation, ToolError> {
        Ok(ModuleToolAuditRelation {
            attempt_id: Some(attempt_id.clone()),
            actor: ActorRef::new(self.audit_actor.clone()).map_err(|_| audit_unavailable())?,
            run_id: RunId::new(ctx.run_id()).map_err(|_| audit_unavailable())?,
            session_ref: ctx
                .session_id()
                .map(SessionRef::new)
                .transpose()
                .map_err(|_| audit_unavailable())?,
            tool_call_id: ToolCallId::new(ctx.tool_call_id()).map_err(|_| audit_unavailable())?,
            module_id: ModuleId::new(self.module.clone()).map_err(|_| audit_unavailable())?,
            operation_id: OperationId::new(self.operation.clone())
                .map_err(|_| audit_unavailable())?,
            authorization_ref: AuthorizationRef::new(authorization_ref)
                .map_err(|_| audit_unavailable())?,
            resource_ref: resource_ref
                .map(ResourceRef::new)
                .transpose()
                .map_err(|_| audit_unavailable())?,
        })
    }

    /// Resolves once the grant behind `authorization_ref` has ended: its
    /// deadline passed, or a change to this tool's consent (this operation,
    /// or the whole module) after which
    /// [`ModuleToolAuthorization::still_current`] says no. A receiver that
    /// lagged re-checks as if a change had arrived; a closed one is
    /// dropped and only the deadline remains. With neither, it never
    /// resolves. A re-check left unfinished by an earlier wait comes first.
    async fn grant_ended(
        &self,
        watch: &mut GrantWatch,
        ctx: &ToolContext,
        authorization_ref: &str,
    ) {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            if watch.recheck {
                if !self.recheck(watch, ctx, authorization_ref).await {
                    return;
                }
                continue;
            }
            let deadline = watch.deadline;
            let received = tokio::select! {
                () = until(deadline) => return,
                received = async {
                    match watch.changes.as_mut() {
                        Some(changes) => changes.recv().await,
                        None => std::future::pending().await,
                    }
                } => received,
            };
            match received {
                Ok(change) if !self.concerns(&change) => {}
                Ok(_) | Err(RecvError::Lagged(_)) => watch.recheck = true,
                Err(RecvError::Closed) => watch.changes = None,
            }
        }
    }

    /// Right before dispatch: whether the grant still holds, settling every
    /// change already delivered (K1-6a-G §2.5) without waiting for more.
    async fn grant_holds(
        &self,
        watch: &mut GrantWatch,
        ctx: &ToolContext,
        authorization_ref: &str,
    ) -> bool {
        use tokio::sync::broadcast::error::TryRecvError;
        loop {
            if watch
                .deadline
                .is_some_and(|deadline| deadline <= tokio::time::Instant::now())
            {
                return false;
            }
            while let Some(changes) = watch.changes.as_mut() {
                match changes.try_recv() {
                    Ok(change) if !self.concerns(&change) => {}
                    Ok(_) | Err(TryRecvError::Lagged(_)) => watch.recheck = true,
                    Err(TryRecvError::Closed) => watch.changes = None,
                    Err(TryRecvError::Empty) => break,
                }
            }
            // A re-check that says current may have let more arrive meanwhile.
            if !watch.recheck {
                return true;
            }
            if !self.recheck(watch, ctx, authorization_ref).await {
                return false;
            }
        }
    }

    /// Re-reads the grant, but no later than its deadline; clears
    /// `watch.recheck` only when the grant is still current.
    async fn recheck(
        &self,
        watch: &mut GrantWatch,
        ctx: &ToolContext,
        authorization_ref: &str,
    ) -> bool {
        let current = tokio::select! {
            biased;
            () = until(watch.deadline) => false,
            current = self.authorization.still_current(&self.module, &self.operation, ctx, authorization_ref) => current,
        };
        watch.recheck &= !current;
        current
    }

    /// Whether `change` is to this tool: this operation, or the whole module.
    fn concerns(&self, change: &agent24_store::ModuleConsentChange) -> bool {
        change.module == self.module && change.op.as_deref().is_none_or(|op| op == self.operation)
    }

    async fn audit_refusal(&self, ctx: &ToolContext) -> Result<(), ToolError> {
        let authorization_ref = self
            .authorization
            .authorize(&self.module, &self.operation, ctx)
            .await
            .as_ref()
            .map_or_else(denied_authorization_ref, |grant| {
                grant.authorization_ref.clone()
            });
        self.audit_refusal_as(ctx, &authorization_ref).await
    }

    async fn audit_refusal_as(
        &self,
        ctx: &ToolContext,
        authorization_ref: &str,
    ) -> Result<(), ToolError> {
        let invocation = ToolInvocation::module(self.owner_token.clone())?;
        let capability = invocation.module.as_ref().ok_or_else(audit_unavailable)?;
        let relation = self.audit_relation(ctx, authorization_ref, None, &capability.attempt_id)?;
        self.append_audit(&ModuleToolAuditEvent::PreDispatch(relation.clone()))
            .await?;
        self.finish_audit(
            &relation,
            ModuleToolResultCode::Denied,
            std::time::Instant::now(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)] // Mirrors the module advert plus the two host adapters.
    pub fn new(
        module: impl Into<String>,
        operation: impl Into<String>,
        description: impl Into<String>,
        schema: Value,
        timeout: Duration,
        inline_wait: Duration,
        risk: RiskClass,
        advert_view: Arc<dyn agent24_domain::tool::ModuleToolAdvertView>,
        authorization: Arc<dyn ModuleToolAuthorization>,
        runtime: Arc<dyn ModuleToolRuntime>,
        audit_store: Store,
        audit_actor: impl Into<String>,
    ) -> Result<Self, &'static str> {
        if inline_wait >= timeout {
            return Err("inline_wait must be shorter than timeout");
        }
        let module = module.into();
        let operation = operation.into();
        Ok(Self {
            owner_token: ModuleToolOwnerToken::new(),
            name: format!("{module}.{operation}"),
            module,
            operation,
            description: description.into(),
            schema,
            timeout,
            inline_wait,
            risk,
            advert_view,
            authorization,
            runtime,
            audit_store,
            audit_actor: audit_actor.into(),
            declared_outbound: true,
            external_effect: false,
        })
    }

    #[must_use]
    pub fn with_external_effect(mut self, external: bool) -> Self {
        self.external_effect = external;
        self
    }

    /// Record what the manifest declares (K1-6b.5f): `false` only for an
    /// operation declared neither `external` nor able to send output off the
    /// device, which may then receive back what this module returned.
    #[must_use]
    pub fn with_declared_outbound(mut self, outbound: bool) -> Self {
        self.declared_outbound = outbound;
        self
    }

    /// What [`Self::with_declared_outbound`] recorded; `true` unless the host
    /// said otherwise.
    #[must_use]
    pub fn declared_outbound(&self) -> bool {
        self.declared_outbound
    }
}

#[async_trait]
impl Tool for ModuleTool {
    fn external_effect(&self) -> bool {
        self.external_effect
    }

    fn result_source(&self) -> ToolResultSource {
        ToolResultSource {
            origin: format!("module:{}", self.module),
            classification: agent24_store::SourceClassification::Unknown,
        }
    }

    fn requires_outbound_policy(&self) -> bool {
        // Enforced dynamically at invocation time via
        // `ToolContext::authorize_egress_if_restricted`.
        false
    }

    fn refused_by_sources(&self, ctx: &ToolContext) -> bool {
        let egress = if self.declared_outbound {
            ctx.clone()
        } else {
            ctx.without_results_of_module(&self.module)
        };
        egress.egress_certainly_refused()
    }

    async fn advertisable(&self) -> bool {
        self.advert_view.module_ready(&self.module).await
            && self
                .advert_view
                .operation_available(&self.module, &self.operation)
                .await
            && self
                .advert_view
                .has_current_consent(&self.module, &self.operation)
                .await
            && self
                .advert_view
                .outbound_gate_ready(&self.module, &self.operation)
                .await
    }

    fn info(&self) -> ToolInfo {
        ToolInfo::new(
            self.name.clone(),
            "module",
            self.description.clone(),
            self.risk,
        )
    }
    fn parameters(&self) -> Value {
        self.schema.clone()
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn isolates_cancellation(&self) -> bool {
        true
    }

    async fn audit_denied(&self, ctx: &ToolContext) -> Result<(), ToolError> {
        self.audit_refusal(ctx).await
    }

    async fn approval_binding(
        &self,
        ctx: &ToolContext,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, ToolError> {
        // #1130 L3: the grant is settled before any card, so a call that
        // `call_with_invocation` would refuse is refused here, with the same
        // audit and the same error. Only the lookup is cancellable and
        // bounded; a refusal's audit is always written whole.
        let lookup = self
            .authorization
            .authorize(&self.module, &self.operation, ctx);
        let authorized = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ToolError::Cancelled),
            looked_up = tokio::time::timeout(self.timeout, lookup) => {
                looked_up.map_err(|_| ToolError::Timeout(self.timeout))?
            }
        };
        match authorized {
            // A resource set the dispatch would refuse (§4 case 10) shows no
            // card either.
            Ok(grant) if !dispatchable_resources(&grant.authorized_resources) => {
                self.audit_refusal_as(ctx, &grant.authorization_ref).await?;
                Err(ToolError::Failed(module_error_json(permission_denied())))
            }
            Ok(grant) => Ok(Some(grant.authorization_ref)),
            Err(error) => {
                self.audit_refusal_as(ctx, &denied_authorization_ref(&error))
                    .await?;
                Err(ToolError::Failed(module_error_json(error)))
            }
        }
    }

    async fn audit_interrupted(
        &self,
        _ctx: &ToolContext,
    ) -> std::result::Result<Option<Result<String, ToolError>>, ToolError> {
        // Settlement without the exact registry-owned capability is never
        // allowed to query prior attempts.
        Ok(Some(Err(unknown_module_outcome("result_unknown"))))
    }

    fn prepare_invocation(&self, _ctx: &ToolContext) -> Result<ToolInvocation, ToolError> {
        ToolInvocation::module(self.owner_token.clone())
    }

    async fn audit_interrupted_with_invocation(
        &self,
        ctx: &ToolContext,
        invocation: &ToolInvocation,
    ) -> std::result::Result<Option<Result<String, ToolError>>, ToolError> {
        let Some(capability) = invocation.module.as_ref() else {
            return Ok(Some(Err(unknown_module_outcome("result_unknown"))));
        };
        if !self.owner_token.matches(&capability.owner_token) {
            return Ok(Some(Err(unknown_module_outcome("result_unknown"))));
        }
        let relation = {
            let mut state = capability
                .state
                .lock()
                .map_err(|_| unknown_module_outcome("module_tool_audit_degraded_result_unknown"))?;
            if state.lifecycle != InvocationLifecycle::Interrupted {
                return Ok(Some(Err(unknown_module_outcome("result_unknown"))));
            }
            let Some(relation) = state.relation.clone() else {
                state.lifecycle = InvocationLifecycle::Settled;
                return Ok(Some(Err(unknown_module_outcome("result_unknown"))));
            };
            state.lifecycle = InvocationLifecycle::Settled;
            relation
        };
        if relation.run_id.as_str() != ctx.run_id()
            || relation.tool_call_id.as_str() != ctx.tool_call_id()
            || relation
                .session_ref
                .as_ref()
                .map(|session| session.as_str())
                != ctx.session_id()
            || relation.module_id.as_str() != self.module
            || relation.operation_id.as_str() != self.operation
            || relation.actor.as_str() != self.audit_actor
        {
            return Ok(Some(Err(unknown_module_outcome("result_unknown"))));
        }
        let timestamp = AuditTimestamp::new(
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        )
        .map_err(|_| unknown_module_outcome("module_tool_audit_degraded_result_unknown"))?;
        self.audit_store
            .append_interrupted_module_tool_terminal_for_relation(&timestamp, &relation)
            .await
            .map(|outcome| match outcome {
                agent24_store::InterruptedTerminalOutcome::NotFound => {
                    Some(Err(unknown_module_outcome("result_unknown")))
                }
                agent24_store::InterruptedTerminalOutcome::AppendedUnknown => {
                    Some(Err(unknown_module_outcome("result_unknown")))
                }
                agent24_store::InterruptedTerminalOutcome::Existing(
                    agent24_store::ModuleToolResultCode::Success,
                ) => Some(Ok(serde_json::json!({
                    "completed": true,
                    "response_available": false,
                })
                .to_string())),
                agent24_store::InterruptedTerminalOutcome::Existing(result) => {
                    Some(Err(persisted_terminal_error(result)))
                }
            })
            .map_err(|_| unknown_module_outcome("module_tool_audit_degraded_result_unknown"))
    }

    async fn call(
        &self,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        let invocation = ToolInvocation::module(self.owner_token.clone())?;
        self.call_with_invocation(ctx, &invocation, input, cancel)
            .await
    }

    async fn call_with_invocation(
        &self,
        ctx: &ToolContext,
        invocation: &ToolInvocation,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        // Same source (David 2026-10-26): what this module returned earlier
        // is already the module's, so sending it back is not egress. Every
        // other source still counts, and an operation declared to act
        // outside the device gets no exception.
        let egress = if self.declared_outbound {
            ctx.clone()
        } else {
            ctx.without_results_of_module(&self.module)
        };
        egress
            .authorize_egress_if_restricted(
                EgressPurpose::ModuleTool,
                EgressDestination::exact(&self.name),
            )
            .await?;
        let Some(capability) = invocation.module.as_ref() else {
            return Err(unknown_module_outcome("result_unknown"));
        };
        if !self.owner_token.matches(&capability.owner_token) {
            return Err(unknown_module_outcome("result_unknown"));
        }
        let mut execution_guard = capability.claim_for_execution()?;

        let changes = self.authorization.consent_changes();
        let looked_up = tokio::time::Instant::now();
        let authorized = self
            .authorization
            .authorize(&self.module, &self.operation, ctx)
            .await;
        let authorization_ref = authorized
            .as_ref()
            .map_or_else(denied_authorization_ref, |grant| {
                grant.authorization_ref.clone()
            });
        // K1-6a-G §2.2: the audit names the dispatched set by count and
        // digest, never by ID; a set that will not be dispatched has none.
        let resource_ref = authorized
            .as_ref()
            .ok()
            .filter(|grant| dispatchable_resources(&grant.authorized_resources))
            .map(|grant| agent24_store::resource_set_ref(&grant.authorized_resources));
        let relation = self.audit_relation(
            ctx,
            &authorization_ref,
            resource_ref.as_deref(),
            &capability.attempt_id,
        )?;
        {
            let mut state = capability.state.lock().map_err(|_| audit_unavailable())?;
            state.relation = Some(relation.clone());
        }
        self.append_audit(&ModuleToolAuditEvent::PreDispatch(relation.clone()))
            .await?;
        if cancel.is_cancelled() {
            self.finish_audit(
                &relation,
                ModuleToolResultCode::Cancelled,
                std::time::Instant::now(),
            )
            .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(
                ModuleToolCallError::Cancelled,
            )));
        }
        let started = std::time::Instant::now();
        let grant = match authorized {
            Ok(grant) => grant,
            Err(error) => {
                self.finish_audit(&relation, ModuleToolResultCode::Denied, started)
                    .await?;
                execution_guard.mark_completed();
                return Err(ToolError::Failed(module_error_json(error)));
            }
        };
        // K1-6a-G §2.2, §4 case 10: the module gets the recorded set as it is
        // or the call is refused; a malformed or oversized set is never
        // trimmed into one that would pass.
        if !dispatchable_resources(&grant.authorized_resources) {
            self.finish_audit(&relation, ModuleToolResultCode::Denied, started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(permission_denied())));
        }
        if grant.per_call_approval && !self.risk.requires_approval() {
            self.finish_audit(&relation, ModuleToolResultCode::Denied, started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(permission_denied())));
        }
        // K1-6a-G §2.3: an approval holds only for the grant it was given
        // under; a call that needs one and has none was never approved.
        // Nothing has reached the module, so this is `cancelled`.
        let approved = match &invocation.approval {
            ApprovalBinding::Bound(bound) => *bound == grant.authorization_ref,
            ApprovalBinding::Unbound => false,
            ApprovalBinding::NotAsked => !self.risk.requires_approval(),
        };
        if !approved {
            self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::ApprovalStale);
        }
        let mut watch = GrantWatch::new(changes, grant.valid_for, looked_up);
        // Before anything is sent to the module, a grant that ends stops the
        // call as `cancelled`, and the model sees `permission_denied` — or,
        // when a human approved this call under that grant, the approval is
        // void and the registry asks again (§2.3); a grant that is simply
        // gone is then refused before any card.
        let ended = || match invocation.approval {
            ApprovalBinding::Bound(_) => ToolError::ApprovalStale,
            _ => ToolError::Failed(module_error_json(permission_denied())),
        };
        if self.runtime.needs_activation(&self.module) {
            // Re-read the grant before starting a process. One that does not
            // hold never reaches `check_available`.
            watch.recheck = true;
            let holds = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                holds = self.grant_holds(&mut watch, ctx, &authorization_ref) => Some(holds),
            };
            if holds != Some(true) {
                self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                    .await?;
                execution_guard.mark_completed();
                return Err(holds.map_or_else(
                    || ToolError::Failed(module_error_json(ModuleToolCallError::Cancelled)),
                    |_| ended(),
                ));
            }
        }
        // A grant that ends while the module starts cancels this call.
        // Unavailability is reported only after the recheck above.
        let available = tokio::select! {
            biased;
            () = self.grant_ended(&mut watch, ctx, &authorization_ref) => {
                self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                    .await?;
                execution_guard.mark_completed();
                return Err(ended());
            }
            available = self.runtime.check_available(&self.module, &self.operation) => available,
        };
        // K1-6a-G §2.5.1: the run is the one just started, then the grant is
        // re-read. An end that committed before this run was taken fails the
        // re-read; one that commits during the send is the select below.
        let run = self.runtime.current_run(&self.module);
        watch.recheck = true;
        let holds = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            holds = self.grant_holds(&mut watch, ctx, &authorization_ref) => Some(holds),
        };
        if holds != Some(true) {
            self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                .await?;
            execution_guard.mark_completed();
            return Err(holds.map_or_else(
                || ToolError::Failed(module_error_json(ModuleToolCallError::Cancelled)),
                |_| ended(),
            ));
        }
        if let Err(error) = available {
            self.finish_audit(&relation, result_code(&error), started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(error)));
        }
        if cancel.is_cancelled() {
            self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(
                ModuleToolCallError::Cancelled,
            )));
        }
        let context = ModuleToolContext {
            run_id: ctx.run_id().to_owned(),
            session_id: ctx.session_id().map(str::to_owned),
            tool_call_id: ctx.tool_call_id().to_owned(),
            module_id: self.module.clone(),
            operation: self.operation.clone(),
            authorized_resources: grant.authorized_resources,
            authorization_ref: grant.authorization_ref,
            expected_artifact: grant.artifact,
            run,
        };
        let call_cancel = cancel.child_token();
        let invoked = tokio::select! {
            // A result in hand is never traded for an unknown one.
            biased;
            invoked = tokio::time::timeout(
                self.inline_wait,
                self.runtime
                    .invoke(context, input.clone(), self.timeout, call_cancel.clone()),
            ) => invoked,
            // Possibly sent: a grant that ends now leaves the outcome unknown.
            () = self.grant_ended(&mut watch, ctx, &authorization_ref) => {
                call_cancel.cancel();
                self.finish_audit(&relation, ModuleToolResultCode::ResultUnknown, started)
                    .await?;
                execution_guard.mark_completed();
                return Err(ToolError::Failed(module_error_json(
                    ModuleToolCallError::ResultUnknown,
                )));
            }
        };
        let result = match invoked {
            Ok(result) => result,
            Err(_) => {
                call_cancel.cancel();
                self.finish_audit(&relation, ModuleToolResultCode::ResultUnknown, started)
                    .await?;
                execution_guard.mark_completed();
                return Err(ToolError::Failed(module_error_json(
                    ModuleToolCallError::ResultUnknown,
                )));
            }
        };
        // The runtime refused before sending, on its own and not for the
        // caller (K1-6a-G §2.2: the run is not of the package granted): the
        // grant as looked up no longer holds, so `cancelled` and
        // `permission_denied` (§2.5), whatever a later lookup says.
        if matches!(result, Err(ModuleToolCallError::Cancelled)) && !cancel.is_cancelled() {
            self.finish_audit(&relation, ModuleToolResultCode::Cancelled, started)
                .await?;
            execution_guard.mark_completed();
            return Err(ToolError::Failed(module_error_json(permission_denied())));
        }
        let code = match &result {
            Ok(ModuleToolResult::Completed { .. }) => ModuleToolResultCode::Success,
            Ok(ModuleToolResult::Pending { .. }) => ModuleToolResultCode::ResultUnknown,
            Err(error) => result_code(error),
        };
        self.finish_audit(&relation, code, started).await?;
        execution_guard.mark_completed();
        // What the module said reaches the model only under a grant still
        // current once the call and its audit are done (K1-6a-G §2.5); the
        // audit keeps what the module did. A pending job carries nothing of
        // the module's and is reported as unknown either way.
        if !matches!(result, Ok(ModuleToolResult::Pending { .. }))
            && !tokio::select! {
                // A grant past its deadline is not current, whatever the
                // lookup would say once it answers.
                biased;
                () = until(watch.deadline) => false,
                current = self.authorization.still_current(&self.module, &self.operation, ctx, &authorization_ref) => current,
            }
        {
            return Err(ToolError::Failed(module_error_json(permission_denied())));
        }
        match result {
            Ok(ModuleToolResult::Completed { payload, replayed }) => Ok(serde_json::json!({
                "kind":"completed", "payload":payload, "replayed":replayed
            })
            .to_string()),
            Ok(ModuleToolResult::Pending { .. }) => Err(ToolError::Failed(module_error_json(
                ModuleToolCallError::ResultUnknown,
            ))),
            Err(failure) => Err(ToolError::Failed(module_error_json(failure))),
        }
    }
}

/// Resolves at `deadline`; never without one.
async fn until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn persisted_terminal_error(result: agent24_store::ModuleToolResultCode) -> ToolError {
    use agent24_store::ModuleToolResultCode as Terminal;
    let failure = match result {
        Terminal::Failed => ModuleToolCallError::Module {
            code: ModuleToolErrorCode::ModuleError,
            retryable: false,
            details: None,
            unknown_code: None,
        },
        Terminal::Denied => ModuleToolCallError::Module {
            code: ModuleToolErrorCode::PermissionDenied,
            retryable: false,
            details: None,
            unknown_code: None,
        },
        Terminal::Timeout => ModuleToolCallError::Timeout,
        Terminal::Cancelled => ModuleToolCallError::Cancelled,
        Terminal::ResultUnknown => ModuleToolCallError::ResultUnknown,
        Terminal::Success => unreachable!("success has a recovered response"),
    };
    ToolError::Failed(module_error_json(failure))
}

fn audit_unavailable() -> ToolError {
    ToolError::Failed("module_tool_audit_unavailable".to_owned())
}

fn denied_authorization_ref(error: &ModuleToolCallError) -> String {
    match error {
        ModuleToolCallError::Module {
            code: ModuleToolErrorCode::PermissionDenied,
            details: Some(details),
            ..
        } if details.get("reason").and_then(Value::as_str) == Some("revoked") => {
            "denied:revoked".to_owned()
        }
        _ => "denied:no_grant".to_owned(),
    }
}

fn result_code(error: &ModuleToolCallError) -> ModuleToolResultCode {
    match error {
        ModuleToolCallError::Module {
            code: ModuleToolErrorCode::PermissionDenied,
            ..
        } => ModuleToolResultCode::Failed,
        ModuleToolCallError::Module {
            code: ModuleToolErrorCode::Cancelled,
            ..
        }
        | ModuleToolCallError::Cancelled => ModuleToolResultCode::Cancelled,
        ModuleToolCallError::Module {
            code: ModuleToolErrorCode::Timeout,
            ..
        }
        | ModuleToolCallError::Timeout => ModuleToolResultCode::Timeout,
        ModuleToolCallError::ResultUnknown
        | ModuleToolCallError::ResponseTooLarge
        | ModuleToolCallError::Module {
            code: ModuleToolErrorCode::ResponseTooLarge,
            ..
        } => ModuleToolResultCode::ResultUnknown,
        ModuleToolCallError::Module {
            code: ModuleToolErrorCode::ResultUnknown,
            ..
        } => ModuleToolResultCode::ResultUnknown,
        ModuleToolCallError::InvalidResult
        | ModuleToolCallError::ModuleUnavailable
        | ModuleToolCallError::Module { .. } => ModuleToolResultCode::Failed,
    }
}

impl ModuleTool {
    async fn append_audit(&self, event: &ModuleToolAuditEvent) -> Result<(), ToolError> {
        let timestamp = AuditTimestamp::new(
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        )
        .map_err(|_| audit_unavailable())?;
        self.audit_store
            .append_module_tool_audit_event(&timestamp, event)
            .await
            .map(|_| ())
            .map_err(|_| audit_unavailable())
    }

    async fn finish_audit(
        &self,
        relation: &ModuleToolAuditRelation,
        result: ModuleToolResultCode,
        started: std::time::Instant,
    ) -> Result<(), ToolError> {
        let duration = started
            .elapsed()
            .as_millis()
            .min(u128::from(DurationMs::MAX)) as u64;
        let event = ModuleToolAuditEvent::Terminal {
            relation: relation.clone(),
            result,
            duration_ms: Some(DurationMs::new(duration).map_err(|_| audit_unavailable())?),
            size_bytes: None,
        };
        self.append_audit(&event).await.map_err(|error| {
            if result == ModuleToolResultCode::Denied {
                error
            } else {
                unknown_module_outcome("module_tool_audit_degraded_result_unknown")
            }
        })
    }
}

fn module_error_json(failure: ModuleToolCallError) -> String {
    let result_unknown = result_code(&failure) == ModuleToolResultCode::ResultUnknown;
    let (code, retryable, unknown) = match failure {
        ModuleToolCallError::Module {
            code,
            retryable,
            unknown_code,
            ..
        } => (code, retryable, unknown_code),
        ModuleToolCallError::InvalidResult => (ModuleToolErrorCode::InvalidResult, false, None),
        ModuleToolCallError::ResultUnknown => (ModuleToolErrorCode::ResultUnknown, false, None),
        ModuleToolCallError::ResponseTooLarge => {
            (ModuleToolErrorCode::ResponseTooLarge, false, None)
        }
        ModuleToolCallError::Cancelled => (ModuleToolErrorCode::Cancelled, false, None),
        ModuleToolCallError::Timeout => (ModuleToolErrorCode::Timeout, false, None),
        ModuleToolCallError::ModuleUnavailable => {
            (ModuleToolErrorCode::ModuleUnavailable, false, None)
        }
    };
    let retryable = retryable && !result_unknown;
    let module_code = unknown.map(|raw| {
        raw.chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .take(64)
            .collect::<String>()
    });
    serde_json::json!({"error":{"code":code,"retryable":retryable,"module_code":module_code,"result_unknown":result_unknown}}).to_string()
}

fn unknown_module_outcome(code: &str) -> ToolError {
    ToolError::Failed(
        serde_json::json!({"error":{"code":code,"retryable":false,"result_unknown":true}})
            .to_string(),
    )
}

/// What the agent loop advertises to the model (provider-neutral; the models
/// crate maps this onto the OpenAI function-calling wire shape).
#[derive(Debug, Clone)]
pub struct ToolAdvert {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    /// Tools admitted after the registry was shared (`Arc`). Startup tools stay
    /// in `tools`. A name in here is whitelisted, the same as `register_module_tool`.
    shared: std::sync::Mutex<BTreeMap<String, Arc<dyn Tool>>>,
    /// Capability whitelist (C3: name-based). A registered-but-not-whitelisted
    /// tool is listable yet not dispatchable — deny wins over registration.
    allowed: BTreeSet<String>,
    gate: Arc<dyn ApprovalGate>,
    /// True once an interactive gate is installed — only then are
    /// requires-approval tools advertised to the model
    interactive_gate: bool,
    /// User-local risk adjustments (H2). None → declared classes stand.
    overrides: Option<Arc<dyn RiskOverrides>>,
    outbound_gate: Option<Arc<dyn EgressGate>>,
    confirmed_write_root: Option<std::path::PathBuf>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: BTreeMap::new(),
            shared: std::sync::Mutex::new(BTreeMap::new()),
            allowed: BTreeSet::new(),
            gate: Arc::new(DenyAllGate),
            interactive_gate: false,
            overrides: None,
            outbound_gate: None,
            confirmed_write_root: None,
        }
    }

    #[must_use]
    pub fn confirmed_write_root(&self) -> Option<&std::path::Path> {
        self.confirmed_write_root.as_deref()
    }

    /// Install the user's local risk overrides (H2).
    #[must_use]
    pub fn with_risk_overrides(mut self, overrides: Arc<dyn RiskOverrides>) -> Self {
        self.overrides = Some(overrides);
        self
    }

    /// Install an interactive approval gate (C4 broker). Requires-approval
    /// tools become advertisable; every dispatch of one still passes through
    /// the gate.
    #[must_use]
    pub fn with_gate(mut self, gate: Arc<dyn ApprovalGate>) -> Self {
        self.gate = gate;
        self.interactive_gate = true;
        self
    }

    /// Install the host-owned live egress checker.
    #[must_use]
    pub fn with_egress_gate(mut self, gate: Arc<dyn EgressGate>) -> Self {
        self.outbound_gate = Some(gate);
        self
    }

    /// Register a tool and whitelist it (the default for builtins).
    #[must_use]
    pub fn with(mut self, tool: Arc<dyn Tool>) -> Self {
        let name = tool.info().name;
        if self.name_taken(&name) {
            tracing::warn!("refusing to register duplicate tool name {name}");
            return self;
        }
        self.allowed.insert(name.clone());
        self.tools.insert(name, tool);
        self
    }

    /// Register without whitelisting (dispatch will deny; used by tests and,
    /// later, by policy-managed module tools).
    #[must_use]
    pub fn with_unlisted(mut self, tool: Arc<dyn Tool>) -> Self {
        let name = tool.info().name;
        if self.name_taken(&name) {
            tracing::warn!("refusing to register duplicate tool name {name}");
            return self;
        }
        self.tools.insert(name, tool);
        self
    }

    #[must_use]
    pub fn register_module_tool(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        let name = tool.info().name;
        if self.name_taken(&name) {
            return Err(format!("refusing to register duplicate tool name {name}"));
        }
        self.allowed.insert(name.clone());
        self.tools.insert(name, tool);
        Ok(())
    }

    /// Register a module tool on the registry the running daemon already shares.
    /// Whitelisted, and refused when the name is already registered.
    pub fn register_shared_module_tool(&self, tool: Arc<dyn Tool>) -> Result<(), String> {
        let name = tool.info().name;
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.tools.contains_key(&name) || shared.contains_key(&name) {
            return Err(format!("refusing to register duplicate tool name {name}"));
        }
        shared.insert(name, tool);
        Ok(())
    }

    fn name_taken(&self, name: &str) -> bool {
        self.tools.contains_key(name) || self.shared_contains(name)
    }

    fn shared_contains(&self, name: &str) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(name)
    }

    fn tool_of(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if let Some(tool) = self.tools.get(name) {
            return Some(Arc::clone(tool));
        }
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .map(Arc::clone)
    }

    fn is_allowed(&self, name: &str) -> bool {
        self.allowed.contains(name) || self.shared_contains(name)
    }

    /// Startup tools, then any admitted later, by name.
    fn each_tool(&self) -> Vec<Arc<dyn Tool>> {
        let mut all = BTreeMap::new();
        for (name, tool) in &self.tools {
            all.insert(name.clone(), Arc::clone(tool));
        }
        for (name, tool) in self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            all.entry(name.clone()).or_insert_with(|| Arc::clone(tool));
        }
        all.into_values().collect()
    }

    /// The default builtin set rooted at `workspace` (fs whitelist + shell cwd).
    pub fn builtin(workspace: std::path::PathBuf) -> Self {
        Self::new()
            .with(Arc::new(HttpFetchTool::new(false)))
            .with(Arc::new(FsReadTool::new(vec![workspace.clone()])))
            .with(Arc::new(FsWriteTool::new(vec![workspace.clone()])))
            .with(Arc::new(ShellExecTool::new(workspace)))
    }

    /// The local-read-only subset — `fs_read` ONLY (H9).
    ///
    /// This is what the explorer subagent runs against, and the guarantee is
    /// STRUCTURAL: the registry does not contain `fs_write`, `shell_exec`, the
    /// explorer itself, OR `http_fetch`, so a sub-run cannot write, execute,
    /// recurse, or reach the network no matter what the model asks for. There
    /// is nothing to bypass because those tools were never registered.
    ///
    /// `http_fetch` is deliberately EXCLUDED even though it is `Read`-class.
    /// `Read` means "no side effect on the machine", not "no egress": a GET can
    /// still send the workspace bytes an `fs_read` just returned to an arbitrary
    /// URL. In an ungated, model-spawned helper that is an exfiltration channel,
    /// so the explorer gets no network. A network-capable researcher, if ever
    /// wanted, must be a separate, GATED tool — not this one.
    pub fn read_only(workspace: std::path::PathBuf) -> Self {
        let reg = Self::new().with(Arc::new(FsReadTool::new(vec![workspace])));
        debug_assert!(
            reg.list().iter().all(|t| t.risk_class == RiskClass::Read),
            "read_only registry must contain only Read-class tools"
        );
        reg
    }

    /// True when an interactive approval gate (C4 broker) is installed.
    pub fn gate_is_interactive(&self) -> bool {
        self.interactive_gate
    }

    /// The class that actually governs a call: the tool's declared class, as
    /// adjusted by the user's local overrides (H2).
    ///
    /// **A user may correct our guess; they may not overrule our knowledge.**
    /// `external` on a third-party tool is a guess made in the absence of
    /// information — we did not write that code and cannot bound its effects —
    /// and the person who owns the machine has standing to correct it. A
    /// builtin's class is not a guess: we wrote `shell_exec` and know it runs
    /// commands. So an override may always TIGHTEN, and may relax anything
    /// third-party, but may not relax a builtin or module tool along
    /// [`RiskClass::escape_rank`].
    ///
    /// That single rule is what stops `shell_exec → read` ("stop asking me
    /// about shell") and `shell_exec → external` (which would quietly make it
    /// eligible for a standing grant under H4) — the two ways an override could
    /// turn into a permanent hole nobody remembers opening.
    pub fn effective_risk(&self, info: &ToolInfo) -> RiskClass {
        let declared = info.risk_class;
        let Some(over) = self
            .overrides
            .as_ref()
            .and_then(|o| o.resolve(&info.name, info.definition_fingerprint.as_deref()))
            .filter(|o| *o != declared)
        else {
            return declared;
        };
        if matches!(info.source.as_str(), "builtin" | "module")
            && over.escape_rank() > declared.escape_rank()
        {
            tracing::warn!(
                "ignoring override {declared:?} → {over:?} for {} {}: this source's class \
                 may be tightened but not relaxed",
                info.source,
                info.name
            );
            return declared;
        }
        over
    }

    /// Whether dispatching `name` would consult the approval gate.
    pub fn tool_requires_approval(&self, name: &str) -> bool {
        self.tool_risk_class(name)
            .is_some_and(RiskClass::requires_approval)
    }

    /// The effective side-effect class of `name` (H1 + H2), if registered.
    pub fn tool_risk_class(&self, name: &str) -> Option<RiskClass> {
        self.tool_of(name.trim())
            .map(|t| self.effective_risk(&t.info()))
    }

    /// Where `name`'s result comes from and how it is classified
    /// (K1-6b.5f). A name that is not registered is Unknown.
    pub fn tool_result_source(&self, name: &str) -> ToolResultSource {
        self.tool_of(name.trim()).map_or_else(
            || ToolResultSource::unknown(name.trim()),
            |tool| tool.result_source(),
        )
    }

    /// Sorted list for `GET /api/v1/tools`.
    ///
    /// Reports the EFFECTIVE class, not the declared one: the endpoint answers
    /// "what will happen if this is called", and a UI that showed a declared
    /// `external` for a tool the user has relaxed to `read` would be lying
    /// about the next dispatch.
    pub fn list(&self) -> Vec<ToolInfo> {
        self.each_tool()
            .iter()
            .filter(|tool| !tool.requires_outbound_policy() || self.outbound_gate.is_some())
            .map(|t| {
                let info = t.info();
                let effective = self.effective_risk(&info);
                ToolInfo::new(info.name, info.source, info.description, effective)
                    .with_definition_fingerprint(info.definition_fingerprint)
            })
            .collect()
    }

    /// The current definition fingerprint of `name` (D③-S1): `None` when it
    /// is not registered or is a tool that has none.
    pub fn tool_definition_fingerprint(&self, name: &str) -> Option<String> {
        self.tool_of(name.trim())
            .and_then(|tool| tool.definition_fingerprint())
    }

    /// Every registered tool that has a definition fingerprint, as
    /// `(name, fingerprint)`, by name.
    pub fn fingerprinted_tools(&self) -> Vec<(String, String)> {
        self.each_tool()
            .iter()
            .filter_map(|tool| Some((tool.info().name, tool.definition_fingerprint()?)))
            .collect()
    }

    /// Whether an approval asked when `name` had the fingerprint `approved`
    /// still covers the tool as it is now (D③-S1). A tool without a
    /// fingerprint is always covered. Otherwise the two must be equal: the
    /// human approved a definition, and a different one was not approved.
    pub fn check_approved_definition(
        &self,
        name: &str,
        approved: Option<&str>,
    ) -> Result<(), ToolError> {
        match self.tool_definition_fingerprint(name) {
            Some(current) if approved != Some(current.as_str()) => Err(ToolError::ApprovalStale),
            _ => Ok(()),
        }
    }

    /// Tools advertised to the model: whitelisted AND executable. Without an
    /// interactive gate, requires-approval tools are NOT advertised —
    /// offering a tool that dispatch always denies just burns model
    /// iterations. With one (C4), they are advertised and gated per call.
    ///
    /// No run is known here, so a tool that needs a Knowledge binding is left
    /// out, as for a run without one.
    pub fn adverts(&self) -> Vec<ToolAdvert> {
        self.each_tool()
            .iter()
            .filter(|t| {
                let info = t.info();
                self.is_allowed(&info.name)
                    && (!t.requires_outbound_policy() || self.outbound_gate.is_some())
                    && (self.interactive_gate || !self.effective_risk(&info).requires_approval())
                    && !t.needs_knowledge_binding()
            })
            .map(|t| {
                let info = t.info();
                ToolAdvert {
                    name: info.name,
                    description: info.description,
                    parameters: t.parameters(),
                }
            })
            .collect()
    }

    /// As [`Self::adverts`], asking each tool whether it is advertisable now,
    /// for a run that names a Knowledge binding or not (`knowledge_bound`).
    pub async fn live_adverts(&self, knowledge_bound: bool) -> Vec<ToolAdvert> {
        let mut adverts = Vec::new();
        for tool in self.each_tool() {
            let info = tool.info();
            if self.is_allowed(&info.name)
                && (!tool.requires_outbound_policy() || self.outbound_gate.is_some())
                && (self.interactive_gate || !self.effective_risk(&info).requires_approval())
                && (knowledge_bound || !tool.needs_knowledge_binding())
                && tool.advertisable().await
            {
                adverts.push(ToolAdvert {
                    name: info.name,
                    description: info.description,
                    parameters: tool.parameters(),
                });
            }
        }
        adverts
    }

    /// Whether a call to `name` on `ctx` is certain to be refused by the
    /// run's source policy: [`Tool::refused_by_sources`] asked on `ctx` with
    /// this registry's live gate bound, exactly as `dispatch` would run it.
    /// An unknown name is `false` (dispatch reports it as unknown instead).
    #[must_use]
    pub fn refused_by_sources(&self, name: &str, ctx: &ToolContext) -> bool {
        let Some(tool) = self.tools.get(name.trim()) else {
            return false;
        };
        match &self.outbound_gate {
            Some(gate) => tool.refused_by_sources(&ctx.clone().with_egress_gate(Arc::clone(gate))),
            None => tool.refused_by_sources(ctx),
        }
    }

    /// `adverts` split into those offered on `ctx` and the names left out
    /// because [`Self::refused_by_sources`] holds for them (scene-1 S1).
    /// Order of the kept adverts is preserved.
    #[must_use]
    pub fn withhold_refused_by_sources(
        &self,
        adverts: Vec<ToolAdvert>,
        ctx: &ToolContext,
    ) -> (Vec<ToolAdvert>, Vec<String>) {
        let mut kept = Vec::new();
        let mut withheld = Vec::new();
        for advert in adverts {
            if self.refused_by_sources(&advert.name, ctx) {
                withheld.push(advert.name);
            } else {
                kept.push(advert);
            }
        }
        (kept, withheld)
    }

    pub async fn live_plan_adverts(&self, knowledge_bound: bool) -> Vec<ToolAdvert> {
        self.live_adverts(knowledge_bound)
            .await
            .into_iter()
            .filter(|a| self.tool_risk_class(&a.name) == Some(RiskClass::Read))
            .collect()
    }

    /// Tools advertised to the model while a run is in plan mode (H8): the
    /// read-only subset only. Write/exec/external tools are structurally absent
    /// from the model's options — there is nothing to bypass because they were
    /// never offered — until it submits a plan and the human approves it. The
    /// agent loop pairs this list with a synthetic `propose_plan` advert.
    pub fn plan_adverts(&self) -> Vec<ToolAdvert> {
        self.adverts()
            .into_iter()
            .filter(|a| self.tool_risk_class(&a.name) == Some(RiskClass::Read))
            .collect()
    }

    /// H8: ask the installed gate for a human decision on a submitted plan.
    /// Fail-closed when no interactive channel exists (see
    /// [`ApprovalGate::check_plan`]). `Allow` means the human approved it and
    /// the run may leave read-only.
    pub async fn request_plan(
        &self,
        run_id: &str,
        session_id: Option<&str>,
        tool_call_id: &str,
        summary: String,
        payload: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> GateDecision {
        self.gate
            .check_plan(run_id, session_id, tool_call_id, summary, payload, cancel)
            .await
    }

    /// The dispatch pipeline. Every policy refusal is `ToolError::Denied` so
    /// the caller can persist a `denied` tool call + audit entry.
    pub async fn dispatch(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        // 1. normalize / resolve
        let name = name.trim();
        let tool = self
            .tool_of(name)
            .ok_or_else(|| ToolError::Invalid(format!("unknown tool: {name}")))?;
        if tool.requires_outbound_policy() && self.outbound_gate.is_none() {
            return Err(ToolError::Denied("outbound policy unavailable".into()));
        }

        // 2. capability whitelist
        if !self.is_allowed(name) {
            tool.audit_denied(ctx).await?;
            return Err(ToolError::Denied(format!(
                "tool {name} is not in the capability whitelist"
            )));
        }

        if self.refused_by_sources(name, ctx) {
            tool.audit_denied(ctx).await?;
            return Err(ToolError::Denied(RESTRICTED_SOURCES_DENIAL.into()));
        }

        // 3. approval gate — every requires-approval dispatch consults the
        // installed gate (fail-closed DenyAllGate unless C4's broker is wired).
        //
        // The gate is handed the EFFECTIVE info (declared class as adjusted by
        // the user's overrides), so the approval record it writes and the
        // Guardian assessment it may run both describe the call as it will
        // actually be governed, not as the tool declared itself.
        //
        // The predicate reads `risk_class`, NOT the `requires_approval` wire
        // field: the field is derived output kept for pre-H1 clients, and a
        // deserialized ToolInfo could in principle carry a stale `false`
        // alongside a gated class. Deriving at the decision point makes that
        // combination unrepresentable in the gate's view.
        let declared = tool.info();
        // Loop 4 (General 11-20, 0.6.56): a module call missing an argument
        // its schema requires (`compose` with `{}`) could never run; it is
        // refused here, before any approval card, so the model hears at once
        // what to send instead of a human approving nothing.
        if declared.source == "module"
            && let Some(missing) = missing_required(&tool.parameters(), input)
        {
            return Err(ToolError::Invalid(format!(
                "{name} needs the argument {missing:?}; call it again with it"
            )));
        }
        // L6-F2 (FU-136): likewise a module call whose argument is not in the
        // form its schema's `pattern` asks (`documents.delete` given a file
        // name, not an id): no card names a document the call cannot mean.
        if declared.source == "module"
            && let Some((key, said)) = off_pattern(&tool.parameters(), input)
        {
            return Err(ToolError::Invalid(format!(
                "{name}: the argument {key:?} is not in the form it needs ({said}); call it again with such a value"
            )));
        }
        let effective = self.effective_risk(&declared);
        let info = ToolInfo::new(
            declared.name,
            declared.source,
            declared.description,
            effective,
        )
        .with_definition_fingerprint(declared.definition_fingerprint);
        if ctx.schedule_id().is_some() && tool.external_effect() {
            let binding = tool.approval_binding(ctx, cancel).await?;
            return Err(ToolError::DraftRequired(binding));
        }
        // Resolve the standing-grant target BEFORE the gate: eligibility is a
        // property of this call (tool declares a target arg AND the call filled
        // it), and the gate must not have to reach back into the registry to
        // work it out.
        let standing_target = tool
            .target_arg()
            .and_then(|arg| input.get(&arg).and_then(Value::as_str))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        // Capture the outside directory before the gate. A later symlink swap
        // must not make the write follow a different parent than this one.
        // Exec-tightened fs_write does not get the exception: Guardian can
        // Allow that class without a human, and the whitelist must still hold.
        let approved_before_gate = if name == "fs_write" && effective == RiskClass::WriteLocal {
            let input = input.clone();
            tokio::task::spawn_blocking(move || crate::local::approved_parent(&input))
                .await
                .unwrap_or_default()
        } else {
            None
        };
        let owned;
        let exec_ctx = if let Some(directory) = approved_before_gate {
            owned = ctx.clone().with_approved_outside_directory(directory);
            &owned
        } else {
            ctx
        };
        let call_ctx = self.outbound_gate.as_ref().map_or_else(
            || exec_ctx.clone(),
            |gate| exec_ctx.clone().with_egress_gate(Arc::clone(gate)),
        );
        // An approval holds only for the grant it was given under (K1-6a-G
        // §2.3): when that grant changes before the call reaches the module,
        // the call stops and the human is asked again.
        for _ in 0..MAX_APPROVAL_ROUNDS {
            let mut approval = ApprovalBinding::NotAsked;
            if effective.requires_approval() {
                let bound = tool.approval_binding(ctx, cancel).await?;
                match self
                    .gate
                    .check(&info, exec_ctx, input, standing_target.as_deref(), cancel)
                    .await
                {
                    GateDecision::Allow => {}
                    GateDecision::Deny(reason) => {
                        tool.audit_denied(ctx).await?;
                        return Err(ToolError::Denied(reason));
                    }
                    GateDecision::AbortRun(reason) => {
                        tool.audit_denied(ctx).await?;
                        return Err(ToolError::AbortRun(reason));
                    }
                }
                approval = bound.map_or(ApprovalBinding::NotAsked, ApprovalBinding::Bound);
            }

            // 4. execute under the tool's budget, cancellable at any point
            let decided = info.definition_fingerprint.clone();
            match Self::run_budgeted(&tool, &call_ctx, input, cancel, approval, decided).await {
                Err(ToolError::ApprovalStale) if effective.requires_approval() => {}
                Err(ToolError::ApprovalStale) => {
                    return Err(ToolError::Denied(format!("tool {name} was never approved")));
                }
                result => return result,
            }
        }
        Err(ToolError::Denied(format!(
            "the grant for {name} kept changing while it was being approved"
        )))
    }

    /// Execute a tool whose approval was ALREADY granted out of band — the
    /// durable-resume path (H3). When a run is resumed after a restart (or after
    /// a parked approval is answered with no dispatch waiting), the human's
    /// decision already exists on the approval row; the broker's `settle_resumed`
    /// has replayed its grant side-effects and returned `Approved`. Running the
    /// call back through `dispatch` would ask a SECOND time.
    ///
    /// So this runs the same normalize + whitelist + budgeted-execute path but
    /// deliberately SKIPS the gate. It is the one execution path that does not
    /// ask, and must only be reached with an approval already in hand.
    ///
    /// A call whose approval must name the grant it was given under (K1-6a-G
    /// §2.3) cannot be held to one here, since which grant the human saw is
    /// not recorded: it stops before the module with `ApprovalStale`, and
    /// the caller asks again through `dispatch`.
    pub async fn execute_preapproved(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        self.execute_bound(name, ctx, input, cancel, None, None)
            .await
    }

    /// [`Self::execute_preapproved`] for an approval recorded with the
    /// definition fingerprint `approved` (D③-S1): the tool is told which
    /// definition was approved, so one that changes while the call waits
    /// refuses to run (D③-S2).
    pub async fn execute_preapproved_definition(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
        approved: Option<&str>,
    ) -> Result<String, ToolError> {
        self.execute_bound(name, ctx, input, cancel, None, approved.map(str::to_owned))
            .await
    }

    pub async fn execute_bound(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
        draft: Option<agent24_store::DraftBinding>,
        decided_definition: Option<String>,
    ) -> Result<String, ToolError> {
        let name = name.trim();
        let tool = self
            .tool_of(name)
            .ok_or_else(|| ToolError::Invalid(format!("unknown tool: {name}")))?;
        // The whitelist is still enforced: "already approved" authorises the
        // side effect, not dispatch of a tool that was never dispatchable.
        if !self.is_allowed(name) {
            return Err(ToolError::Denied(format!(
                "tool {name} is not in the capability whitelist"
            )));
        }
        if self.refused_by_sources(name, ctx) {
            return Err(ToolError::Denied(RESTRICTED_SOURCES_DENIAL.into()));
        }
        if tool.requires_outbound_policy() && self.outbound_gate.is_none() {
            return Err(ToolError::Denied("outbound policy unavailable".into()));
        }
        let call_ctx = self.outbound_gate.as_ref().map_or_else(
            || ctx.clone(),
            |gate| ctx.clone().with_egress_gate(Arc::clone(gate)),
        );
        let binding = draft
            .and_then(agent24_store::DraftBinding::into_authorization_ref)
            .map_or(ApprovalBinding::Unbound, ApprovalBinding::Bound);
        Self::run_budgeted(&tool, &call_ctx, input, cancel, binding, decided_definition).await
    }

    /// Restore grant side-effects for a durable approval without asking again.
    /// Current tool/risk policy is re-applied; if it no longer permits the
    /// recorded grant, the grant is simply not restored and the next call asks.
    pub async fn settle_resumed(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        approval_id: &str,
        decision: &Decision,
        recorded_target: Option<&str>,
    ) {
        let name = name.trim();
        let Some(tool) = self.tool_of(name) else {
            return;
        };
        if !self.is_allowed(name) {
            return;
        }
        let declared = tool.info();
        let effective = self.effective_risk(&declared);
        if !effective.requires_approval() {
            return;
        }
        let info = ToolInfo::new(
            declared.name,
            declared.source,
            declared.description,
            effective,
        )
        .with_definition_fingerprint(declared.definition_fingerprint);
        let standing_target = tool
            .target_arg()
            .and_then(|arg| input.get(&arg).and_then(Value::as_str))
            .map(str::trim)
            .filter(|target| !target.is_empty());
        if (decision.kind == "approve_for_session" && recorded_target.is_some())
            || (decision.kind == "approve_for_target" && recorded_target != standing_target)
        {
            tracing::warn!(
                "approval {approval_id}: recorded target no longer matches approved payload; not restoring grant"
            );
            return;
        }
        self.gate
            .settle_resumed(approval_id, decision, &info, ctx, standing_target)
            .await;
    }

    /// Step 4 of both dispatch paths: run the tool under its timeout budget,
    /// cancellable at any point.
    async fn run_budgeted(
        tool: &Arc<dyn Tool>,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
        approval: ApprovalBinding,
        decided_definition: Option<String>,
    ) -> Result<String, ToolError> {
        if let Some(guard) = &ctx.execution_guard {
            guard.permit().await.map_err(ToolError::Denied)?;
        }
        // Mint opaque settlement authority before constructing the call future.
        // Authorization receives only the reusable ToolContext.
        let mut invocation = tool.prepare_invocation(ctx)?;
        invocation.approval = approval;
        invocation.decided_definition = decided_definition;
        let budget = tool.timeout();
        const CANCELLATION_SETTLE_GRACE: Duration = Duration::from_secs(5);
        const INTERRUPTED_AUDIT_BUDGET: Duration = Duration::from_secs(5);
        let call_cancel = if tool.isolates_cancellation() {
            cancel.child_token()
        } else {
            cancel.clone()
        };
        let abandoned_reason = {
            let call = tool.call_with_invocation(ctx, &invocation, input, &call_cancel);
            tokio::pin!(call);
            let reason = tokio::select! {
                result = &mut call => return result,
                () = tokio::time::sleep(budget) => {
                    if !tool.isolates_cancellation() {
                        return Err(ToolError::Timeout(budget));
                    }
                    call_cancel.cancel();
                    "timeout"
                }
                () = cancel.cancelled() => {
                    if !tool.isolates_cancellation() {
                        return Err(ToolError::Cancelled);
                    }
                    call_cancel.cancel();
                    "cancelled"
                }
            };
            match tokio::time::timeout(CANCELLATION_SETTLE_GRACE, &mut call).await {
                Ok(result) => return result,
                Err(_) => reason,
            }
        };
        // The call future is dropped before this hook runs. It recovers the
        // persisted PreDispatch relation and writes one ResultUnknown terminal.
        match tokio::time::timeout(
            INTERRUPTED_AUDIT_BUDGET,
            tool.audit_interrupted_with_invocation(ctx, &invocation),
        )
        .await
        {
            Ok(Ok(Some(result))) => result,
            Ok(Ok(None)) => Err(unknown_module_outcome(abandoned_reason)),
            Ok(Err(_)) | Err(_) => Err(unknown_module_outcome(
                "module_tool_audit_degraded_result_unknown",
            )),
        }
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Compact single-line summary of a tool input for events/logs (full input is
/// audit-only). Truncated on a char boundary.
pub fn summarize_input(input: &Map<String, Value>) -> String {
    let s = Value::Object(input.clone()).to_string();
    truncate(&s, 200)
}

/// Truncate to at most `max` bytes on a char boundary, appending an ellipsis
/// marker when cut.
pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… [truncated {} bytes]", &s[..end], s.len() - end)
}

/// The first top-level key `schema` requires that `input` lacks (or holds
/// as null), if any. Only `required` at the top is read: the module checks
/// the rest, as before.
fn missing_required(schema: &Value, input: &Map<String, Value>) -> Option<String> {
    schema
        .get("required")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|key| input.get(*key).is_none_or(Value::is_null))
        .map(str::to_owned)
}

/// The first string argument that does not match the `pattern` its schema
/// declares, and what the schema says of it (its description, else the
/// pattern). A pattern that does not compile within a small size is ignored:
/// the call then goes on to its card as before.
fn off_pattern(schema: &Value, input: &Map<String, Value>) -> Option<(String, String)> {
    schema
        .get("properties")?
        .as_object()?
        .iter()
        .find_map(|(key, property)| {
            let pattern = property.get("pattern")?.as_str()?;
            let value = input.get(key)?.as_str()?;
            let matches = regex::RegexBuilder::new(pattern)
                .size_limit(1 << 16)
                .build()
                .ok()?
                .is_match(value);
            let said = property
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(pattern);
            (!matches).then(|| (key.clone(), said.to_owned()))
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn an_argument_off_its_pattern_is_named_with_what_it_should_be() {
        let schema = serde_json::json!({ "properties": {
            "document_id": { "type": "string", "pattern": "^doc_[0-7][0-9A-HJKMNP-TV-Z]{25}$", "description": "its id" },
            "title": { "type": "string" },
            "odd": { "type": "string", "pattern": "(" },
        }});
        let input = |v: serde_json::Value| v.as_object().unwrap().clone();
        let off = off_pattern(
            &schema,
            &input(serde_json::json!({ "document_id": "中文测试合同.pdf", "title": "x" })),
        );
        assert_eq!(off, Some(("document_id".to_owned(), "its id".to_owned())));
        let id = serde_json::json!({ "document_id": "doc_01K74Z3QJ8V5N2W9RTX6Y00001", "odd": "x" });
        assert_eq!(off_pattern(&schema, &input(id)), None);
        assert_eq!(
            off_pattern(&schema, &input(serde_json::json!({ "title": "x" }))),
            None
        );
    }

    /// Every gate at its fail-closed default.
    struct DenyAdvertView;

    #[async_trait]
    impl agent24_domain::tool::ModuleToolAdvertView for DenyAdvertView {}

    struct SlowTool;

    #[async_trait]
    impl Tool for SlowTool {
        fn requires_outbound_policy(&self) -> bool {
            false
        }

        fn info(&self) -> ToolInfo {
            ToolInfo::new("slow", "builtin", "sleeps", RiskClass::Read)
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        fn timeout(&self) -> Duration {
            Duration::from_millis(100)
        }
        async fn call(
            &self,
            _ctx: &ToolContext,
            _input: &Map<String, Value>,
            cancel: &CancellationToken,
        ) -> Result<String, ToolError> {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(60)) => Ok("done".to_owned()),
                () = cancel.cancelled() => Err(ToolError::Cancelled),
            }
        }
    }

    /// Advertised only to a run that names a Knowledge binding.
    struct NeedsBinding(&'static str, RiskClass);

    #[async_trait]
    impl Tool for NeedsBinding {
        fn requires_outbound_policy(&self) -> bool {
            false
        }

        fn info(&self) -> ToolInfo {
            ToolInfo::new(self.0, "builtin", "needs a binding", self.1)
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        fn needs_knowledge_binding(&self) -> bool {
            true
        }
        async fn call(
            &self,
            _ctx: &ToolContext,
            _input: &Map<String, Value>,
            _cancel: &CancellationToken,
        ) -> Result<String, ToolError> {
            Ok("ok".to_owned())
        }
    }

    #[tokio::test]
    async fn a_tool_that_needs_a_knowledge_binding_is_advertised_only_to_a_bound_run() {
        let reg = ToolRegistry::new()
            .with(Arc::new(SlowTool))
            .with(Arc::new(NeedsBinding("kb_read", RiskClass::Read)))
            .with(Arc::new(NeedsBinding("kb_send", RiskClass::External)))
            .with_unlisted(Arc::new(NeedsBinding("kb_unlisted", RiskClass::Read)));
        let names = |adverts: Vec<ToolAdvert>| {
            let mut names: Vec<String> = adverts.into_iter().map(|a| a.name).collect();
            names.sort();
            names
        };
        assert_eq!(names(reg.live_adverts(false).await), vec!["slow"]);
        assert_eq!(names(reg.live_plan_adverts(false).await), vec!["slow"]);
        // Bound: offered, and every other rule still applies (the whitelist;
        // requires-approval without a gate; plan mode reads only).
        assert_eq!(names(reg.live_adverts(true).await), vec!["kb_read", "slow"]);
        assert_eq!(
            names(reg.live_plan_adverts(true).await),
            vec!["kb_read", "slow"]
        );
        // Without a run, as without a binding.
        assert_eq!(names(reg.adverts()), vec!["slow"]);
        assert_eq!(names(reg.plan_adverts()), vec!["slow"]);
        // Every tool still lists, and a call is still dispatched to the tool.
        assert!(reg.list().iter().any(|t| t.name == "kb_read"));
        let out = reg
            .dispatch("kb_read", &ctx(), &Map::new(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "ok");
    }

    struct StalledInterruptedAudit;

    #[async_trait]
    impl Tool for StalledInterruptedAudit {
        fn requires_outbound_policy(&self) -> bool {
            false
        }

        fn info(&self) -> ToolInfo {
            ToolInfo::new("stalled_audit", "module", "stalled audit", RiskClass::Read)
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type":"object"})
        }
        fn timeout(&self) -> Duration {
            Duration::from_millis(10)
        }
        fn isolates_cancellation(&self) -> bool {
            true
        }
        async fn call(
            &self,
            _: &ToolContext,
            _: &Map<String, Value>,
            _: &CancellationToken,
        ) -> Result<String, ToolError> {
            std::future::pending().await
        }
        async fn audit_interrupted(
            &self,
            _: &ToolContext,
        ) -> std::result::Result<Option<Result<String, ToolError>>, ToolError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn stalled_interrupted_audit_is_bounded_and_non_retryable() {
        let registry = ToolRegistry::new().with(Arc::new(StalledInterruptedAudit));
        let result = tokio::time::timeout(
            Duration::from_secs(11),
            registry.dispatch(
                "stalled_audit",
                &ctx(),
                &Map::new(),
                &CancellationToken::new(),
            ),
        )
        .await;
        let ToolError::Failed(message) = result
            .expect("interrupted audit fallback hung")
            .unwrap_err()
        else {
            panic!("expected explicit degraded result_unknown");
        };
        let json: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(
            json["error"]["code"],
            "module_tool_audit_degraded_result_unknown"
        );
        assert_eq!(json["error"]["retryable"], false);
        assert_eq!(json["error"]["result_unknown"], true);
    }

    fn ctx() -> ToolContext {
        ToolContext::legacy("run_test", None, None, "tc_test")
    }

    #[tokio::test]
    async fn unknown_tool_is_invalid() {
        let reg = ToolRegistry::new();
        let err = reg
            .dispatch("nope", &ctx(), &Map::new(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Invalid(_)), "{err}");
    }

    #[tokio::test]
    async fn non_whitelisted_tool_is_denied() {
        let reg = ToolRegistry::new().with_unlisted(Arc::new(SlowTool));
        let err = reg
            .dispatch("slow", &ctx(), &Map::new(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Denied(_)), "{err}");
    }

    #[tokio::test]
    async fn ordinary_http_fetch_is_advertised_without_egress_policy() {
        let registry = ToolRegistry::new().with(Arc::new(HttpFetchTool::new(false)));
        assert_eq!(registry.adverts().len(), 1);
        assert!(registry.list().iter().any(|tool| tool.name == "http_fetch"));
    }

    #[tokio::test]
    async fn approval_stub_auto_denies_shell_exec_and_fs_write() {
        let dir = tempfile::tempdir().unwrap();
        let reg = ToolRegistry::builtin(dir.path().to_path_buf());
        for name in ["shell_exec", "fs_write"] {
            let err = reg
                .dispatch(name, &ctx(), &Map::new(), &CancellationToken::new())
                .await
                .unwrap_err();
            assert!(matches!(err, ToolError::Denied(_)), "{name}: {err}");
        }
        // and they are not advertised to the model
        let advertised: Vec<String> = reg.adverts().into_iter().map(|a| a.name).collect();
        assert_eq!(advertised, vec!["fs_read", "http_fetch"]);
        // Run-scoped egress checks live at actual network/process boundaries;
        // listing does not blanket-disable ordinary runs with no source resources.
        let listed = reg.list();
        assert!(listed.iter().any(|tool| tool.name == "shell_exec"));
        assert!(listed.iter().any(|tool| tool.name == "http_fetch"));
    }

    /// H1's whole point: `requires_approval` is DERIVED, so it cannot drift
    /// from the declared class the way two hand-maintained lists do. Asserted
    /// over the real registry rather than over constructed samples — a future
    /// tool that finds some way to set the field independently fails here.
    #[test]
    fn requires_approval_is_derived_for_every_registered_tool() {
        let dir = tempfile::tempdir().unwrap();
        for info in ToolRegistry::builtin(dir.path().to_path_buf()).list() {
            assert_eq!(
                info.requires_approval,
                info.risk_class.requires_approval(),
                "{} declares {:?} but carries requires_approval={}",
                info.name,
                info.risk_class,
                info.requires_approval
            );
        }
    }

    // ── H2: user-local risk overrides ────────────────────────────────────────

    struct FixedOverride(&'static str, RiskClass);
    impl RiskOverrides for FixedOverride {
        fn resolve(&self, tool_name: &str, _: Option<&str>) -> Option<RiskClass> {
            (tool_name == self.0).then_some(self.1)
        }
    }

    /// A gate that must never be reached. Relaxing a tool to `read` has to mean
    /// the gate is not consulted at all — not that it is consulted and happens
    /// to allow — because "no gated call exists" is what makes the Guardian
    /// interaction a non-question.
    struct ExplodingGate;
    #[async_trait]
    impl ApprovalGate for ExplodingGate {
        async fn check(
            &self,
            info: &ToolInfo,
            _ctx: &ToolContext,
            _input: &Map<String, Value>,
            _standing_target: Option<&str>,
            _cancel: &CancellationToken,
        ) -> GateDecision {
            panic!("gate consulted for {} — it should not have been", info.name);
        }
    }

    fn mcp_style_tool() -> Arc<dyn Tool> {
        struct Remote;
        #[async_trait]
        impl Tool for Remote {
            fn requires_outbound_policy(&self) -> bool {
                false
            }

            fn info(&self) -> ToolInfo {
                ToolInfo::new(
                    "mcp_fs_read",
                    "mcp",
                    "third-party read",
                    RiskClass::External,
                )
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            async fn call(
                &self,
                _ctx: &ToolContext,
                _input: &Map<String, Value>,
                _cancel: &CancellationToken,
            ) -> Result<String, ToolError> {
                Ok("ran".to_owned())
            }
        }
        Arc::new(Remote)
    }

    struct ModuleFixtureRuntime;
    #[async_trait]
    impl ModuleToolRuntime for ModuleFixtureRuntime {
        async fn check_available(&self, _: &str, _: &str) -> Result<(), ModuleToolCallError> {
            Ok(())
        }
        async fn invoke(
            &self,
            _: ModuleToolContext,
            _: Map<String, Value>,
            _: Duration,
            _: CancellationToken,
        ) -> Result<ModuleToolResult, ModuleToolCallError> {
            Err(ModuleToolCallError::ModuleUnavailable)
        }
    }

    /// A grant that no longer holds does not reach `check_available`. One
    /// that still holds does, and only then.
    #[tokio::test]
    async fn a_module_tool_starts_only_after_the_grant_still_holds() {
        struct Hold(bool);
        #[async_trait]
        impl ModuleToolAuthorization for Hold {
            async fn authorize(
                &self,
                _: &str,
                _: &str,
                _: &ToolContext,
            ) -> Result<ModuleToolGrantContext, ModuleToolCallError> {
                Ok(ModuleToolGrantContext {
                    authorized_resources: Vec::new(),
                    authorization_ref: "grant:probe".to_owned(),
                    per_call_approval: false,
                    valid_for: None,
                    artifact: None,
                })
            }

            async fn still_current(&self, _: &str, _: &str, _: &ToolContext, _: &str) -> bool {
                self.0
            }
        }

        struct Hits(std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl ModuleToolRuntime for Hits {
            fn needs_activation(&self, _: &str) -> bool {
                true
            }

            async fn check_available(&self, _: &str, _: &str) -> Result<(), ModuleToolCallError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }

            async fn invoke(
                &self,
                _: ModuleToolContext,
                _: Map<String, Value>,
                _: Duration,
                _: CancellationToken,
            ) -> Result<ModuleToolResult, ModuleToolCallError> {
                Ok(ModuleToolResult::Completed {
                    payload: serde_json::json!({}),
                    replayed: false,
                })
            }
        }

        let hits = Arc::new(Hits(std::sync::atomic::AtomicUsize::new(0)));
        let call = |holds: bool, hits: Arc<Hits>| async move {
            let store = Store::open_memory().await.unwrap();
            let tool = ModuleTool::new(
                "documents",
                "ping",
                "ping",
                serde_json::json!({"type":"object"}),
                Duration::from_secs(2),
                Duration::from_secs(1),
                RiskClass::Read,
                Arc::new(DenyAdvertView),
                Arc::new(Hold(holds)),
                hits,
                store,
                "agent24-tools-test",
            )
            .unwrap();
            tool.call(&ctx(), &Map::new(), &CancellationToken::new())
                .await
        };
        let denied = call(false, Arc::clone(&hits)).await;
        assert!(denied.is_err(), "{denied:?}");
        assert_eq!(hits.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        call(true, Arc::clone(&hits)).await.unwrap();
        assert_eq!(hits.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    async fn module_fixture(name: &str, operation: &str, risk: RiskClass) -> Arc<dyn Tool> {
        let store = Store::open_memory().await.unwrap();
        Arc::new(
            ModuleTool::new(
                name,
                operation,
                "module fixture",
                serde_json::json!({"type":"object"}),
                Duration::from_secs(2),
                Duration::from_secs(1),
                risk,
                Arc::new(DenyAdvertView),
                Arc::new(DenyModuleToolAuthorization),
                Arc::new(ModuleFixtureRuntime),
                store,
                "agent24-tools-test",
            )
            .unwrap(),
        )
    }

    /// L6-F2 (FU-136): `documents.delete` with a file name never reaches a
    /// card; the model is told what the argument must be.
    #[tokio::test]
    async fn a_module_argument_off_its_pattern_is_refused_before_the_gate() {
        let store = Store::open_memory().await.unwrap();
        let tool = ModuleTool::new(
            "documents",
            "delete",
            "delete one document",
            serde_json::json!({ "type": "object", "required": ["document_id"], "properties": {
                "document_id": { "type": "string", "pattern": "^doc_[0-7][0-9A-HJKMNP-TV-Z]{25}$", "description": "its id, never its file name" }
            }}),
            Duration::from_secs(2),
            Duration::from_secs(1),
            RiskClass::External,
            Arc::new(DenyAdvertView),
            Arc::new(DenyModuleToolAuthorization),
            Arc::new(ModuleFixtureRuntime),
            store,
            "agent24-tools-test",
        )
        .unwrap();
        let registry = ToolRegistry::new()
            .with(Arc::new(tool))
            .with_gate(Arc::new(ExplodingGate));
        let input = serde_json::json!({ "document_id": "《中文测试合同.pdf》" });
        let out = registry
            .dispatch(
                "documents.delete",
                &ctx(),
                input.as_object().unwrap(),
                &CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(&out, Err(ToolError::Invalid(m)) if m.contains("document_id") && m.contains("never its file name")),
            "{out:?}"
        );
    }

    /// General (L6-F2): the pre-card check changes nothing for a tool that
    /// declares no pattern, nor for a value that matches one: such a call
    /// goes on to the grant and the card as before (here the fixture's grant
    /// lookup refuses it, as it did before this check existed).
    #[tokio::test]
    async fn a_module_argument_with_no_pattern_or_a_matching_one_goes_on_as_before() {
        for (schema, value) in [
            (
                serde_json::json!({ "type": "object", "properties": { "document_id": { "type": "string" } } }),
                "《中文测试合同.pdf》",
            ),
            (
                serde_json::json!({ "type": "object", "properties": { "document_id": { "type": "string", "pattern": "^doc_[0-7][0-9A-HJKMNP-TV-Z]{25}$" } } }),
                "doc_01K74Z3QJ8V5N2W9RTX6Y00001",
            ),
        ] {
            let store = Store::open_memory().await.unwrap();
            let tool = ModuleTool::new(
                "documents",
                "get",
                "a module tool",
                schema,
                Duration::from_secs(2),
                Duration::from_secs(1),
                RiskClass::External,
                Arc::new(DenyAdvertView),
                Arc::new(DenyModuleToolAuthorization),
                Arc::new(ModuleFixtureRuntime),
                store,
                "agent24-tools-test",
            )
            .unwrap();
            let registry = ToolRegistry::new()
                .with(Arc::new(tool))
                .with_gate(Arc::new(ExplodingGate));
            let input = serde_json::json!({ "document_id": value });
            let out = registry
                .dispatch(
                    "documents.get",
                    &ctx(),
                    input.as_object().unwrap(),
                    &CancellationToken::new(),
                )
                .await;
            assert!(
                matches!(&out, Err(ToolError::Failed(m)) if m.contains("permission_denied")),
                "{value}: {out:?}"
            );
        }
    }

    #[tokio::test]
    async fn module_tool_risk_override_cannot_relax_declared_risk() {
        let reg = ToolRegistry::new()
            .with(module_fixture("sample", "write", RiskClass::WriteLocal).await)
            .with_risk_overrides(Arc::new(FixedOverride("sample.write", RiskClass::Read)));

        assert_eq!(
            reg.tool_risk_class("sample.write"),
            Some(RiskClass::WriteLocal)
        );
        assert!(reg.tool_requires_approval("sample.write"));
    }

    #[tokio::test]
    async fn module_tool_registration_reports_duplicate_names_without_replacing_existing_tool() {
        let registry =
            ToolRegistry::new().with(module_fixture("sample", "write", RiskClass::Read).await);
        let mut registry = registry;
        assert!(matches!(
            registry.register_module_tool(
                module_fixture("sample", "write", RiskClass::External).await
            ),
            Err(error) if error.contains("duplicate tool name sample.write")
        ));
    }

    #[tokio::test]
    async fn registering_a_module_name_collision_keeps_the_existing_tool() {
        struct Existing;
        #[async_trait]
        impl Tool for Existing {
            fn requires_outbound_policy(&self) -> bool {
                false
            }

            fn info(&self) -> ToolInfo {
                ToolInfo::new("sample.read", "builtin", "existing", RiskClass::Read)
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type":"object"})
            }
            async fn call(
                &self,
                _: &ToolContext,
                _: &Map<String, Value>,
                _: &CancellationToken,
            ) -> Result<String, ToolError> {
                Ok("existing".to_owned())
            }
        }

        let reg = ToolRegistry::new()
            .with(Arc::new(Existing))
            .with(module_fixture("sample", "read", RiskClass::WriteLocal).await);
        let listed = reg.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].source, "builtin");
        assert_eq!(listed[0].risk_class, RiskClass::Read);
    }

    fn targeted_external_tool() -> Arc<dyn Tool> {
        struct Remote;
        #[async_trait]
        impl Tool for Remote {
            fn requires_outbound_policy(&self) -> bool {
                false
            }

            fn info(&self) -> ToolInfo {
                ToolInfo::new("mcp_post", "mcp", "post", RiskClass::External)
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type":"object"})
            }
            fn target_arg(&self) -> Option<String> {
                Some("channel".to_owned())
            }
            async fn call(
                &self,
                _ctx: &ToolContext,
                _input: &Map<String, Value>,
                _cancel: &CancellationToken,
            ) -> Result<String, ToolError> {
                Ok("ran".to_owned())
            }
        }
        Arc::new(Remote)
    }

    struct CountingReplayGate(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl ApprovalGate for CountingReplayGate {
        async fn check(
            &self,
            _info: &ToolInfo,
            _ctx: &ToolContext,
            _input: &Map<String, Value>,
            _standing_target: Option<&str>,
            _cancel: &CancellationToken,
        ) -> GateDecision {
            GateDecision::Allow
        }
        async fn settle_resumed(
            &self,
            _approval_id: &str,
            _decision: &Decision,
            _info: &ToolInfo,
            _ctx: &ToolContext,
            _standing_target: Option<&str>,
        ) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn resumed_target_grant_requires_recorded_target_to_match_payload() {
        let gate = Arc::new(CountingReplayGate(std::sync::atomic::AtomicUsize::new(0)));
        let reg = ToolRegistry::new()
            .with(targeted_external_tool())
            .with_gate(gate.clone());
        let input = serde_json::json!({"channel":"#ops"})
            .as_object()
            .unwrap()
            .clone();
        let decision = Decision {
            kind: "approve_for_target".to_owned(),
            reason: None,
            extra: Map::new(),
        };

        reg.settle_resumed("mcp_post", &ctx(), &input, "apr", &decision, Some("#other"))
            .await;
        assert_eq!(gate.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        reg.settle_resumed("mcp_post", &ctx(), &input, "apr", &decision, Some("#ops"))
            .await;
        assert_eq!(gate.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn user_may_relax_a_third_party_tool_and_the_gate_is_then_skipped() {
        let reg = ToolRegistry::new()
            .with(mcp_style_tool())
            .with_gate(Arc::new(ExplodingGate))
            .with_risk_overrides(Arc::new(FixedOverride("mcp_fs_read", RiskClass::Read)));

        assert_eq!(reg.tool_risk_class("mcp_fs_read"), Some(RiskClass::Read));
        assert!(!reg.tool_requires_approval("mcp_fs_read"));
        let out = reg
            .dispatch(
                "mcp_fs_read",
                &ctx(),
                &Map::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, "ran");
    }

    /// Durable resume (H3): a call whose approval was granted out of band runs
    /// via `execute_preapproved`, which must NOT consult the gate — the human
    /// already decided. `ExplodingGate` proves the gate is never touched even
    /// for an `external`, requires-approval tool.
    #[tokio::test]
    async fn execute_preapproved_runs_a_gated_tool_without_asking() {
        let reg = ToolRegistry::new()
            .with(mcp_style_tool()) // external → requires approval
            .with_gate(Arc::new(ExplodingGate));
        assert!(reg.tool_requires_approval("mcp_fs_read"));
        let out = reg
            .execute_preapproved(
                "mcp_fs_read",
                &ctx(),
                &Map::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            out, "ran",
            "the tool must run without the gate being consulted"
        );
    }

    /// "Already approved" authorises the side effect, not dispatch of a tool that
    /// was never dispatchable: the whitelist is still enforced.
    #[tokio::test]
    async fn execute_preapproved_still_enforces_the_whitelist() {
        let reg = ToolRegistry::new().with_unlisted(mcp_style_tool());
        let err = reg
            .execute_preapproved(
                "mcp_fs_read",
                &ctx(),
                &Map::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Denied(_)), "{err:?}");
    }

    /// The line the override rule draws: `external` on third-party code is a
    /// GUESS the user may correct; a builtin's class is KNOWLEDGE they may not
    /// overrule. Both relaxations here would otherwise be permanent holes —
    /// `read` stops the asking entirely, `external` quietly makes shell
    /// eligible for a standing grant under H4.
    #[test]
    fn a_builtin_may_not_be_relaxed() {
        let dir = tempfile::tempdir().unwrap();
        for attempt in [RiskClass::Read, RiskClass::External, RiskClass::WriteLocal] {
            let reg = ToolRegistry::builtin(dir.path().to_path_buf())
                .with_risk_overrides(Arc::new(FixedOverride("shell_exec", attempt)));
            assert_eq!(
                reg.tool_risk_class("shell_exec"),
                Some(RiskClass::Exec),
                "shell_exec must stay exec despite an override to {attempt:?}"
            );
            assert!(reg.tool_requires_approval("shell_exec"));
        }
    }

    /// Tightening is always the user's call, on anything.
    #[test]
    fn a_builtin_may_be_tightened() {
        let dir = tempfile::tempdir().unwrap();
        let reg = ToolRegistry::builtin(dir.path().to_path_buf())
            .with_risk_overrides(Arc::new(FixedOverride("fs_read", RiskClass::Exec)));
        assert_eq!(reg.tool_risk_class("fs_read"), Some(RiskClass::Exec));
        assert!(reg.tool_requires_approval("fs_read"));
        // The tightened read tool disappears; ordinary HTTP stays available.
        let advertised: Vec<String> = reg.adverts().into_iter().map(|a| a.name).collect();
        assert_eq!(advertised, vec!["http_fetch"]);
    }

    /// `GET /api/v1/tools` must describe what will actually happen on the next
    /// dispatch, not what the tool declared about itself.
    #[test]
    fn listing_reports_the_effective_class() {
        let reg = ToolRegistry::new()
            .with(mcp_style_tool())
            .with_risk_overrides(Arc::new(FixedOverride("mcp_fs_read", RiskClass::Read)));
        let listed = reg.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].risk_class, RiskClass::Read);
        assert!(!listed[0].requires_approval);
    }

    /// K1-6b.5f (David 2026-10-26): only what the host can trace or a
    /// receipt is Ordinary; a command's output, and any name the registry
    /// does not know, is Unknown.
    #[test]
    fn builtin_results_are_classified_by_the_host() {
        use agent24_store::SourceClassification::{Ordinary, Unknown};
        let registry = ToolRegistry::builtin(std::path::PathBuf::from("/nonexistent"));
        for (tool, classification) in [
            ("fs_read", Ordinary),
            ("fs_write", Ordinary),
            ("http_fetch", Ordinary),
            ("shell_exec", Unknown),
            ("no_such_tool", Unknown),
        ] {
            let source = registry.tool_result_source(tool);
            assert_eq!(source.classification, classification, "{tool}");
            assert_eq!(source.origin, format!("tool:{tool}"));
        }
    }

    /// H1 is an additive migration: the gating outcome must be byte-for-byte
    /// what it was before the risk classes existed. If a future edit changes a
    /// builtin's class, this test is where the behaviour change surfaces —
    /// which is the point. Update it deliberately, never to make CI green.
    #[test]
    fn builtin_classes_preserve_pre_h1_gating_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let reg = ToolRegistry::builtin(dir.path().to_path_buf());
        let expected = [
            ("fs_read", RiskClass::Read, false),
            ("http_fetch", RiskClass::Read, false),
            ("fs_write", RiskClass::WriteLocal, true),
            ("shell_exec", RiskClass::Exec, true),
        ];
        for (name, class, gated) in expected {
            assert_eq!(reg.tool_risk_class(name), Some(class), "{name}");
            assert_eq!(reg.tool_requires_approval(name), gated, "{name}");
        }
    }

    #[tokio::test]
    async fn slow_tool_hits_its_timeout_budget() {
        let reg = ToolRegistry::new().with(Arc::new(SlowTool));
        let started = std::time::Instant::now();
        let err = reg
            .dispatch("slow", &ctx(), &Map::new(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Timeout(_)), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_running_tool() {
        struct Hanging;
        #[async_trait]
        impl Tool for Hanging {
            fn requires_outbound_policy(&self) -> bool {
                false
            }

            fn info(&self) -> ToolInfo {
                ToolInfo::new("hang", "builtin", "", RiskClass::Read)
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            async fn call(
                &self,
                _ctx: &ToolContext,
                _input: &Map<String, Value>,
                cancel: &CancellationToken,
            ) -> Result<String, ToolError> {
                cancel.cancelled().await;
                Err(ToolError::Cancelled)
            }
        }
        let reg = ToolRegistry::new().with(Arc::new(Hanging));
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            c.cancel();
        });
        let started = std::time::Instant::now();
        let err = reg
            .dispatch("hang", &ctx(), &Map::new(), &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Cancelled), "{err}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn module_tool_authorization_defaults_to_denial_before_dispatch() {
        struct Runtime;
        #[async_trait]
        impl ModuleToolRuntime for Runtime {
            async fn check_available(&self, _: &str, _: &str) -> Result<(), ModuleToolCallError> {
                Ok(())
            }
            async fn invoke(
                &self,
                _: ModuleToolContext,
                _: Map<String, Value>,
                _: Duration,
                _: CancellationToken,
            ) -> Result<ModuleToolResult, ModuleToolCallError> {
                Err(ModuleToolCallError::ModuleUnavailable)
            }
        }
        assert!(
            ModuleTool::new(
                "m",
                "op",
                "description",
                serde_json::json!({"type":"object"}),
                Duration::from_secs(2),
                Duration::from_secs(1),
                RiskClass::External,
                Arc::new(DenyAdvertView),
                Arc::new(DenyModuleToolAuthorization),
                Arc::new(Runtime),
                agent24_store::Store::open_memory().await.unwrap(),
                "agent24d",
            )
            .unwrap()
            .call(&ctx(), &Map::new(), &CancellationToken::new())
            .await
            .unwrap_err()
            .to_string()
            .contains("permission_denied")
        );
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        let s = "中文中文中文";
        let t = truncate(s, 4);
        assert!(t.starts_with('中'));
        assert!(t.contains("truncated"));
        assert_eq!(truncate("short", 100), "short");
    }

    fn unknown_resource() -> EgressResource {
        EgressResource::local_only("unknown", "rev-1")
    }

    fn restricted_ctx() -> ToolContext {
        ctx().with_egress_resources(vec![unknown_resource()])
    }

    fn builtin_registry() -> (tempfile::TempDir, ToolRegistry) {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::builtin(dir.path().to_path_buf());
        (dir, registry)
    }

    struct AllowEgress;
    #[async_trait]
    impl EgressGate for AllowEgress {
        async fn check(
            &self,
            _request: &EgressRequest,
        ) -> Result<(), agent24_domain::EgressDecision> {
            Ok(())
        }
    }

    struct CountingApproval(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl ApprovalGate for CountingApproval {
        async fn check(
            &self,
            _info: &ToolInfo,
            _ctx: &ToolContext,
            _input: &Map<String, Value>,
            _standing_target: Option<&str>,
            _cancel: &CancellationToken,
        ) -> GateDecision {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            GateDecision::Allow
        }
    }

    fn touch(marker: &std::path::Path) -> Map<String, Value> {
        let mut input = Map::new();
        input.insert(
            "argv".to_owned(),
            serde_json::json!(["/usr/bin/touch", marker]),
        );
        input
    }

    fn advert(name: &str) -> ToolAdvert {
        ToolAdvert {
            name: name.to_owned(),
            description: String::new(),
            parameters: Value::Null,
        }
    }

    #[test]
    fn refused_by_sources_matches_each_builtin_egress_boundary() {
        let (_dir, registry) = builtin_registry();
        let restricted = restricted_ctx();
        assert!(registry.refused_by_sources("shell_exec", &restricted));
        assert!(registry.refused_by_sources("http_fetch", &restricted));
        assert!(!registry.refused_by_sources("fs_write", &restricted));
        assert!(!registry.refused_by_sources("fs_read", &restricted));
        let ordinary = ctx();
        assert!(!registry.refused_by_sources("shell_exec", &ordinary));
        assert!(!registry.refused_by_sources("http_fetch", &ordinary));
        assert!(!registry.refused_by_sources("fs_write", &ordinary));
        assert!(!registry.refused_by_sources("fs_read", &ordinary));
    }

    #[test]
    fn an_allowing_egress_gate_clears_http_fetch_but_not_shell_exec() {
        let dir = tempfile::tempdir().unwrap();
        let registry =
            ToolRegistry::builtin(dir.path().to_path_buf()).with_egress_gate(Arc::new(AllowEgress));
        let restricted = restricted_ctx();
        assert!(!registry.refused_by_sources("http_fetch", &restricted));
        assert!(registry.refused_by_sources("shell_exec", &restricted));
    }

    #[tokio::test]
    async fn restricted_shell_exec_is_denied_before_approval_and_does_not_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child-ran");
        let gate = Arc::new(CountingApproval(std::sync::atomic::AtomicUsize::new(0)));
        let registry = ToolRegistry::builtin(dir.path().to_path_buf()).with_gate(gate.clone());
        let err = registry
            .dispatch(
                "shell_exec",
                &restricted_ctx(),
                &touch(&marker),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        match err {
            ToolError::Denied(message) => assert_eq!(message, RESTRICTED_SOURCES_DENIAL),
            other => panic!("expected Denied, got {other}"),
        }
        assert_eq!(gate.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!marker.exists(), "a refused shell_exec must not spawn");

        let ordinary_gate = Arc::new(CountingApproval(std::sync::atomic::AtomicUsize::new(0)));
        let ordinary_registry =
            ToolRegistry::builtin(dir.path().to_path_buf()).with_gate(ordinary_gate.clone());
        let _ = ordinary_registry
            .dispatch(
                "shell_exec",
                &ctx(),
                &touch(&dir.path().join("ordinary")),
                &CancellationToken::new(),
            )
            .await;
        assert!(ordinary_gate.0.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }

    #[tokio::test]
    async fn execute_preapproved_denies_restricted_shell_exec_without_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child-ran");
        let registry = ToolRegistry::builtin(dir.path().to_path_buf());
        let err = registry
            .execute_preapproved(
                "shell_exec",
                &restricted_ctx(),
                &touch(&marker),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        match err {
            ToolError::Denied(message) => assert_eq!(message, RESTRICTED_SOURCES_DENIAL),
            other => panic!("expected Denied, got {other}"),
        }
        assert!(!marker.exists(), "a refused shell_exec must not spawn");
    }

    #[test]
    fn withhold_refused_by_sources_keeps_order_and_names_the_rest() {
        let (_dir, registry) = builtin_registry();
        let adverts = vec![
            advert("fs_read"),
            advert("shell_exec"),
            advert("http_fetch"),
            advert("fs_write"),
        ];
        let (kept, withheld) = registry.withhold_refused_by_sources(adverts, &restricted_ctx());
        let kept_names: Vec<&str> = kept.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(kept_names, ["fs_read", "fs_write"]);
        assert_eq!(withheld, ["shell_exec", "http_fetch"]);
    }

    // ── D③-S1: tools whose definition has a fingerprint ──────────────────────

    /// An external tool with a definition fingerprint, as `McpTool` is.
    struct Fingerprinted(&'static str);
    #[async_trait]
    impl Tool for Fingerprinted {
        fn requires_outbound_policy(&self) -> bool {
            false
        }
        fn info(&self) -> ToolInfo {
            ToolInfo::new("mcp_fx_post", "mcp", "post", RiskClass::External)
                .with_definition_fingerprint(Some(self.0.to_owned()))
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type":"object"})
        }
        fn definition_fingerprint(&self) -> Option<String> {
            Some(self.0.to_owned())
        }
        async fn call(
            &self,
            _: &ToolContext,
            _: &Map<String, Value>,
            _: &CancellationToken,
        ) -> Result<String, ToolError> {
            Ok("ran".to_owned())
        }
    }

    /// Relaxes `mcp_fx_post` to `read` at one fingerprint, and records every
    /// fingerprint it is asked about.
    struct BoundOverride {
        confirmed: &'static str,
        asked: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }
    impl RiskOverrides for BoundOverride {
        fn resolve(&self, tool_name: &str, fingerprint: Option<&str>) -> Option<RiskClass> {
            self.asked
                .lock()
                .unwrap()
                .push((tool_name.to_owned(), fingerprint.map(str::to_owned)));
            (fingerprint == Some(self.confirmed)).then_some(RiskClass::Read)
        }
    }

    struct SeenByGate(std::sync::Mutex<Vec<Option<String>>>);
    #[async_trait]
    impl ApprovalGate for SeenByGate {
        async fn check(
            &self,
            info: &ToolInfo,
            _: &ToolContext,
            _: &Map<String, Value>,
            _: Option<&str>,
            _: &CancellationToken,
        ) -> GateDecision {
            self.0
                .lock()
                .unwrap()
                .push(info.definition_fingerprint.clone());
            GateDecision::Allow
        }
    }

    /// The registry hands the tool's fingerprint to the override set, and the
    /// class follows: `read` at the confirmed definition, the declared
    /// `external` (so the gate is asked, and told the fingerprint) at another.
    #[tokio::test]
    async fn a_fingerprinted_tool_is_resolved_and_gated_with_its_fingerprint() {
        for (current, relaxed) in [("sha256:one", true), ("sha256:two", false)] {
            let overrides = Arc::new(BoundOverride {
                confirmed: "sha256:one",
                asked: std::sync::Mutex::new(Vec::new()),
            });
            let gate = Arc::new(SeenByGate(std::sync::Mutex::new(Vec::new())));
            let reg = ToolRegistry::new()
                .with(Arc::new(Fingerprinted(current)))
                .with_risk_overrides(overrides.clone())
                .with_gate(gate.clone());
            assert_eq!(
                reg.tool_risk_class("mcp_fx_post"),
                Some(if relaxed {
                    RiskClass::Read
                } else {
                    RiskClass::External
                })
            );
            assert_eq!(
                reg.list()[0].definition_fingerprint.as_deref(),
                Some(current)
            );
            assert_eq!(
                reg.fingerprinted_tools(),
                vec![("mcp_fx_post".to_owned(), current.to_owned())]
            );
            reg.dispatch(
                "mcp_fx_post",
                &ctx(),
                &Map::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let seen = gate.0.lock().unwrap().clone();
            if relaxed {
                assert!(seen.is_empty(), "a read tool is not gated");
            } else {
                assert_eq!(seen, vec![Some(current.to_owned())]);
            }
            assert!(
                overrides
                    .asked
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(name, fp)| name == "mcp_fx_post" && fp.as_deref() == Some(current))
            );
        }
    }

    /// An approval shown for one definition does not cover another.
    #[test]
    fn an_approval_covers_only_the_definition_it_was_asked_for() {
        let reg = ToolRegistry::new().with(Arc::new(Fingerprinted("sha256:two")));
        assert!(
            reg.check_approved_definition("mcp_fx_post", Some("sha256:two"))
                .is_ok()
        );
        for approved in [Some("sha256:one"), None] {
            assert!(matches!(
                reg.check_approved_definition("mcp_fx_post", approved),
                Err(ToolError::ApprovalStale)
            ));
        }
    }

    /// Regression: builtin and module tools have no fingerprint, none reaches
    /// the override set or the wire, and their approvals are never void for
    /// that reason.
    #[tokio::test]
    async fn builtin_and_module_tools_have_no_fingerprint_and_resolve_by_name() {
        let overrides = Arc::new(BoundOverride {
            confirmed: "sha256:one",
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let reg = ToolRegistry::builtin(std::env::temp_dir())
            .with(module_fixture("sample", "write", RiskClass::WriteLocal).await)
            .with_risk_overrides(overrides.clone());
        assert!(reg.fingerprinted_tools().is_empty());
        let listed = reg.list();
        assert!(listed.iter().any(|info| info.source == "builtin"));
        assert!(listed.iter().any(|info| info.source == "module"));
        for info in &listed {
            assert_eq!(info.definition_fingerprint, None, "{}", info.name);
            assert!(
                serde_json::to_value(info)
                    .unwrap()
                    .get("definition_fingerprint")
                    .is_none()
            );
            for approved in [None, Some("sha256:anything")] {
                assert!(reg.check_approved_definition(&info.name, approved).is_ok());
            }
        }
        let asked = overrides.asked.lock().unwrap();
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|(_, fingerprint)| fingerprint.is_none()));
    }
}
