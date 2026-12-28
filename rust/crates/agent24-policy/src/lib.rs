//! Agent24 approval system (C4).
//!
//! Fail-closed semantics throughout (SPEC-002 §1.4, ADR-026 hard constraint
//! #2): a pending approval resolves to a NEGATIVE outcome on every non-answer
//! path — timeout → `timed_out` (equivalent to deny), run cancellation /
//! dropped channel → `aborted`. The store row is authoritative; the in-memory
//! oneshot channel only wakes the waiting dispatch. Duplicate decisions lose
//! in the store's pending-only UPDATE and surface as 409s.
//!
//! Audit is double-written: full detail into the hash-chained audit table,
//! ids-only into logs (payloads never hit stderr).

pub mod consent_gate;
pub mod guardian;
pub mod overrides;
pub mod tool_summary;
pub mod write_scope;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use guardian::{AssessInput, Guardian, GuardianDecision};

use agent24_core::util::{now_iso8601, ulid};
use agent24_protocol::{
    Approval, ApprovalResolvedPayload, ApprovalStatus, Decision, EventBody, RiskClass,
};
use agent24_store::{Store, StoreError};
use serde_json::{Map, Value};
use std::sync::Mutex;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use agent24_tools::{ApprovalGate, GateDecision, ToolContext, summarize_input};
use async_trait::async_trait;

/// Decision types the server offers on a C4 approval (open set, server-driven —
/// UIs render exactly this list).
pub const AVAILABLE_DECISIONS: [&str; 4] = ["approve", "approve_for_session", "deny", "abort"];

/// The decisions offered for ONE approval (H4).
///
/// Three rules, applied when each approval is created:
///
/// 1. `approve_for_target` appears only when this call is eligible — the tool
///    is `external` AND declares a target argument AND the call filled it.
/// 2. `approve_for_session` DISAPPEARS for `external` tools. Adding a narrow
///    option beside the broad one would not have helped: a user faced with
///    "allow this address" and "allow this tool" picks the one that stops the
///    prompting, and the broad grant then covers every address that tool can
///    reach. Making the safe option the only option is the whole mechanism.
///
/// 3. A module call with `per_call_approval=true` gets neither standing option.
///    The broker also skips matching existing grants before it creates the
///    approval.
/// 4. Builtin `exec` and `write_local` also get no `approve_for_session`.
///    A session-wide tool grant is not an exact target (L-APPR-5 / L-APPR-8).
///    An outside `fs_write` may still offer `approve_for_target` for one
///    canonical directory. A confirmed workspace root is not wired yet.
pub fn decisions_for(
    risk: RiskClass,
    standing_target: Option<&str>,
    source: &str,
    per_call_approval: bool,
) -> Vec<String> {
    let mut out = vec!["approve".to_owned()];
    if source == "module" && per_call_approval {
        // Per-call module approvals may only authorize this invocation.
    } else if risk.standing_grant_eligible() {
        if standing_target.is_some() {
            out.push("approve_for_target".to_owned());
        }
    } else if session_wide_grant_allowed(risk) {
        out.push("approve_for_session".to_owned());
    }
    out.push("deny".to_owned());
    out.push("abort".to_owned());
    out
}

/// How a gated dispatch should proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    /// Denied but the run continues (the reason goes back to the model)
    Denied(String),
    /// Deny AND cancel the whole run
    Aborted(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("approval {0} not found")]
    NotFound(String),
    #[error("approval {0} already resolved")]
    AlreadyResolved(String),
    #[error("invalid decision: {0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One gated dispatch, as handed to [`ApprovalBroker::request`].
///
/// A struct rather than a parameter list because the list had already reached
/// nine same-shaped arguments and H4 adds three more — `&str` positional args
/// of the same type are exactly what silently transposes.
pub struct ApprovalRequest<'a> {
    pub run_id: &'a str,
    pub session_id: Option<&'a str>,
    /// Set when the run was fired by a schedule — the owner of any standing
    /// grant minted here (H4).
    pub schedule_id: Option<&'a str>,
    pub tool_call_id: &'a str,
    pub tool: &'a str,
    /// Registry origin, used to keep module tools' per-call approvals isolated
    /// from standing grants created for other tool implementations.
    pub source: &'a str,
    /// Open enum used by the always-review policy: exec | fs_write | network | module
    pub kind: &'a str,
    /// EFFECTIVE class (declared + user overrides), not the declared one.
    pub risk: RiskClass,
    /// Whether this call requires an approval every time, independent of
    /// standing grants. Module WriteLocal/Exec/External calls set this true.
    pub per_call_approval: bool,
    /// This call's value for the tool's declared target argument, if any.
    pub standing_target: Option<&'a str>,
    /// The tool's definition fingerprint, for a tool that has one (D③-S1).
    /// A standing grant matches only at the fingerprint it was given for.
    pub tool_fingerprint: Option<&'a str>,
    pub summary: String,
    pub payload: Map<String, Value>,
    /// Builtin workspace root for L-APPR-8. Absent means no confirmed root.
    pub workspace_root: Option<&'a Path>,
    /// Parent directory captured before the gate. When set, this is the only
    /// directory the grant may name. The raw path is not resolved again.
    pub captured_write_directory: Option<&'a Path>,
}

/// What an approved decision needs in order to mint the right kind of grant.
struct GrantCtx {
    /// Broad in-memory session grant scope (session id, or run id when there is
    /// no session).
    scope: String,
    tool: String,
    /// Durable owner for a target-scoped grant, when one exists.
    scope_kind: Option<&'static str>,
    scope_id: Option<String>,
    /// The exact target this call named, when it is eligible for a grant.
    target: Option<String>,
    /// The definition a grant minted here is given for (D③-S1).
    tool_fingerprint: Option<String>,
}

/// A `(session, tool)` grant is only still offered for `Read`.
///
/// `Exec` is asked on every call when the default always-review list includes
/// exec. `WriteLocal` may later hold a path-scoped grant; a grant of the tool
/// itself is not that. A Guardian can still auto-approve WriteLocal, and can
/// auto-approve Exec if always-review is explicitly emptied. That is existing
/// behavior, not a session grant.
fn session_wide_grant_allowed(risk: RiskClass) -> bool {
    matches!(risk, RiskClass::Read)
}

fn write_decisions(
    mut offered: Vec<String>,
    risk: RiskClass,
    tool: &str,
    directory: Option<&str>,
) -> Vec<String> {
    if risk == RiskClass::WriteLocal && tool == "fs_write" && directory.is_some() {
        let target = "approve_for_target".to_owned();
        if !offered.contains(&target) {
            offered.insert(1, target);
        }
    }
    offered
}

fn classify_write(
    source: &str,
    tool: &str,
    risk: RiskClass,
    workspace_root: Option<&Path>,
    payload: &Map<String, Value>,
    captured_write_directory: Option<&Path>,
) -> Option<write_scope::WriteLocation> {
    if source != "builtin" || tool != "fs_write" || risk != RiskClass::WriteLocal {
        return None;
    }
    if let Some(path) = captured_write_directory {
        let Some(directory) = path.to_str() else {
            return Some(write_scope::WriteLocation::AskWithoutDirectoryGrant);
        };
        if write_scope::directory_grant_forbidden(path) {
            return Some(write_scope::WriteLocation::AskWithoutDirectoryGrant);
        }
        return Some(write_scope::WriteLocation::Outside {
            directory: directory.to_owned(),
        });
    }
    let raw = payload.get("path").and_then(Value::as_str)?;
    Some(write_scope::classify_builtin_write(workspace_root, raw))
}

/// Where a standing grant would live: the schedule if one fired this run, else
/// the session. Schedule wins because that is what the user was consenting to —
/// "this automation may post there", not "this conversation may".
fn grant_scope<'a>(
    session_id: Option<&'a str>,
    schedule_id: Option<&'a str>,
) -> Option<(&'static str, &'a str)> {
    if let Some(id) = schedule_id {
        return Some(("schedule", id));
    }
    session_id.map(|id| ("session", id))
}

fn grant_ctx(
    run_id: &str,
    session_id: Option<&str>,
    schedule_id: Option<&str>,
    tool: &str,
    risk: RiskClass,
    standing_target: Option<&str>,
    tool_fingerprint: Option<&str>,
) -> GrantCtx {
    let scope = session_id.unwrap_or(run_id).to_owned();
    let durable_scope = grant_scope(session_id, schedule_id);
    let target = risk
        .standing_grant_eligible()
        .then_some(standing_target)
        .flatten()
        .filter(|_| durable_scope.is_some());
    GrantCtx {
        scope,
        tool: tool.to_owned(),
        scope_kind: durable_scope.map(|(kind, _)| kind),
        scope_id: durable_scope.map(|(_, id)| id.to_owned()),
        target: target.map(str::to_owned),
        tool_fingerprint: tool_fingerprint.map(str::to_owned),
    }
}

pub struct ApprovalBroker {
    store: Store,
    emit: Arc<dyn Fn(EventBody) + Send + Sync>,
    /// approval_id → the waiting dispatch. std Mutex (never held across an
    /// await) so a Drop guard can clean it even when the waiting future is
    /// dropped mid-wait. The store row stays the single arbiter.
    pending: Mutex<HashMap<String, oneshot::Sender<Decision>>>,
    /// approve_for_session grants: (scope, tool) — scope is the session id,
    /// falling back to the run id for session-less runs. Bounded: on
    /// overflow the set is CLEARED (fail-closed — users get re-asked).
    grants: Mutex<HashSet<(String, String)>>,
    /// D3 auto-approver. When present, a low-risk verdict skips the human ask;
    /// absent (the default) means every gated call goes to a human.
    guardian: Option<Arc<Guardian>>,
    timeout: Duration,
}

const MAX_GRANTS: usize = 1024;

/// Removes the pending-map entry when the waiting future is dropped for any
/// reason — nothing may leak a sender (the watchdog then times the row out).
struct PendingGuard<'a> {
    broker: &'a ApprovalBroker,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.broker.pending.lock() {
            map.remove(&self.id);
        }
    }
}

impl ApprovalBroker {
    pub fn new(
        store: Store,
        emit: Arc<dyn Fn(EventBody) + Send + Sync>,
        timeout: Duration,
    ) -> Arc<Self> {
        Self::with_guardian(store, emit, timeout, None)
    }

