//! Process-bound daily tokens and single-use D4 elevation grants.
use super::presence::*;
use super::{
    token::{CapabilityToken, digest, random_capability_id},
    types::{FirstPartyClaims, FirstPartyTier},
    *,
};
use crate::enroll_api::*;
use async_trait::async_trait;
use axum::http::Method;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const TOKEN_TTL: u64 = 3600;
pub(crate) const BRIDGE_RENEW_GRACE: Duration = Duration::from_secs(10 * 60);
const GRANT_TTL: u64 = 60;

impl BridgeRole {
    pub(super) fn permits(self, method: &str, template: &str) -> bool {
        matches!(
            (self, method, template),
            (_, "POST", "/api/v1/runs")
                | (_, "GET", "/api/v1/peer/runs/{id}")
                // Owner-scoped in the handler: `runs::cancel_run` answers 404
                // for any run this bridge did not start.
                | (_, "POST", "/api/v1/runs/{id}/cancel")
                | (Self::Acp, "POST", "/api/v1/sessions")
                | (Self::Acp, "GET", "/api/v1/events")
                | (Self::Mcp, "GET", "/api/v1/tools" | "/api/v1/peer/runs")
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub operation: Operation,
    pub method: String,
    pub template: String,
    pub path: String,
    pub body_sha256: String,
}
struct Grant {
    challenge_id: String,
    token_id: String,
    target: Target,
    /// §3.5 widening captured when the dialog was built. `None` when that
    /// dialog named no widening, and for every grant that is not an attached
    /// registration. Not parsed back out of the display sentence.
    approved_scope: Option<String>,
    expires_at: Instant,
}
/// A presence summary the daemon derived from the rejected request's own
/// body, kept until the matching `elevate` arrives (one per token).
struct RequestSummary {
    target: Target,
    summary: String,
    /// Same structured scope as [`Grant::approved_scope`], copied onto the
    /// grant when the user allows the dialog.
    approved_scope: Option<String>,
    expires_at: Instant,
}

pub struct FirstPartyAuthority {
    store: CapabilityStore,
    provider: Mutex<Option<Arc<dyn PresenceProvider>>>,
    /// K-B3 #1715: service mode's presence queue, handed to the enrolment
    /// endpoint for `role:"presence"` connections.
    presence_connection: Mutex<Option<Arc<crate::presence_service::ServicePresence>>>,
    grants: Mutex<HashMap<[u8; 32], Grant>>,
    request_summaries: Mutex<HashMap<String, RequestSummary>>,
    module_surfaces: Mutex<Arc<Vec<super::delegation::ModuleSurface>>>,
    bundled: Arc<crate::late_adopt::BundledCatalog>,
    /// Docked daemon (CORE-5 Q3): tokens carry only `HealthRead` and
    /// `DiagnosticRead`, whatever else the route policy lists.
    docked: bool,
}
impl FirstPartyAuthority {
    /// The authority of a docked daemon: it can enrol a shell, but what it
    /// issues reaches nothing beyond the docked diagnostics.
    pub fn new_docked(store: CapabilityStore) -> Self {
        Self {
            docked: true,
            ..Self::new(store)
        }
    }
    pub fn new(store: CapabilityStore) -> Self {
        Self::with_bundled(store, Arc::default())
    }

    pub(crate) fn with_bundled(
        store: CapabilityStore,
        bundled: Arc<crate::late_adopt::BundledCatalog>,
    ) -> Self {
        Self {
            docked: false,
            store,
            provider: Mutex::new(None),
            presence_connection: Mutex::new(None),
            grants: Mutex::new(HashMap::new()),
            request_summaries: Mutex::new(HashMap::new()),
            module_surfaces: Mutex::new(Arc::new(Vec::new())),
            bundled,
        }
    }

    /// Derive display context from the rejected HTTP request itself. The
    /// frozen UDS frame carries only a hash, never the body or a trusted name.
    pub fn remember_attached_request(
        &self,
        token_id: &str,
        bytes: &[u8],
        registrations: &[agent24_protocol::AttachedView],
        relax: impl FnOnce(&str) -> Result<Option<String>, String>,
    ) {
        let Ok(body) = serde_json::from_slice::<agent24_protocol::AttachedAddRequest>(bytes) else {
            return;
        };
        let Ok(manifest) = agent24_domain::DomainOsManifest::from_yaml(&body.manifest) else {
            return;
        };
        // Service mode: this dialog is the §3.5 confirmation. `scope` is the
        // structured widening (`relaxation`'s text, or none). It is stored on
        // the grant and handed to the handler as-is. The sentence is only
        // what the user reads; nothing parses it back. A registry that cannot
        // be read leaves no dialog, so nothing is approved.
        let Ok(scope) = relax(&body.manifest) else {
            return;
        };
        let widens = match &scope {
            Some(what) => format!("; WIDENS PRIVACY ({what}) — allowing confirms it"),
            None => String::new(),
        };
        let summary = format!(
            "register attached module '{}'; {}; allow_relax: {}; model_access: {}; kernel_capabilities: [{}]; host_commands: [{}]{widens}",
            manifest.name(),
            if registrations.iter().any(|r| r.name == manifest.name()) {
                "replace existing registration"
            } else {
                "new registration"
            },
            body.allow_relax,
            manifest.model_access().as_str(),
            manifest
                .kernel_capabilities()
                .iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            manifest.host_commands().join(", "),
        );
        self.remember(
            token_id,
            Target {
                operation: Operation::ModuleAdmin,
                method: "POST".into(),
                template: "/api/v1/attached".into(),
                path: "/api/v1/attached".into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            scope,
        );
    }
    /// I-1: derive the presence summary for an iDoris install or connect
    /// from the rejected request's body. Any other template, or a body the
    /// handler would refuse, leaves nothing to approve.
    pub fn remember_idoris_request(&self, token_id: &str, template: &str, bytes: &[u8]) {
        let summary = match template {
            "/api/v1/idoris/install" => {
                let Ok(body) =
                    serde_json::from_slice::<agent24_idoris::idoris_host::InstallRequest>(bytes)
                else {
                    return;
                };
                format!(
                    "install the locked iDoris release (downloads and runs software after integrity and signature checks); consent: {}",
                    body.consent
                )
            }
            "/api/v1/idoris/connect" => {
                let Ok(body) =
                    serde_json::from_slice::<agent24_idoris::idoris_host::ConnectRequest>(bytes)
                else {
                    return;
                };
                // The handler refuses every other source.
                if body.source != "omlx" {
                    return;
                }
                let (Some(daily), Some(deep)) = (
                    shown(&body.daily_model),
                    body.deep_model
                        .as_deref()
                        .map_or_else(|| Some("none".to_owned()), shown),
                ) else {
                    return;
                };
                format!(
                    "connect iDoris to the oMLX it manages; daily model: {daily}; deep model: {deep}; replace existing connection: {}; core reserved bytes: {}",
                    body.replace,
                    body.core_reserved_bytes
                        .map_or_else(|| "daemon allocation".to_owned(), |n| n.to_string()),
                )
            }
            _ => return,
        };
        self.remember(
            token_id,
            Target {
                operation: Operation::IdorisLifecycle,
                method: "POST".into(),
                template: template.into(),
                path: template.into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            None,
        );
    }
    /// SL-4: the summary the daemon built from stored revisions for a rejected
    /// `POST /api/v1/skills/{id}/activate`. The body hash binds it to this
    /// exact request; a different body finds nothing to approve.
    pub fn remember_skill_activation(
        &self,
        token_id: &str,
        path: &str,
        bytes: &[u8],
        summary: String,
    ) {
        self.remember(
            token_id,
            Target {
                operation: Operation::SkillsActivate,
                method: "POST".into(),
                template: "/api/v1/skills/{id}/activate".into(),
                path: path.into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            None,
        );
    }
    /// K-B6: derive the presence summary for a Knowledge host change from the
    /// rejected request's body. A body the handler would refuse, or a binding
    /// id that cannot be shown, leaves nothing to approve. The summary never
    /// carries the credential value.
    pub fn remember_knowledge_request(
        &self,
        token_id: &str,
        method: &str,
        template: &str,
        path: &str,
        bytes: &[u8],
    ) {
        let is_credential = match (method, template) {
            ("PUT" | "DELETE", "/api/v1/host/knowledge/bindings/{binding_id}") => false,
            ("PUT" | "DELETE", "/api/v1/host/knowledge/bindings/{binding_id}/credential") => true,
            _ => return,
        };
        let Some(parsed) = crate::knowledge_routes::parse_change_body(method, is_credential, bytes)
        else {
            return;
        };
        let Some(summary) = knowledge_summary(path, is_credential, &parsed) else {
            return;
        };
        self.remember(
            token_id,
            Target {
                operation: Operation::KnowledgeHost,
                method: method.into(),
                template: template.into(),
                path: path.into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            None,
        );
    }
    /// K-B3b: keep a summary the daemon derived (`crate::elevation_summaries`)
    /// for an approval decision, a schedule change or shutdown, bound to this
    /// token and to the exact method, path and body it was derived from.
    pub fn remember_derived(
        &self,
        token_id: &str,
        method: &str,
        template: &str,
        path: &str,
        bytes: &[u8],
        summary: String,
    ) {
        // The operation is the route policy's own, never the caller's.
        let Some(operation) = derived_route(method, template)
            .then(|| {
                policies()
                    .iter()
                    .find(|p| p.method == method && p.template == template)
                    .map(|p| p.operation)
            })
            .flatten()
        else {
            return;
        };
        self.remember(
            token_id,
            Target {
                operation,
                method: method.into(),
                template: template.into(),
                path: path.into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            None,
        );
    }
    /// A module operation declared `access: confirm` (COMPONENT-SPEC-v1 甲.6
    /// #8). The middleware builds `target` from the module's own table and
    /// `summary` from the module name, its declared summary, method and path.
    pub(crate) fn remember_module_confirm(&self, token_id: &str, target: Target, summary: String) {
        if target.operation != Operation::ModuleConfirm {
            return;
        }
        self.remember(token_id, target, summary, None);
    }
    /// The remembered module-confirm target for this exact request, if any.
    /// Module paths are not on the fixed table, so `resolve_target` cannot
    /// find them; only the middleware's own record can.
    fn remembered_module_target(&self, token_id: &str, request: &ElevateRequest) -> Option<Target> {
        let summaries = self.request_summaries.lock().ok()?;
        let remembered = summaries.get(token_id)?;
        let target = &remembered.target;
        (remembered.expires_at > Instant::now()
            && target.operation == Operation::ModuleConfirm
            && target.method == request.method
            && target.path == request.path
            && target.body_sha256 == request.body_sha256)
            .then(|| target.clone())
    }
    /// Kernel consent: the summary lists the capabilities about to be stored.
    /// Kernel consent has its own precheck outside `DERIVED_ROUTES`.
    pub fn remember_kernel_consent(
        &self,
        token_id: &str,
        path: &str,
        bytes: &[u8],
        summary: String,
    ) {
        self.remember(
            token_id,
            Target {
                operation: Operation::ModuleAdmin,
                method: "POST".into(),
                template: "/api/v1/os/{name}/kernel-consent".into(),
                path: path.into(),
                body_sha256: body_digest(bytes),
            },
            summary,
            None,
        );
    }
    fn remember(
        &self,
        token_id: &str,
        target: Target,
        summary: String,
        approved_scope: Option<String>,
    ) {
        // Defence in depth only: this caps `details`, not the dialog string.
        // The authoritative check is in `elevate()`, which measures the full
        // "{identifier} (pid {pid}) wants to: {details}" the desktop clips.
        if summary.encode_utf16().count() > SUMMARY_MAX_UTF16 {
            return;
        }
        let Ok(mut summaries) = self.request_summaries.lock() else {
            return;
        };
        let now = Instant::now();
        summaries.retain(|_, s| s.expires_at > now);
        if summaries.len() >= 128
            && let Some(oldest) = summaries
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(id, _)| id.clone())
        {
            summaries.remove(&oldest);
        }
        summaries.insert(
            token_id.to_owned(),
            RequestSummary {
                target,
                summary,
                approved_scope,
                expires_at: now + Duration::from_secs(GRANT_TTL),
            },
        );
    }
    /// Display text plus the structured §3.5 scope, for one remembered dialog.
    fn remembered_dialog(
        &self,
        token_id: &str,
        target: &Target,
    ) -> Option<(String, Option<String>)> {
        let mut summaries = self.request_summaries.lock().ok()?;
        let summary = summaries
            .get(token_id)
            .filter(|s| s.expires_at > Instant::now() && s.target == *target)?;
        let dialog = (summary.summary.clone(), summary.approved_scope.clone());
        // Revocation deletes the record. A second request must find it again
        // before it can ask the user about the same grant.
        if target.operation == Operation::GrantManage {
            summaries.remove(token_id);
        }
        Some(dialog)
    }
    fn uses_remembered_summary(target: &Target) -> bool {
        target.operation == Operation::ModuleConfirm
            || matches!(
                target.template.as_str(),
                "/api/v1/attached"
                    | "/api/v1/idoris/install"
                    | "/api/v1/idoris/connect"
                    | "/api/v1/skills/{id}/activate"
                    | "/api/v1/host/knowledge/bindings/{binding_id}"
                    | "/api/v1/host/knowledge/bindings/{binding_id}/credential"
                    | "/api/v1/os/{name}/kernel-consent"
            )
            || derived_route(&target.method, &target.template)
    }
    pub fn set_module_surfaces(&self, surfaces: Arc<Vec<super::delegation::ModuleSurface>>) {
        if let Ok(mut slot) = self.module_surfaces.lock() {
            *slot = surfaces;
        }
    }
    fn target_summary(&self, token_id: &str, target: &Target) -> Option<String> {
        if Self::uses_remembered_summary(target) {
            return self
                .remembered_dialog(token_id, target)
                .map(|(summary, _)| summary);
        }
        // `{}` is not the empty digest. The desktop proxy sends exactly those
        // two bytes. A body that names a path or a command has no summary.
        if target.template == "/api/v1/os/{name}/adopt" {
            let name = target
                .path
                .strip_prefix("/api/v1/os/")?
                .strip_suffix("/adopt")?;
            if !self.bundled.contains(name)
                || (target.body_sha256 != body_digest(b"")
                    && target.body_sha256 != body_digest(b"{}"))
            {
                return None;
            }
            return Some(format!("activate the verified bundled {name} package"));
        }
        if target.template == "/api/v1/os/{name}/bundled-install" {
            let name = crate::bundled_install::name_from_install_path(&target.path, &self.bundled)?;
            if target.body_sha256 != body_digest(b"") && target.body_sha256 != body_digest(b"{}") {
                return None;
            }
            return crate::bundled_install::elevation_summary(name, &self.bundled);
        }
        if target.body_sha256 != body_digest(b"") {
            return None;
        }
        match target.template.as_str() {
            "/api/v1/components/{id}/content/{item}" => {
                return crate::component_routes::content::elevation_summary(&target.path);
            }
            "/api/v1/components/{id}/install"
            | "/api/v1/components/{id}/start"
            | "/api/v1/components/{id}/stop" => {
                return crate::component_lifecycle::elevation_summary(
                    &target.template,
                    &target.path,
                );
            }
            "/api/v1/idoris/start" => return Some("start managed iDoris".to_owned()),
            "/api/v1/idoris/stop" => return Some("stop managed iDoris".to_owned()),
            "/api/v1/comm/install" => {
                return Some(
                    "download, verify and set up the pinned Hyphae communication component"
                        .to_owned(),
                );
            }
            "/api/v1/idoris/omlx/candidates" => {
                return Some(
                    "list local oMLX endpoints, their identity, authentication and model IDs"
                        .to_owned(),
                );
            }
            "/api/v1/capabilities/bridge" => {
                return Some("签发 8 小时微信桥开发令牌，只能写入入站事件".to_owned());
            }
            "/api/v1/capabilities/{capability_id}/revoke" => {
                // Elevation is only for a live or already-revoked dev-bridge
                // token. A shell token, a creative token, or a missing id
                // has no summary, so the grant is refused.
                let id = target
                    .path
                    .strip_prefix("/api/v1/capabilities/")?
                    .strip_suffix("/revoke")?;
                if id.is_empty() || id.contains('/') {
                    return None;
                }
                let claims = self.store.claims_by_id(id)?;
                if !super::bridge::is_dev_bridge(&claims) {
                    return None;
                }
                let prefix = id.get(..8).unwrap_or(id);
                return Some(format!("撤销微信桥开发令牌 {prefix}"));
            }
            "/api/v1/idoris/operations/{id}/cancel" => {
                let id = target
                    .path
                    .strip_prefix("/api/v1/idoris/operations/")?
                    .strip_suffix("/cancel")?;
                return Some(format!("cancel iDoris operation {}", shown(id)?));
            }
            "/api/v1/skills/{id}/trajectory-consent" => {
                // Only the grant is elevated. An id that is not shown as-is
                // (encoded, nested, hidden characters) has no summary.
                let id = target
                    .path
                    .strip_prefix("/api/v1/skills/")?
                    .strip_suffix("/trajectory-consent")?;
                if target.method != "PUT" || id.is_empty() || id.contains(['/', '%']) {
                    return None;
                }
                shown(id)?;
                return Some(crate::skill_routes::trajectory_consent_summary(id));
            }
            "/api/v1/os/trusted-teams/{team}" => {
                let team = target.path.strip_prefix("/api/v1/os/trusted-teams/")?;
                if team.contains('/') {
                    return None;
                }
                let team = shown(team)?;
                return Some(match target.method.as_str() {
                    "PUT" => format!("trust OS package team {team}"),
                    "DELETE" => format!("stop trusting OS package team {team}"),
                    _ => return None,
                });
            }
            _ => {}
        }
        let name = target
            .path
            .strip_prefix("/api/v1/os/")?
            .strip_suffix("/delegation")?;
        let surfaces = self.module_surfaces.lock().ok()?;
        let surface = surfaces.iter().find(|s| s.name == name)?;
        if surface.routes_sha256.len() != 64
            || !surface.routes_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(crate::elevation_summaries::module_delegation_summary(
            &surface.name,
            &surface.version,
            &surface.namespace,
            &surface.routes_sha256[..12],
        ))
    }
    pub fn set_provider(&self, provider: Option<Arc<dyn PresenceProvider>>) {
        if let Ok(mut slot) = self.provider.lock() {
            *slot = provider;
        }
    }
    pub fn set_presence_connection(
        &self,
        presence: Option<Arc<crate::presence_service::ServicePresence>>,
    ) {
        if let Ok(mut slot) = self.presence_connection.lock() {
            *slot = presence;
        }
    }
    fn live_peer(&self, peer: &EnrolledPeer, id: &str) -> Result<(), EnrollErrorCode> {
        let mut state = self
            .store
            .shared
            .state
            .lock()
            .map_err(|_| EnrollErrorCode::Internal)?;
        let key = state
            .ids
            .get(id)
            .copied()
            .ok_or(EnrollErrorCode::NotEnrolled)?;
        let record = state
            .records
            .get(&key)
            .ok_or(EnrollErrorCode::NotEnrolled)?;
        if record.claims.first_party.as_ref().map(|c| &c.peer) != Some(peer) {
            return Err(EnrollErrorCode::NotEnrolled);
        }
        if record.revoked
            || record.expired(unix_now())
            || record.claims.daemon_generation != self.store.daemon_generation()
            || !peer_live(peer)
        {
            state.ids.remove(id);
            state.records.remove(&key);
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.store.shared.changed.send(state.epoch);
            return Err(EnrollErrorCode::NotEnrolled);
        }
        Ok(())
    }
    fn mint(&self, peer: &EnrolledPeer, old: Option<&str>) -> Result<IssuedToken, EnrollErrorCode> {
        if peer.generation != self.store.daemon_generation() {
            return Err(EnrollErrorCode::IdentityRejected);
        }
        let mut state = self
            .store
            .shared
            .state
            .lock()
            .map_err(|_| EnrollErrorCode::Internal)?;
        if let Some(id) = old {
            let digest = state
                .ids
                .get(id)
                .copied()
                .ok_or(EnrollErrorCode::NotEnrolled)?;
            let record = state
                .records
                .get(&digest)
                .ok_or(EnrollErrorCode::NotEnrolled)?;
            let claims = record
                .claims
                .first_party
                .as_ref()
                .filter(|claims| &claims.peer == peer)
                .ok_or(EnrollErrorCode::NotEnrolled)?;
            // Only renewal on this bridge's original connection gets grace.
            // Both clocks must still be within the window.
            let now = unix_now();
            let too_late = if peer.bridge.is_some() {
                now.saturating_sub(record.claims.expires_at) > BRIDGE_RENEW_GRACE.as_secs()
                    || Instant::now() > claims.deadline + BRIDGE_RENEW_GRACE
            } else {
                record.expired(now)
            };
            if record.revoked || too_late {
                return Err(EnrollErrorCode::NotEnrolled);
            }
        }
        if !peer_live(peer) {
            if let Some(id) = old
                && let Some(key) = state.ids.remove(id)
            {
                state.records.remove(&key);
                state.epoch = state.epoch.wrapping_add(1);
                let _ = self.store.shared.changed.send(state.epoch);
            }
            return Err(EnrollErrorCode::IdentityRejected);
        }
        let now = unix_now();
        let minted = self
            .store
            .insert_locked(
                &mut state,
                CapabilityClaims {
                    capability_id: random_capability_id(),
                    audience: Audience::FirstPartyShell,
                    component_id: None,
                    first_party: Some(FirstPartyClaims {
                        peer: peer.clone(),
                        tier: FirstPartyTier::Daily,
                        deadline: Instant::now() + Duration::from_secs(TOKEN_TTL),
                    }),
                    workspace_id: None,
                    attachment_id: None,
                    principal_id: None,
                    daemon_generation: peer.generation.clone(),
                    host_generation: None,
                    sidecar_generation: None,
                    created_at: now,
                    expires_at: now + TOKEN_TTL,
                    deadline: None,
                    // The presence channel answers this token's own elevation
                    // challenges: a first-party shell must never reach it,
                    // or an enrolled CLI could approve itself (#1447 F1).
                    // `presence_desktop::gate` is the second, independent layer.
                    // `InboundWrite` is ProductHost-only the same way.
                    // `InboundIngest` is the dev-bridge component token only.
                    // Leaving them off this token means a later route that
                    // forgets its gate still stays closed to a shell.
                    // `ModelsAdmin` stays: saving the default chat model is
                    // Elevated, so a shell reaches it only after presence.
                    allowed_operations: if let Some(role) = peer.bridge {
                        policies()
                            .iter()
                            .filter(|p| !self.docked && role.permits(p.method, p.template))
                            .map(|p| p.operation)
                            .collect()
                    } else if self.docked {
                        [Operation::HealthRead, Operation::DiagnosticRead].into()
                    } else {
                        policies()
                            .iter()
                            .map(|p| p.operation)
                            .filter(|op| {
                                !op.is_presence_channel()
                                    && *op != Operation::InboundWrite
                                    && *op != Operation::InboundIngest
                            })
                            .chain([Operation::ModuleRoute, Operation::ModuleConfirm])
                            .collect()
                    },
                },
            )
            .map_err(|_| EnrollErrorCode::Internal)?;
        if let Some(id) = old
            && let Some(digest) = state.ids.remove(id)
        {
            // The same enrolled peer keeps its runs across token rotation.
            if let Some(previous) = state.records.remove(&digest)
                && let Some(current) = state.records.get_mut(&super::token::digest(minted.token()))
            {
                current.bridge_runs = previous.bridge_runs;
            }
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.store.shared.changed.send(state.epoch);
        }
        let (secret, token_id, _) = minted.into_bearer_parts();
        tracing::info!(
            event = "first_party_issued",
            token_id,
            pid = peer.pid,
            identifier = peer.identity.identifier,
            generation = peer.generation,
            renewed = old.is_some()
        );
        Ok(IssuedToken {
            token_id,
            secret: Zeroizing::new(secret),
            expires_in: TOKEN_TTL,
        })
    }
    pub fn consume(&self, secret: &str, token_id: &str, target: &Target, now: UnixSeconds) -> bool {
        self.consume_approved(secret, token_id, target, now)
            .is_some()
    }
    /// [`Self::consume`], returning the structured §3.5 scope stored when the
    /// dialog was built. `None` means the grant was not consumed. A consumed
    /// grant whose dialog named no widening (and every non-attached grant)
    /// yields `approved_scope: None`.
    pub fn consume_approved(
        &self,
        secret: &str,
        token_id: &str,
        target: &Target,
        now: UnixSeconds,
    ) -> Option<ConsumedGrant> {
        let Ok(token) = CapabilityToken::parse_bearer(secret) else {
            return None;
        };
        // Linearize token liveness and grant consumption with revocation and
        // renewal. HTTP's earlier check alone leaves a revocation race.
        let Ok(mut state) = self.store.shared.state.lock() else {
            return None;
        };
        let record = state
            .ids
            .get(token_id)
            .and_then(|key| state.records.get(key))?;
        if record
            .claims
            .first_party
            .as_ref()
            .is_some_and(|c| !peer_live(&c.peer))
        {
            if let Some(key) = state.ids.remove(token_id) {
                state.records.remove(&key);
            }
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.store.shared.changed.send(state.epoch);
            return None;
        }
        if record.claims.audience != Audience::FirstPartyShell
            || record.claims.first_party.is_none()
            || self
                .store
                .validate_record(
                    record,
                    target.operation,
                    &Resource::global(),
                    now,
                    state.epoch,
                )
                .is_err()
        {
            return None;
        }
        let Ok(mut grants) = self.grants.lock() else {
            return None;
        };
        grants.retain(|_, grant| grant.expires_at > Instant::now());
        let key = digest(&token);
        let valid = grants
            .get(&key)
            .is_some_and(|grant| grant.token_id == token_id && grant.target == *target);
        if valid && let Some(grant) = grants.remove(&key) {
            tracing::info!(event = "elevation_consumed", token_id, challenge_id = grant.challenge_id, operation = ?target.operation, method = target.method, path = target.path, body_sha256 = target.body_sha256);
            return Some(ConsumedGrant {
                approved_scope: grant.approved_scope,
            });
        }
        tracing::info!(event = "elevation_rejected", token_id, operation = ?target.operation, reason = "invalid_or_expired");
        None
    }
}
/// A presence grant that was just consumed.
pub(crate) struct ConsumedGrant {
    /// §3.5 widening captured when the dialog was built, if it named one.
    pub approved_scope: Option<String>,
}

pub(crate) fn peer_live(peer: &EnrolledPeer) -> bool {
    let audit_live = match peer.identity.audit_token {
        Some(token) => {
            token.pid() == peer.pid
                && token.euid() == peer.uid
                && agent24_os_proc::audit_token_is_live(token)
        }
        None => cfg!(test),
    };
    audit_live
        && agent24_os_proc::is_alive(peer.pid)
        && agent24_os_proc::start_time(peer.pid)
            .is_ok_and(|s| s.sec == peer.start.sec && s.usec == peer.start.usec)
}
/// Resolve the actual path against the same fixed table used by HTTP auth.
pub fn resolve_target(request: &ElevateRequest) -> Result<Target, EnrollErrorCode> {
    let method: Method = request
        .method
        .parse()
        .map_err(|_| EnrollErrorCode::UnknownRoute)?;
    if !request.path.starts_with('/') || request.path.contains(['?', '#']) {
        return Err(EnrollErrorCode::UnknownRoute);
    }
    let policy = policies()
        .iter()
        .find(|p| p.method == method.as_str() && template_matches(p.template, &request.path))
        .ok_or(EnrollErrorCode::UnknownRoute)?;
    // Full CORE-2 will enable elevated operations individually; each must first
    // have a daemon-generated summary derived from its actual request body.
    let supported = (policy.operation == Operation::ModuleAdmin
        && matches!(
            (method.as_str(), policy.template),
            ("POST", "/api/v1/attached")
                | ("POST", "/api/v1/os/{name}/delegation")
                | ("POST", "/api/v1/os/{name}/kernel-consent")
                | ("POST", "/api/v1/os/{name}/adopt")
                | ("POST", "/api/v1/os/{name}/bundled-install")
                | ("PUT", "/api/v1/os/trusted-teams/{team}")
                | ("DELETE", "/api/v1/os/trusted-teams/{team}")
        ))
        // I-1: the iDoris lifecycle, each with a daemon-derived summary.
        || (policy.operation == Operation::IdorisLifecycle
            && matches!(
                (method.as_str(), policy.template),
                ("POST", "/api/v1/idoris/install")
                    | ("POST", "/api/v1/idoris/connect")
                    | ("POST", "/api/v1/idoris/start")
                    | ("POST", "/api/v1/idoris/stop")
                    | ("POST", "/api/v1/idoris/operations/{id}/cancel")
                    | ("GET", "/api/v1/idoris/omlx/candidates")
            ))
        // The Hyphae component install: the bytes are pinned by the embedded lock.
        || (policy.operation == Operation::ComponentInstall
            && matches!(
                (method.as_str(), policy.template),
                ("POST", "/api/v1/comm/install")
                    | ("DELETE", "/api/v1/components/{id}/content/{item}")
                    | ("POST", "/api/v1/components/{id}/install")
                    | ("POST", "/api/v1/components/{id}/start")
                    | ("POST", "/api/v1/components/{id}/stop")
            ))
        || (policy.operation == Operation::CapabilityMint
            && matches!(
                (method.as_str(), policy.template),
                ("POST", "/api/v1/capabilities/bridge")
            ))
        || (policy.operation == Operation::CapabilityRevoke
            && matches!(
                (method.as_str(), policy.template),
                ("POST", "/api/v1/capabilities/{capability_id}/revoke")
            ))
        // SL-4: skill activation and rollback, summarised from stored rows.
        || (policy.operation == Operation::SkillsActivate
            && matches!(
                (method.as_str(), policy.template),
                ("POST", "/api/v1/skills/{id}/activate")
            ))
        // R-08: the standing consent to take redacted trajectories off device.
        || (policy.operation == Operation::SkillTrajectoryConsent
            && matches!(
                (method.as_str(), policy.template),
                ("PUT", "/api/v1/skills/{id}/trajectory-consent")
            ))
        || (policy.operation == Operation::KnowledgeHost
            && matches!(
                (method.as_str(), policy.template),
                ("PUT", "/api/v1/host/knowledge/bindings/{binding_id}")
                    | ("DELETE", "/api/v1/host/knowledge/bindings/{binding_id}")
                    | ("PUT", "/api/v1/host/knowledge/bindings/{binding_id}/credential")
                    | (
                        "DELETE",
                        "/api/v1/host/knowledge/bindings/{binding_id}/credential"
                    )
            ))
        // K-B3b: approval decisions, schedule changes and shutdown, each with
        // a summary the daemon derived from its own records.
        || (matches!(
            policy.operation,
            Operation::ApprovalDecision
                | Operation::ScheduleManage
                | Operation::Shutdown
                | Operation::ModelsAdmin
                | Operation::CommWrite
                | Operation::GrantManage
                | Operation::OverrideManage
                | Operation::MemorySettingsWrite
                | Operation::ModuleAdmin
        ) && derived_route(method.as_str(), policy.template));
    if policy.level != AssuranceLevel::Elevated || !supported {
        return Err(EnrollErrorCode::NotElevatedOperation);
    }
    Ok(Target {
        operation: policy.operation,
        method: method.to_string(),
        template: policy.template.to_owned(),
        path: request.path.clone(),
        body_sha256: request.body_sha256.clone(),
    })
}
fn template_matches(template: &str, path: &str) -> bool {
    let a: Vec<_> = template.split('/').collect();
    let b: Vec<_> = path.split('/').collect();
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| *a == b || (a.starts_with('{') && a.ends_with('}') && !b.is_empty()))
}
#[async_trait]
impl EnrollAuthority for FirstPartyAuthority {
    fn issue(&self, peer: &EnrolledPeer) -> Result<IssuedToken, EnrollErrorCode> {
        self.mint(peer, None)
    }
    fn revoke(&self, peer: &EnrolledPeer, id: &str) {
        if let Ok(mut state) = self.store.shared.state.lock()
            && let Some(key) = state.ids.get(id).copied()
            && state
                .records
                .get(&key)
                .and_then(|r| r.claims.first_party.as_ref())
                .is_some_and(|c| &c.peer == peer)
        {
            state.ids.remove(id);
            state.records.remove(&key);
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.store.shared.changed.send(state.epoch);
        }
    }
    fn renew(&self, peer: &EnrolledPeer, id: &str) -> Result<IssuedToken, EnrollErrorCode> {
        self.mint(peer, Some(id))
    }
    async fn elevate(
        &self,
        peer: &EnrolledPeer,
        id: &str,
        request: ElevateRequest,
        pending: tokio::sync::oneshot::Sender<crate::enroll_api::PendingElevation>,
        cancel: CancellationToken,
    ) -> Result<ElevationGrant, EnrollErrorCode> {
        self.live_peer(peer, id)?;
        if peer.bridge.is_some() {
            return Err(EnrollErrorCode::WrongRole);
        }
        let target = match self.remembered_module_target(id, &request) {
            Some(target) => target,
            None => resolve_target(&request)?,
        };
        let challenge_id = random_capability_id()[..16].to_owned();
        let expires_at = unix_now() + GRANT_TTL;
        let deadline = Instant::now() + Duration::from_secs(GRANT_TTL);
        let (details, approved_scope) = if Self::uses_remembered_summary(&target) {
            self.remembered_dialog(id, &target)
                .ok_or(EnrollErrorCode::NotElevatedOperation)?
        } else {
            (
                self.target_summary(id, &target)
                    .ok_or(EnrollErrorCode::NotElevatedOperation)?,
                None,
            )
        };
        let kind = super::presence::RequesterKind::of_executable(&peer.identity.executable);
        // Only the desktop manages the restart. A CLI stop stays a stop even
        // if it sends one of the desktop's reasons.
        let details = if target.operation == Operation::Shutdown && kind != RequesterKind::Desktop {
            crate::elevation_summaries::SHUTDOWN_TEXT
        } else {
            &details
        };
        let summary = format!(
            "{} ({}, pid {}) wants to: {}",
            peer.identity.identifier,
            kind.label(),
            peer.pid,
            details
        );
        // The desktop clips this whole string, not just `details`: refuse
        // before anything is sent to `pending` or shown, so no tail is hidden.
        if summary.encode_utf16().count() > SUMMARY_MAX_UTF16 {
            return Err(EnrollErrorCode::NotElevatedOperation);
        }
        let req = PresenceRequest {
            challenge_id: challenge_id.clone(),
            operation: target.operation,
            method: target.method.clone(),
            path: target.path.clone(),
            summary,
            requester: RequesterIdentity {
                identifier: peer.identity.identifier.clone(),
                pid: peer.pid,
                kind,
            },
            expires_at,
        };
        let provider = self
            .provider
            .lock()
            .map_err(|_| EnrollErrorCode::Internal)?
            .clone()
            .unwrap_or_else(|| Arc::new(NoPresenceProvider));
        let _ = pending.send(crate::enroll_api::PendingElevation {
            challenge_id: challenge_id.clone(),
            channel: provider.channel(),
        });
        // Yield once so the endpoint always sends pending before a fast outcome.
        tokio::task::yield_now().await;
        let outcome = tokio::select! {
            _ = cancel.cancelled() => return Err(EnrollErrorCode::PresenceTimeout),
            result = tokio::time::timeout(Duration::from_secs(GRANT_TTL), provider.confirm(req, cancel.clone())) => result.unwrap_or(PresenceOutcome::TimedOut),
        };
        tracing::info!(event = "presence_outcome", token_id = id, challenge_id, operation = ?target.operation, outcome = ?outcome);
        match outcome {
            PresenceOutcome::Allowed => {}
            PresenceOutcome::Denied => return Err(EnrollErrorCode::PresenceDenied),
            PresenceOutcome::Unavailable => return Err(EnrollErrorCode::PresenceUnavailable),
            PresenceOutcome::TimedOut => return Err(EnrollErrorCode::PresenceTimeout),
        }
        if Instant::now() >= deadline {
            return Err(EnrollErrorCode::PresenceTimeout);
        }
        self.live_peer(peer, id)?;
        let secret = CapabilityToken::random();
        let now = Instant::now();
        let mut grants = self.grants.lock().map_err(|_| EnrollErrorCode::Internal)?;
        grants.retain(|_, g| g.expires_at > now);
        grants.insert(
            digest(&secret),
            Grant {
                challenge_id: challenge_id.clone(),
                token_id: id.to_owned(),
                target,
                approved_scope,
                expires_at: now + Duration::from_secs(GRANT_TTL),
            },
        );
        Ok(ElevationGrant {
            challenge_id,
            secret: Zeroizing::new(secret.bearer()),
            expires_in: GRANT_TTL,
        })
    }
    fn presence_connection(&self) -> Option<Arc<crate::presence_service::ServicePresence>> {
        self.presence_connection.lock().ok()?.clone()
    }
}

/// The longest request-supplied value a presence summary shows.
pub(crate) const SHOWN_MAX_CHARS: usize = 120;

/// The longest whole dialog summary, in UTF-16 code units. MUST match the
/// desktop `clip()` limit in `apps/desktop/src/main/presence-poller.ts`: a
/// longer string would be clipped there and its tail hidden from the user.
/// The authoritative check is in `elevate()`, on the full string including
/// the "{identifier} (pid {pid}) wants to: " prefix and for every summary
/// source (including delegation); `remember()` repeats it on the details
/// alone as redundancy.
pub(crate) const SUMMARY_MAX_UTF16: usize = 500;

/// K-B3b: the routes whose summary `crate::elevation_summaries` derives.
/// Every one is an Elevated row of the route policy; the level table itself
/// is unchanged (`derived_routes_are_the_elevated_rows_they_summarise`).
pub(crate) const DERIVED_ROUTES: [(&str, &str); 17] = [
    ("POST", "/api/v1/approvals/{id}"),
    ("POST", "/api/v1/module-approvals/{id}"),
    (
        "POST",
        "/api/v1/module-consents/modules/{module}/tools/{tool}",
    ),
    ("POST", "/api/v1/module-consents/modules/{module}/tools"),
    ("POST", "/api/v1/schedules"),
    ("PATCH", "/api/v1/schedules/{id}"),
    ("DELETE", "/api/v1/schedules/{id}"),
    ("POST", "/api/v1/schedules/{id}/run_now"),
    ("POST", "/api/v1/schedules/{id}/suspend"),
    ("POST", "/api/v1/schedules/{id}/resume"),
    ("POST", "/api/v1/shutdown"),
    ("PUT", "/api/v1/models/default"),
    ("DELETE", "/api/v1/standing-grants/{id}"),
    ("PUT", "/api/v1/tool-overrides/{pattern}"),
    ("DELETE", "/api/v1/tool-overrides/{pattern}"),
    ("PUT", "/api/v1/memory/settings"),
    ("POST", "/api/v1/os/{name}/commands/{command}"),
];

/// The Hyphae writes the desktop makes in service mode, each summarised by
/// `crate::elevation_summaries` from its path and body. Kept apart from
/// [`DERIVED_ROUTES`]: not every `comm.write` row is here (identity export
/// and import, unlock, HOME import and the inbox/outbox maintenance stay
/// unelevatable).
pub(crate) const COMM_DERIVED_ROUTES: [(&str, &str); 15] = [
    ("POST", "/api/v1/comm/identity"),
    ("POST", "/api/v1/comm/identity/default"),
    ("POST", "/api/v1/comm/contact"),
    ("PATCH", "/api/v1/comm/contact/{name}"),
    ("DELETE", "/api/v1/comm/contact/{name}"),
    ("PUT", "/api/v1/comm/relay"),
    ("POST", "/api/v1/comm/relay/probe"),
    ("POST", "/api/v1/comm/daemon/start"),
    ("POST", "/api/v1/comm/daemon/stop"),
    ("POST", "/api/v1/comm/send"),
    ("POST", "/api/v1/comm/outbox/{event_id}/retry"),
    ("POST", "/api/v1/comm/groupchat"),
    ("POST", "/api/v1/comm/groupchat/{group_id}/messages"),
    (
        "POST",
        "/api/v1/comm/groupchat/{group_id}/messages/{logical_id}/retry",
    ),
    ("POST", "/api/v1/comm/groupchat/invites/{invite_id}/accept"),
];

/// Disabling, re-enabling and unpairing an attached module (the desktop's
/// AgentEar switch and unpair button), summarised by
/// `crate::elevation_summaries`.
pub(crate) const ATTACHED_DERIVED_ROUTES: [(&str, &str); 2] = [
    ("PATCH", "/api/v1/attached/{name}"),
    ("DELETE", "/api/v1/attached/{name}"),
];

pub(crate) fn derived_route(method: &str, template: &str) -> bool {
    DERIVED_ROUTES.contains(&(method, template))
        || COMM_DERIVED_ROUTES.contains(&(method, template))
        || ATTACHED_DERIVED_ROUTES.contains(&(method, template))
}

/// Binding id from the request path: the last segment, or the one before
/// `credential` on a credential route. Empty segments from a leading or
/// trailing slash are not an id.
fn binding_segment(path: &str, credential_route: bool) -> Option<&str> {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let index = segments
        .len()
        .checked_sub(if credential_route { 2 } else { 1 })?;
    segments.get(index).copied()
}

/// The binding id as the handler sees it: the path segment percent-decoded
/// like axum's `Path`, refused when that is not UTF-8 or the handler would
/// refuse the id, so `b1` and `%62%31` show the same text.
fn binding_id_of(path: &str, credential_route: bool) -> Option<String> {
    let raw = binding_segment(path, credential_route)?;
    let id = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?
        .into_owned();
    crate::knowledge_routes::valid_binding_id(&id).then_some(id)
}

fn expires_rfc3339(secs: u64) -> Option<String> {
    let secs = i64::try_from(secs).ok()?;
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0).map(|stamp| stamp.to_rfc3339())
}

/// The approval text for `parsed`. Every string it shows goes through
/// [`shown`]; `None` leaves nothing to approve. For the endpoint that string
/// is the one `parsed` holds, i.e. the raw value as `validate_base_url`
/// normalised it (F1), not the raw value itself: a raw endpoint whose hidden
/// characters the URL parser drops or percent-encodes (a newline in the host,
/// a bidi override in the path) is shown, as the target it really connects
/// to. The credential value is not shown at all: the text has neither the
/// value, nor a fragment of it, nor its length.
fn knowledge_summary(
    path: &str,
    credential_route: bool,
    parsed: &crate::knowledge_routes::ParsedChange,
) -> Option<String> {
    use crate::knowledge_routes::ParsedChange;
    use agent24_knowledge::host::Credential;
    let id = shown(&binding_id_of(path, credential_route)?)?;
    match parsed {
        ParsedChange::Activate {
            seq,
            endpoint: None,
            ..
        } => Some(format!(
            "activate Knowledge binding {id} with no Knowledge service (every call refused); sequence {seq}"
        )),
        ParsedChange::Activate {
            seq,
            endpoint: Some(endpoint),
            credential,
        } => {
            let base = shown(&endpoint.base_url)?;
            let bases = endpoint
                .knowledge_base_ids
                .iter()
                .map(|base_id| shown(base_id))
                .collect::<Option<Vec<_>>>()?
                .join(", ");
            // U1: C with it is named by kind and expiry only, as on its own route.
            let with = match credential {
                None => String::new(),
                Some((credential, expires_at)) => {
                    let kind = shown(match credential {
                        Credential::Bearer(_) => "bearer",
                        Credential::ApiKey(_) => "api_key",
                    })?;
                    format!(
                        ", with its credential ({kind}, valid until {})",
                        expires_rfc3339(*expires_at)?
                    )
                }
            };
            Some(format!(
                "activate Knowledge binding {id} for {base}; knowledge bases: [{bases}]{with}; sequence {seq}"
            ))
        }
        ParsedChange::Deactivate { seq } => {
            Some(format!("deactivate Knowledge binding {id}; sequence {seq}"))
        }
        ParsedChange::PushCredential {
            seq,
            credential,
            expires_at,
        } => {
            // The value is never read here: the parser has already limited
            // it to visible ASCII, and the text names only its kind.
            let kind = shown(match credential {
                Credential::Bearer(_) => "bearer",
                Credential::ApiKey(_) => "api_key",
            })?;
            let expires_at = expires_rfc3339(*expires_at)?;
            Some(format!(
                "replace the Knowledge credential of binding {id} ({kind}, valid until {expires_at}); sequence {seq}"
            ))
        }
        ParsedChange::RevokeCredential { seq } => Some(format!(
            "revoke the Knowledge credential of binding {id}; sequence {seq}"
        )),
    }
}

/// A request-supplied string as a presence summary shows it, or `None` when
/// it cannot be shown faithfully, which leaves nothing to approve. The value
/// comes back as a double-quoted, escaped JSON string so its boundaries are
/// unambiguous even if it contains `; ` or other summary punctuation.
/// Refused rather than dropped or cut: control, format (bidi overrides,
/// zero-width), line and paragraph separator characters; any whitespace other
/// than a plain ASCII space; every `Default_Ignorable_Code_Point` (variation
/// selectors of both blocks, the Hangul and Mongolian fillers, U+034F, tags,
/// see [`default_ignorable`]); and U+2800. A value over
/// `SHOWN_MAX_CHARS` is refused. The length of the *whole* summary is capped
/// separately (`SUMMARY_MAX_UTF16`, enforced in `elevate`); this function
/// alone does not stop a long summary from being clipped by the dialog.
pub(crate) fn shown(value: &str) -> Option<String> {
    if value.chars().count() > SHOWN_MAX_CHARS || value.chars().any(hidden) {
        return None;
    }
    serde_json::to_string(value).ok()
}
/// A character [`shown`] refuses: it could be drawn as nothing, or move or
/// break the text around it.
pub(crate) fn hidden(c: char) -> bool {
    use unicode_general_category::{GeneralCategory as G, get_general_category};
    matches!(
        get_general_category(c),
        G::Control | G::Format | G::LineSeparator | G::ParagraphSeparator
    ) || (c.is_whitespace() && c != ' ')
        || c == '\u{2800}'
        || default_ignorable(c)
}
/// Unicode `Default_Ignorable_Code_Point` (DerivedCoreProperties.txt):
/// characters a renderer may draw as nothing, so two different ids could
/// look the same in the dialog. Many are also `Format`, but not all (U+034F,
/// U+17B4, the variation selectors, the Hangul fillers, unassigned ones).
fn default_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}
pub fn body_digest(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
pub(crate) fn test_peer_as(generation: &str, identifier: &str) -> EnrolledPeer {
    let pid = std::process::id() as i32;
    let start =
        agent24_os_proc::start_time(pid).unwrap_or(agent24_os_proc::ProcStart { sec: 0, usec: 0 });
    EnrolledPeer {
        bridge: None,
        conn_id: "original-connection".into(),
        uid: 0,
        pid,
        start: ProcStart {
            sec: start.sec,
            usec: start.usec,
        },
        identity: VerifiedIdentity {
            kind: IdentityKind::MacosSecCode,
            identifier: identifier.into(),
            team_id: "HYAP444FN9".into(),
            executable: std::env::current_exe().unwrap_or_default(),
            audit_token: None,
        },
        generation: generation.into(),
    }
}

#[cfg(test)]
pub(crate) fn test_peer(generation: &str) -> EnrolledPeer {
    test_peer_as(generation, "agent24")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    struct Provider(PresenceOutcome);
    #[async_trait]
    impl PresenceProvider for Provider {
        async fn confirm(
            &self,
            req: PresenceRequest,
            _cancel: CancellationToken,
        ) -> PresenceOutcome {
            assert!(req.summary.contains("register attached module"));
            assert!(!req.summary.contains("CLIENT SECRET"));
            self.0
        }
    }
    fn attached_body() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"manifest": "name: agentear\nversion: '1'\nroute_namespace: /api/v1/agentear\nevent_module: agentear\ndata_dir: ~/.agent24/os/agentear/\nimpl_kind: attached_process\n"})).unwrap()
    }
    fn request() -> ElevateRequest {
        ElevateRequest {
            method: "POST".into(),
            path: "/api/v1/attached".into(),
            body_sha256: body_digest(&attached_body()),
            client_summary: "CLIENT SECRET".into(),
        }
    }
    async fn grant(
        authority: &FirstPartyAuthority,
        peer: &EnrolledPeer,
        id: &str,
    ) -> ElevationGrant {
        authority.remember_attached_request(id, &attached_body(), &[], |_| Ok(None));
        let (tx, _rx) = tokio::sync::oneshot::channel();
        authority
            .elevate(peer, id, request(), tx, CancellationToken::new())
            .await
            .unwrap()
    }
    /// CORE-5 M4: a docked authority issues exactly HealthRead + DiagnosticRead.
    #[test]
    fn docked_tokens_reach_only_health_and_diagnostics() {
        let store = CapabilityStore::new("g");
        let mut peer = test_peer("g");
        peer.bridge = Some(BridgeRole::Acp);
        let bridge = FirstPartyAuthority::new_docked(store.clone())
            .issue(&peer)
            .unwrap();
        let claims = store.claims_by_id(&bridge.token_id).unwrap();
        assert!(claims.allowed_operations.is_empty());
        let token = FirstPartyAuthority::new_docked(store.clone())
            .issue(&test_peer("g"))
            .unwrap();
        let allowed: Vec<_> = policies()
            .iter()
            .map(|p| p.operation)
            .filter(|op| {
                store
                    .validate_bearer(&token.secret, *op, &Resource::global(), unix_now())
                    .is_ok()
            })
            .collect();
        assert!(allowed.contains(&Operation::DiagnosticRead));
        assert!(
            allowed
                .iter()
                .all(|op| matches!(op, Operation::HealthRead | Operation::DiagnosticRead)),
            "{allowed:?}"
        );
        let normal = FirstPartyAuthority::new(store.clone())
            .issue(&test_peer("g"))
            .unwrap();
        assert!(
            store
                .validate_bearer(
                    &normal.secret,
                    Operation::ModelsRead,
                    &Resource::global(),
                    unix_now()
                )
                .is_ok(),
            "control: a normal token still reaches more"
        );
    }

