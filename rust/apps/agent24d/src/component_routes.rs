//! `GET /api/v1/components` and `POST /api/v1/components/{id}/report` (ADR-038 D5, C3a).
//!
//! One status model for every component. The daemon reads the sources it owns (iDoris, the
//! Hyphae daemon, attached modules, the Documents package, other domain OS modules, Knowledge,
//! configured MCP servers and the resident locks). Only ids the identity directory reserves as
//! desktop-reported accept desktop reports (WeKnora Lite today). WeKnora Lite has no reporter
//! yet, so that row reads `not_reported`.
//! The old status routes stay as they are and are not called from here; for iDoris, Hyphae,
//! attached modules and Documents this route reads the same objects (`IdorisHost`, the comm
//! daemon supervisor, `AttachRegistry`, `os_reports` + `module_status`) at request time.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent24_domain::http::{error_response, read_body_or_response};
use agent24_idoris::idoris_host::{Action, State as IdorisState};
use agent24_os_proto::drain::DrainState;
use agent24_os_proto::supervisor::Status as Supervised;
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capabilities::requires::{self, Consent, DenyReason, GrantForm};
use crate::capabilities::{Audience, Authorization};
use crate::comm_routes::BuildMark;
use crate::component_activation::ModuleReading;
use crate::domain::{MountOutcome, MountReport};
use crate::server::AppState;
use agent24_components::identity::{IdentityDirectory, OriginKind};
use agent24_components::{ComponentState, Form};
use agent24_protocol::state_file::AuthMode;

pub(crate) mod content;
mod package_catalog;

/// A desktop report is believed for this long. The desktop re-sends on a timer (C3b), so a
/// silent desktop (crashed, quit) reads as "not reporting" rather than as a stale `ready`.
/// There is no connection to watch: the report is a plain HTTP POST.
pub const REPORT_TTL: Duration = Duration::from_secs(90);
/// Whether the desktop owns this component's state: the identity directory
/// reserves `id` for a desktop-reported instance. Anything else is the daemon's
/// to say.
fn desktop_owned(identity: &IdentityDirectory, id: &str) -> bool {
    identity
        .reserved(id)
        .is_some_and(|entry| entry.origin.kind() == OriginKind::DesktopReported)
}

#[derive(Serialize, Clone)]
pub struct Provide {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Value>,
    /// One-line description in zh/en/th. Locks that omit it stay as C3a shipped them.
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<Value>,
    /// Tool names this capability exposes (D9). Empty for a lock that lists none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<String>,
    /// `unavailable` when the component's own report omits a capability this
    /// build expects (ADR-038 D9). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    availability: Option<&'static str>,
}

/// `requires` as declared. Not what the mount handed out.
#[derive(Serialize, Clone, PartialEq, Eq, Default)]
struct Declared {
    kernel: Vec<String>,
    operations: Vec<String>,
}

/// One closed denial. `code` serializes as the snake_case [`DenyReason`].
#[derive(Serialize, Clone, PartialEq, Eq)]
struct Denial {
    item: String,
    code: DenyReason,
}

/// What SBX-2 classifies. Not D5 [`Form`]: `resident` covers both in-process
/// daemons and out-of-process OS packages, and only the latter is started by
/// `agent24-os-proto` launch (seatbelt on macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComponentClass {
    /// `impl_kind: out_of_process_provider`, including Documents.
    OsModule,
    Resident,
    Sidecar,
    Cli,
    Attach,
    Remote,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum IsolationMechanism {
    Seatbelt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum NotIsolatedReason {
    PlatformUnsupported,
    FormNotCovered,
}

/// Wire `isolation` on both the host view and the redacted view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Isolation {
    Isolated { mechanism: IsolationMechanism },
    NotIsolated { reason: NotIsolatedReason },
}

/// OS module on macOS is isolated. An OS module anywhere else is
/// `platform_unsupported` (Linux is SBX-4). Every other class is
/// `form_not_covered`. `macos` is `cfg!(target_os = "macos")` in production
/// and a parameter here so tests do not depend on the host.
fn component_isolation(class: ComponentClass, macos: bool) -> Isolation {
    match class {
        ComponentClass::OsModule if macos => Isolation::Isolated {
            mechanism: IsolationMechanism::Seatbelt,
        },
        ComponentClass::OsModule => Isolation::NotIsolated {
            reason: NotIsolatedReason::PlatformUnsupported,
        },
        ComponentClass::Resident
        | ComponentClass::Sidecar
        | ComponentClass::Cli
        | ComponentClass::Attach
        | ComponentClass::Remote
        | ComponentClass::Mcp => Isolation::NotIsolated {
            reason: NotIsolatedReason::FormNotCovered,
        },
    }
}

fn class_of(form: Form) -> ComponentClass {
    match form {
        Form::Resident => ComponentClass::Resident,
        Form::Sidecar => ComponentClass::Sidecar,
        Form::Cli => ComponentClass::Cli,
        Form::Attach => ComponentClass::Attach,
        Form::Remote => ComponentClass::Remote,
        Form::Mcp => ComponentClass::Mcp,
    }
}

fn isolation_here(class: ComponentClass) -> Isolation {
    component_isolation(class, cfg!(target_os = "macos"))
}

/// Operations in the consent fingerprint. A package with a compiled-in catalog
/// uses the catalog's. Every other package has none. Mount, show, and grant all
/// call this.
pub(crate) fn kernel_consent_operations(name: &str) -> Vec<String> {
    package_catalog::PackageCatalog::embedded(name)
        .map(|catalog| catalog.requires.operations)
        .unwrap_or_default()
}

/// The reserved domain packages whose catalog is compiled into the daemon
/// (COMPONENT-SPEC-v1 甲.4): a `Package` reservation in the identity directory
/// plus an entry `has_catalog` finds. Each gets the row [`package_item`] builds.
fn builtin_packages(identity: &IdentityDirectory, has_catalog: impl Fn(&str) -> bool) -> Vec<&str> {
    identity
        .ids_with_origin(OriginKind::Package)
        .into_iter()
        .filter(|id| has_catalog(id))
        .collect()
}

fn has_embedded_catalog(id: &str) -> bool {
    crate::component_manifest::package_catalog_text(id).is_some()
}

/// OS package classification. A name with no recorded team is `None` on
/// macOS, which is not the built-in team, so a bundled name is not exempt.
fn kernel_consent_of(state: &AppState, name: &str) -> crate::kernel_consent::KernelConsentClass {
    let teams = state
        .os_signing_teams
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let team = teams.get(name).and_then(|team| team.as_deref());
    crate::kernel_consent::classify(
        &state.late_board.catalog(),
        name,
        team,
        cfg!(target_os = "macos"),
    )
}

/// The declaration the consent card and `GET /components` both fingerprint.
/// A built-in package ([`builtin_packages`]) uses its catalog's operations (and
/// its kernel when no manifest was read). Other packages use the mounted D9
/// kernel and no operations.
pub(crate) struct OsKernelDeclaration {
    pub kernel: Vec<String>,
    pub operations: Vec<String>,
    pub version: String,
    pub team: Option<String>,
    pub exempt: bool,
}