    /// Build a broker fronted by a [`Guardian`]. A low-risk verdict from the
    /// guardian auto-approves (audited, no human ask); every other outcome —
    /// high-risk, an unavailable/garbled model, or a hard-listed kind — falls
    /// through to the normal human approval flow.
    pub fn with_guardian(
        store: Store,
        emit: Arc<dyn Fn(EventBody) + Send + Sync>,
        timeout: Duration,
        guardian: Option<Arc<Guardian>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            emit,
            pending: Mutex::new(HashMap::new()),
            grants: Mutex::new(HashSet::new()),
            guardian,
            timeout,
        })
    }

    /// Append an audit record, propagating the store error. Used where the
    /// audit is a HARD precondition (an unattended auto-approval).
    async fn try_audit(&self, action: &str, detail: &Value) -> std::result::Result<(), StoreError> {
        self.store
            .append_audit(&now_iso8601(), "policy", action, detail)
            .await
            .map(|_| ())
    }

    async fn audit(&self, action: &str, detail: Value) {
        if let Err(err) = self.try_audit(action, &detail).await {
            tracing::error!("audit append failed: {err}");
        }
    }

    /// Block until the approval is decided (or fails closed). Called from the
    /// tool dispatch path via [`BrokerGate`].
    pub async fn request(&self, req: ApprovalRequest<'_>, cancel: &CancellationToken) -> Verdict {
        let ApprovalRequest {
            run_id,
            session_id,
            schedule_id,
            tool_call_id,
            tool,
            source,
            kind,
            risk,
            per_call_approval,
            standing_target,
            tool_fingerprint,
            summary,
            payload,
            workspace_root,
            captured_write_directory,
        } = req;
        let module_per_call = source == "module" && per_call_approval;
        // A target-scoped grant is only offerable when there is something
        // durable to hang it on. A transient run's id never recurs, so a grant
        // scoped to it could never match again — offering it would be a button
        // that silently does nothing.
        let mut grant_ctx = grant_ctx(
            run_id,
            session_id,
            schedule_id,
            tool,
            risk,
            if module_per_call {
                None
            } else {
                standing_target
            },
            tool_fingerprint,
        );
        let scope = grant_ctx.scope.clone();
        let grant_scope = grant_scope(session_id, schedule_id);
        let write_location = classify_write(
            source,
            tool,
            risk,
            workspace_root,
            &payload,
            captured_write_directory,
        );
        if matches!(
            write_location,
            Some(write_scope::WriteLocation::InsideConfirmedRoot)
        ) {
            let detail = serde_json::json!({
                "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                "kind": kind, "reason": "confirmed_workspace_root"
            });
            if self
                .try_audit("approval.workspace_write_allowed", &detail)
                .await
                .is_ok()
            {
                return Verdict::Approved;
            }
        }
        if let Some(write_scope::WriteLocation::Outside { directory }) = &write_location
            && grant_ctx.scope_kind.is_some()
        {
            grant_ctx.target = Some(directory.clone());
        }
        let offer_target = grant_ctx.target.as_deref();

        // Set when this call is asked although the user had authorised the
        // tool, because its definition is no longer the one they saw (D③-S1).
        let mut definition_changed: Option<Value> = None;

        // Standing grant (H4): persistent, and matched on the EXACT target —
        // and, for a tool that has a definition fingerprint, on the exact
        // definition the grant was given for.
        if !module_per_call && let (Some((kind_s, id)), Some(target)) = (grant_scope, offer_target)
        {
            match self
                .store
                .standing_grant_exists(kind_s, id, tool, target, tool_fingerprint)
                .await
            {
                Ok(true) => {
                    self.audit(
                        "approval.standing_grant_used",
                        serde_json::json!({
                            "run_id": run_id, "tool": tool, "target": target,
                            "scope_kind": kind_s, "scope_id": id,
                        }),
                    )
                    .await;
                    return Verdict::Approved;
                }
                Ok(false) => {
                    if tool_fingerprint.is_some()
                        && self
                            .store
                            .standing_grant_recorded(kind_s, id, tool, target)
                            .await
                            .unwrap_or(false)
                    {
                        definition_changed = Some(serde_json::json!({
                            "standing_grant": { "scope_kind": kind_s, "scope_id": id, "target": target },
                        }));
                    }
                }
                // Fail closed: an unreadable grant table means we ask a human,
                // never that we assume a grant exists.
                Err(err) => {
                    tracing::error!("standing grant lookup failed ({err}); asking a human")
                }
            }
        }
        // A risk override that covered this tool under another definition no
        // longer lowers its class, which is why the call is here at all.
        if definition_changed.is_none()
            && let Some(fingerprint) = tool_fingerprint
            && let Ok(overrides) = overrides::RiskOverrideStore::load(&self.store).await
            && let overrides::OverrideBinding::NotConfirmed {
                pattern,
                changed: true,
            } = overrides.binding_for(tool, fingerprint)
        {
            definition_changed = Some(serde_json::json!({ "risk_override": pattern }));
        }
        if let Some(previous) = &definition_changed {
            self.audit(
                "mcp.tool_definition_changed",
                serde_json::json!({
                    "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                    "fingerprint": tool_fingerprint, "no_longer_applies": previous,
                }),
            )
            .await;
        }

        // Broad session grant. Deliberately NOT consulted for external tools:
        // they can no longer mint one (see `decisions_for`), and a grant minted
        // before H4 must not keep authorising every address afterwards.
        let granted = session_wide_grant_allowed(risk)
            && !module_per_call
            && !risk.standing_grant_eligible()
            && self
                .grants
                .lock()
                .map(|g| g.contains(&(scope.clone(), tool.to_owned())))
                .unwrap_or(false);
        if granted {
            self.audit(
                "approval.auto_granted",
                serde_json::json!({ "run_id": run_id, "tool": tool, "scope": scope }),
            )
            .await;
            return Verdict::Approved;
        }

        // D3 Guardian: a low-risk verdict auto-approves (audited, no human ask);
        // every other outcome falls through to the human flow below. Fail-closed
        // — the guardian never DENIES here, only "approve now" or "ask a human".
        //
        // NOTE ON ORDERING: the guardian is consulted AFTER the session-grant
        // fast path above. A prior `approve_for_session` is an EXPLICIT human
        // pre-authorisation and outranks the model's per-call opinion, so a
        // granted (session, tool) never re-consults the guardian — by design.
        if write_location.is_none()
            && let Some(guardian) = &self.guardian
        {
            let assess = AssessInput {
                tool,
                kind,
                summary: &summary,
                payload: &payload,
            };
            // Bound the assessment by the approval timeout: a stuck local model
            // must not hang the dispatch. Cancellation is already threaded into
            // evaluate(); this backstops a model that hangs without cancelling.
            // On timeout we fail closed to a human (AssessorUnavailable).
            let decision = match tokio::time::timeout(
                self.timeout,
                guardian.evaluate(&assess, cancel),
            )
            .await
            {
                Ok(decision) => decision,
                Err(_) => GuardianDecision::Escalate(guardian::Escalation::AssessorUnavailable(
                    "assessment timed out".to_owned(),
                )),
            };
            match decision {
                GuardianDecision::AutoApprove(_) if module_per_call => {
                    // L-APPR-5 requires a human decision on every module call;
                    // Guardian approval is also an automatic decision.
                    self.audit(
                        "approval.guardian_escalated",
                        serde_json::json!({
                            "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                            "kind": kind, "reason": "module_per_call_approval",
                        }),
                    )
                    .await;
                }
                GuardianDecision::AutoApprove(assessment) => {
                    // No human saw this call, so the audit must prove WHAT was
                    // auto-approved — full payload, not just the summary (the
                    // human path's approval.required does the same). The audit
                    // is a HARD precondition: if it cannot be recorded we must
                    // NOT auto-approve — fall through to a human instead.
                    let detail = serde_json::json!({
                        "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                        "kind": kind, "risk_level": "low",
                        "rationale": assessment.rationale, "summary": summary,
                        "payload": payload,
                    });
                    match self.try_audit("approval.auto_approved", &detail).await {
                        Ok(()) => {
                            tracing::info!("guardian auto-approved {tool} for run {run_id}");
                            return Verdict::Approved;
                        }
                        Err(err) => {
                            // Fail-closed: no audit → no auto-approval. Best-effort
                            // record of the downgrade, then the human flow runs.
                            tracing::error!(
                                "guardian auto-approval audit failed ({err}); escalating to human"
                            );
                            self.audit(
                                "approval.guardian_escalated",
                                serde_json::json!({
                                    "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                                    "kind": kind, "reason": "audit_failed",
                                }),
                            )
                            .await;
                        }
                    }
                }
                GuardianDecision::Escalate(reason) => {
                    // Record WHY the guardian handed this to a human, then fall
                    // through to the normal pending-approval flow.
                    self.audit(
                        "approval.guardian_escalated",
                        serde_json::json!({
                            "run_id": run_id, "tool": tool, "tool_call_id": tool_call_id,
                            "kind": kind, "reason": reason.reason_code(),
                            "detail": reason.detail(),
                        }),
                    )
                    .await;
                    tracing::info!(
                        "guardian escalated {tool} for run {run_id}: {}",
                        reason.reason_code()
                    );
                }
            }
        }

        let now = now_iso8601();
        let approval = Approval {
            tool_fingerprint: tool_fingerprint.map(str::to_owned),
            definition_changed: definition_changed.is_some(),
            id: format!("apr_{}", ulid()),
            run_id: run_id.to_owned(),
            tool_call_id: tool_call_id.to_owned(),
            kind: kind.to_owned(),
            summary,
            payload,
            available_decisions: write_decisions(
                decisions_for(risk, offer_target, source, per_call_approval),
                risk,
                tool,
                offer_target,
            ),
            standing_target: offer_target.map(str::to_owned),
            status: ApprovalStatus::Pending,
            decision: None,
            expires_at: agent24_core::util::iso8601_after(self.timeout),
            created_at: now,
            decided_at: None,
        };
        self.run_pending_approval(approval, grant_ctx, run_id, tool, tool_call_id, cancel)
            .await
    }

    /// The shared human-approval tail: register the resolver, persist the row
    /// (fail-closed if it can't), arm the timeout watchdog, emit + audit, then
    /// await a decision / timeout / cancel. Both the normal gated path
    /// ([`request`], after its grant + Guardian fast-paths) and the plan-mode
    /// path ([`request_plan`], which deliberately has neither) funnel through
    /// here so the fail-closed resolution logic lives in exactly one place.
    async fn run_pending_approval(
        &self,
        approval: Approval,
        grant_ctx: GrantCtx,
        run_id: &str,
        tool: &str,
        tool_call_id: &str,
        cancel: &CancellationToken,
    ) -> Verdict {
        // Sender registered BEFORE the row becomes visible: a polling client
        // that resolves the instant the row appears always finds the sender.
        let (tx, mut rx) = oneshot::channel::<Decision>();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(approval.id.clone(), tx);
        }
        let guard = PendingGuard {
            broker: self,
            id: approval.id.clone(),
        };
        if let Err(err) = self.store.insert_approval(&approval).await {
            tracing::error!("approval persist failed: {err}");
            drop(guard);
            // Fail closed: an approval that cannot be recorded is denied
            return Verdict::Denied("approval could not be recorded (fail-closed)".to_owned());
        }
        // Watchdog backstop: if this waiting future is dropped (task killed,
        // panic elsewhere) the row must still fail closed. The pending-only
        // UPDATE makes the normal paths win harmlessly (Conflict → no-op).
        {
            let store = self.store.clone();
            let emit = Arc::clone(&self.emit);
            let id = approval.id.clone();
            let run_id = run_id.to_owned();
            let after = self.timeout + Duration::from_secs(1);
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                if store
                    .resolve_approval(&id, ApprovalStatus::TimedOut, None, now_iso8601())
                    .await
                    .is_ok()
                {
                    tracing::warn!("approval {id} force-timed-out by watchdog");
                    (emit)(EventBody::ApprovalResolved(ApprovalResolvedPayload {
                        approval_id: id.clone(),
                        run_id: run_id.clone(),
                        decision_type: "timed_out".to_owned(),
                    }));
                    // The fail-closed backstop must be audited like every
                    // other resolution path (review C4 R2)
                    if let Err(err) = store
                        .append_audit(
                            &now_iso8601(),
                            "policy",
                            "approval.resolved",
                            &serde_json::json!({
                                "approval_id": id, "run_id": run_id,
                                "resolution": "timed_out", "via": "watchdog",
                            }),
                        )
                        .await
                    {
                        tracing::error!("watchdog audit append failed: {err}");
                    }
                }
            });
        }
        (self.emit)(EventBody::ApprovalRequired(Box::new(approval.clone())));
        self.audit(
            "approval.required",
            serde_json::json!({
                "approval_id": approval.id, "run_id": run_id,
                "tool": tool, "tool_call_id": tool_call_id,
                // Chain the full content: the audit log must prove WHAT was
                // asked, not merely that an id existed (review C4)
                "summary": approval.summary,
                "payload": approval.payload,
                "available_decisions": approval.available_decisions,
                "expires_at": approval.expires_at,
            }),
        )
        .await;
        tracing::info!("approval {} pending for run {run_id}", approval.id);

        let id = approval.id.clone();
        let verdict = tokio::select! {
            decision = &mut rx => match decision {
                Ok(decision) => self.apply_decision(&id, &grant_ctx, decision).await,
                // Sender dropped without a decision — treat as abort
                Err(_) => Verdict::Aborted("approval channel dropped".to_owned()),
            },
            () = tokio::time::sleep(self.timeout) => {
                match self
                    .store
                    .resolve_approval(&id, ApprovalStatus::TimedOut, None, now_iso8601())
                    .await
                {
                    Ok(_) => {
                        self.broadcast_resolution(&id, run_id, "timed_out").await;
                        Verdict::Denied("approval timed out (fail-closed)".to_owned())
                    }
                    // A decision won the race against the timeout — the row
                    // (single arbiter) tells us which; never block on the
                    // channel here (fail-closed, review C4)
                    Err(StoreError::Conflict(_)) => self.verdict_from_row(&id, &grant_ctx).await,
                    Err(err) => {
                        tracing::error!("approval timeout persist failed: {err}");
                        Verdict::Denied("approval store error (fail-closed)".to_owned())
                    }
                }
            }
            () = cancel.cancelled() => {
                match self
                    .store
                    .resolve_approval(&id, ApprovalStatus::Aborted, None, now_iso8601())
                    .await
                {
                    Ok(_) => self.broadcast_resolution(&id, run_id, "aborted").await,
                    Err(err) => tracing::debug!("approval abort persist skipped: {err}"),
                }
                Verdict::Aborted("run cancelled while approval pending".to_owned())
            }
        };
        drop(guard);
        verdict
    }

    /// H8 plan-mode approval — the human ALWAYS decides. Unlike [`request`],
    /// this deliberately skips the standing-grant and Guardian fast-paths: a
    /// plan unlocks the full tool set for the rest of the run, so a model may
    /// never auto-approve its own exit from read-only, and no session grant can
    /// pre-authorise it. Decisions are exactly approve / deny.
    pub async fn request_plan(
        &self,
        run_id: &str,
        session_id: Option<&str>,
        tool_call_id: &str,
        summary: String,
        payload: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Verdict {
        let approval = Approval {
            tool_fingerprint: None,
            definition_changed: false,
            id: format!("apr_{}", ulid()),
            run_id: run_id.to_owned(),
            tool_call_id: tool_call_id.to_owned(),
            kind: "plan".to_owned(),
            summary,
            payload,
            available_decisions: vec!["approve".to_owned(), "deny".to_owned()],
            standing_target: None,
            status: ApprovalStatus::Pending,
            decision: None,
            expires_at: agent24_core::util::iso8601_after(self.timeout),
            created_at: now_iso8601(),
            decided_at: None,
        };
        // No target, no session/schedule grant scope — a plan approval mints
        // nothing durable, so apply_decision only resolves the row.
        let grant_ctx = GrantCtx {
            scope: session_id.unwrap_or(run_id).to_owned(),
            tool: "propose_plan".to_owned(),
            scope_kind: None,
            scope_id: None,
            target: None,
            tool_fingerprint: None,
        };
        self.run_pending_approval(
            approval,
            grant_ctx,
            run_id,
            "propose_plan",
            tool_call_id,
            cancel,
        )
        .await
    }

    /// Derive the verdict from the authoritative store row (used when a
    /// concurrent resolution won a race). Fail-closed on anything unexpected.
    async fn verdict_from_row(&self, id: &str, ctx: &GrantCtx) -> Verdict {
        match self.store.get_approval(id).await {
            Ok(Some(row)) => match row.status {
                ApprovalStatus::Approved => {
                    // The winning decision may have carried a grant with it;
                    // replay that side effect here so a lost race still leaves
                    // the same state a won one would have.
                    if let Some(decision) = row.decision.clone() {
                        return self.apply_decision(id, ctx, decision).await;
                    }
                    Verdict::Approved
                }
                ApprovalStatus::Denied => Verdict::Denied(format!(
                    "denied by user: {}",
                    row.decision
                        .as_ref()
                        .and_then(|d| d.reason.as_deref())
                        .unwrap_or("no reason given")
                )),
                ApprovalStatus::Aborted => Verdict::Aborted("aborted by user".to_owned()),
                ApprovalStatus::TimedOut => {
                    Verdict::Denied("approval timed out (fail-closed)".to_owned())
                }
                ApprovalStatus::Pending => {
                    Verdict::Denied("approval in inconsistent state (fail-closed)".to_owned())
                }
            },
            other => {
                tracing::error!("approval {id} row unreadable after conflict: {other:?}");
                Verdict::Denied("approval store error (fail-closed)".to_owned())
            }
        }
    }

    fn grant(&self, scope: &str, tool: &str) {
        if let Ok(mut grants) = self.grants.lock() {
            if grants.len() >= MAX_GRANTS {
                // Fail-closed bound: clearing only means users get re-asked
                tracing::warn!("session-grant set full ({MAX_GRANTS}); clearing");
                grants.clear();
            }
            grants.insert((scope.to_owned(), tool.to_owned()));
        }
    }

    /// Persist a target-scoped standing grant (H4).
    ///
    /// The write is a HARD precondition for treating the call as pre-authorised
    /// beyond this one time: if it fails, the call still proceeds (a human just
    /// approved it) but no grant is recorded, so the next call asks again.
    /// Failing the other way — proceeding as if granted — would leave a
    /// permission the user believes exists and the daemon cannot show them.
    async fn record_standing_grant(
        &self,
        approval_id: &str,
        scope_kind: &str,
        scope_id: &str,
        tool: &str,
        target: &str,
        tool_fingerprint: Option<&str>,
    ) {
        let grant = agent24_store::StandingGrant {
            id: format!("sg_{}", ulid()),
            scope_kind: scope_kind.to_owned(),
            scope_id: scope_id.to_owned(),
            tool: tool.to_owned(),
            target: target.to_owned(),
            created_at: now_iso8601(),
            tool_fingerprint: tool_fingerprint.map(str::to_owned),
        };
        match self.store.insert_standing_grant(&grant).await {
            Ok(()) => {
                self.audit(
                    "approval.standing_grant_created",
                    serde_json::json!({
                        "approval_id": approval_id, "grant_id": grant.id,
                        "scope_kind": scope_kind, "scope_id": scope_id,
                        "tool": tool, "target": target,
                    }),
                )
                .await;
            }
            Err(err) => tracing::error!(
                "standing grant for {tool} → {target} not recorded ({err}); the next call will ask again"
            ),
        }
    }

    /// Interpret a decision that already won the store transition.
    async fn apply_decision(
        &self,
        approval_id: &str,
        ctx: &GrantCtx,
        decision: Decision,
    ) -> Verdict {
        match decision.kind.as_str() {
            "approve" => Verdict::Approved,
            "approve_for_session" => {
                self.grant(&ctx.scope, &ctx.tool);
                self.audit(
                    "approval.session_grant",
                    serde_json::json!({
                        "approval_id": approval_id, "scope": ctx.scope, "tool": ctx.tool,
                    }),
                )
                .await;
                Verdict::Approved
            }
            "approve_for_target" => {
                // Re-check eligibility at apply time rather than trusting that
                // the offer list was respected: `resolve` validates the decision
                // against available_decisions, but this is the write that grants
                // lasting authority, so it verifies its own preconditions.
                match (
                    ctx.scope_kind,
                    ctx.scope_id.as_deref(),
                    ctx.target.as_deref(),
                ) {
                    (Some(kind), Some(id), Some(target)) => {
                        self.record_standing_grant(
                            approval_id,
                            kind,
                            id,
                            &ctx.tool,
                            target,
                            ctx.tool_fingerprint.as_deref(),
                        )
                        .await;
                        Verdict::Approved
                    }
                    _ => {
                        tracing::error!(
                            "approval {approval_id}: approve_for_target without an eligible \
                             target; approving this call only"
                        );
                        Verdict::Approved
                    }
                }
            }
            "deny" => Verdict::Denied(format!(
                "denied by user: {}",
                decision.reason.as_deref().unwrap_or("no reason given")
            )),
            "abort" => Verdict::Aborted("aborted by user".to_owned()),
            other => {
                // resolve() validates against available_decisions, so this is
                // unreachable in practice — fail closed anyway
                tracing::error!("approval {approval_id}: unknown decision type {other}");
                Verdict::Denied(format!("unknown decision type {other} (fail-closed)"))
            }
        }
    }

    async fn broadcast_resolution(&self, approval_id: &str, run_id: &str, resolution: &str) {
        (self.emit)(EventBody::ApprovalResolved(ApprovalResolvedPayload {
            approval_id: approval_id.to_owned(),
            run_id: run_id.to_owned(),
            decision_type: resolution.to_owned(),
        }));
        self.audit(
            "approval.resolved",
            serde_json::json!({ "approval_id": approval_id, "run_id": run_id, "resolution": resolution }),
        )
        .await;
        tracing::info!("approval {approval_id} resolved: {resolution}");
    }

    /// Durable expiry sweep used at daemon startup and by the periodic
    /// recovery loop.  The store CAS chooses the winners; only those rows are
    /// announced and audited here, so repeated scans are side-effect free.
    pub async fn timeout_expired(&self, now: &str) -> Result<u64, StoreError> {
        for draft in self.store.remind_due_drafts(now).await? {
            (self.emit)(EventBody::ApprovalRequired(Box::new(draft)));
        }
        let expired = self.store.timeout_expired_approvals(now).await?;
        for (approval_id, run_id) in &expired {
            self.broadcast_resolution(approval_id, run_id, "timed_out")
                .await;
        }
        Ok(expired.len() as u64)
    }

    /// Apply a client decision (REST `POST /api/v1/approvals/{id}`).
    /// Store-first: the pending-only UPDATE is the single arbiter, so a
    /// duplicate/late decision surfaces as 409 and is discarded.
    pub async fn resolve(&self, id: &str, decision: Decision) -> Result<Approval, ResolveError> {
        let approval = self
            .store
            .get_approval(id)
            .await?
            .ok_or_else(|| ResolveError::NotFound(id.to_owned()))?;
        // 409 comes BEFORE decision validation: a bad decision against an
        // already-resolved approval is still "already resolved" per openapi
        if approval.status != ApprovalStatus::Pending {
            return Err(ResolveError::AlreadyResolved(id.to_owned()));
        }
        if !approval
            .available_decisions
            .iter()
            .any(|d| d == &decision.kind)
        {
            return Err(ResolveError::Invalid(format!(
                "decision type {} is not offered (available: {})",
                decision.kind,
                approval.available_decisions.join(", ")
            )));
        }
        if decision.kind == "deny" && decision.reason.as_deref().unwrap_or("").is_empty() {
            return Err(ResolveError::Invalid(
                "deny requires a non-empty reason".to_owned(),
            ));
        }
        let status = match decision.kind.as_str() {
            "approve" | "approve_for_session" | "approve_for_target" => ApprovalStatus::Approved,
            "deny" => ApprovalStatus::Denied,
            "abort" => ApprovalStatus::Aborted,
            other => return Err(ResolveError::Invalid(format!("unknown decision {other}"))),
        };
        let now = now_iso8601();
        let resolved = self
            .store
            .resolve_approval_client_decision(id, status, &decision, &now)
            .await
            .map_err(|err| match err {
                StoreError::Conflict(_) => ResolveError::AlreadyResolved(id.to_owned()),
                StoreError::NotFound(_) => ResolveError::NotFound(id.to_owned()),
                other => ResolveError::Store(other),
            })?;
        // Wake the waiting dispatch (absent waiter is fine — the row rules)
        let tx = self.pending.lock().ok().and_then(|mut map| map.remove(id));
        if let Some(tx) = tx {
            let _ = tx.send(decision.clone());
        }
        self.broadcast_resolution(id, &resolved.run_id, &decision.kind)
            .await;
        Ok(resolved)
    }
}