    /// Dropping `InboundWrite` from the filter in `issue` turns the first
    /// assertion red. `InboundRead` is the control: this is a normal shell
    /// grant, not an empty one.
    #[test]
    fn shell_token_is_not_granted_inbound_write() {
        let store = CapabilityStore::new("g");
        let token = FirstPartyAuthority::new(store.clone())
            .issue(&test_peer("g"))
            .unwrap();
        let parsed = CapabilityToken::parse_bearer(&token.secret).unwrap();
        let allowed = store.shared.state.lock().unwrap().records[&digest(&parsed)]
            .claims
            .allowed_operations
            .clone();
        assert!(!allowed.contains(&Operation::InboundWrite), "{allowed:?}");
        assert!(!allowed.contains(&Operation::InboundIngest), "{allowed:?}");
        assert!(allowed.contains(&Operation::ModelsAdmin), "{allowed:?}");
        assert!(allowed.contains(&Operation::InboundRead), "{allowed:?}");
        assert!(
            store
                .validate_bearer(
                    &token.secret,
                    Operation::InboundWrite,
                    &Resource::global(),
                    unix_now(),
                )
                .is_err()
        );
    }

    /// `mint` copies route-table operations except presence and `InboundWrite`.
    /// Skill list / show / install use this daily token (skill-loader §4.9).
    /// Filtering `skills.*` out of `issue` turns the assertions red.
    #[test]
    fn shell_token_keeps_skill_read_and_install() {
        let store = CapabilityStore::new("g");
        let token = FirstPartyAuthority::new(store.clone())
            .issue(&test_peer("g"))
            .unwrap();
        let parsed = CapabilityToken::parse_bearer(&token.secret).unwrap();
        let allowed = store.shared.state.lock().unwrap().records[&digest(&parsed)]
            .claims
            .allowed_operations
            .clone();
        assert!(allowed.contains(&Operation::SkillsRead), "{allowed:?}");
        assert!(allowed.contains(&Operation::SkillsInstall), "{allowed:?}");
    }