pub(crate) fn os_kernel_declaration(state: &AppState, name: &str) -> Option<OsKernelDeclaration> {
    let reports = state.late_board.reports(&state.os_reports);
    let teams = state
        .os_signing_teams
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let team = teams.get(name).cloned().flatten();
    let exempt = crate::kernel_consent::classify(
        &state.late_board.catalog(),
        name,
        team.as_deref(),
        cfg!(target_os = "macos"),
    ) == crate::kernel_consent::KernelConsentClass::Exempt;
    if builtin_packages(&state.identity, has_embedded_catalog).contains(&name) {
        let catalog = package_catalog::PackageCatalog::embedded(name).ok();
        let report = package_report(&reports, name);
        let kernel = if let Some(d9) = report.and_then(|report| report.d9.as_ref()) {
            d9.requires_kernel.clone()
        } else {
            catalog.as_ref()?.requires.kernel.clone()
        };
        let operations = kernel_consent_operations(name);
        let version = report
            .map(|report| report.version.clone())
            .unwrap_or_else(|| {
                catalog
                    .as_ref()
                    .map(|catalog| catalog.version.clone())
                    .unwrap_or_default()
            });
        return Some(OsKernelDeclaration {
            kernel,
            operations,
            version,
            team,
            exempt,
        });
    }
    let report = reports.iter().find(|report| report.name == name)?;
    let d9 = report.d9.as_ref()?;
    if d9.in_process {
        return None;
    }
    Some(OsKernelDeclaration {
        kernel: d9.requires_kernel.clone(),
        operations: kernel_consent_operations(name),
        version: report.version.clone(),
        team,
        exempt,
    })
}

/// Host-only kernel picture. `kernel_grants` is the mount's list.
/// `declared` is `None` when the manifest was not read.
struct KernelView {
    kernel_grants: Vec<String>,
    declared: Option<Declared>,
    denied: Vec<Denial>,
}

/// The host view of one component.
#[derive(Serialize, Clone)]
pub struct Item {
    id: String,
    version: Option<String>,
    state: ComponentState,
    form: Form,
    provides: Vec<Provide>,
    /// A short machine-readable cause. Host-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Ports, contract expectations, counters. Host-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Value>,
    /// Capabilities the mount actually handed out (`MountReport.granted`).
    /// Host-only. Empty when nothing is mounted. Not the resolver's grant set:
    /// a missing model callback leaves `models` out of this list.
    kernel_grants: Vec<String>,
    /// The component's `requires` declaration. Host-only. Null when the
    /// manifest was not read (unknown; denials are not computed).
    declared: Option<Declared>,
    /// Why a declared or ceiling item is not in [`Self::kernel_grants`].
    /// Host-only; the redacted view omits it.
    denied: Vec<Denial>,
    /// Seatbelt or why this row is not isolated. Both audiences.
    isolation: Isolation,
    /// Host only. Present on an OS package. `exempt` keeps the mount grant.
    /// `missing` means the card applies and nothing usable is stored.
    /// `granted` means a record is still in force; `kernel_grants` is then
    /// the declaration, the ceiling, and that record.
    #[serde(skip_serializing_if = "Option::is_none")]
    kernel_consent: Option<crate::kernel_consent::KernelConsentClass>,
    /// Where the component serves its own interface, while it is ready and its lock
    /// declares one. The host, and a shell that may `ensure` components.
    #[serde(skip_serializing_if = "Option::is_none")]
    ui: Option<agent24_components::resident::UiAddress>,
    /// How far an install is, while `installing`. Both audiences: phase and byte
    /// counts only.
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<agent24_components::resident::InstallProgress>,
}

/// What a non-host audience sees in capability mode (see [`sees_everything`]): the fields are
/// only id, version, state and provides, so no paths, pids, ports, messages, team ids or commits.
#[derive(Serialize)]
struct Redacted<'a> {
    id: &'a str,
    version: Option<&'a str>,
    state: ComponentState,
    provides: &'a [Provide],
    isolation: Isolation,
    /// Only for a caller that may `ensure` components (see [`sees_ui`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    ui: Option<&'a agent24_components::resident::UiAddress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<agent24_components::resident::InstallProgress>,
}

impl Item {
    fn new(id: &str, form: Form, state: ComponentState) -> Self {
        Self {
            id: id.to_owned(),
            version: None,
            state,
            form,
            provides: Vec::new(),
            reason: None,
            detail: None,
            kernel_grants: Vec::new(),
            // Unknown until a row reads a declaration (`set_kernel` or a lock).
            declared: None,
            denied: Vec::new(),
            isolation: isolation_here(class_of(form)),
            kernel_consent: None,
            ui: None,
            progress: None,
        }
    }
    fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
    /// D9 provides, straight from the component's lock (names only where it has them).
    fn provides_of(lock: &agent24_components::ComponentLock) -> Vec<Provide> {
        lock.provides
            .iter()
            .map(|p| Provide {
                id: p.id.clone(),
                name: p
                    .name
                    .as_ref()
                    .map(|n| json!({"zh": n.zh, "en": n.en, "th": n.th})),
                summary: None,
                tools: p.tools.clone(),
                availability: None,
            })
            .collect()
    }
    fn redacted(&self, ui: bool) -> Redacted<'_> {
        Redacted {
            id: &self.id,
            version: self.version.as_deref(),
            state: self.state,
            provides: &self.provides,
            isolation: self.isolation,
            ui: self.ui.as_ref().filter(|_| ui),
            progress: self.progress,
        }
    }

    fn set_kernel(&mut self, view: KernelView) {
        self.kernel_grants = view.kernel_grants;
        self.declared = view.declared;
        self.denied = view.denied;
    }
}

fn declared_of(kernel: &[String], operations: &[String]) -> Declared {
    Declared {
        kernel: kernel.to_vec(),
        operations: operations.to_vec(),
    }
}

fn denials_of(denied: &[requires::Denial]) -> Vec<Denial> {
    denied
        .iter()
        .map(|denial| Denial {
            item: denial.item.clone(),
            code: denial.reason,
        })
        .collect()
}

/// First denial wins. A declaration can repeat a token that sits in both
/// `kernel` and `operations`, or twice in one of them.
fn unique_by_item(denied: Vec<Denial>) -> Vec<Denial> {
    let mut seen = BTreeSet::new();
    denied
        .into_iter()
        .filter(|denial| seen.insert(denial.item.clone()))
        .collect()
}

/// A resident with no kernel callback (Hyphae). Declared tokens are
/// `no_channel`; an invalid declaration is `requires_invalid` and grants nothing.
fn kernel_without_channel(kernel: &[String], operations: &[String]) -> KernelView {
    let spec = requires::RequiresSpec::parse(kernel, operations);
    let declared = declared_of(kernel, operations);
    if !spec.is_valid() {
        let resolution = requires::resolve(
            &spec,
            GrantForm::InProcess.host_cap(),
            Consent::FirstPartyEnabled,
        );
        return KernelView {
            kernel_grants: Vec::new(),
            declared: Some(declared),
            denied: unique_by_item(denials_of(&resolution.denied)),
        };
    }
    let denied = kernel
        .iter()
        .chain(operations.iter())
        .map(|item| Denial {
            item: item.clone(),
            code: DenyReason::NoChannel,
        })
        .collect();
    KernelView {
        kernel_grants: Vec::new(),
        declared: Some(declared),
        denied: unique_by_item(denied),
    }
}