/// The C4 gate: every requires-approval dispatch becomes a blocking approval
/// request through the broker.
pub struct BrokerGate {
    broker: Arc<ApprovalBroker>,
}

impl BrokerGate {
    pub fn new(broker: Arc<ApprovalBroker>) -> Self {
        Self { broker }
    }
}

#[async_trait]
impl ApprovalGate for BrokerGate {
    async fn settle_resumed(
        &self,
        approval_id: &str,
        decision: &Decision,
        info: &agent24_protocol::ToolInfo,
        ctx: &ToolContext,
        standing_target: Option<&str>,
    ) {
        if info.source == "module" && info.risk_class.requires_approval() {
            // Module per-call approvals cannot mint or restore standing grants.
            return;
        }
        let eligible = match decision.kind.as_str() {
            "approve_for_session" => session_wide_grant_allowed(info.risk_class),
            "approve_for_target" => {
                info.risk_class.standing_grant_eligible() && standing_target.is_some()
            }
            _ => false,
        };
        if !eligible {
            return;
        }
        let grant_ctx = grant_ctx(
            ctx.run_id(),
            ctx.session_id(),
            ctx.schedule_id(),
            &info.name,
            info.risk_class,
            standing_target,
            info.definition_fingerprint.as_deref(),
        );
        let _ = self
            .broker
            .apply_decision(approval_id, &grant_ctx, decision.clone())
            .await;
    }