    /// SL-4. Removing the activate row from `resolve_target`'s supported set
    /// turns the first assertion into `NotElevatedOperation`, which is how a
    /// CLI elevation would fail. The summary needs the remembered request.
    #[test]
    fn skill_activate_is_elevatable_with_a_remembered_summary_only() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let path = "/api/v1/skills/demo/activate";
        let body = br#"{"expected_generation":0}"#;
        let request = ElevateRequest {
            method: "POST".into(),
            path: path.into(),
            body_sha256: body_digest(body),
            client_summary: "CLIENT SECRET".into(),
        };
        let target = resolve_target(&request).unwrap();
        assert_eq!(target.operation, Operation::SkillsActivate);
        assert!(authority.target_summary("id", &target).is_none());
        authority.remember_skill_activation("id", path, body, "激活技能 \"demo\"".to_owned());
        assert_eq!(
            authority.target_summary("id", &target).unwrap(),
            "激活技能 \"demo\""
        );
        // Another body, or another skill's path, finds nothing to approve.
        let other_body = ElevateRequest {
            body_sha256: body_digest(b"{}"),
            ..request
        };
        let other = resolve_target(&other_body).unwrap();
        assert!(authority.target_summary("id", &other).is_none());
        let elsewhere = ElevateRequest {
            path: "/api/v1/skills/other/activate".into(),
            body_sha256: body_digest(body),
            ..other_body
        };
        let other = resolve_target(&elsewhere).unwrap();
        assert!(authority.target_summary("id", &other).is_none());
        // Reading a skill is Everyday, not elevatable.
        let read = ElevateRequest {
            method: "GET".into(),
            path: "/api/v1/skills/demo".into(),
            body_sha256: body_digest(b""),
            client_summary: String::new(),
        };
        assert_eq!(
            resolve_target(&read).unwrap_err(),
            EnrollErrorCode::NotElevatedOperation
        );
    }

    #[test]
    fn bridge_summary_is_fixed_and_ignores_client_text() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let request = ElevateRequest {
            method: "POST".into(),
            path: "/api/v1/capabilities/bridge".into(),
            body_sha256: body_digest(b""),
            client_summary: "客户端自述".into(),
        };
        let target = resolve_target(&request).unwrap();
        let details = authority.target_summary("absent", &target).unwrap();
        assert_eq!(details, "签发 8 小时微信桥开发令牌，只能写入入站事件");
        assert!(!details.contains("客户端"));
        let dirty = ElevateRequest {
            body_sha256: body_digest(b"{}"),
            ..request
        };
        let target = resolve_target(&dirty).unwrap();
        assert!(authority.target_summary("absent", &target).is_none());
    }

    /// Dropping `CapabilityRevoke` from `resolve_target` turns the first
    /// `unwrap` red. Dropping the summary arm, or the `claims_by_id` bridge
    /// check, turns the details `unwrap` red or lets a non-bridge id through.
    #[test]
    fn bridge_revoke_summary_names_the_bridge_id_prefix() {
        use std::collections::BTreeSet;

        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let bridge_id = "aabbccddeeff00112233445566778899";
        let now = unix_now();
        store
            .insert(CapabilityClaims {
                first_party: None,
                capability_id: bridge_id.to_owned(),
                audience: Audience::ComponentRuntime,
                component_id: Some("wechat-bridge".into()),
                workspace_id: None,
                attachment_id: None,
                principal_id: None,
                daemon_generation: "g".into(),
                host_generation: None,
                sidecar_generation: None,
                created_at: now,
                expires_at: now + 3600,
                deadline: None,
                allowed_operations: BTreeSet::from([Operation::InboundIngest]),
            })
            .unwrap();
        let shell = authority.issue(&test_peer("g")).unwrap();
        let mut creative = store.claims_by_id(bridge_id).unwrap();
        creative.capability_id = "cc11223344556677889900aabbccddee".into();
        creative.audience = Audience::CreativeRuntime;
        creative.component_id = None;
        creative.allowed_operations = BTreeSet::from([Operation::ModelsRead]);
        store.insert(creative).unwrap();

        let request = |id: &str| ElevateRequest {
            method: "POST".into(),
            path: format!("/api/v1/capabilities/{id}/revoke"),
            body_sha256: body_digest(b""),
            client_summary: "客户端自述".into(),
        };
        let target = resolve_target(&request(bridge_id)).unwrap();
        let details = authority.target_summary("absent", &target).unwrap();
        assert_eq!(details, "撤销微信桥开发令牌 aabbccdd");
        assert!(!details.contains("客户端"));
        assert!(details.contains(&bridge_id[..8]));
        for id in [
            shell.token_id.as_str(),
            "cc11223344556677889900aabbccddee",
            "deadbeefdeadbeefdeadbeefdeadbeef",
        ] {
            let target = resolve_target(&request(id)).unwrap();
            assert!(
                authority.target_summary("absent", &target).is_none(),
                "{id}"
            );
        }
        let dirty = ElevateRequest {
            body_sha256: body_digest(b"{}"),
            ..request(bridge_id)
        };
        let target = resolve_target(&dirty).unwrap();
        assert!(authority.target_summary("absent", &target).is_none());
        assert!(
            store
                .validate_bearer(
                    &shell.secret,
                    Operation::ModelsRead,
                    &Resource::global(),
                    unix_now(),
                )
                .is_ok()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn daily_token_ttl_ignores_wall_clock_jumps() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let token = authority.issue(&test_peer("g")).unwrap();
        assert!(
            store
                .require_live_bearer(&token.secret, unix_now() + TOKEN_TTL * 100)
                .is_ok()
        );
        assert!(
            store
                .validate_bearer(
                    &token.secret,
                    Operation::ModelsRead,
                    &Resource::global(),
                    unix_now() + TOKEN_TTL * 100
                )
                .is_ok()
        );
        tokio::time::advance(Duration::from_secs(TOKEN_TTL)).await;
        assert!(store.require_live_bearer(&token.secret, 0).is_err());
        assert!(
            store
                .validate_bearer(&token.secret, Operation::ModelsRead, &Resource::global(), 0)
                .is_err()
        );
        assert!(authority.renew(&test_peer("g"), &token.token_id).is_err());
    }
    #[test]
    fn attached_summary_discloses_relax_and_registration_kind() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let mut body: serde_json::Value = serde_json::from_slice(&attached_body()).unwrap();
        for allow in [false, true] {
            body["allow_relax"] = allow.into();
            let bytes = serde_json::to_vec(&body).unwrap();
            authority.remember_attached_request("id", &bytes, &[], |_| Ok(None));
            let mut req = request();
            req.body_sha256 = body_digest(&bytes);
            let summary = authority
                .target_summary("id", &resolve_target(&req).unwrap())
                .unwrap();
            assert!(
                summary.contains(&format!("allow_relax: {allow}")),
                "{summary}"
            );
            assert!(summary.contains("new registration"), "{summary}");
            let registered = agent24_protocol::AttachedView {
                name: "agentear".into(),
                manifest_digest: String::new(),
                token_id: String::new(),
                created_at: String::new(),
                attach_status: "detached".into(),
                generation: None,
            };
            authority.remember_attached_request("id", &bytes, &[registered], |_| Ok(None));
            let summary = authority
                .target_summary("id", &resolve_target(&req).unwrap())
                .unwrap();
            assert!(
                summary.contains("replace existing registration"),
                "{summary}"
            );
            assert!(
                summary.contains(&format!("allow_relax: {allow}")),
                "{summary}"
            );
            assert!(!summary.contains("WIDENS PRIVACY"), "{summary}");
            authority.remember_attached_request("id", &bytes, &[], |_| {
                Ok(Some("new kernel_capabilities [assistant]".into()))
            });
            let summary = authority
                .target_summary("id", &resolve_target(&req).unwrap())
                .unwrap();
            assert!(
                summary.contains("WIDENS PRIVACY (new kernel_capabilities [assistant])"),
                "{summary}"
            );
        }
    }
    #[tokio::test(start_paused = true)]
    async fn daily_claims_ttl_scope_and_atomic_renewal() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let peer = test_peer("g");
        let old = authority.issue(&peer).unwrap();
        let auth = store
            .validate_bearer(
                &old.secret,
                Operation::ModelsRead,
                &Resource::global(),
                unix_now(),
            )
            .unwrap();
        assert_eq!(auth.claims.audience, Audience::FirstPartyShell);
        assert_eq!(
            auth.claims.first_party.as_ref().unwrap().tier,
            FirstPartyTier::Daily
        );
        assert_eq!(auth.claims.expires_at - auth.claims.created_at, 3600);
        assert!(
            store
                .validate_bearer(
                    &old.secret,
                    Operation::ModuleRead,
                    &Resource::workspace("other"),
                    unix_now()
                )
                .is_err()
        );
        let mut other = peer.clone();
        other.conn_id = "different".into();
        assert!(authority.renew(&other, &old.token_id).is_err());
        let new = authority.renew(&peer, &old.token_id).unwrap();
        assert!(store.require_live_bearer(&old.secret, unix_now()).is_err());
        assert!(store.require_live_bearer(&new.secret, unix_now()).is_ok());
        assert!(authority.renew(&peer, &old.token_id).is_err());
    }
    #[test]
    fn bridge_renewal_after_sleep_preserves_runs_only_on_the_same_connection() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let mut peer = test_peer("g");
        peer.bridge = Some(BridgeRole::Acp);
        let old = authority.issue(&peer).unwrap();
        let runs = store.bridge_runs(&old.token_id).unwrap();
        runs.insert("prior-run");
        {
            let mut state = store.shared.state.lock().unwrap();
            let key = state.ids[&old.token_id];
            state.records.get_mut(&key).unwrap().claims.expires_at = unix_now() - 300;
        }
        assert!(store.require_live_bearer(&old.secret, unix_now()).is_err());
        let mut other = peer.clone();
        other.conn_id = "another".into();
        assert!(authority.renew(&other, &old.token_id).is_err());
        let new = authority.renew(&peer, &old.token_id).unwrap();
        assert!(store.require_live_bearer(&new.secret, unix_now()).is_ok());
        assert!(runs.same_bridge(&store.bridge_runs(&new.token_id).unwrap()));
        assert!(authority.renew(&peer, &old.token_id).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_renewal_rejects_stale_and_revoked_tokens() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let mut peer = test_peer("g");
        peer.bridge = Some(BridgeRole::Mcp);
        let revoked = authority.issue(&peer).unwrap();
        let stale = authority.issue(&peer).unwrap();
        {
            let mut state = store.shared.state.lock().unwrap();
            let key = state.ids[&stale.token_id];
            state.records.get_mut(&key).unwrap().claims.expires_at = unix_now() - 601;
        }
        assert!(authority.renew(&peer, &stale.token_id).is_err());
        let old = authority.issue(&peer).unwrap();
        tokio::time::advance(Duration::from_secs(TOKEN_TTL + 300)).await;
        assert!(store.revoke_by_id(&revoked.token_id));
        assert!(authority.renew(&peer, &revoked.token_id).is_err());
        let boundary = authority.issue(&peer).unwrap();
        tokio::time::advance(Duration::from_secs(TOKEN_TTL + 600)).await;
        assert!(authority.renew(&peer, &old.token_id).is_err());
        assert!(authority.renew(&peer, &boundary.token_id).is_ok());
    }

    #[test]
    fn invalid_process_on_uds_renewal_deletes_the_token() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let mut peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        peer.start.sec += 1;
        {
            let mut state = store.shared.state.lock().unwrap();
            let key = state.ids[&token.token_id];
            state
                .records
                .get_mut(&key)
                .unwrap()
                .claims
                .first_party
                .as_mut()
                .unwrap()
                .peer = peer.clone();
        }
        assert!(authority.renew(&peer, &token.token_id).is_err());
        assert!(
            !store
                .shared
                .state
                .lock()
                .unwrap()
                .ids
                .contains_key(&token.token_id)
        );
    }

    #[test]
    fn process_exit_or_reused_pid_deletes_the_token() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        let token = authority.issue(&test_peer("g")).unwrap();
        let parsed = CapabilityToken::parse_bearer(&token.secret).unwrap();
        {
            let mut state = store.shared.state.lock().unwrap();
            let record = state.records.get_mut(&digest(&parsed)).unwrap();
            record.claims.first_party.as_mut().unwrap().peer.start.sec += 1;
        }
        assert!(
            store
                .require_live_bearer(&token.secret, unix_now())
                .is_err()
        );
        assert!(
            !store
                .shared
                .state
                .lock()
                .unwrap()
                .ids
                .contains_key(&token.token_id)
        );
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let mut peer = test_peer("g");
        peer.pid = child.id() as i32;
        let start = agent24_os_proc::start_time(peer.pid).unwrap();
        peer.start = ProcStart {
            sec: start.sec,
            usec: start.usec,
        };
        let token = authority.issue(&peer).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            store
                .validate_bearer(
                    &token.secret,
                    Operation::ModelsRead,
                    &Resource::global(),
                    unix_now()
                )
                .is_err()
        );
        assert!(
            !store
                .shared
                .state
                .lock()
                .unwrap()
                .ids
                .contains_key(&token.token_id)
        );
    }
    #[tokio::test(start_paused = true)]
    async fn grants_bind_every_target_field_expire_and_consume_once() {
        let store = CapabilityStore::new("g");
        let authority = Arc::new(FirstPartyAuthority::new(store));
        authority.set_provider(Some(Arc::new(Provider(PresenceOutcome::Allowed))));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        let grant = grant(&authority, &peer, &token.token_id).await;
        let target = resolve_target(&request()).unwrap();
        for field in 0..5 {
            let mut wrong = target.clone();
            match field {
                0 => wrong.path.push('x'),
                1 => wrong.method = "DELETE".into(),
                2 => wrong.body_sha256 = body_digest(b"changed"),
                3 => wrong.template.push('x'),
                _ => wrong.operation = Operation::Shutdown,
            }
            assert!(!authority.consume(&grant.secret, &token.token_id, &wrong, unix_now()));
        }
        assert!(!authority.consume(&grant.secret, "other-token", &target, unix_now()));
        let a = authority.clone();
        let b = authority.clone();
        let secret = grant.secret.clone();
        let id = token.token_id.clone();
        let t = target.clone();
        let one = std::thread::spawn(move || a.consume(&secret, &id, &t, unix_now()));
        let secret = grant.secret.clone();
        let id = token.token_id.clone();
        let t = target.clone();
        let two = std::thread::spawn(move || b.consume(&secret, &id, &t, unix_now()));
        assert_ne!(one.join().unwrap(), two.join().unwrap());
        let expired = self::grant(&authority, &peer, &token.token_id).await;
        tokio::time::advance(Duration::from_secs(GRANT_TTL)).await;
        assert!(!authority.consume(&expired.secret, &token.token_id, &target, 0));
    }
    #[tokio::test(start_paused = true)]
    async fn grant_ttl_ignores_wall_clock_jumps() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        authority.set_provider(Some(Arc::new(Provider(PresenceOutcome::Allowed))));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        let first = grant(&authority, &peer, &token.token_id).await;
        let target = resolve_target(&request()).unwrap();
        assert_eq!(first.expires_in, GRANT_TTL);
        assert!(authority.consume(
            &first.secret,
            &token.token_id,
            &target,
            unix_now() + TOKEN_TTL * 100
        ));
        let expired = grant(&authority, &peer, &token.token_id).await;
        tokio::time::advance(Duration::from_secs(GRANT_TTL)).await;
        assert!(!authority.consume(&expired.secret, &token.token_id, &target, 0));
    }
    #[tokio::test]
    async fn revoked_tokens_cannot_consume_grants() {
        let store = CapabilityStore::new("g");
        let authority = FirstPartyAuthority::new(store.clone());
        authority.set_provider(Some(Arc::new(Provider(PresenceOutcome::Allowed))));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        let grant = grant(&authority, &peer, &token.token_id).await;
        assert!(store.revoke_by_id(&token.token_id));
        assert!(!authority.consume(
            &grant.secret,
            &token.token_id,
            &resolve_target(&request()).unwrap(),
            unix_now()
        ));
    }

    #[tokio::test]
    async fn independent_presence_failures_never_mint_a_grant() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        authority.remember_attached_request(&token.token_id, &attached_body(), &[], |_| Ok(None));
        for (outcome, code) in [
            (PresenceOutcome::Denied, EnrollErrorCode::PresenceDenied),
            (
                PresenceOutcome::Unavailable,
                EnrollErrorCode::PresenceUnavailable,
            ),
            (PresenceOutcome::TimedOut, EnrollErrorCode::PresenceTimeout),
        ] {
            authority.set_provider(Some(Arc::new(Provider(outcome))));
            let (tx, _rx) = tokio::sync::oneshot::channel();
            assert_eq!(
                authority
                    .elevate(
                        &peer,
                        &token.token_id,
                        request(),
                        tx,
                        CancellationToken::new()
                    )
                    .await
                    .err(),
                Some(code)
            );
        }
        assert!(authority.grants.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn delegation_summary_requires_registered_routes_and_empty_body() {
        struct Capture(Mutex<Vec<PresenceRequest>>);
        #[async_trait]
        impl PresenceProvider for Capture {
            async fn confirm(&self, req: PresenceRequest, _: CancellationToken) -> PresenceOutcome {
                self.0.lock().unwrap().push(req);
                PresenceOutcome::Allowed
            }
        }
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        let capture = Arc::new(Capture(Mutex::new(Vec::new())));
        authority.set_provider(Some(capture.clone()));
        let mut req = request();
        req.path = "/api/v1/os/probe/delegation".into();
        req.body_sha256 = body_digest(b"");
        let surface = super::super::delegation::ModuleSurface {
            name: "probe".into(),
            version: "2.3".into(),
            namespace: "/api/v1/probe".into(),
            routes_sha256: body_digest(b"POST /write"),
        };
        for surfaces in [
            vec![],
            vec![super::super::delegation::ModuleSurface {
                routes_sha256: String::new(),
                ..surface.clone()
            }],
        ] {
            authority.set_module_surfaces(Arc::new(surfaces));
            let (tx, _) = tokio::sync::oneshot::channel();
            assert_eq!(
                authority
                    .elevate(
                        &peer,
                        &token.token_id,
                        req.clone(),
                        tx,
                        CancellationToken::new()
                    )
                    .await
                    .err(),
                Some(EnrollErrorCode::NotElevatedOperation)
            );
        }
        authority.set_module_surfaces(Arc::new(vec![surface.clone()]));
        let mut nonempty = req.clone();
        nonempty.body_sha256 = body_digest(b"body");
        let (tx, _) = tokio::sync::oneshot::channel();
        assert_eq!(
            authority
                .elevate(
                    &peer,
                    &token.token_id,
                    nonempty,
                    tx,
                    CancellationToken::new()
                )
                .await
                .err(),
            Some(EnrollErrorCode::NotElevatedOperation)
        );
        assert!(capture.0.lock().unwrap().is_empty());
        assert!(authority.grants.lock().unwrap().is_empty());
        let (tx, _) = tokio::sync::oneshot::channel();
        authority
            .elevate(&peer, &token.token_id, req, tx, CancellationToken::new())
            .await
            .unwrap();
        let calls = capture.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        // Loop 4: the kind of program asking is named, from its executable.
        assert!(calls[0].summary.contains("pid "), "{}", calls[0].summary);
        for detail in [
            "允许发起方写入 probe 模块的数据",
            "'probe'",
            "version: 2.3",
            "namespace: /api/v1/probe",
            &surface.routes_sha256[..12],
        ] {
            assert!(calls[0].summary.contains(detail), "{}", calls[0].summary);
        }
    }

    struct Capture(Mutex<Vec<PresenceRequest>>);
    #[async_trait]
    impl PresenceProvider for Capture {
        async fn confirm(&self, req: PresenceRequest, _: CancellationToken) -> PresenceOutcome {
            self.0.lock().unwrap().push(req);
            PresenceOutcome::Allowed
        }
    }

    /// Drive the real `elevate()` for a delegation whose manifest version is
    /// `version`; returns the result, whether `pending` was sent, and the
    /// summaries the provider saw.
    async fn delegate_with_version(
        version: &str,
    ) -> (Result<(), EnrollErrorCode>, bool, Vec<String>) {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let peer = test_peer("g");
        let token = authority.issue(&peer).unwrap();
        let capture = Arc::new(Capture(Mutex::new(Vec::new())));
        authority.set_provider(Some(capture.clone()));
        authority.set_module_surfaces(Arc::new(vec![super::super::delegation::ModuleSurface {
            name: "probe".into(),
            version: version.into(),
            namespace: "/api/v1/probe".into(),
            routes_sha256: body_digest(b"POST /write"),
        }]));
        let req = ElevateRequest {
            method: "POST".into(),
            path: "/api/v1/os/probe/delegation".into(),
            body_sha256: body_digest(b""),
            client_summary: "CLIENT SECRET".into(),
        };
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let result = authority
            .elevate(&peer, &token.token_id, req, tx, CancellationToken::new())
            .await
            .map(|_| ());
        let sent = rx.try_recv().is_ok();
        let seen = capture
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.summary.clone())
            .collect();
        (result, sent, seen)
    }

    #[tokio::test]
    async fn elevate_caps_the_full_dialog_summary_at_the_exact_boundary() {
        // Measure the fixed part with a one-character version, then pad.
        let (_, _, seen) = delegate_with_version("v").await;
        let base = seen[0].encode_utf16().count();
        let pad = SUMMARY_MAX_UTF16 - base;
        let at = format!("v{}", "x".repeat(pad));
        let (result, sent, seen) = delegate_with_version(&at).await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].encode_utf16().count(), SUMMARY_MAX_UTF16);
        assert!(result.is_ok() && sent);
        let over = format!("{at}x");
        let (result, sent, seen) = delegate_with_version(&over).await;
        assert_eq!(result, Err(EnrollErrorCode::NotElevatedOperation));
        assert!(!sent, "nothing may be sent to pending");
        assert!(seen.is_empty(), "no dialog request may be made");
    }

    #[tokio::test]
    async fn delegation_with_a_long_version_is_refused_before_any_dialog() {
        let (result, sent, seen) = delegate_with_version(&"1".repeat(800)).await;
        assert_eq!(result, Err(EnrollErrorCode::NotElevatedOperation));
        assert!(!sent);
        assert!(seen.is_empty());
    }

    fn idoris(method: &str, path: &str, body: &[u8]) -> ElevateRequest {
        ElevateRequest {
            method: method.into(),
            path: path.into(),
            body_sha256: body_digest(body),
            client_summary: "CLIENT SECRET".into(),
        }
    }

    #[test]
    fn first_party_shell_can_elevate_a_named_bundled_adoption() {
        let authority = FirstPartyAuthority::with_bundled(
            CapabilityStore::new("g"),
            Arc::new(crate::late_adopt::BundledCatalog::from_names(["documents"])),
        );
        for (path, body, allowed) in [
            ("/api/v1/os/documents/adopt", b"{}".as_slice(), true),
            (
                "/api/v1/os/documents/adopt",
                br#"{"path":"/tmp/x"}"#.as_slice(),
                false,
            ),
            ("/api/v1/os/other/adopt", b"{}".as_slice(), false),
        ] {
            let summary = resolve_target(&idoris("POST", path, body))
                .ok()
                .and_then(|target| authority.target_summary("id", &target));
            assert_eq!(summary.is_some(), allowed, "{path}");
        }
    }

    #[test]
    fn bundled_install_is_elevatable_only_for_an_empty_allowlisted_body() {
        let authority = FirstPartyAuthority::with_bundled(
            CapabilityStore::new("g"),
            Arc::new(crate::late_adopt::BundledCatalog::from_names(["sin90"])),
        );
        for body in [b"".as_slice(), b"{}".as_slice()] {
            let target =
                resolve_target(&idoris("POST", "/api/v1/os/sin90/bundled-install", body)).unwrap();
            assert_eq!(target.operation, Operation::ModuleAdmin);
            let summary = authority.target_summary("id", &target).unwrap();
            assert!(summary.contains("sin90"), "{summary}");
            assert!(!summary.contains('/'), "{summary}");
        }
        let with_path = resolve_target(&idoris(
            "POST",
            "/api/v1/os/sin90/bundled-install",
            br#"{"path":"/tmp/x"}"#,
        ))
        .unwrap();
        assert!(authority.target_summary("id", &with_path).is_none());
        let other =
            resolve_target(&idoris("POST", "/api/v1/os/other/bundled-install", b"{}")).unwrap();
        assert!(authority.target_summary("id", &other).is_none());
    }

    #[test]
    fn component_content_only_removal_is_elevatable() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let path = "/api/v1/components/demo/content/item-1";
        for action in ["download", "cancel"] {
            let target = resolve_target(&idoris("POST", &format!("{path}/{action}"), b""));
            assert!(target.is_err(), "{action}");
        }
        let target = resolve_target(&idoris("DELETE", path, b"")).unwrap();
        assert_eq!(target.operation, Operation::ComponentInstall);
        assert_eq!(
            authority.target_summary("id", &target).as_deref(),
            Some("remove content item-1 from the demo component")
        );
        // Names outside the two character sets get no summary, so no prompt.
        for bad in [
            "/api/v1/components/Demo/content/item-1",
            "/api/v1/components/demo/content/Item",
            "/api/v1/components/demo/content/a%2Fb",
        ] {
            let summary = resolve_target(&idoris("DELETE", bad, b""))
                .ok()
                .and_then(|target| authority.target_summary("id", &target));
            assert!(summary.is_none(), "{bad}");
        }
        let with_body = resolve_target(&idoris("DELETE", path, b"{}")).unwrap();
        assert!(authority.target_summary("id", &with_body).is_none());
    }

    #[test]
    fn hyphae_install_is_elevatable_with_a_fixed_summary() {
        // Service mode routes the desktop's install through elevation; without
        // this row the daemon refused it and Hyphae could not be installed.
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let target = resolve_target(&idoris("POST", "/api/v1/comm/install", b"")).unwrap();
        assert_eq!(target.operation, Operation::ComponentInstall);
        let summary = authority.target_summary("id", &target).unwrap();
        assert!(summary.contains("Hyphae"), "{summary}");
        let with_body = resolve_target(&idoris("POST", "/api/v1/comm/install", b"{}")).unwrap();
        assert!(authority.target_summary("id", &with_body).is_none());
    }

    #[test]
    fn desktop_comm_writes_are_elevatable_and_secrets_stay_unelevatable() {
        // Service mode routes every desktop Hyphae write through elevation;
        // without these rows send, rename and group chat were all refused.
        for (method, template) in COMM_DERIVED_ROUTES {
            let target = resolve_target(&idoris(method, template, b"{}")).unwrap();
            assert_eq!(
                target.operation,
                Operation::CommWrite,
                "{method} {template}"
            );
        }
        // Every other Elevated comm.write row stays unelevatable.
        let excluded = [
            ("POST", "/api/v1/comm/identity/export"),
            ("POST", "/api/v1/comm/identity/import"),
            ("POST", "/api/v1/comm/unlock"),
            ("POST", "/api/v1/comm/import"),
            ("POST", "/api/v1/comm/inbox/pull"),
            ("POST", "/api/v1/comm/outbox/clear"),
        ];
        let mut rest: Vec<(&str, &str)> = policies()
            .iter()
            .filter(|p| p.operation == Operation::CommWrite && p.level == AssuranceLevel::Elevated)
            .map(|p| (p.method, p.template))
            .filter(|row| !COMM_DERIVED_ROUTES.contains(row))
            .collect();
        rest.sort();
        let mut expected = excluded.to_vec();
        expected.sort();
        assert_eq!(rest, expected);
        for (method, path) in excluded {
            assert_eq!(
                resolve_target(&idoris(method, path, b"{}")).unwrap_err(),
                EnrollErrorCode::NotElevatedOperation
            );
        }
    }

    #[test]
    fn idoris_reads_are_everyday_and_mutations_are_elevatable() {
        for (method, path) in [
            ("GET", "/api/v1/idoris/status"),
            ("GET", "/api/v1/idoris/operations/op1"),
        ] {
            assert_eq!(
                resolve_target(&idoris(method, path, b"")).unwrap_err(),
                EnrollErrorCode::NotElevatedOperation,
                "{path}"
            );
        }
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        for (method, path, expected) in [
            ("POST", "/api/v1/idoris/start", "start managed iDoris"),
            ("POST", "/api/v1/idoris/stop", "stop managed iDoris"),
            (
                "GET",
                "/api/v1/idoris/omlx/candidates",
                "list local oMLX endpoints",
            ),
            (
                "POST",
                "/api/v1/idoris/operations/op1/cancel",
                "cancel iDoris operation \"op1\"",
            ),
        ] {
            let target = resolve_target(&idoris(method, path, b"")).unwrap();
            assert_eq!(target.operation, Operation::IdorisLifecycle);
            let summary = authority.target_summary("id", &target).unwrap();
            assert!(summary.contains(expected), "{summary}");
            // A body the summary does not describe is never approvable.
            let with_body = resolve_target(&idoris(method, path, b"{}")).unwrap();
            assert!(
                authority.target_summary("id", &with_body).is_none(),
                "{path}"
            );
        }
    }

    /// Dropping the trusted-team templates from `resolve_target`'s supported
    /// set turns the PUT/DELETE assertions into `NotElevatedOperation`.
    #[test]
    fn trusted_team_writes_are_elevatable_and_reads_are_not() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        assert_eq!(
            resolve_target(&idoris("GET", "/api/v1/os/trusted-teams", b"")).unwrap_err(),
            EnrollErrorCode::NotElevatedOperation
        );
        let put =
            resolve_target(&idoris("PUT", "/api/v1/os/trusted-teams/ABCDE12345", b"")).unwrap();
        assert_eq!(put.operation, Operation::ModuleAdmin);
        let summary = authority.target_summary("id", &put).unwrap();
        assert!(summary.contains("ABCDE12345"), "{summary}");
        assert!(summary.contains("trust OS package team"), "{summary}");
        let with_body =
            resolve_target(&idoris("PUT", "/api/v1/os/trusted-teams/ABCDE12345", b"{}")).unwrap();
        assert!(authority.target_summary("id", &with_body).is_none());
        let del = resolve_target(&idoris(
            "DELETE",
            "/api/v1/os/trusted-teams/ABCDE12345",
            b"",
        ))
        .unwrap();
        assert_eq!(del.operation, Operation::ModuleAdmin);
        let summary = authority.target_summary("id", &del).unwrap();
        assert!(summary.contains("ABCDE12345"), "{summary}");
        assert!(summary.contains("stop trusting"), "{summary}");
    }

    /// Dropping the template from `resolve_target`'s supported set turns the
    /// PUT assertion into `NotElevatedOperation`.
    #[test]
    fn trajectory_consent_grant_is_elevatable_and_revoke_is_not() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let path = "/api/v1/skills/demo/trajectory-consent";
        let put = resolve_target(&idoris("PUT", path, b"")).unwrap();
        assert_eq!(put.operation, Operation::SkillTrajectoryConsent);
        let summary = authority.target_summary("id", &put).unwrap();
        assert!(summary.contains("demo"), "{summary}");
        assert!(summary.contains("长期同意"), "{summary}");
        let with_body = resolve_target(&idoris("PUT", path, b"{}")).unwrap();
        assert!(authority.target_summary("id", &with_body).is_none());
        for method in ["GET", "DELETE"] {
            assert_eq!(
                resolve_target(&idoris(method, path, b"")).unwrap_err(),
                EnrollErrorCode::NotElevatedOperation,
                "{method}"
            );
        }
    }

    #[test]
    fn kernel_consent_grant_is_elevatable_without_joining_derived_routes() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        assert!(!derived_route("POST", "/api/v1/os/{name}/kernel-consent"));
        assert_eq!(
            resolve_target(&idoris("GET", "/api/v1/os/widget/kernel-consent", b"")).unwrap_err(),
            EnrollErrorCode::NotElevatedOperation
        );
        let body = br#"{"fingerprint":"k=events;o=","capabilities":["events"]}"#;
        let target =
            resolve_target(&idoris("POST", "/api/v1/os/widget/kernel-consent", body)).unwrap();
        assert_eq!(target.operation, Operation::ModuleAdmin);
        assert_eq!(target.template, "/api/v1/os/{name}/kernel-consent");
        assert!(authority.target_summary("id", &target).is_none());
        authority.remember_kernel_consent(
            "id",
            "/api/v1/os/widget/kernel-consent",
            body,
            "同意 widget 的内核能力：以这个模块的名字发出事件".into(),
        );
        let summary = authority.target_summary("id", &target).unwrap();
        assert!(summary.contains("以这个模块的名字发出事件"), "{summary}");
    }

    #[test]
    fn a_removed_connect_source_leaves_nothing_to_approve() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let body = serde_json::to_vec(&serde_json::json!({
            "source":"openai_compat", "endpoint":"http://localhost:3456", "daily_model":"daily-m"
        }))
        .unwrap();
        authority.remember_idoris_request("id", "/api/v1/idoris/connect", &body);
        let target = resolve_target(&idoris("POST", "/api/v1/idoris/connect", &body)).unwrap();
        assert!(authority.target_summary("id", &target).is_none());
    }

    #[test]
    fn idoris_install_and_connect_summaries_come_from_the_request_body() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let install = br#"{"consent":true}"#;
        let target = resolve_target(&idoris("POST", "/api/v1/idoris/install", install)).unwrap();
        assert!(authority.target_summary("id", &target).is_none());
        authority.remember_idoris_request("id", "/api/v1/idoris/install", install);
        let summary = authority.target_summary("id", &target).unwrap();
        assert!(
            summary.contains("install the locked iDoris release"),
            "{summary}"
        );
        assert!(summary.contains("consent: true"), "{summary}");

        let connect = serde_json::to_vec(&serde_json::json!({
            "endpoint": "http://127.0.0.1:8000", "daily_model": "daily-m",
            "deep_model": null, "core_reserved_bytes": 1024, "save_omlx_key": false,
            "replace": true,
            "consent": {"share_omlx_key": true, "daily_model": "daily-m", "deep_model": null}
        }))
        .unwrap();
        authority.remember_idoris_request("id", "/api/v1/idoris/connect", &connect);
        let target = resolve_target(&idoris("POST", "/api/v1/idoris/connect", &connect)).unwrap();
        let summary = authority.target_summary("id", &target).unwrap();
        for detail in [
            "connect iDoris to the oMLX it manages;",
            "daily model: \"daily-m\";",
            "deep model: none;",
            "replace existing connection: true",
            "core reserved bytes: 1024",
        ] {
            assert!(summary.contains(detail), "{summary}");
        }
        assert!(!summary.contains("CLIENT SECRET"));
        assert!(!summary.contains("credential") && !summary.contains("127.0.0.1"));
        // Another body hashes differently: the remembered summary does not cover it.
        let other = resolve_target(&idoris("POST", "/api/v1/idoris/connect", b"{}")).unwrap();
        assert!(authority.target_summary("id", &other).is_none());
        // A body the handler would refuse leaves nothing to approve.
        authority.remember_idoris_request("x", "/api/v1/idoris/install", b"{\"bad\":1}");
        let bad =
            resolve_target(&idoris("POST", "/api/v1/idoris/install", b"{\"bad\":1}")).unwrap();
        assert!(authority.target_summary("x", &bad).is_none());
    }

    #[test]
    fn summaries_refuse_hidden_characters_and_hidden_suffixes() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let summary = |daily: &str| {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "endpoint": "http://127.0.0.1:8000", "daily_model": daily,
                "consent": {"share_omlx_key": true, "daily_model": daily}
            }))
            .unwrap();
            authority.remember_idoris_request("id", "/api/v1/idoris/connect", &bytes);
            let target = resolve_target(&idoris("POST", "/api/v1/idoris/connect", &bytes)).unwrap();
            authority.target_summary("id", &target)
        };
        let at_limit = "m".repeat(SHOWN_MAX_CHARS);
        assert!(summary(&at_limit).unwrap().contains(&at_limit));
        let invisible = [
            "U+3164", "U+2800", "U+00A0", "U+2003", "U+FE0F", "U+FE00", "U+115F", "U+1160",
            "U+FFA0", "tab",
        ];
        for (label, c) in invisible.iter().zip([
            '\u{3164}', '\u{2800}', '\u{00A0}', '\u{2003}', '\u{FE0F}', '\u{FE00}', '\u{115F}',
            '\u{1160}', '\u{FFA0}', '\t',
        ]) {
            assert_eq!(summary(&format!("a{c}b")), None, "{label}");
        }
        // K-B6 (PR-Daemon #1722): every Default_Ignorable_Code_Point, not
        // only the U+FE00 block; some are not `Format` (U+034F, U+17B4, the
        // supplementary variation selectors, unassigned U+2065 and U+FFF0).
        for c in [
            '\u{034F}',
            '\u{17B4}',
            '\u{17B5}',
            '\u{180B}',
            '\u{180F}',
            '\u{2065}',
            '\u{FFF0}',
            '\u{FFF8}',
            '\u{1BCA0}',
            '\u{1D173}',
            '\u{E0000}',
            '\u{E0100}',
            '\u{E01EF}',
            '\u{E0FFF}',
        ] {
            assert!(default_ignorable(c), "U+{:04X}", c as u32);
            assert_eq!(summary(&format!("a{c}b")), None, "U+{:04X}", c as u32);
        }
        // Visible neighbours of those ranges still show.
        for c in [
            '\u{034E}',
            '\u{17B6}',
            '\u{1810}',
            '\u{FFF9}',
            '\u{E1000}',
            'é',
        ] {
            assert!(!default_ignorable(c), "U+{:04X}", c as u32);
        }
        for (label, daily) in [
            (
                "U+202E right-to-left override",
                "safe\u{202E}ledom".to_owned(),
            ),
            ("U+200B zero-width space", "daily\u{200B}-m".to_owned()),
            ("U+2028 line separator", "daily\u{2028}-m".to_owned()),
            ("hidden suffix past the limit", format!("{at_limit}-evil")),
        ] {
            assert_eq!(summary(&daily), None, "{label}");
        }
        let cancel = "/api/v1/idoris/operations/a\u{200B}b/cancel";
        let target = resolve_target(&idoris("POST", cancel, b"")).unwrap();
        assert_eq!(authority.target_summary("id", &target), None);
    }

    fn connect_summary(
        authority: &FirstPartyAuthority,
        daily: &str,
        deep: Option<&str>,
    ) -> Option<String> {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "endpoint": "http://127.0.0.1:8000", "daily_model": daily, "deep_model": deep,
            "core_reserved_bytes": 1024, "save_omlx_key": true, "replace": true,
            "consent": {"share_omlx_key": true, "daily_model": daily, "deep_model": deep}
        }))
        .unwrap();
        authority.remember_idoris_request("id", "/api/v1/idoris/connect", &bytes);
        let target = resolve_target(&idoris("POST", "/api/v1/idoris/connect", &bytes)).unwrap();
        authority.target_summary("id", &target)
    }

    #[test]
    fn summary_refuses_forged_tail_that_the_dialog_would_clip() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let daily = "\u{1F600}".repeat(SHOWN_MAX_CHARS); // 2 UTF-16 units each
        // Each value passes `shown` on its own; only the whole-summary cap refuses them.
        let tail = "m; replace existing connection: false; core reserved bytes: 1024";
        let deep = format!(
            "{}{tail}",
            "\u{1F600}".repeat(SHOWN_MAX_CHARS - tail.chars().count())
        );
        assert_eq!(connect_summary(&authority, &daily, Some(&deep)), None);
        // The honest short form is still accepted.
        assert!(connect_summary(&authority, "daily-m", Some("deep-m")).is_some());
    }

    #[test]
    fn summary_values_are_unambiguous() {
        let authority = FirstPartyAuthority::new(CapabilityStore::new("g"));
        let a = connect_summary(&authority, "a; deep model: b", Some("c")).unwrap();
        let b = connect_summary(&authority, "a", Some("b; deep model: c")).unwrap();
        assert_ne!(a, b);
        let none = connect_summary(&authority, "a", None).unwrap();
        let named = connect_summary(&authority, "a", Some("none")).unwrap();
        assert_ne!(none, named);
        assert!(none.contains("deep model: none;"), "{none}");
        assert!(named.contains("deep model: \"none\";"), "{named}");
    }

    #[test]
    fn daemon_resolves_routes_and_levels() {
        let mut r = request();
        r.path = "/api/v1/models".into();
        r.method = "GET".into();
        assert_eq!(
            resolve_target(&r).unwrap_err(),
            EnrollErrorCode::NotElevatedOperation
        );
        r.path = "/api/v1/missing".into();
        assert_eq!(
            resolve_target(&r).unwrap_err(),
            EnrollErrorCode::UnknownRoute
        );
    }
}