/// `kernel_grants` copies `actual` (the mount's or the admission's list).
/// `no_channel` is only for a live mount: a capability the resolver would
/// grant and this form's ceiling allows, but `actual` does not hold. A
/// module that is not [`MountOutcome::Mounted`] keeps the resolver's static
/// denials and does not gain `no_channel`.
fn kernel_from_mount(
    form: GrantForm,
    kernel: &[String],
    operations: &[String],
    actual: &[String],
    mounted: bool,
) -> KernelView {
    let spec = requires::RequiresSpec::parse(kernel, operations);
    let resolution = requires::resolve(&spec, form.host_cap(), Consent::FirstPartyEnabled);
    let mut denied = denials_of(&resolution.denied);
    if mounted {
        let held: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
        for cap in resolution.granted.iter() {
            if !held.contains(cap.as_str()) {
                denied.push(Denial {
                    item: cap.as_str().to_owned(),
                    code: DenyReason::NoChannel,
                });
            }
        }
    }
    KernelView {
        kernel_grants: actual.to_vec(),
        declared: Some(declared_of(kernel, operations)),
        denied: unique_by_item(denied),
    }
}

/// `{components: [...]}`, full or redacted as [`sees_everything`] decided for this request.
#[cfg(test)]
fn render(items: &[Item], full: bool) -> Value {
    render_for(items, full, false)
}

/// `ui`: whether a redacted view still carries each component's `ui.url`.
fn render_for(items: &[Item], full: bool, ui: bool) -> Value {
    let components = if full {
        serde_json::to_value(items)
    } else {
        serde_json::to_value(items.iter().map(|i| i.redacted(ui)).collect::<Vec<_>>())
    };
    json!({ "components": components.unwrap_or(Value::Null) })
}

// ---- mappings from the states that existed before D5 ----------------------------------

/// iDoris's lifecycle state. D5's table does not list it; the same definitions apply. An
/// install in flight is `installing` whatever the stored state says.
fn from_idoris(
    state: IdorisState,
    installing: bool,
    error: Option<agent24_idoris::idoris_host::Code>,
) -> (ComponentState, Option<&'static str>) {
    use ComponentState as S;
    if installing {
        return (S::Installing, None);
    }
    match state {
        IdorisState::NotInstalled => (S::Absent, None),
        IdorisState::NotConfigured => (S::Installed, Some("not_configured")),
        IdorisState::Stopped => (S::Stopped, None),
        IdorisState::Starting => (S::Starting, None),
        IdorisState::Degraded => (S::Degraded, Some("idoris_recovering")),
        IdorisState::Running => (S::Ready, None),
        // `ContractMismatch` comes from the supervisor's `/health` check as a whole: a wrong
        // contract version, but also a wrong `service`, an empty `instance_id` or dev-no-key.
        // Each means the installed binary is not the one this daemon can drive, so all are
        // `incompatible` rather than a crash.
        IdorisState::Failed
            if error == Some(agent24_idoris::idoris_host::Code::ContractMismatch) =>
        {
            (S::Incompatible, Some("component_contract_mismatch"))
        }
        IdorisState::Failed => (S::Failed, None),
        IdorisState::InstanceConflict => (S::Failed, Some("instance_conflict")),
    }
}

/// D5's `DrainState` rows, exactly.
fn from_drain(state: DrainState) -> ComponentState {
    match state {
        DrainState::Starting => ComponentState::Starting,
        DrainState::Running => ComponentState::Ready,
        DrainState::Draining | DrainState::Revoked => ComponentState::Stopping,
    }
}

/// A supervised package's live status. Not in D5's table either; a failed run is `failed`
/// (it will retry or has given up), a requested stop is `stopped`.
fn from_supervised(status: &Supervised) -> (ComponentState, Option<&'static str>) {
    use ComponentState as S;
    match status {
        Supervised::Starting { .. } => (S::Starting, None),
        Supervised::Running => (S::Ready, None),
        Supervised::Stopping => (S::Stopping, None),
        Supervised::Stopped => (S::Stopped, None),
        Supervised::Backoff { .. } => (S::Failed, Some("restarting")),
        Supervised::GaveUp { .. } => (S::Failed, Some("gave_up")),
        Supervised::PackageChanged { code, .. } => {
            (S::Failed, Some(code.unwrap_or("package_changed")))
        }
        Supervised::StopFailed { .. } => (S::Failed, Some("stop_failed")),
        Supervised::Panicked => (S::Failed, Some("panicked")),
        Supervised::Killed => (S::Failed, Some("killed")),
    }
}

/// The Hyphae daemon, from the supervisor's process state alone (is the child
/// alive, did it exit). This mapping never returns `degraded`: that comes from
/// [`overlay_hyphae`] after N consecutive `hyphae health` failures (ADR-038 D5).
/// A process that died and will be restarted or gave up is `failed`; one that
/// needs its password, is not configured, or was stopped is `stopped`.
fn from_hyphae(process: &str) -> (ComponentState, Option<String>) {
    use ComponentState as S;
    match process {
        "running" => (S::Ready, None),
        "starting" => (S::Starting, None),
        "locked" => (S::Stopped, Some("locked".to_owned())),
        "stopped" => (S::Stopped, None),
        "not_configured" => (S::Stopped, Some("not_configured".to_owned())),
        other => (S::Failed, Some(other.to_owned())),
    }
}

/// Process state first, then the contract verdict and the health book (ADR-038
/// D3/D5). A contract mismatch or a handshake that never produced a report wins
/// over the process string (`gave_up` would otherwise read as `failed`). Health
/// moves `running` to `degraded`, and holds it in `starting` until the first passing sample; a stopped process keeps its process
/// mapping so a stale book cannot flap the component.
fn overlay_hyphae(
    process_state: &str,
    probe: &agent24_comm::ProbeSnapshot,
) -> (ComponentState, Option<String>) {
    use agent24_comm::ContractView;
    match probe.contract {
        ContractView::Mismatch => {
            return (
                ComponentState::Incompatible,
                Some("component_contract_mismatch".into()),
            );
        }
        ContractView::CheckFailed => {
            return (ComponentState::Failed, Some("contract_check_failed".into()));
        }
        ContractView::Unknown | ContractView::Compatible => {}
    }
    let (mapped, reason) = from_hyphae(process_state);
    if process_state == "running" && probe.health.as_ref().is_some_and(|health| health.degraded) {
        return (ComponentState::Degraded, Some(degraded_reason(probe)));
    }
    // ADR-038 D5: `starting -> ready` is "健康探测首次通过". With a probe armed, a
    // running process that has no passing sample yet is still `starting`; the
    // first N failures stay `starting` too, then the rule above says `degraded`.
    // Without an arm (fixtures, old path) nothing probes, so keep `ready`.
    if process_state == "running"
        && probe.health_armed
        && !probe.health.as_ref().is_some_and(|health| health.confirmed)
    {
        return (ComponentState::Starting, None);
    }
    (mapped, reason)
}