    async fn check_plan(
        &self,
        run_id: &str,
        session_id: Option<&str>,
        tool_call_id: &str,
        summary: String,
        payload: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> GateDecision {
        match self
            .broker
            .request_plan(run_id, session_id, tool_call_id, summary, payload, cancel)
            .await
        {
            Verdict::Approved => GateDecision::Allow,
            Verdict::Denied(reason) => GateDecision::Deny(reason),
            Verdict::Aborted(reason) => GateDecision::AbortRun(reason),
        }
    }

    async fn check(
        &self,
        info: &agent24_protocol::ToolInfo,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        standing_target: Option<&str>,
        cancel: &CancellationToken,
    ) -> GateDecision {
        let kind = match info.name.as_str() {
            "shell_exec" => "exec",
            "fs_write" => "fs_write",
            "http_fetch" => "network",
            _ => "module",
        };
        let summary = format!("{}: {}", info.name, summarize_input(input));
        let verdict = self
            .broker
            .request(
                ApprovalRequest {
                    run_id: ctx.run_id(),
                    session_id: ctx.session_id(),
                    schedule_id: ctx.schedule_id(),
                    tool_call_id: ctx.tool_call_id(),
                    tool: &info.name,
                    source: &info.source,
                    kind,
                    // `info` is the EFFECTIVE ToolInfo the registry built, so
                    // this already accounts for the user's H2 overrides.
                    risk: info.risk_class,
                    per_call_approval: info.source == "module"
                        && info.risk_class.requires_approval(),
                    standing_target,
                    tool_fingerprint: info.definition_fingerprint.as_deref(),
                    summary,
                    payload: input.clone(),
                    workspace_root: ctx.confirmed_write_root(),
                    captured_write_directory: ctx.approved_outside_directory(),
                },
                cancel,
            )
            .await;
        match verdict {
            Verdict::Approved => GateDecision::Allow,
            Verdict::Denied(reason) => GateDecision::Deny(reason),
            Verdict::Aborted(reason) => GateDecision::AbortRun(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::sync::Mutex as StdMutex;

    /// Build a request for the pre-H4 shape used by the existing coverage:
    /// no schedule, no target, and a class derived from `kind` that keeps every
    /// one of these tools NON-external — so their session-grant behaviour is
    /// unchanged. H4's new paths build `ApprovalRequest` literals instead, which
    /// keeps "what changed" visible in the tests that exercise it.
    fn req<'a>(
        run_id: &'a str,
        session_id: Option<&'a str>,
        tool_call_id: &'a str,
        tool: &'a str,
        kind: &'a str,
        summary: String,
        payload: Map<String, Value>,
    ) -> ApprovalRequest<'a> {
        let risk = match kind {
            "exec" => RiskClass::Exec,
            _ => RiskClass::WriteLocal,
        };
        ApprovalRequest {
            run_id,
            session_id,
            schedule_id: None,
            tool_call_id,
            tool,
            source: "builtin",
            kind,
            risk,
            per_call_approval: false,
            standing_target: None,
            tool_fingerprint: None,
            summary,
            payload,
            workspace_root: None,
            captured_write_directory: None,
        }
    }

    fn req_read<'a>(
        run_id: &'a str,
        session_id: Option<&'a str>,
        tool_call_id: &'a str,
        tool: &'a str,
    ) -> ApprovalRequest<'a> {
        let mut request = req(
            run_id,
            session_id,
            tool_call_id,
            tool,
            "read",
            "s".to_owned(),
            Map::new(),
        );
        request.risk = RiskClass::Read;
        request
    }

    struct Recorded(Arc<StdMutex<Vec<String>>>);

    async fn broker_with_timeout(timeout: Duration) -> (Arc<ApprovalBroker>, Recorded, Store) {
        broker_with(timeout, None).await
    }

    async fn broker_with(
        timeout: Duration,
        guardian: Option<Arc<Guardian>>,
    ) -> (Arc<ApprovalBroker>, Recorded, Store) {
        let store = Store::open_memory().await.unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let ev = Arc::clone(&events);
        let emit: Arc<dyn Fn(EventBody) + Send + Sync> = Arc::new(move |body: EventBody| {
            if let Ok(mut v) = ev.lock() {
                v.push(body.wire_type().to_owned());
            }
        });
        (
            ApprovalBroker::with_guardian(store.clone(), emit, timeout, guardian),
            Recorded(events),
            store,
        )
    }

    struct FixedAssessor(guardian::RiskLevel);

    #[async_trait]
    impl guardian::RiskAssessor for FixedAssessor {
        async fn assess(
            &self,
            _input: &guardian::AssessInput<'_>,
            _cancel: &CancellationToken,
        ) -> std::result::Result<guardian::RiskAssessment, guardian::AssessError> {
            Ok(guardian::RiskAssessment {
                level: self.0,
                rationale: "fixed".to_owned(),
            })
        }
    }

    fn guardian_rating(level: guardian::RiskLevel) -> Arc<Guardian> {
        Arc::new(Guardian::new(Arc::new(FixedAssessor(level))))
    }

    /// An assessor that never returns in time — used to prove the broker bounds
    /// guardian latency and fails closed.
    struct HangingAssessor;

    #[async_trait]
    impl guardian::RiskAssessor for HangingAssessor {
        async fn assess(
            &self,
            _input: &guardian::AssessInput<'_>,
            _cancel: &CancellationToken,
        ) -> std::result::Result<guardian::RiskAssessment, guardian::AssessError> {
            // Far longer than any test's broker timeout; the timeout wrapper
            // must drop this future rather than wait it out.
            tokio::time::sleep(Duration::from_secs(3600)).await;
            unreachable!("hanging assessor should be cancelled by the broker timeout")
        }
    }