#[cfg(test)]
mod requester_kind_tests {
    /// Loop 4 (PM 11-20): who asks is told from the executable the daemon
    /// verified: the app, the command line, or another program.
    #[test]
    fn the_requester_kind_comes_from_the_verified_executable() {
        use crate::capabilities::presence::RequesterKind;
        use std::path::Path;
        for (path, kind) in [
            (
                "/Applications/Agent24.app/Contents/MacOS/Agent24",
                RequesterKind::Desktop,
            ),
            (
                "/Applications/Agent24.app/Contents/Resources/backend/agent24",
                RequesterKind::CommandLine,
            ),
            (
                "/Applications/Agent24.app/Contents/Resources/backend/agent24-dev-unsigned",
                RequesterKind::CommandLine,
            ),
            ("/usr/local/bin/agent24", RequesterKind::CommandLine),
            (
                "/Applications/Agent24.app/Contents/Resources/backend/agent24d",
                RequesterKind::Other,
            ),
            ("/tmp/Agent24", RequesterKind::Other),
            ("/usr/bin/python3", RequesterKind::Other),
        ] {
            assert_eq!(
                RequesterKind::of_executable(Path::new(path)),
                kind,
                "{path}"
            );
        }
        assert_eq!(RequesterKind::CommandLine.as_str(), "cli");
        assert!(RequesterKind::CommandLine.label().contains("command line"));
    }
}