fn degraded_reason(probe: &agent24_comm::ProbeSnapshot) -> String {
    let Some(health) = probe.health.as_ref() else {
        return "health".to_owned();
    };
    if health.failed_probes.is_empty() {
        return "health".to_owned();
    }
    let mut names = health.failed_probes.clone();
    names.sort();
    names.dedup();
    names.join(",")
}

/// Host-only health summary. Probe names and counters only — never a relay URL.
fn health_json(health: &agent24_comm::HealthView) -> Value {
    let checks = health
        .checks
        .iter()
        .map(|(name, check)| {
            (
                name.clone(),
                json!({
                    "ok": check.ok,
                    "consecutive_failures": check.consecutive_failures,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    json!({
        "consecutive_failures": health.consecutive_failures,
        "degraded": health.degraded,
        "checks": checks,
    })
}

fn apply_hyphae_runtime(
    item: &mut Item,
    process_state: &str,
    process_reason: Option<String>,
    generation: u64,
    process_failures: u32,
    probe: &agent24_comm::ProbeSnapshot,
) {
    let (mapped, reason) = overlay_hyphae(process_state, probe);
    item.state = mapped;
    item.reason = reason.or(process_reason);
    if let Some(Value::Object(detail)) = item.detail.as_mut() {
        detail.insert("generation".into(), json!(generation));
        detail.insert("consecutive_failures".into(), json!(process_failures));
        if process_state == "running"
            && let Some(health) = probe.health.as_ref()
        {
            detail.insert("health".into(), health_json(health));
        }
    }
}

// ---- sources ---------------------------------------------------------------------------

async fn idoris_item(state: &AppState) -> Item {
    let provides = Item::provides_of(&agent24_idoris::IdorisLock::embedded().to_component());
    let item = Item::new("idoris", Form::Resident, ComponentState::Absent);
    let Some(host) = state.idoris_host.as_ref() else {
        return item.with(|i| {
            i.provides = provides;
            i.detail = Some(json!({"core": true, "uninstallable": false}));
            if state.idoris_unavailable {
                i.state = ComponentState::Failed;
                i.reason = Some("persistence_failed".into());
            }
        });
    };
    let status = host.status().await;
    let installing = match &status.current_operation {
        Some(id) => host
            .operation(id)
            .await
            .is_ok_and(|op| op.action == Action::Install),
        None => false,
    };
    let (mapped, reason) = from_idoris(status.state, installing, status.last_error);
    item.with(|i| {
        i.provides = provides;
        i.state = mapped;
        i.version = status.version.clone();
        i.reason = reason.map(str::to_owned).or_else(|| {
            status
                .last_error
                .and_then(|c| serde_json::to_value(c).ok()?.as_str().map(str::to_owned))
        });
        i.detail = Some(json!({
            "core": true, "uninstallable": false,
            "data_port": status.data_port, "admin_port": status.admin_port,
            "roles": status.roles, "current_operation": status.current_operation,
            "migration_pending": status.migration_pending,
        }));
    })
}

fn hyphae_item(state: &AppState) -> Item {
    // C1b: contract and provides come from the embedded schema-2 lock (ADR-038 §7.4).
    let lock = match crate::hyphae_install::HyphaeLock::embedded() {
        Ok(lock) => lock,
        Err(_) => {
            return Item::new(
                agent24_comm::HYPHAE_COMPONENT_ID,
                Form::Resident,
                ComponentState::Failed,
            )
            .with(|i| i.reason = Some("lock_invalid".into()));
        }
    };
    let contract = lock.contract();
    let lock = lock.component();
    let kernel = kernel_without_channel(&lock.requires.kernel, &lock.requires.operations);
    let item = Item::new(
        agent24_comm::HYPHAE_COMPONENT_ID,
        Form::Resident,
        ComponentState::Absent,
    )
    .with(|i| {
        i.provides = Item::provides_of(lock);
        i.detail = Some(json!({"contract": {
            "name": contract.name, "major": contract.major,
            "min_minor": contract.min_minor,
        }}));
        i.set_kernel(kernel);
    });
    // A binary the last start (or install rebuild) refused is `failed` with the stable
    // code, ahead of any supervisor left registered from before. Host view only: the
    // redacted view drops `reason`. Not installed at all keeps the plain `absent`.
    // A start that failed without a binary verdict (missing file, I/O) is the same
    // `failed`, with `start_failed`: D5 reserves `failed` for a start that did not
    // come up, and `absent` only for nothing installed. The code carries no path.
    if let Some(slot) = state.comm_slot.as_ref() {
        // One `BuildNote` lock. Two reads can both miss if `note()` lands
        // between them, and this GET would fall through to the supervisor or `absent`.
        if let Some(mark) = slot.build_mark() {
            return item.with(|i| {
                i.state = ComponentState::Failed;
                i.reason = Some(match mark {
                    BuildMark::Rejected(rejection) => rejection.as_str().to_owned(),
                    BuildMark::StartFailed => "start_failed".into(),
                });
            });
        }
    }
    let Some(daemon) = state.comm_slot.as_ref().and_then(|slot| slot.current()) else {
        return item;
    };
    let process = daemon.status();
    let probe = daemon.probe_snapshot();
    item.with(|i| {
        i.version = Some(lock.version.clone());
        apply_hyphae_runtime(
            i,
            process.state,
            process.reason,
            process.generation,
            process.consecutive_failures,
            &probe,
        );
    })
}

/// An attached module: `ready` while a generation is running, `stopped` when not connected,
/// disabled, or after the generation is revoked (D5's attach subset: a dropped connection
/// returns to `stopped`, whereas D5's `DrainState` row would say `stopping` forever).
fn attach_state(
    disabled: bool,
    drain: Option<DrainState>,
) -> (ComponentState, Option<&'static str>) {
    match (disabled, drain) {
        (true, _) => (ComponentState::Stopped, Some("disabled")),
        (false, None | Some(DrainState::Revoked)) => (ComponentState::Stopped, None),
        (false, Some(d)) => (from_drain(d), None),
    }
}

fn attach_items(state: &AppState) -> Vec<Item> {
    attach_items_from(state.attach_registry.snapshot(), &state.identity)
}

fn attach_items_from(
    mut modules: Vec<agent24_attach::attach_registry::AttachSnap>,
    identity: &IdentityDirectory,
) -> Vec<Item> {
    // D9 has no catalog for an attached module: no component lock (D2 does
    // not apply), `kernel_capabilities` are `requires` (ADR-039 §4), and
    // `docs/capabilities/REGISTRY.md` is C7. `provides` stays empty.
    modules.sort_by(|a, b| a.name.cmp(&b.name));
    modules
        .into_iter()
        // A record under an id reserved for another origin (stored before the
        // rule) is hidden. An id reserved for an attached module is that module.
        .filter(|module| {
            identity
                .reserved(&module.name)
                .is_none_or(|entry| entry.origin.kind() == OriginKind::Attach)
        })
        .map(|module| {
            let (mapped, reason) = attach_state(module.disabled, module.drain);
            // A user-disabled module stays `stopped`. The mismatch is kept
            // and shows again once the module is re-enabled.
            let mismatch = module.mismatch.filter(|_| !module.disabled);
            Item::new(&module.name, Form::Attach, mapped).with(|item| {
                if !module.version.is_empty() {
                    item.version = Some(module.version);
                }
                if let Some(mismatch) = mismatch {
                    item.state = ComponentState::Incompatible;
                    item.reason = Some("component_contract_mismatch".to_owned());
                    let id = item.id.clone();
                    item.detail = Some(json!({
                        "id": id,
                        "expected": mismatch.expected,
                        "actual": mismatch.actual,
                    }));
                } else {
                    item.reason = reason.map(str::to_owned);
                }
                // The admission already decided the channel. `mounted` stays
                // true so a missing model callback is `no_channel` against
                // the attach ceiling even while the module is stopped.
                item.set_kernel(kernel_from_mount(
                    GrantForm::Attach,
                    &module.declared_kernel,
                    &[],
                    &module.kernel_grants,
                    true,
                ));
            })
        })
        .collect()
}

/// A built-in package runs as a supervised out-of-process domain OS
/// (`domain-os.yml`: `impl_kind: out_of_process_provider`). D5's 常驻型 uses the
/// whole state set, so the form is [`Form::Resident`]. The supervisor's
/// starting, ready, stopping and stopped readings all belong to that set.
fn builtin_package_form() -> Form {
    Form::Resident
}

/// Fill provides from the catalog and check it against what the mount report
/// says is running (ADR-038 D9: the compiled catalog is the expectation, the
/// report is the actual).
///
/// - `version` is the report's; the catalog's goes to `detail.expected_version`.
///   With no report there is no runtime, and the catalog's version is shown.
///   A different version does not change the state: the package is installed on
///   demand and can be ahead of or behind this daemon, so `detail` gets
///   `actual_version` and `update_available: true` and nothing else.
/// - A capability the manifest declares without a tool the catalog expects is
///   `component_contract_mismatch` and `incompatible`, but only over a live
///   `ready` or `degraded` reading: the process states that follow it
///   (starting, stopping, failed, stopped) say more about what is happening.
/// - A capability the catalog expects and a non-empty manifest list omits is
///   `unavailable`. Extra capabilities in the manifest are ignored.
///
/// A missing or broken catalog leaves the state alone and the provides empty:
/// listing components must not panic because the JSON failed to parse.
fn apply_package_catalog(
    item: &mut Item,
    catalog: Result<package_catalog::PackageCatalog, package_catalog::CatalogError>,
    report: Option<&MountReport>,
) {
    match catalog {
        Ok(catalog) => {
            let runtime = report.map(|report| report.version.as_str());
            let actual = report
                .and_then(|report| report.d9.as_ref())
                .map(|d9| d9.provides.as_slice());
            let checked = catalog.check(runtime, actual);
            if runtime.is_none() {
                item.version = Some(catalog.version.clone());
            }
            let mut detail = match item.detail.take() {
                Some(Value::Object(map)) => map,
                _ => serde_json::Map::new(),
            };
            detail.insert("expected_version".to_owned(), json!(catalog.version));
            if let Some((_, running)) = checked.version_drift {
                detail.insert("actual_version".to_owned(), json!(running));
                detail.insert("update_available".to_owned(), json!(true));
            }
            let live = matches!(item.state, ComponentState::Ready | ComponentState::Degraded);
            if let (Some(mismatch), true) = (checked.mismatch, live) {
                item.state = ComponentState::Incompatible;
                item.reason = Some("component_contract_mismatch".to_owned());
                detail.insert("id".to_owned(), json!(item.id));
                detail.extend(mismatch.into_detail());
            }
            item.detail = Some(Value::Object(detail));
            item.provides = catalog.into_provides();
            for provide in &mut item.provides {
                if checked.unavailable.contains(&provide.id) {
                    provide.availability = Some("unavailable");
                }
            }
        }
        Err(err) => {
            tracing::warn!(%err, id = %item.id, "component catalog is unusable; provides left empty");
            if item.reason.is_none() {
                item.reason = Some("catalog_invalid".into());
            }
        }
    }
}

#[cfg(test)]
fn package_from(
    id: &str,
    report: Option<&MountReport>,
    live: Option<&Supervised>,
    catalog: Result<package_catalog::PackageCatalog, package_catalog::CatalogError>,
) -> Item {
    package_shown(
        id,
        report,
        report.map(|report| &report.outcome),
        live,
        catalog,
    )
}

fn package_shown(
    id: &str,
    report: Option<&MountReport>,
    outcome: Option<&MountOutcome>,
    live: Option<&Supervised>,
    catalog: Result<package_catalog::PackageCatalog, package_catalog::CatalogError>,
) -> Item {
    let mut item = Item::new(id, builtin_package_form(), ComponentState::Absent);
    let effective = outcome.or(report.map(|report| &report.outcome));
    if let Some(report) = report {
        let outcome = effective.unwrap_or(&report.outcome);
        let (mapped, reason, detail) = os_mapped(outcome, live);
        item.state = mapped;
        item.version = Some(report.version.clone());
        item.reason = reason.map(str::to_owned);
        item.detail = detail.map(|why| json!({"message": why}));
    }
    let operations = match &catalog {
        Ok(catalog) => catalog.requires.operations.clone(),
        Err(_) => Vec::new(),
    };
    let catalog_kernel = match &catalog {
        Ok(catalog) => catalog.requires.kernel.clone(),
        Err(_) => Vec::new(),
    };
    let d9 = report.and_then(|report| report.d9.as_ref());
    let actual = report
        .map(|report| report.granted.clone())
        .unwrap_or_default();
    let mounted = effective.is_some_and(|outcome| matches!(outcome, MountOutcome::Mounted));
    apply_package_catalog(&mut item, catalog, report);
    // D9 missing: keep the catalog as `declared` (the two sources stay).
    // Do not run a ceiling and do not invent denials — the manifest was
    // not read. A present D9 uses the mount outcome, and `no_channel` only
    // when that outcome is Mounted.
    match d9 {
        Some(d9) => {
            let form = if d9.in_process {
                GrantForm::InProcess
            } else {
                GrantForm::OutOfProcess
            };
            item.set_kernel(kernel_from_mount(
                form,
                &d9.requires_kernel,
                &operations,
                &actual,
                mounted,
            ));
        }
        None if report.is_some() || !catalog_kernel.is_empty() || !operations.is_empty() => {
            item.set_kernel(KernelView {
                kernel_grants: actual,
                declared: Some(declared_of(&catalog_kernel, &operations)),
                denied: Vec::new(),
            });
        }
        None => {}
    }
    // A built-in package is out of process (`domain-os.yml` spawn), including
    // the row shown when nothing is mounted.
    item.isolation = isolation_here(ComponentClass::OsModule);
    item
}

/// A built-in package ([`builtin_packages`]). State comes from the mount report
/// and its supervisor. Not mounted at all is `absent`. Provides and version come
/// from the D9 catalog.
fn package_item(
    state: &AppState,
    reports: &[MountReport],
    id: &str,
    catalog: Result<package_catalog::PackageCatalog, package_catalog::CatalogError>,
) -> Item {
    // A package that only borrowed the name (refused as `reserved_component_name`)
    // is not this package; it is listed on its own row by `os_module_items`.
    let report = package_report(reports, id);
    let outcome = report.map(|report| state.os_outcome(&report.name, &report.outcome));
    let reading = report.and_then(|_| state.live_module_status(id));
    let live = match &reading {
        Some(ModuleReading::Status(status)) => Some(status),
        _ => None,
    };
    let mut item = package_shown(id, report, outcome.as_ref(), live, catalog);
    if matches!(reading, Some(ModuleReading::Standby))
        && matches!(outcome, Some(MountOutcome::Mounted))
    {
        item.state = ComponentState::Installed;
        item.reason = Some("standby".to_owned());
    }
    item.kernel_consent = Some(kernel_consent_of(state, id));
    item
}

/// Mount outcome plus the supervisor's live status, for domain OS and
/// in-process modules and for the built-in packages ([`package_item`]). The
/// state is D5's; a catalog does not choose it.
fn os_mapped(
    outcome: &MountOutcome,
    live: Option<&Supervised>,
) -> (ComponentState, Option<&'static str>, Option<String>) {
    match (outcome, live) {
        (MountOutcome::Mounted, Some(status)) => {
            let (state, reason) = from_supervised(status);
            (state, reason, None)
        }
        (MountOutcome::Mounted, None) => (ComponentState::Ready, None, None),
        (MountOutcome::Disabled, _) => (ComponentState::Stopped, Some("disabled"), None),
        (MountOutcome::Degraded(why), _) => {
            (ComponentState::Failed, Some("degraded"), Some(why.clone()))
        }
        (MountOutcome::Refused(why), _) => {
            (ComponentState::Failed, Some("refused"), Some(why.clone()))
        }
        (MountOutcome::RefusedFor(reason, why), _) => (
            ComponentState::Failed,
            Some(reason.code()),
            Some(why.clone()),
        ),
    }
}

/// Refused because a user package took a builtin component's name.
fn squats_builtin_name(outcome: &MountOutcome) -> bool {
    matches!(
        outcome,
        MountOutcome::RefusedFor(crate::domain::RefusalReason::ReservedComponentName, _)
    )
}

fn is_refused(outcome: &MountOutcome) -> bool {
    matches!(
        outcome,
        MountOutcome::Refused(_) | MountOutcome::RefusedFor(..)
    )
}

/// The report [`package_item`] describes: the first one named `id` that is not
/// a name squatter.
fn package_report<'a>(reports: &'a [MountReport], id: &str) -> Option<&'a MountReport> {
    reports
        .iter()
        .find(|r| r.name == id && !squats_builtin_name(&r.outcome))
}

/// `packages` are the built-in packages, whose own reports are on their own rows.
fn os_module_items(state: &AppState, reports: &[MountReport], packages: &[&str]) -> Vec<Item> {
    let own: Vec<*const MountReport> = packages
        .iter()
        .filter_map(|id| package_report(reports, id))
        .map(std::ptr::from_ref)
        .collect();
    let mut reports: Vec<_> = reports
        .iter()
        // A refused package keeps its row even when it carries a builtin name
        // (a squatter, or a second directory with the same name), so a refusal
        // is never invisible; `dedupe_component_ids` makes its id unique. The
        // builtin's own report is not listed twice.
        .filter(|r| {
            !state.identity.is_reserved(&r.name)
                || (is_refused(&r.outcome) && !own.contains(&std::ptr::from_ref(*r)))
        })
        .collect();
    reports.sort_by(|a, b| a.name.cmp(&b.name));
    reports
        .into_iter()
        .map(|report| {
            let reading = state.live_module_status(&report.name);
            let outcome = state.os_outcome(&report.name, &report.outcome);
            let (mapped, reason, message) = match &reading {
                Some(ModuleReading::Standby) if matches!(outcome, MountOutcome::Mounted) => {
                    (ComponentState::Installed, Some("standby"), None)
                }
                Some(ModuleReading::Status(status)) => os_mapped(&outcome, Some(status)),
                _ => os_mapped(&outcome, None),
            };
            let d9 = report.d9.as_ref();
            let provides = d9
                .map(|d| {
                    d.provides
                        .iter()
                        .map(|p| Provide {
                            id: p.id.clone(),
                            name: None,
                            summary: None,
                            tools: p.tools.clone(),
                            availability: None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let binding = d9.map(|d| {
                if d.in_process {
                    "in_process"
                } else {
                    "package"
                }
            });
            let mounted = matches!(outcome, MountOutcome::Mounted);
            // No D9: the manifest was not read. `declared` is unknown, so
            // there is no denial list and no out-of-process ceiling.
            let kernel = match d9 {
                Some(d9) => {
                    let form = if d9.in_process {
                        GrantForm::InProcess
                    } else {
                        GrantForm::OutOfProcess
                    };
                    kernel_from_mount(form, &d9.requires_kernel, &[], &report.granted, mounted)
                }
                None => KernelView {
                    kernel_grants: report.granted.clone(),
                    declared: None,
                    denied: Vec::new(),
                },
            };
            Item::new(&report.name, Form::Resident, mapped).with(|i| {
                // An integrity refusal with no trusted version is unknown,
                // not the empty string.
                // A package (`!in_process`) is started by os-proto launch.
                // No D9 means the manifest was not read: not classified as an
                // OS module (FU). In-process stays `form_not_covered`.
                if d9.is_some_and(|d| !d.in_process) {
                    i.isolation = isolation_here(ComponentClass::OsModule);
                    i.kernel_consent = Some(kernel_consent_of(state, &report.name));
                }
                i.set_kernel(kernel);
                i.version = if report.version.is_empty() {
                    None
                } else {
                    Some(report.version.clone())
                };
                i.provides = provides;
                i.reason = reason.map(str::to_owned);
                let mut detail = json!({
                    "requires": {
                        "kernel": d9.map(|d| d.requires_kernel.clone()).unwrap_or_default(),
                        "operations": [],
                    },
                });
                if let Some(binding) = binding {
                    detail["binding"] = json!(binding);
                }
                if let Some(message) = message {
                    detail["message"] = json!(message);
                }
                if state.identity.is_reserved(&report.name) {
                    detail["package"] = json!(report.name);
                }
                i.detail = Some(detail);
            })
        })
        .collect()
}

/// `POST /api/v1/components/{id}/discover` (D③-S3): have the MCP server behind
/// component `id` list its tools again. Returns at once with 202; progress is
/// the row's state in `GET /api/v1/components` (`starting`, then `ready` or
/// `failed`). `started` is false when a start or discovery was already under
/// way, which is left to finish instead of starting a second process.
pub async fn discover(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    use crate::mcp::DiscoverOutcome;
    let started = match state.mcp_roster.discover(&id) {
        DiscoverOutcome::Started => true,
        DiscoverOutcome::AlreadyRunning => false,
        DiscoverOutcome::Disabled => {
            return error_response(
                StatusCode::CONFLICT,
                "component_invalid_state",
                "This MCP server is disabled in mcp.json",
            );
        }
        DiscoverOutcome::NotFound => {
            return error_response(
                StatusCode::NOT_FOUND,
                "not_found",
                "No configured MCP server has this component id",
            );
        }
    };
    let current = state
        .mcp_roster
        .records()
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| r.state);
    (
        StatusCode::ACCEPTED,
        Json(json!({ "id": id, "state": current, "started": started })),
    )
        .into_response()
}

/// Configured MCP servers. One provide per legal id, tools from `tools/list`.
/// D5's MCP subset is what the roster already stored. A server with no
/// capability id contributes tools to the agent and nothing to `provides`.
fn mcp_items(state: &AppState) -> Vec<Item> {
    let mut records = state.mcp_roster.records();
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
        .into_iter()
        .map(|record| {
            // `provide_ids` is the only gate: tools on the record stay off
            // `provides` when the server has no capability id of its own.
            let capability = record.provide_ids().into_iter().next();
            let crate::mcp::McpRecord {
                server,
                id,
                state,
                reason,
                tools,
                protocol_version,
                ..
            } = record;
            let provides = capability
                .map(|cap| Provide {
                    id: cap,
                    name: None,
                    summary: None,
                    tools,
                    availability: None,
                })
                .into_iter()
                .collect();
            Item::new(&id, Form::Mcp, state).with(|i| {
                i.provides = provides;
                i.reason = reason;
                i.detail = Some(json!({
                    "server": server,
                    "protocol_version": protocol_version,
                    "requires": { "kernel": [], "operations": [] },
                }));
            })
        })
        .collect()
}

/// Component ids in one list are unique. A later row that reuses an id already
/// taken (a domain package named `mcp-files` beside the MCP server `files`)
/// is shown as `mcp-bad-<hash>`. Its reason becomes `duplicate` when it had none.
fn dedupe_component_ids(items: &mut [Item]) {
    let mut seen = BTreeSet::new();
    for item in items.iter_mut() {
        if seen.insert(item.id.clone()) {
            continue;
        }
        let original = item.id.clone();
        item.id = crate::mcp::claim_fallback_id(&original, &mut seen);
        if item.reason.is_none() {
            item.reason = Some("duplicate".to_owned());
        }
    }
}

/// Knowledge, remote subset (ADR-038 D5, C5). No endpoint is `stopped`. A
/// configured binding is whatever the cached `/system/capabilities` probe said.
async fn knowledge_item(
    registry: &agent24_knowledge::host::KnowledgeHostRegistry,
    now: Instant,
) -> Item {
    let view = registry.component_status(now).await;
    Item::new("knowledge", Form::Remote, view.state).with(|i| {
        i.version = view.version;
        i.reason = view.reason;
        i.detail = view.detail;
    })
}

/// A sidecar the desktop owns and reports (the local knowledge base's WeKnora
/// Lite, KB-LITE-02).
fn desktop_item(state: &AppState, id: &str, now: Instant) -> Item {
    let item = Item::new(id, Form::Sidecar, ComponentState::Absent);
    match state.component_reports.current(id, now) {
        Some(r) => item.with(|i| {
            i.state = r.state;
            i.version = r.version;
            i.reason = r.reason;
            i.detail = r
                .unexpected
                .map(|(from, to)| json!({"unexpected_transition": {"from": from, "to": to}}));
        }),
        None => item.with(|i| i.reason = Some("not_reported".into())),
    }
}

/// Components the kernel runs by lock (R-43); the state is the registry's own.
fn resident_items(state: &AppState) -> Vec<Item> {
    state
        .resident_components
        .iter()
        .map(|component| {
            let status = component.status();
            Item::new(&status.id, Form::Resident, status.state).with(|i| {
                i.version = Some(status.version);
                i.reason = status.reason;
                i.detail = status.port.map(|port| json!({ "port": port }));
                i.ui = status.ui;
                i.progress = status.progress;
                i.provides = Item::provides_of(component.lock());
            })
        })
        // A resident lock with no asset for this platform is listed, not hidden.
        .chain(state.resident_components.unsupported().map(|id| {
            Item::new(id, Form::Resident, ComponentState::Absent)
                .with(|i| i.reason = Some("platform_unsupported".into()))
        }))
        .collect()
}

async fn collect(state: &AppState, now: Instant) -> Vec<Item> {
    let mut items = vec![idoris_item(state).await, hyphae_item(state)];
    items.extend(attach_items(state));
    let reports = state.late_board.reports(&state.os_reports);
    let packages = builtin_packages(&state.identity, has_embedded_catalog);
    items.extend(packages.iter().map(|id| {
        package_item(
            state,
            &reports,
            id,
            package_catalog::PackageCatalog::embedded(id),
        )
    }));
    items.extend(os_module_items(state, &reports, &packages));
    items.push(knowledge_item(&state.knowledge_host, now).await);
    items.extend(
        state
            .identity
            .ids_with_origin(OriginKind::DesktopReported)
            .into_iter()
            .map(|id| desktop_item(state, id, now)),
    );
    items.extend(resident_items(state));
    items.extend(mcp_items(state));
    dedupe_component_ids(&mut items);
    overlay_kernel_consent(state, &mut items).await;
    items
}

/// Non-exempt packages do not keep the mount snapshot. A missing, expired,
/// or grown record clears `kernel_grants`. A same-or-smaller fingerprint
/// keeps the record and shows the intersection. Exempt rows are left as the
/// mount wrote them. This read does not update the live call map.
async fn overlay_kernel_consent(state: &AppState, items: &mut [Item]) {
    for item in items.iter_mut() {
        if item.kernel_consent != Some(crate::kernel_consent::KernelConsentClass::Missing) {
            continue;
        }
        let Some(declared) = item.declared.as_ref() else {
            item.kernel_grants.clear();
            continue;
        };
        let current = crate::kernel_consent::fingerprint(&declared.kernel, &declared.operations);
        let offer = crate::kernel_consent::offered(&declared.kernel);
        let team = {
            let teams = state
                .os_signing_teams
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            teams.get(&item.id).cloned().flatten()
        };
        let row = match state.store.get_kernel_consent(&item.id).await {
            Ok(row) => row,
            Err(_) => {
                item.kernel_grants.clear();
                continue;
            }
        };
        let held = crate::kernel_consent::hold(
            &current,
            &offer,
            row.as_ref(),
            chrono::Utc::now(),
            team.as_deref(),
        );
        if held.delete {
            let _ = state.store.delete_kernel_consent(&item.id).await;
        }
        item.kernel_consent = Some(held.class);
        item.kernel_grants = held.grants;
    }
}

// ---- providers for a skill run (SL-5) -------------------------------------------------

/// The components that provide a capability right now, for admitting a run that names a
/// skill. One component view per admission; a component counts when it is `ready` and its own
/// report has not marked that capability unavailable.
pub(crate) struct ComponentProviders<'a> {
    state: &'a AppState,
    items: tokio::sync::OnceCell<Vec<Item>>,
}

impl<'a> ComponentProviders<'a> {
    pub(crate) fn new(state: &'a AppState) -> Self {
        Self {
            state,
            items: tokio::sync::OnceCell::new(),
        }
    }
}

#[async_trait::async_trait]
impl agent24_agent::SkillProviderSource for ComponentProviders<'_> {
    async fn providers(&self, capability: &str) -> Vec<agent24_agent::SkillProvider> {
        let items = self
            .items
            .get_or_init(|| collect(self.state, Instant::now()))
            .await;
        items
            .iter()
            .filter(|item| item.state == ComponentState::Ready)
            .filter(|item| {
                item.provides
                    .iter()
                    .any(|p| p.id == capability && p.availability.is_none())
            })
            .map(|item| agent24_agent::SkillProvider {
                component: item.id.clone(),
                version: item.version.clone(),
            })
            .collect()
    }

    fn registered_provider(&self, capability: &str) -> Option<String> {
        crate::component_manifest::registered_provider_name(capability).map(str::to_owned)
    }

    fn capability_name(&self, capability: &str) -> Option<&'static str> {
        crate::component_manifest::capability_name_zh(capability)
    }
}

// ---- GET -------------------------------------------------------------------------------

/// Host sees everything. In capability mode anyone else, and a request that somehow reached
/// here without an authorization, gets the redacted view. Legacy mode has one shared token
/// that already reads every full status route, so it gets the full view.
fn sees_everything(mode: AuthMode, authorization: Option<&Authorization>) -> bool {
    match (mode, authorization) {
        (_, Some(a)) => a.claims.audience == Audience::ProductHost,
        (AuthMode::LegacySingleToken, None) => true,
        (AuthMode::Capabilities, None) => false,
    }
}

/// A component's `ui.url` goes to whoever may `ensure` components: the host and
/// first-party shells. Bridge roles and module tokens are not issued that operation.
fn sees_ui(authorization: Option<&Authorization>) -> bool {
    authorization.is_some_and(|a| {
        a.claims
            .allowed_operations
            .contains(&crate::capabilities::Operation::ComponentEnsure)
    })
}

/// Host JSON of `GET /api/v1/components`, for tests that drive enable and then
/// read the row the desktop reads.
#[cfg(test)]
pub(crate) async fn host_components_json(state: &AppState) -> Value {
    render(&collect(state, Instant::now()).await, true)
}

pub async fn list(
    State(state): State<AppState>,
    authorization: Option<Extension<Authorization>>,
) -> Response {
    let authorization = authorization.as_ref().map(|e| &e.0);
    let full = sees_everything(state.auth_mode, authorization);
    let ui = sees_ui(authorization);
    Json(render_for(&collect(&state, Instant::now()).await, full, ui)).into_response()
}

// ---- the desktop's report --------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportBody {
    state: ComponentState,
    version: Option<String>,
    reason: Option<String>,
}

impl ReportBody {
    fn valid(&self) -> bool {
        let version = self.version.as_deref().is_none_or(|v| {
            (1..=64).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        });
        let reason = self
            .reason
            .as_deref()
            .is_none_or(|r| r.len() <= 256 && !r.chars().any(char::is_control));
        version && reason
    }
}

#[derive(Clone)]
pub struct Reported {
    state: ComponentState,
    version: Option<String>,
    reason: Option<String>,
    /// Set when this report did not follow the last live one by a D5 edge. Host-only.
    unexpected: Option<(ComponentState, ComponentState)>,
    at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReportError {
    UnknownComponent,
    /// Not a state this form ever shows (cannot happen for the sidecar form today).
    IllegalState(ComponentState),
}

/// What the desktop last said about the components it owns, in memory only. An entry older than
/// [`REPORT_TTL`] is ignored: reading it gives `None`, and the next report is a fresh baseline.
#[derive(Default)]
pub struct ComponentReports(Mutex<HashMap<String, Reported>>);

impl ComponentReports {
    pub fn current(&self, id: &str, now: Instant) -> Option<Reported> {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(id)
            .filter(|r| now.duration_since(r.at) < REPORT_TTL)
            .cloned()
    }

    /// Record a report. The daemon only aggregates (D5): any state legal for the
    /// form is
    /// stored and the TTL refreshed, or a restarted desktop would leave a stale state on
    /// show. A state that does not follow the last live one by a D5 edge (or the same state
    /// again) is still stored, logged, and marked in `detail.unexpected_transition`; with
    /// nothing live to compare to, the report is a baseline. Returns the unexpected edge.
    fn report(
        &self,
        id: &str,
        body: ReportBody,
        now: Instant,
    ) -> Result<Option<(ComponentState, ComponentState)>, ReportError> {
        if !desktop_owned(crate::component_manifest::embedded_identity(), id) {
            return Err(ReportError::UnknownComponent);
        }
        if !Form::Sidecar.allows(body.state) {
            return Err(ReportError::IllegalState(body.state));
        }
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = map
            .get(id)
            .filter(|r| now.duration_since(r.at) < REPORT_TTL);
        let unexpected = prev
            .filter(|p| p.state != body.state && !Form::Sidecar.can_transition(p.state, body.state))
            .map(|p| (p.state, body.state));
        // A version describes an installation; absent or mid-install has none to inherit.
        let keeps_version = !matches!(
            body.state,
            ComponentState::Absent | ComponentState::Installing
        );
        let version = body.version.or_else(|| {
            prev.and_then(|p| p.version.clone())
                .filter(|_| keeps_version)
        });
        map.insert(
            id.to_owned(),
            Reported {
                state: body.state,
                version,
                reason: body.reason,
                unexpected,
                at: now,
            },
        );
        if let Some((from, to)) = unexpected {
            tracing::warn!(
                component = id,
                ?from,
                ?to,
                "desktop reported an unexpected transition"
            );
        }
        Ok(unexpected)
    }
}

/// Host audience only: [`crate::server`]'s `host_only_route` refuses everyone else (and
/// legacy mode) before this runs.
pub async fn report(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    // The id first: an unknown component is 404 whatever the body looks like.
    if !desktop_owned(&state.identity, &id) {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "No component reported by the desktop has this id",
        );
    }
    let bytes = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let body: ReportBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("invalid body: {e}"),
            );
        }
    };
    if !body.valid() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invalid version or reason",
        );
    }
    match state.component_reports.report(&id, body, Instant::now()) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(ReportError::UnknownComponent) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "No component reported by the desktop has this id",
        ),
        Err(ReportError::IllegalState(state)) => error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            &format!("{state:?} is not a state this component shows").to_lowercase(),
        ),
    }
}

#[cfg(test)]
mod tests;