    async fn seed_run(store: &Store, id: &str) {
        store
            .insert_run(&agent24_protocol::Run {
                id: id.to_owned(),
                session_id: None,
                workspace_id: None,
                status: agent24_protocol::RunStatus::Running,
                input: agent24_protocol::RunInput {
                    prompt: "p".to_owned(),
                    workspace_id: None,
                    model_override: None,
                    mode: agent24_protocol::RunMode::Normal,
                    knowledge_binding_id: None,
                },
                output: None,
                error: None,
                usage: agent24_protocol::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    cost_usd: 0.0,
                },
                schedule_id: None,
                created_at: now_iso8601(),
                started_at: Some(now_iso8601()),
                ended_at: None,
            })
            .await
            .unwrap();
    }

    fn decision(kind: &str, reason: Option<&str>) -> Decision {
        Decision {
            kind: kind.to_owned(),
            reason: reason.map(str::to_owned),
            extra: Map::new(),
        }
    }

    /// Spawn a request(), then resolve it once the row is visible.
    async fn round_trip(kind: &'static str, reason: Option<&'static str>) -> (Verdict, Store) {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        // (seed once; every round_trip uses run_1)
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "shell_exec: {}".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker.resolve(&id, decision(kind, reason)).await.unwrap();
        (waiter.await.unwrap(), store)
    }

    async fn wait_for_pending(store: &Store) -> String {
        for _ in 0..200 {
            let pending = store
                .list_approvals(Some(ApprovalStatus::Pending))
                .await
                .unwrap();
            if let Some(a) = pending.first() {
                return a.id.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending approval appeared");
    }

    #[tokio::test]
    async fn approve_resolves_the_waiting_dispatch() {
        let (verdict, store) = round_trip("approve", None).await;
        assert_eq!(verdict, Verdict::Approved);
        let all = store.list_approvals(None).await.unwrap();
        assert_eq!(all[0].status, ApprovalStatus::Approved);
        assert!(all[0].decided_at.is_some());
    }

    #[tokio::test]
    async fn deny_returns_the_reason_to_the_model() {
        let (verdict, store) = round_trip("deny", Some("too risky")).await;
        assert_eq!(
            verdict,
            Verdict::Denied("denied by user: too risky".to_owned())
        );
        let all = store.list_approvals(None).await.unwrap();
        assert_eq!(all[0].status, ApprovalStatus::Denied);
        assert_eq!(all[0].decision.as_ref().unwrap().kind, "deny");
    }

    #[tokio::test]
    async fn abort_aborts_the_run() {
        let (verdict, _store) = round_trip("abort", None).await;
        assert!(matches!(verdict, Verdict::Aborted(_)));
    }

    #[tokio::test]
    async fn deny_without_reason_is_invalid() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "fs_write",
                    "fs_write",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        let err = broker
            .resolve(&id, decision("deny", None))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::Invalid(_)), "{err}");
        // still pending — resolve with approve to unblock
        broker
            .resolve(&id, decision("approve", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);
    }

    #[tokio::test]
    async fn unknown_decision_type_is_invalid() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let _waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "fs_write",
                    "fs_write",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        let err = broker
            .resolve(&id, decision("approve_and_remember", None))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::Invalid(_)), "{err}");
    }

    #[tokio::test]
    async fn duplicate_decision_is_a_conflict() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let _waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve", None))
            .await
            .unwrap();
        let err = broker
            .resolve(&id, decision("deny", Some("late")))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::AlreadyResolved(_)), "{err}");
    }

    #[tokio::test]
    async fn expired_pending_client_decision_is_rejected() {
        let (broker, events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let id = "apr_expired";
        store
            .insert_approval(&Approval {
                tool_fingerprint: None,
                definition_changed: false,
                id: id.to_owned(),
                run_id: "run_1".to_owned(),
                tool_call_id: "tc_1".to_owned(),
                kind: "exec".to_owned(),
                summary: "s".to_owned(),
                payload: Map::new(),
                available_decisions: vec!["approve".to_owned()],
                standing_target: None,
                status: ApprovalStatus::Pending,
                decision: None,
                expires_at: "2020-01-01T00:00:01Z".to_owned(),
                created_at: "2020-01-01T00:00:00Z".to_owned(),
                decided_at: None,
            })
            .await
            .unwrap();
        let resolved_before = events
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.as_str() == "approval.resolved")
            .count();
        let err = broker
            .resolve(id, decision("approve", None))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::AlreadyResolved(_)), "{err}");
        assert_eq!(
            store.get_approval(id).await.unwrap().unwrap().status,
            ApprovalStatus::Pending
        );
        assert_eq!(
            events
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.as_str() == "approval.resolved")
                .count(),
            resolved_before
        );
    }

    #[tokio::test]
    async fn durable_expiry_sweep_emits_and_audits_only_cas_winners() {
        let (broker, events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        store
            .insert_approval(&Approval {
                tool_fingerprint: None,
                definition_changed: false,
                id: "apr_expired".to_owned(),
                run_id: "run_1".to_owned(),
                tool_call_id: "tc_1".to_owned(),
                kind: "exec".to_owned(),
                summary: "s".to_owned(),
                payload: Map::new(),
                available_decisions: vec!["approve".to_owned()],
                standing_target: None,
                status: ApprovalStatus::Pending,
                decision: None,
                expires_at: "2026-09-30T00:00:00Z".to_owned(),
                created_at: "2026-09-29T23:59:00Z".to_owned(),
                decided_at: None,
            })
            .await
            .unwrap();

        assert_eq!(
            broker
                .timeout_expired("2026-09-30T00:00:01Z")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .get_approval("apr_expired")
                .await
                .unwrap()
                .unwrap()
                .status,
            ApprovalStatus::TimedOut
        );
        let resolved_events = || {
            events
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.as_str() == "approval.resolved")
                .count()
        };
        assert_eq!(resolved_events(), 1);
        let resolved_audits = store
            .list_audit()
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry.action == "approval.resolved")
            .count();
        assert_eq!(resolved_audits, 1);

        assert_eq!(
            broker
                .timeout_expired("2026-09-30T00:00:02Z")
                .await
                .unwrap(),
            0
        );
        assert_eq!(resolved_events(), 1);
        assert_eq!(
            store
                .list_audit()
                .await
                .unwrap()
                .into_iter()
                .filter(|entry| entry.action == "approval.resolved")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn resolved_approval_beats_decision_validation_with_409() {
        // openapi: an already-resolved approval is 409 even for a decision
        // type that would otherwise be invalid
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let _waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve", None))
            .await
            .unwrap();
        let err = broker
            .resolve(&id, decision("definitely_not_offered", None))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::AlreadyResolved(_)), "{err}");
    }

    #[tokio::test]
    async fn timeout_fails_closed_as_timed_out() {
        let (broker, events, store) = broker_with_timeout(Duration::from_millis(100)).await;
        seed_run(&store, "run_1").await;
        let verdict = broker
            .request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(verdict, Verdict::Denied(ref r) if r.contains("timed out")),
            "{verdict:?}"
        );
        let all = store.list_approvals(None).await.unwrap();
        assert_eq!(all[0].status, ApprovalStatus::TimedOut);
        let seen = events.0.lock().unwrap().clone();
        assert_eq!(seen, vec!["approval.required", "approval.resolved"]);
    }

    #[tokio::test]
    async fn run_cancellation_aborts_a_pending_approval() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c.cancel();
        });
        let verdict = broker
            .request(
                req(
                    "run_1",
                    None,
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &cancel,
            )
            .await;
        assert!(matches!(verdict, Verdict::Aborted(_)), "{verdict:?}");
        let all = store.list_approvals(None).await.unwrap();
        assert_eq!(all[0].status, ApprovalStatus::Aborted);
    }

    #[tokio::test]
    async fn exec_session_grant_does_not_skip_the_next_ask() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        broker.grant("sess_1", "shell_exec");
        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &request_cancel,
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        let pending = store.get_approval(&id).await.unwrap().unwrap();
        assert!(
            !pending
                .available_decisions
                .iter()
                .any(|d| d == "approve_for_session")
        );
        cancel.cancel();
        assert!(matches!(waiter.await.unwrap(), Verdict::Aborted(_)));
    }

    fn write_req<'a>(
        run_id: &'a str,
        session_id: Option<&'a str>,
        tool_call_id: &'a str,
        path: &'a str,
        root: Option<&'a Path>,
    ) -> ApprovalRequest<'a> {
        let mut payload = Map::new();
        payload.insert("path".to_owned(), Value::String(path.to_owned()));
        let mut request = req(
            run_id,
            session_id,
            tool_call_id,
            "fs_write",
            "fs_write",
            "write".to_owned(),
            payload,
        );
        request.workspace_root = root;
        request
    }

    #[tokio::test]
    async fn a_standing_grant_matches_the_captured_directory_not_a_second_parse() {
        let dir = std::env::temp_dir().join(format!("a24-cap-{}", std::process::id()));
        let safe = dir.join("safe");
        let secret = dir.join("secret");
        std::fs::create_dir_all(&safe).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let safe_owned = safe.clone();
        let waiter = tokio::spawn(async move {
            let mut request = write_req("run_1", Some("sess_1"), "tc_1", "/tmp/ignored", None);
            request.captured_write_directory = Some(&safe_owned);
            b.request(request, &CancellationToken::new()).await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve_for_target", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);

        seed_run(&store, "run_2").await;
        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let secret_owned = secret.clone();
        let second = tokio::spawn(async move {
            let mut request = write_req("run_2", Some("sess_1"), "tc_2", "/tmp/ignored", None);
            request.captured_write_directory = Some(&secret_owned);
            b.request(request, &request_cancel).await
        });
        let id2 = wait_for_pending(&store).await;
        let pending = store.get_approval(&id2).await.unwrap().unwrap();
        assert_eq!(pending.standing_target.as_deref(), secret.to_str());
        cancel.cancel();
        assert!(matches!(second.await.unwrap(), Verdict::Aborted(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct SwapAroundBroker {
        inner: BrokerGate,
        link: std::path::PathBuf,
        safe: std::path::PathBuf,
        secret: std::path::PathBuf,
    }

    #[async_trait]
    impl ApprovalGate for SwapAroundBroker {
        async fn check(
            &self,
            info: &agent24_protocol::ToolInfo,
            ctx: &ToolContext,
            input: &Map<String, Value>,
            standing_target: Option<&str>,
            cancel: &CancellationToken,
        ) -> GateDecision {
            let _ = std::fs::remove_file(&self.link);
            std::os::unix::fs::symlink(&self.safe, &self.link).unwrap();
            let decision = self
                .inner
                .check(info, ctx, input, standing_target, cancel)
                .await;
            let _ = std::fs::remove_file(&self.link);
            std::os::unix::fs::symlink(&self.secret, &self.link).unwrap();
            decision
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn captured_directory_not_the_grant_is_denied_through_the_real_gate() {
        let dir = std::env::temp_dir().join(format!("a24-wire-{}", std::process::id()));
        let ws = dir.join("ws");
        let safe = dir.join("safe");
        let secret = dir.join("secret");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&safe).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let (broker, _events, store) = broker_with_timeout(Duration::from_millis(200)).await;
        seed_run(&store, "run_1").await;
        store
            .insert_standing_grant(&agent24_store::StandingGrant {
                id: "sg_safe".to_owned(),
                scope_kind: "session".to_owned(),
                scope_id: "sess_1".to_owned(),
                tool: "fs_write".to_owned(),
                target: safe.canonicalize().unwrap().to_str().unwrap().to_owned(),
                created_at: now_iso8601(),
                tool_fingerprint: None,
            })
            .await
            .unwrap();
        let gate = SwapAroundBroker {
            inner: BrokerGate::new(Arc::clone(&broker)),
            link: link.clone(),
            safe: safe.clone(),
            secret: secret.clone(),
        };
        let reg = agent24_tools::ToolRegistry::builtin(ws).with_gate(Arc::new(gate));
        let file = link.join("a.txt");
        let mut input = Map::new();
        input.insert(
            "path".to_owned(),
            Value::String(file.to_str().unwrap().to_owned()),
        );
        input.insert("content".to_owned(), Value::String("no".to_owned()));
        let err = reg
            .dispatch(
                "fs_write",
                &ToolContext::legacy("run_1", Some("sess_1".to_owned()), None, "tc_1"),
                &input,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, agent24_tools::ToolError::Denied(_)),
            "{err:?}"
        );
        assert!(!secret.join("a.txt").exists());
        assert!(!safe.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_write_inside_the_confirmed_root_does_not_ask() {
        let dir = std::env::temp_dir().join(format!("a24-ws-in-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.txt");
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let verdict = broker
            .request(
                write_req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    file.to_str().unwrap(),
                    Some(&dir),
                ),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(verdict, Verdict::Approved);
        assert!(store.list_approvals(None).await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_outside_directory_grant_does_not_cover_a_sibling() {
        let dir = std::env::temp_dir().join(format!("a24-ws-out-{}", std::process::id()));
        let root = dir.join("proj");
        let other = dir.join("other");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let outside = other.join("a.txt");
        let sibling = dir.join("third").join("b.txt");
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let path = outside.to_str().unwrap().to_owned();
        let root_owned = root.clone();
        let waiter = tokio::spawn(async move {
            b.request(
                write_req("run_1", Some("sess_1"), "tc_1", &path, Some(&root_owned)),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        let pending = store.get_approval(&id).await.unwrap().unwrap();
        assert!(
            pending
                .available_decisions
                .iter()
                .any(|d| d == "approve_for_target")
        );
        broker
            .resolve(&id, decision("approve_for_target", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);

        seed_run(&store, "run_2").await;
        let again = outside.to_str().unwrap().to_owned();
        let root_owned = root.clone();
        let verdict = broker
            .request(
                write_req("run_2", Some("sess_1"), "tc_2", &again, Some(&root_owned)),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(verdict, Verdict::Approved);

        seed_run(&store, "run_3").await;
        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let sibling_path = sibling.to_str().unwrap().to_owned();
        let root_owned = root.clone();
        let third = tokio::spawn(async move {
            b.request(
                write_req(
                    "run_3",
                    Some("sess_1"),
                    "tc_3",
                    &sibling_path,
                    Some(&root_owned),
                ),
                &request_cancel,
            )
            .await
        });
        let id3 = wait_for_pending(&store).await;
        assert_ne!(id3, id);
        cancel.cancel();
        assert!(matches!(third.await.unwrap(), Verdict::Aborted(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_local_session_grant_does_not_skip_the_next_ask() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        broker.grant("sess_1", "fs_write");
        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let waiter = tokio::spawn(async move {
            b.request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "fs_write",
                    "fs_write",
                    "s".to_owned(),
                    Map::new(),
                ),
                &request_cancel,
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        assert!(
            !store
                .get_approval(&id)
                .await
                .unwrap()
                .unwrap()
                .available_decisions
                .iter()
                .any(|d| d == "approve_for_session")
        );
        cancel.cancel();
        assert!(matches!(waiter.await.unwrap(), Verdict::Aborted(_)));
    }

    #[tokio::test]
    async fn approve_for_session_grants_skip_the_next_ask() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                req_read("run_1", Some("sess_1"), "tc_1", "fs_read"),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve_for_session", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);

        // Second ask in the same session: instant approve, NO new row.
        // This remains only for Read. Exec is covered by
        // exec_session_grant_does_not_skip_the_next_ask.
        seed_run(&store, "run_2").await;
        let verdict = broker
            .request(
                req_read("run_2", Some("sess_1"), "tc_2", "fs_read"),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(verdict, Verdict::Approved);
        assert_eq!(store.list_approvals(None).await.unwrap().len(), 1);

        let audits = store.list_audit().await.unwrap();
        assert!(audits.iter().any(|a| a.action == "approval.auto_granted"));
        store.verify_audit_chain().await.unwrap();
    }

    #[tokio::test]
    async fn module_per_call_approval_ignores_existing_session_grants() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let first = tokio::spawn(async move {
            b.request(
                req_read("run_1", Some("sess_1"), "tc_1", "shared-name"),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve_for_session", None))
            .await
            .unwrap();
        assert_eq!(first.await.unwrap(), Verdict::Approved);

        // Simulate a module implementation now occupying a name that already
        // has a legacy grant. Per-call approval must still create a new ask.
        seed_run(&store, "run_2").await;
        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let second = tokio::spawn(async move {
            let mut request = req(
                "run_2",
                Some("sess_1"),
                "tc_2",
                "shared-name",
                "exec",
                "module call".to_owned(),
                Map::new(),
            );
            request.source = "module";
            request.per_call_approval = true;
            b.request(request, &request_cancel).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            store.list_approvals(None).await.unwrap().len(),
            2,
            "module per-call approval must ask despite an existing session grant"
        );
        cancel.cancel();
        assert!(matches!(second.await.unwrap(), Verdict::Aborted(_)));
    }

    #[tokio::test]
    async fn guardian_low_risk_module_per_call_approval_still_asks_a_human() {
        let guardian = Arc::new(Guardian::new(Arc::new(FixedAssessor(
            guardian::RiskLevel::Low,
        ))));
        let (broker, _events, store) = broker_with(Duration::from_secs(30), Some(guardian)).await;
        seed_run(&store, "run_module_guardian").await;

        let b = Arc::clone(&broker);
        let cancel = CancellationToken::new();
        let request_cancel = cancel.clone();
        let waiter = tokio::spawn(async move {
            let mut request = req(
                "run_module_guardian",
                Some("sess_guardian"),
                "tc_module_guardian",
                "module.write_local",
                "module",
                "module.write_local: {}".to_owned(),
                Map::new(),
            );
            request.source = "module";
            request.per_call_approval = true;
            b.request(request, &request_cancel).await
        });

        let id = wait_for_pending(&store).await;
        let audits = store.list_audit().await.unwrap();
        assert!(audits.iter().any(|audit| {
            audit.action == "approval.guardian_escalated"
                && audit.detail["reason"] == "module_per_call_approval"
                && audit.detail["tool_call_id"] == "tc_module_guardian"
        }));
        assert_eq!(
            store
                .list_approvals(Some(ApprovalStatus::Pending))
                .await
                .unwrap()
                .len(),
            1,
            "a low Guardian verdict must not approve a module call without a human"
        );

        cancel.cancel();
        assert!(matches!(waiter.await.unwrap(), Verdict::Aborted(_)));
        assert_eq!(
            store.get_approval(&id).await.unwrap().unwrap().status,
            ApprovalStatus::Aborted
        );
    }

    #[tokio::test]
    async fn grants_are_scoped_to_session_and_tool() {
        // An approve_for_session grant must NOT leak across sessions or tools:
        // a different session, or a different tool in the same session, still
        // creates a fresh pending approval that must be explicitly asked and
        // explicitly denied, never silently auto-granted (review C4
        // grant-scoping). Use a 30s arrangement for this non-timeout test;
        // the grant-scope assertions must not rely on the timeout firing.
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                req_read("run_1", Some("sess_1"), "tc_1", "fs_read"),
                &CancellationToken::new(),
            )
            .await
        });
        let id1 = wait_for_pending(&store).await;
        broker
            .resolve(&id1, decision("approve_for_session", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);

        // Different SESSION, same tool → the grant does not apply: a fresh
        // pending row is created (never the already-resolved id1) and must be
        // explicitly denied.
        seed_run(&store, "run_2").await;
        let b2 = Arc::clone(&broker);
        let waiter_2 = tokio::spawn(async move {
            b2.request(
                req_read("run_2", Some("sess_2"), "tc_2", "fs_read"),
                &CancellationToken::new(),
            )
            .await
        });
        let id2 = wait_for_pending(&store).await;
        assert_ne!(
            id2, id1,
            "a different session must get a fresh row, not the resolved one"
        );
        let row2 = store.get_approval(&id2).await.unwrap().unwrap();
        assert_eq!(row2.run_id, "run_2");
        assert_eq!(row2.tool_call_id, "tc_2");
        assert_eq!(row2.status, ApprovalStatus::Pending);
        broker
            .resolve(
                &id2,
                decision("deny", Some("different session must re-ask")),
            )
            .await
            .unwrap();
        let other_session = waiter_2.await.unwrap();
        assert_eq!(
            other_session,
            Verdict::Denied("denied by user: different session must re-ask".to_owned()),
            "a different session must still be asked: {other_session:?}"
        );
        assert_eq!(
            store.get_approval(&id2).await.unwrap().unwrap().status,
            ApprovalStatus::Denied
        );
        assert!(
            store.list_audit().await.unwrap().iter().all(|entry| {
                !(entry.action == "approval.auto_granted"
                    && entry.detail.get("run_id").and_then(Value::as_str) == Some("run_2"))
            }),
            "a different session must never be audited as auto-granted"
        );

        // Same session, different TOOL → the grant does not apply either: a
        // fresh pending row is created and must be explicitly denied too.
        seed_run(&store, "run_3").await;
        let b3 = Arc::clone(&broker);
        let waiter_3 = tokio::spawn(async move {
            b3.request(
                req_read("run_3", Some("sess_1"), "tc_3", "fs_read_other"),
                &CancellationToken::new(),
            )
            .await
        });
        let id3 = wait_for_pending(&store).await;
        assert_ne!(
            id3, id1,
            "a different tool must get a fresh row, not the resolved one"
        );
        assert_ne!(id3, id2, "run_3's row must not be run_2's leftover row");
        let row3 = store.get_approval(&id3).await.unwrap().unwrap();
        assert_eq!(row3.run_id, "run_3");
        assert_eq!(row3.tool_call_id, "tc_3");
        assert_eq!(row3.status, ApprovalStatus::Pending);
        broker
            .resolve(&id3, decision("deny", Some("different tool must re-ask")))
            .await
            .unwrap();
        let other_tool = waiter_3.await.unwrap();
        assert_eq!(
            other_tool,
            Verdict::Denied("denied by user: different tool must re-ask".to_owned()),
            "a different tool must still be asked: {other_tool:?}"
        );
        assert_eq!(
            store.get_approval(&id3).await.unwrap().unwrap().status,
            ApprovalStatus::Denied
        );
        assert!(
            store.list_audit().await.unwrap().iter().all(|entry| {
                !(entry.action == "approval.auto_granted"
                    && entry.detail.get("run_id").and_then(Value::as_str) == Some("run_3"))
            }),
            "a different tool must never be audited as auto-granted"
        );
    }

    #[tokio::test]
    async fn guardian_low_risk_auto_approves_without_a_human() {
        let (broker, events, store) = broker_with(
            Duration::from_secs(30),
            Some(guardian_rating(guardian::RiskLevel::Low)),
        )
        .await;
        seed_run(&store, "run_1").await;
        let mut payload = Map::new();
        payload.insert("path".to_owned(), serde_json::json!("/tmp/x"));
        let verdict = broker
            .request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "notes_write",
                    "fs_write",
                    "fs_write: /tmp/x".to_owned(),
                    payload,
                ),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(verdict, Verdict::Approved);
        // No human was asked: no approval row, no ApprovalRequired event.
        assert!(store.list_approvals(None).await.unwrap().is_empty());
        assert!(events.0.lock().unwrap().is_empty());
        // The auto-approval is audited with rationale AND the full payload (no
        // human saw it), and the hash chain holds.
        let audits = store.list_audit().await.unwrap();
        let rec = audits
            .iter()
            .find(|a| a.action == "approval.auto_approved")
            .expect("auto_approved audit");
        assert_eq!(rec.detail["risk_level"], "low");
        assert_eq!(rec.detail["payload"]["path"], "/tmp/x");
        store.verify_audit_chain().await.unwrap();
    }

    #[tokio::test]
    async fn guardian_high_risk_escalates_to_a_human() {
        // High risk → fall through to the human flow. With no resolver it times
        // out (fail-closed), which proves a real pending approval was created.
        let (broker, events, store) = broker_with(
            Duration::from_millis(100),
            Some(guardian_rating(guardian::RiskLevel::High)),
        )
        .await;
        seed_run(&store, "run_1").await;
        let verdict = broker
            .request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "shell_exec: rm -rf /".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(verdict, Verdict::Denied(ref r) if r.contains("timed out")),
            "{verdict:?}"
        );
        // A human approval row was created and then failed closed.
        let all = store.list_approvals(None).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].status, ApprovalStatus::TimedOut);
        // The escalation reason is audited, and the human ask was emitted.
        let audits = store.list_audit().await.unwrap();
        assert!(
            audits
                .iter()
                .any(|a| a.action == "approval.guardian_escalated")
        );
        assert!(
            events
                .0
                .lock()
                .unwrap()
                .contains(&"approval.required".to_owned())
        );
        store.verify_audit_chain().await.unwrap();
    }

    #[tokio::test]
    async fn guardian_slow_assessor_is_bounded_and_fails_closed() {
        // A hung assessor must not hang the dispatch: the broker timeout bounds
        // it, the guardian escalates, and the human flow then times out closed.
        let hanging = Arc::new(Guardian::new(Arc::new(HangingAssessor)));
        let (broker, _events, store) = broker_with(Duration::from_millis(80), Some(hanging)).await;
        seed_run(&store, "run_1").await;
        let verdict = broker
            .request(
                req(
                    "run_1",
                    Some("sess_1"),
                    "tc_1",
                    "shell_exec",
                    "exec",
                    "s".to_owned(),
                    Map::new(),
                ),
                &CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(verdict, Verdict::Denied(ref r) if r.contains("timed out")),
            "{verdict:?}"
        );
        // The escalation was audited as an assessor problem, and a human row
        // was created (proving we fell through, not silently approved).
        let audits = store.list_audit().await.unwrap();
        assert!(audits.iter().any(|a| {
            a.action == "approval.guardian_escalated"
                && a.detail["reason"] == "assessor_unavailable"
        }));
        assert_eq!(store.list_approvals(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn guardian_respects_session_grant_before_assessing() {
        // An approve_for_session grant short-circuits BEFORE the guardian, so a
        // granted tool never re-consults the model.
        let (broker, _events, store) = broker_with(
            Duration::from_secs(30),
            Some(guardian_rating(guardian::RiskLevel::High)),
        )
        .await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                req_read("run_1", Some("sess_1"), "tc_1", "fs_read"),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;
        broker
            .resolve(&id, decision("approve_for_session", None))
            .await
            .unwrap();
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);

        // Second call, same session+tool: granted → Approved with NO new row,
        // even though the guardian would have rated it high. Exec does not
        // take this path; see exec_session_grant_does_not_skip_the_next_ask.
        seed_run(&store, "run_2").await;
        let verdict = broker
            .request(
                req_read("run_2", Some("sess_1"), "tc_2", "fs_read"),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(verdict, Verdict::Approved);
        assert_eq!(store.list_approvals(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn resolve_unknown_id_is_not_found() {
        let (broker, _events, _store) = broker_with_timeout(Duration::from_secs(1)).await;
        let err = broker
            .resolve("apr_nope", decision("approve", None))
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::NotFound(_)), "{err}");
    }

    // ── H4: target-scoped standing grants ────────────────────────────────────

    fn external_req<'a>(
        run_id: &'a str,
        session_id: Option<&'a str>,
        schedule_id: Option<&'a str>,
        target: Option<&'a str>,
    ) -> ApprovalRequest<'a> {
        ApprovalRequest {
            run_id,
            session_id,
            schedule_id,
            tool_call_id: "tc_1",
            tool: "mcp_slack_post",
            source: "mcp",
            kind: "module",
            risk: RiskClass::External,
            per_call_approval: false,
            standing_target: target,
            tool_fingerprint: None,
            summary: "post a message".to_owned(),
            payload: Map::new(),
            workspace_root: None,
            captured_write_directory: None,
        }
    }

    /// The core substitution: an external call that names a target is offered
    /// the NARROW option and is NOT offered the broad one. Putting both on the
    /// card would defeat the purpose — a user who wants the prompting to stop
    /// picks whichever button stops it, and the broad grant then covers every
    /// address the tool can reach.
    #[test]
    fn external_calls_swap_the_broad_grant_for_a_targeted_one() {
        let offered = decisions_for(RiskClass::External, Some("#ops"), "mcp", false);
        assert!(offered.contains(&"approve_for_target".to_owned()));
        assert!(
            !offered.contains(&"approve_for_session".to_owned()),
            "an external tool must not be able to mint a whole-tool grant: {offered:?}"
        );
    }

    /// No declared target (or a call that left it empty) means no standing
    /// grant at all — not a broad one as a consolation prize.
    #[test]
    fn an_external_call_without_a_target_gets_no_standing_option() {
        let offered = decisions_for(RiskClass::External, None, "mcp", false);
        assert_eq!(offered, vec!["approve", "deny", "abort"]);
    }

    #[test]
    fn module_per_call_approval_offers_no_standing_grants() {
        for risk in [RiskClass::WriteLocal, RiskClass::Exec, RiskClass::External] {
            assert_eq!(
                decisions_for(risk, Some("#ops"), "module", true),
                vec!["approve", "deny", "abort"],
                "{risk:?} module calls must ask for this invocation only"
            );
        }
        for risk in [RiskClass::Exec, RiskClass::WriteLocal] {
            assert!(
                !decisions_for(risk, None, "builtin", false)
                    .contains(&"approve_for_session".to_owned()),
                "{risk:?} must not offer a session-wide tool grant"
            );
        }
    }

    /// Read may still offer a session grant. Exec and write_local must not, and
    /// none of them gain an external-style target grant from H4.
    #[test]
    fn exec_and_write_do_not_offer_a_session_wide_grant() {
        for risk in [RiskClass::Exec, RiskClass::WriteLocal, RiskClass::Read] {
            let offered = decisions_for(risk, Some("#ops"), "builtin", false);
            assert!(
                !offered.contains(&"approve_for_target".to_owned()),
                "{risk:?} must never be eligible for an external target grant"
            );
        }
        assert!(
            decisions_for(RiskClass::Read, None, "builtin", false)
                .contains(&"approve_for_session".to_owned())
        );
        for risk in [RiskClass::Exec, RiskClass::WriteLocal] {
            assert_eq!(
                decisions_for(risk, Some("#ops"), "builtin", false),
                vec!["approve", "deny", "abort"],
                "{risk:?}"
            );
        }
    }

    /// A grant fires only for the EXACT target it was minted for. This is the
    /// property the whole design rests on: if "#ops" also authorised "#ops-2",
    /// a target-scoped grant would just be a slower broad grant.
    #[tokio::test]
    async fn a_grant_authorises_only_its_exact_target() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_millis(300)).await;
        store
            .insert_standing_grant(&agent24_store::StandingGrant {
                id: "sg_1".to_owned(),
                scope_kind: "schedule".to_owned(),
                scope_id: "sch_1".to_owned(),
                tool: "mcp_slack_post".to_owned(),
                target: "#ops".to_owned(),
                created_at: now_iso8601(),
                tool_fingerprint: None,
            })
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        seed_run(&store, "run_1").await;

        let hit = broker
            .request(
                external_req("run_1", None, Some("sch_1"), Some("#ops")),
                &cancel,
            )
            .await;
        assert_eq!(
            hit,
            Verdict::Approved,
            "the granted target must not ask again"
        );

        // A neighbouring channel is a different authorisation: this one must
        // reach a human, so it times out fail-closed rather than proceeding.
        let miss = broker
            .request(
                external_req("run_1", None, Some("sch_1"), Some("#ops-2")),
                &cancel,
            )
            .await;
        assert!(matches!(miss, Verdict::Denied(_)), "{miss:?}");
    }

    #[tokio::test]
    async fn approve_for_target_resolves_and_records_the_exact_grant() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let b = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b.request(
                external_req("run_1", None, Some("sch_1"), Some("#ops")),
                &CancellationToken::new(),
            )
            .await
        });
        let id = wait_for_pending(&store).await;

        let approval = broker
            .resolve(&id, decision("approve_for_target", None))
            .await
            .unwrap();
        assert_eq!(approval.status, ApprovalStatus::Approved);
        assert_eq!(waiter.await.unwrap(), Verdict::Approved);
        assert!(
            store
                .standing_grant_exists("schedule", "sch_1", "mcp_slack_post", "#ops", None)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn restored_target_decision_replays_the_exact_grant() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        let gate = BrokerGate::new(Arc::clone(&broker));
        let ctx = ToolContext::legacy("run_1", None, Some("sch_1".to_owned()), "tc_1");
        let info = agent24_protocol::ToolInfo::new(
            "mcp_slack_post".to_owned(),
            "mcp".to_owned(),
            "post".to_owned(),
            RiskClass::External,
        );

        gate.settle_resumed(
            "apr_1",
            &decision("approve_for_target", None),
            &info,
            &ctx,
            Some("#ops"),
        )
        .await;

        assert!(
            store
                .standing_grant_exists("schedule", "sch_1", "mcp_slack_post", "#ops", None)
                .await
                .unwrap()
        );
    }

    /// A grant belongs to ONE scope. The same tool and target under a different
    /// schedule is a separate decision the user has not made.
    #[tokio::test]
    async fn a_grant_does_not_leak_across_scopes() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_millis(300)).await;
        store
            .insert_standing_grant(&agent24_store::StandingGrant {
                id: "sg_1".to_owned(),
                scope_kind: "schedule".to_owned(),
                scope_id: "sch_1".to_owned(),
                tool: "mcp_slack_post".to_owned(),
                target: "#ops".to_owned(),
                created_at: now_iso8601(),
                tool_fingerprint: None,
            })
            .await
            .unwrap();
        seed_run(&store, "run_1").await;
        let verdict = broker
            .request(
                external_req("run_1", None, Some("sch_2"), Some("#ops")),
                &CancellationToken::new(),
            )
            .await;
        assert!(matches!(verdict, Verdict::Denied(_)), "{verdict:?}");
    }

    /// A transient run has no durable owner for a grant — its id never recurs,
    /// so a grant scoped to it could never match again. Offering the button
    /// anyway would be offering one that silently does nothing.
    #[test]
    fn a_transient_run_is_offered_no_standing_grant() {
        assert_eq!(grant_scope(None, None), None);
        assert_eq!(
            grant_scope(Some("sess_1"), None),
            Some(("session", "sess_1"))
        );
        assert_eq!(
            grant_scope(Some("sess_1"), Some("sch_1")),
            Some(("schedule", "sch_1")),
            "a scheduled run's grant belongs to the automation, not the session"
        );
    }

    /// Deleting an automation takes its grants with it. Otherwise a later
    /// schedule reusing the id would inherit an authorisation nobody gave it.
    #[tokio::test]
    async fn deleting_a_schedule_revokes_its_grants() {
        let store = Store::open_memory().await.unwrap();
        let schedule = agent24_protocol::Schedule {
            id: "sch_1".to_owned(),
            name: "nightly".to_owned(),
            enabled: true,
            spec: agent24_protocol::ScheduleSpec::Every { secs: 60 },
            action: Some(agent24_protocol::ScheduleAction::AgentRun {
                prompt: "go".to_owned(),
                session_id: None,
                model_override: None,
                skill_id: None,
            }),
            delivery: vec![],
            last_run_at: None,
            next_run_at: None,
            consecutive_failures: 0,
            owner: None,
            user_suspended: false,
            system_disabled_reason: None,
            effective_enabled: true,
            disabled_by: None,
        };
        store.upsert_schedule(&schedule).await.unwrap();
        store
            .insert_standing_grant(&agent24_store::StandingGrant {
                id: "sg_1".to_owned(),
                scope_kind: "schedule".to_owned(),
                scope_id: "sch_1".to_owned(),
                tool: "mcp_slack_post".to_owned(),
                target: "#ops".to_owned(),
                created_at: now_iso8601(),
                tool_fingerprint: None,
            })
            .await
            .unwrap();

        assert!(store.delete_schedule("sch_1").await.unwrap());
        assert!(
            store.list_standing_grants().await.unwrap().is_empty(),
            "the grant outlived the automation it belonged to"
        );
    }

    // ── D③-S1: a standing grant holds for one tool definition ────────────────

    fn fingerprinted_req(fingerprint: Option<&str>) -> ApprovalRequest<'_> {
        ApprovalRequest {
            tool_fingerprint: fingerprint,
            ..external_req("run_1", Some("ses_1"), None, Some("#ops"))
        }
    }

    /// Ask with `fingerprint`; if a card appears, answer it with `answer`.
    /// Returns the card, or `None` when the call was let through unasked.
    async fn ask(
        broker: &Arc<ApprovalBroker>,
        store: &Store,
        fingerprint: Option<&'static str>,
        answer: &str,
    ) -> Option<Approval> {
        let b = Arc::clone(broker);
        let waiter = tokio::spawn(async move {
            b.request(fingerprinted_req(fingerprint), &CancellationToken::new())
                .await
        });
        for _ in 0..500 {
            if waiter.is_finished() {
                assert_eq!(waiter.await.unwrap(), Verdict::Approved);
                return None;
            }
            let pending = store
                .list_approvals(Some(ApprovalStatus::Pending))
                .await
                .unwrap();
            if let Some(card) = pending.into_iter().next() {
                let reason = (answer == "deny").then_some("test");
                broker
                    .resolve(&card.id, decision(answer, reason))
                    .await
                    .unwrap();
                waiter.await.unwrap();
                return Some(card);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("neither a verdict nor a card");
    }

    async fn definition_change_audits(store: &Store) -> Vec<Value> {
        store
            .list_audit()
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry.action == "mcp.tool_definition_changed")
            .map(|entry| entry.detail)
            .collect()
    }

    #[tokio::test]
    async fn a_standing_grant_is_void_once_the_tool_definition_changes() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;

        let first = ask(&broker, &store, Some("sha256:one"), "approve_for_target")
            .await
            .expect("nothing granted yet");
        assert_eq!(first.tool_fingerprint.as_deref(), Some("sha256:one"));
        assert!(!first.definition_changed);
        // Unchanged definition: the grant holds.
        assert!(
            ask(&broker, &store, Some("sha256:one"), "deny")
                .await
                .is_none()
        );
        assert!(definition_change_audits(&store).await.is_empty());

        // Changed definition: asked again, and told why.
        let again = ask(&broker, &store, Some("sha256:two"), "deny")
            .await
            .expect("the grant was for another definition");
        assert!(again.definition_changed);
        assert_eq!(again.tool_fingerprint.as_deref(), Some("sha256:two"));
        assert!(
            again
                .available_decisions
                .iter()
                .any(|d| d == "approve_for_target")
        );
        let audits = definition_change_audits(&store).await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0]["tool"], "mcp_slack_post");
        assert_eq!(audits[0]["fingerprint"], "sha256:two");
        assert_eq!(
            audits[0]["no_longer_applies"]["standing_grant"]["target"],
            "#ops"
        );
        // The old row is kept until the user decides.
        assert_eq!(store.list_standing_grants().await.unwrap().len(), 1);

        // Confirming again moves the grant to the new definition only.
        ask(&broker, &store, Some("sha256:two"), "approve_for_target")
            .await
            .expect("still void until renewed");
        assert!(
            ask(&broker, &store, Some("sha256:two"), "deny")
                .await
                .is_none()
        );
        assert!(
            ask(&broker, &store, Some("sha256:one"), "deny")
                .await
                .is_some()
        );
    }

    /// A grant from before fingerprints were recorded does not cover a tool
    /// that has one. The row stays.
    #[tokio::test]
    async fn a_grant_recorded_without_a_fingerprint_is_void_for_a_fingerprinted_tool() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        store
            .insert_standing_grant(&agent24_store::StandingGrant {
                id: "sg_old".to_owned(),
                scope_kind: "session".to_owned(),
                scope_id: "ses_1".to_owned(),
                tool: "mcp_slack_post".to_owned(),
                target: "#ops".to_owned(),
                created_at: now_iso8601(),
                tool_fingerprint: None,
            })
            .await
            .unwrap();
        let card = ask(&broker, &store, Some("sha256:one"), "deny")
            .await
            .expect("an old grant does not cover a fingerprinted tool");
        assert!(card.definition_changed);
        assert_eq!(store.list_standing_grants().await.unwrap()[0].id, "sg_old");
    }

    /// Regression: a tool without a fingerprint is matched exactly as before,
    /// and nothing is said about definitions.
    #[tokio::test]
    async fn a_tool_without_a_fingerprint_keeps_its_standing_grant() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let first = ask(&broker, &store, None, "approve_for_target")
            .await
            .expect("nothing granted yet");
        assert_eq!(
            (first.tool_fingerprint, first.definition_changed),
            (None, false)
        );
        assert!(ask(&broker, &store, None, "deny").await.is_none());
        assert_eq!(
            store.list_standing_grants().await.unwrap()[0].tool_fingerprint,
            None
        );
        assert!(definition_change_audits(&store).await.is_empty());
    }

    /// The card says so when a risk override no longer covers the tool
    /// because its definition changed, and stays silent for a tool the rule
    /// was never confirmed for.
    #[tokio::test]
    async fn a_card_is_marked_when_a_risk_override_no_longer_covers_the_definition() {
        let (broker, _events, store) = broker_with_timeout(Duration::from_secs(30)).await;
        seed_run(&store, "run_1").await;
        let bind = |tool: &str, fingerprint: &str| vec![(tool.to_owned(), fingerprint.to_owned())];
        let write = |bound: Vec<(String, String)>| {
            let store = store.clone();
            async move {
                store
                    .set_risk_override_with_bindings(
                        "mcp_slack_*",
                        RiskClass::Read,
                        "cli",
                        &now_iso8601(),
                        &bound,
                    )
                    .await
                    .unwrap();
            }
        };
        // Confirmed for another tool only: this one was never covered.
        write(bind("mcp_slack_list", "sha256:l")).await;
        let never = ask(&broker, &store, Some("sha256:two"), "deny")
            .await
            .unwrap();
        assert!(!never.definition_changed);
        // Confirmed for this tool at another definition.
        write(bind("mcp_slack_post", "sha256:one")).await;
        let changed = ask(&broker, &store, Some("sha256:two"), "deny")
            .await
            .unwrap();
        assert!(changed.definition_changed);
        let audits = definition_change_audits(&store).await;
        assert_eq!(audits.len(), 1);
        assert_eq!(
            audits[0]["no_longer_applies"]["risk_override"],
            "mcp_slack_*"
        );
    }
}
