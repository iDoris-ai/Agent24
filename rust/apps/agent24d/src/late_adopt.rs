//! Allowlisted bundled packages that appear after the daemon has started.
//!
//! Startup still mounts whatever discovery found. This module pre-nests a proxy
//! for each allowlisted name that startup did not mount, and does not publish
//! the namespace. A request stays 404 until adopt has registered the package on
//! that same [`agent24_os_proto::drain::Current`], `ensure` has reached
//! `Running`, and [`LateBoard::publish`] opens the namespace.
//! Publishing earlier would answer `503 module_not_ready` for a process that
//! is not running.
//!
//! Admission is [`crate::domain::admit_late_package`]: the same identity,
//! permission, resource, and grant path as `mount_package`. `ensure` is what
//! starts the process. This file does not build a second supervisor.
//!
//! A successful mount publishes its catalogue row and scheduling owner, then
//! [`crate::server::publish_mounted_package_tools`] registers that package's
//! tools and grant cards on the startup runtime.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use agent24_domain::DomainOsManifest;
use agent24_os_packages::discovery::{self, Discovered};
use agent24_os_packages::signature::Policy;
use agent24_os_proto::drain::{Current, Generation};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::capabilities::delegation::ModuleSurface;
use crate::server::{AppState, error_response};

/// Bundled components the desktop may install and this daemon may adopt.
/// Email and forms stay absent until a real package is on disk.
pub const BUNDLED_NAMES: &[&str] = &["sin90", "documents", "email", "forms"];

struct Adopted {
    dir: PathBuf,
    digest: String,
    version: String,
    disabled: bool,
    published: bool,
    current: Arc<Current>,
}

struct Record {
    dir: PathBuf,
    digest: String,
    version: String,
    disabled: bool,
    published: bool,
}

struct Slot {
    current: Arc<Current>,
    record: Option<Record>,
}

struct Inner {
    slots: BTreeMap<String, Slot>,
    published: BTreeSet<String>,
    surfaces: Vec<ModuleSurface>,
    reports: BTreeMap<String, crate::domain::MountReport>,
    /// Tests point registry reads here. Production leaves it empty and uses
    /// `os.json` beside the daemon state directory.
    registry_override: Option<PathBuf>,
}

/// Shared by every `AppState` clone. The router keeps the `Current` values
/// created in [`nest_unmounted`].
pub struct LateBoard {
    inner: Mutex<Inner>,
}

impl LateBoard {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                slots: BTreeMap::new(),
                published: BTreeSet::new(),
                surfaces: Vec::new(),
                reports: BTreeMap::new(),
                registry_override: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The adopted record and its pre-nested `Current`, when adopt stored one.
    fn adopted(&self, name: &str) -> Option<Adopted> {
        let inner = self.lock();
        let slot = inner.slots.get(name)?;
        let record = slot.record.as_ref()?;
        Some(Adopted {
            dir: record.dir.clone(),
            digest: record.digest.clone(),
            version: record.version.clone(),
            disabled: record.disabled,
            published: record.published,
            current: Arc::clone(&slot.current),
        })
    }

    /// The `Current` pre-nested for `name`. One slot per name.
    pub(crate) fn ensure_slot(&self, name: &str) -> Arc<Current> {
        let mut inner = self.lock();
        if let Some(slot) = inner.slots.get(name) {
            return Arc::clone(&slot.current);
        }
        let current = Current::new(Generation::starting());
        inner.slots.insert(
            name.to_owned(),
            Slot {
                current: Arc::clone(&current),
                record: None,
            },
        );
        current
    }

    #[cfg(test)]
    pub(crate) fn has_slot(&self, name: &str) -> bool {
        self.lock().slots.contains_key(name)
    }

    #[cfg(test)]
    pub(crate) fn set_registry_override(&self, path: PathBuf) {
        self.lock().registry_override = Some(path);
    }

    /// Startup rows plus packages adopted after startup. A late row replaces
    /// every startup row of the same name, so a stale `Refused` cannot stay
    /// beside the package that was just admitted.
    pub(crate) fn reports<'a>(
        &self,
        startup: &'a [crate::domain::MountReport],
    ) -> std::borrow::Cow<'a, [crate::domain::MountReport]> {
        let inner = self.lock();
        if inner.reports.is_empty() {
            return std::borrow::Cow::Borrowed(startup);
        }
        let mut reports: Vec<_> = startup
            .iter()
            .filter(|report| !inner.reports.contains_key(&report.name))
            .cloned()
            .collect();
        reports.extend(inner.reports.values().cloned());
        std::borrow::Cow::Owned(reports)
    }

    pub(crate) fn published_dir(&self, name: &str) -> Option<PathBuf> {
        self.adopted(name)
            .filter(|record| record.published)
            .map(|record| record.dir)
    }

    fn registry_override(&self) -> Option<PathBuf> {
        self.lock().registry_override.clone()
    }

    /// True when `path` is under an allowlisted namespace that startup did not
    /// mount and [`Self::publish`] has not opened.
    #[must_use]
    pub fn hides(&self, path: &str, startup: &BTreeSet<String>) -> bool {
        let Some(name) = bundled_name_of_path(path) else {
            return false;
        };
        let namespace = DomainOsManifest::declared_namespace(name);
        if startup.contains(&namespace) {
            return false;
        }
        !self.lock().published.contains(&namespace)
    }

    #[must_use]
    pub fn visible_namespaces(&self, startup: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = startup.clone();
        out.extend(self.lock().published.iter().cloned());
        out
    }

    /// Open a verified package's pre-bound proxy once its handshake has finished.
    fn publish(&self, name: &str) -> bool {
        let mut inner = self.lock();
        let Some(record) = inner
            .slots
            .get_mut(name)
            .and_then(|slot| slot.record.as_mut())
        else {
            return false;
        };
        if record.disabled {
            return false;
        }
        if record.published {
            return true;
        }
        record.published = true;
        let namespace = DomainOsManifest::declared_namespace(name);
        let surface = module_surface(name, &record.version, &namespace, &record.digest);
        inner.published.insert(namespace);
        inner.surfaces.push(surface);
        true
    }

    #[must_use]
    pub fn surface_named(&self, name: &str) -> Option<ModuleSurface> {
        self.lock()
            .surfaces
            .iter()
            .find(|surface| surface.name == name)
            .cloned()
    }

    #[must_use]
    pub fn surface_for_path(&self, path: &str) -> Option<ModuleSurface> {
        self.lock()
            .surfaces
            .iter()
            .find(|surface| path_in_namespace(path, &surface.namespace))
            .cloned()
    }
}

/// Startup namespaces plus namespaces [`LateBoard::publish`] opened.
/// A hidden bundled path drops `matched`, so an unknown template cannot skip
/// the namespace check.
pub(crate) fn decide_view<'a>(
    board: &LateBoard,
    startup: &BTreeSet<String>,
    path: &str,
    matched: Option<&'a str>,
) -> (Option<&'a str>, BTreeSet<String>) {
    let matched = if board.hides(path, startup) {
        None
    } else {
        matched
    };
    (matched, board.visible_namespaces(startup))
}

/// Nest a proxy for each allowlisted name startup did not already mount.
/// Does not publish those namespaces.
pub(crate) fn nest_unmounted(
    mut app: axum::Router,
    startup: &BTreeSet<String>,
    board: &LateBoard,
) -> axum::Router {
    for name in BUNDLED_NAMES {
        let namespace = DomainOsManifest::declared_namespace(name);
        if startup.contains(&namespace) {
            continue;
        }
        let current = board.ensure_slot(name);
        app = agent24_os_proto::proxy::mount(app, &namespace, current);
    }
    app
}

fn canonical_name(name: &str) -> Option<&'static str> {
    BUNDLED_NAMES
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
}

pub(crate) fn bundled_name_of_path(path: &str) -> Option<&'static str> {
    let rest = path.strip_prefix("/api/v1/")?;
    let name = rest.split('/').next()?;
    if name.is_empty() {
        return None;
    }
    canonical_name(name)
}

fn path_in_namespace(path: &str, namespace: &str) -> bool {
    path.strip_prefix(namespace)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn module_surface(name: &str, version: &str, namespace: &str, digest: &str) -> ModuleSurface {
    ModuleSurface {
        name: name.to_owned(),
        version: version.to_owned(),
        namespace: namespace.to_owned(),
        routes_sha256: crate::capabilities::first_party::body_digest(
            format!("ANY {namespace}\nANY {namespace}/{{*rest}}\n{digest}").as_bytes(),
        ),
    }
}

/// `os.json` for this adopt. `Err` fails closed (missing home, unreadable
/// file, or an unknown disabled name). A missing file is the default, enabled.
pub(crate) fn load_enabled(board: &LateBoard, provided: &[String], name: &str) -> Result<bool, ()> {
    let path = board
        .registry_override()
        .or_else(crate::os_config::config_path);
    let Some(path) = path else {
        return Err(());
    };
    let cfg = crate::os_config::OsConfig::load(&path).map_err(|_| ())?;
    let set: BTreeSet<&str> = provided.iter().map(String::as_str).collect();
    if !cfg.unknown_disabled(&set).is_empty() {
        return Err(());
    }
    Ok(cfg.is_enabled(name))
}

enum Reply {
    NotFound,
    RegistryInvalid,
    Rejected(String),
    Changed,
    Unavailable,
    Body(Value),
}

fn reply_response(reply: Reply) -> Response {
    match reply {
        Reply::NotFound => error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route"),
        Reply::RegistryInvalid => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "registry_invalid",
            "os.json cannot be applied",
        ),
        Reply::Rejected(message) => {
            error_response(StatusCode::CONFLICT, "package_rejected", &message)
        }
        Reply::Changed => error_response(
            StatusCode::CONFLICT,
            "package_changed",
            "the published package changed; restart the daemon to replace it",
        ),
        Reply::Unavailable => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "package_check_cancelled",
            "the package check did not finish",
        ),
        Reply::Body(value) => (StatusCode::OK, Json(value)).into_response(),
    }
}

fn body_is_empty_object(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed == "{}"
}

fn startup_names(state: &AppState) -> Vec<String> {
    let mut names: Vec<String> = state
        .os_reports
        .iter()
        .map(|report| report.name.clone())
        .collect();
    for name in BUNDLED_NAMES {
        if !names.iter().any(|have| have == name) {
            names.push((*name).to_owned());
        }
    }
    names
}

fn startup_settled(state: &AppState) -> Vec<(String, bool)> {
    state
        .os_reports
        .iter()
        .map(|report| {
            let settled = matches!(
                report.outcome,
                crate::domain::MountOutcome::Mounted
                    | crate::domain::MountOutcome::Disabled
                    | crate::domain::MountOutcome::Degraded(_)
            );
            (report.name.clone(), settled)
        })
        .collect()
}

/// `POST /api/v1/os/{name}/adopt`. ModuleAdmin Elevated, like stop. Empty
/// object body. The directory is only `packages_root/<allowlisted name>`.
pub async fn adopt(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Response {
    if canonical_name(&name).is_none() || name.contains('/') || name.contains("..") {
        return reply_response(Reply::NotFound);
    }
    if !body_is_empty_object(&body) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "unexpected_body",
            "adopt takes an empty body",
        );
    }
    // Held until activation finishes, including after the client disconnects.
    // Dropping it with the request would let stop run against a half-started module.
    let control = state.os_control.clone().lock_owned().await;
    let names = startup_names(&state);
    let registry = load_enabled(&state.late_board, &names, &name);
    let job = AdoptJob {
        packages_root: (*state.packages_root).clone(),
        startup: startup_settled(&state),
        board: Arc::clone(&state.late_board),
        policy: state.os_signature.clone(),
        name: name.clone(),
        registry,
    };
    let reply = match tokio::task::spawn_blocking(move || adopt_job(job)).await {
        Ok(reply) => reply,
        Err(_) => Reply::Unavailable,
    };
    let pending = match &reply {
        Reply::Body(value) => value.get("activation").and_then(Value::as_str) == Some("pending"),
        _ => false,
    };
    if !pending {
        return reply_response(reply);
    }
    let status = match &reply {
        Reply::Body(value) => value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("registered")
            .to_owned(),
        _ => "registered".to_owned(),
    };
    // The client may time out after the process is live and before this
    // handler returns. The task keeps the control lock and finishes the
    // handshake and the catalogue row.
    let task = tokio::spawn(async move {
        let _control = control;
        finish_activation(state, &name, &status).await
    });
    match task.await {
        Ok(response) => response,
        Err(_) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "activation_failed",
            "activation stopped before it could register",
        ),
    }
}

/// Run the mount admission on the pre-nested `Current`, start the process, and
/// only then publish the namespace. A failure leaves the namespace hidden:
/// `module_not_ready` would promise a supervisor that is not running.
#[allow(clippy::too_many_lines)]
async fn finish_activation(state: AppState, name: &str, status: &str) -> Response {
    let (Some(spawn), Some(supervisors), Some(activation)) = (
        state.os_spawn.clone(),
        state.supervisors.clone(),
        state.activation.clone(),
    ) else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "activation_unavailable",
            "this daemon cannot start a package that was installed after startup",
        );
    };
    let Some(adopted) = state.late_board.adopted(name) else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "activation_unavailable",
            "the package was not recorded",
        );
    };
    if adopted.disabled {
        return reply_response(Reply::Body(json!({
            "status": "disabled",
            "activation": "none",
            "version": adopted.version,
            "digest": adopted.digest,
        })));
    }
    if adopted.published {
        return reply_response(Reply::Body(json!({
            "status": "already_registered",
            "activation": "live",
            "version": adopted.version,
            "digest": adopted.digest,
        })));
    }
    let policy = state.os_signature.clone();
    let dir = adopted.dir.clone();
    let digest = adopted.digest.clone();
    let version = adopted.version.clone();
    let expected = name.to_owned();
    let built =
        tokio::task::spawn_blocking(move || load_package(dir, digest, version, expected, policy))
            .await;
    let package = match built {
        Ok(Ok(package)) => package,
        Ok(Err(message)) => return reply_response(Reply::Rejected(message)),
        Err(_) => return reply_response(Reply::Unavailable),
    };
    let memory = match (&state.memory_kv, &state.memory_owner) {
        (Some(kv), Some(owner)) => crate::domain::MemoryLease::open(owner, kv.clone()).await,
        _ => None,
    };
    let host = crate::domain::ProcessHost {
        signature: state.os_signature.clone(),
        callback_dir: spawn.callback_dir.clone(),
        trampoline: spawn.trampoline.clone(),
        timings: spawn.timings,
        supervisors,
        shutdown: state.shutdown.token().clone(),
        activation: Some(Arc::clone(&activation)),
    };
    let deps = crate::domain::CallbackDeps {
        scheduler: state.scheduler.clone(),
        models: state.model_deps.clone(),
        assistant: Some(crate::assistant_callback::AssistantCallbackDeps::from(
            &state,
        )),
        net_audit: Some(state.store.clone()),
    };
    let prior = state.late_board.reports(&state.os_reports);
    let report = crate::domain::admit_late_package(
        &package,
        &state.os_data_root,
        &state.events,
        state.model_inventory.as_ref(),
        memory.as_ref(),
        &host,
        &state.module_approval_broker,
        &deps,
        Some(&state.store),
        adopted.current,
        &prior,
    )
    .await;
    let granted = report.granted.clone();
    let version = report.version.clone();
    let digest = package.digest.clone();
    match report.outcome.clone() {
        crate::domain::MountOutcome::Mounted => {
            // Visible to stop and disable before the handshake. A failure
            // below leaves this row so the supervisor cannot outlive the
            // control plane. The namespace stays hidden until publish.
            remember_report(&state, name, report);
        }
        crate::domain::MountOutcome::Refused(message)
        | crate::domain::MountOutcome::RefusedFor(_, message) => {
            return reply_response(Reply::Rejected(message));
        }
        crate::domain::MountOutcome::Degraded(message) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "activation_failed",
                &message,
            );
        }
        crate::domain::MountOutcome::Disabled => {
            return reply_response(Reply::Body(json!({
                "status": "disabled",
                "activation": "none",
                "version": version,
                "digest": digest,
            })));
        }
    }
    if let Err(err) = activation.ensure(name).await {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "activation_failed",
            &err.to_string(),
        );
    }
    if !state.late_board.publish(name) {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "activation_failed",
            "the package was not published on its current",
        );
    }
    state
        .scheduler
        .installed_owners()
        .record_installed(name.to_owned());
    crate::module_notify::record_activated(
        &state.notify_table,
        package.manifest.name(),
        package.manifest.notifies(),
    );
    state
        .os_signing_teams
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(name.to_owned(), package.signing_team.clone());
    crate::server::publish_mounted_package_tools(&state, &package).await;
    crate::skill_routes::scan_package_skills(&state.store, name, &package.dir).await;
    reply_response(Reply::Body(json!({
        "status": status,
        "activation": "live",
        "version": version,
        "digest": digest,
        "granted": granted,
    })))
}

fn remember_report(state: &AppState, name: &str, report: crate::domain::MountReport) {
    state
        .late_board
        .lock()
        .reports
        .insert(name.to_owned(), report);
}

fn load_package(
    dir: PathBuf,
    digest: String,
    version: String,
    name: String,
    policy: Policy,
) -> Result<crate::domain::Package, String> {
    let yaml = std::fs::read_to_string(dir.join("domain-os.yml")).map_err(|err| err.to_string())?;
    let manifest = DomainOsManifest::from_yaml(&yaml).map_err(|err| err.to_string())?;
    if manifest.name() != name || manifest.version() != version {
        return Err("the manifest no longer matches the adopted package".to_owned());
    }
    let signing_team = crate::server::package_signing_team(&policy, &manifest, &dir);
    Ok(crate::domain::Package {
        manifest,
        dir,
        digest,
        signing_team,
    })
}

struct AdoptJob {
    packages_root: PathBuf,
    startup: Vec<(String, bool)>,
    board: Arc<LateBoard>,
    policy: Policy,
    name: String,
    registry: Result<bool, ()>,
}

fn adopt_job(job: AdoptJob) -> Reply {
    let Some(name) = canonical_name(&job.name) else {
        return Reply::NotFound;
    };
    if job
        .startup
        .iter()
        .any(|(have, settled)| have == name && *settled)
    {
        return Reply::Body(json!({
            "status": "already_mounted",
            "activation": "startup",
        }));
    }
    let enabled = match job.registry {
        Ok(enabled) => enabled,
        Err(()) => return Reply::RegistryInvalid,
    };
    let dir = job.packages_root.join(name);
    let cancel = CancellationToken::new();
    let scan = discovery::scan_one_with_policy(&dir, &cancel, &job.policy);
    if !scan.cancelled.is_empty() {
        return Reply::Unavailable;
    }
    if scan.found.is_empty() && scan.refused.is_empty() {
        return Reply::NotFound;
    }
    if scan.found.is_empty() {
        return Reply::Rejected(scan.refused[0].why.clone());
    }
    if scan.found.len() != 1 {
        return Reply::Rejected("the package directory did not yield one manifest".to_owned());
    }
    let found = &scan.found[0];
    if found.manifest.name() != name {
        return Reply::Rejected(
            "the manifest name does not match the package directory".to_owned(),
        );
    }
    if found.manifest.route_namespace() != DomainOsManifest::declared_namespace(name) {
        return Reply::Rejected(
            "the manifest namespace does not match the package name".to_owned(),
        );
    }
    if let Err(error) = discovery::recheck_with_policy(&dir, &found.digest, &cancel, &job.policy) {
        return match error {
            discovery::RecheckError::Cancelled => Reply::Unavailable,
            discovery::RecheckError::Failed { message, .. } => Reply::Rejected(message),
        };
    }
    commit_found(&job.board, name, found, enabled)
}

fn commit_found(board: &LateBoard, name: &str, found: &Discovered, enabled: bool) -> Reply {
    let mut inner = board.lock();
    let slot = inner.slots.entry(name.to_owned()).or_insert_with(|| Slot {
        current: Current::new(Generation::starting()),
        record: None,
    });
    if let Some(record) = slot.record.as_ref() {
        if record.published && record.digest != found.digest {
            return Reply::Changed;
        }
        if record.published {
            return Reply::Body(json!({
                "status": "already_registered",
                "activation": "live",
                "version": record.version,
                "digest": record.digest,
            }));
        }
    }
    let same = slot
        .record
        .as_ref()
        .is_some_and(|record| record.digest == found.digest && record.disabled != enabled);
    if !same {
        slot.record = Some(Record {
            dir: found.dir.clone(),
            digest: found.digest.clone(),
            version: found.manifest.version().to_owned(),
            disabled: !enabled,
            published: false,
        });
    }
    let Some(record) = slot.record.as_ref() else {
        return Reply::Unavailable;
    };
    if record.disabled {
        return Reply::Body(json!({
            "status": "disabled",
            "activation": "none",
            "version": record.version,
            "digest": record.digest,
        }));
    }
    let status = if same {
        "already_registered"
    } else {
        "registered"
    };
    Reply::Body(json!({
        "status": status,
        "activation": "pending",
        "version": record.version,
        "digest": record.digest,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    use super::*;
    use crate::capabilities::{RouteDecision, decide};

    fn seal_named(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/mod\n"
            ),
        )
        .unwrap();
        agent24_os_packages::test_support::seal_exit_stub(dir, "bin/mod").unwrap();
    }

    fn job(
        root: &Path,
        board: &Arc<LateBoard>,
        name: &str,
        registry: Result<bool, ()>,
        startup: Vec<(String, bool)>,
    ) -> AdoptJob {
        AdoptJob {
            packages_root: root.to_path_buf(),
            startup,
            board: Arc::clone(board),
            policy: agent24_os_packages::test_support::signature_policy(),
            name: name.to_owned(),
            registry,
        }
    }

    fn ok_body(reply: Reply) -> Value {
        match reply {
            Reply::Body(value) => value,
            other => panic!("expected a body, got {}", reply_response(other).status()),
        }
    }

    #[test]
    fn allowlist_rejects_other_names_without_reading_a_path() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("sin90")).unwrap();
        let board = Arc::new(LateBoard::new());
        for name in ["other", "..", "sin90/../other", "email/extra"] {
            let reply = adopt_job(job(root.path(), &board, name, Ok(true), Vec::new()));
            assert_eq!(
                reply_response(reply).status(),
                StatusCode::NOT_FOUND,
                "{name}"
            );
        }
        assert!(!board.has_slot("other"));
        assert!(!board.has_slot(".."));
        assert!(board.visible_namespaces(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn missing_allowlisted_directory_is_not_found_and_not_pending() {
        let root = tempfile::tempdir().unwrap();
        let board = Arc::new(LateBoard::new());
        let reply = adopt_job(job(root.path(), &board, "email", Ok(true), Vec::new()));
        assert_eq!(reply_response(reply).status(), StatusCode::NOT_FOUND);
        assert!(board.visible_namespaces(&BTreeSet::new()).is_empty());
        assert!(board.hides("/api/v1/email", &BTreeSet::new()));
    }

    #[test]
    fn startup_mounted_name_is_already_mounted_and_not_slotted_again() {
        let root = tempfile::tempdir().unwrap();
        let board = Arc::new(LateBoard::new());
        let value = ok_body(adopt_job(job(
            root.path(),
            &board,
            "sin90",
            Ok(true),
            vec![("sin90".to_owned(), true)],
        )));
        assert_eq!(value["status"], "already_mounted");
        assert!(!board.has_slot("sin90"));
    }

    #[test]
    fn nest_skips_a_namespace_startup_already_mounted() {
        let board = LateBoard::new();
        let startup = BTreeSet::from([DomainOsManifest::declared_namespace("sin90")]);
        let _app = nest_unmounted(Router::new(), &startup, &board);
        assert!(!board.has_slot("sin90"));
        assert!(board.has_slot("documents"));
        assert!(board.has_slot("email"));
        assert!(board.has_slot("forms"));
    }

    #[test]
    fn unsealed_package_does_not_register_or_publish() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("sin90");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("domain-os.yml"), "name: sin90\n").unwrap();
        let board = Arc::new(LateBoard::new());
        let reply = adopt_job(job(root.path(), &board, "sin90", Ok(true), Vec::new()));
        assert_eq!(reply_response(reply).status(), StatusCode::CONFLICT);
        assert!(board.visible_namespaces(&BTreeSet::new()).is_empty());
        assert!(!board.publish("sin90"));
        assert!(board.hides("/api/v1/sin90/health", &BTreeSet::new()));
    }

    #[test]
    fn tampered_seal_does_not_register() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("documents");
        seal_named(&dir, "documents");
        std::fs::write(dir.join("extra.txt"), b"tamper").unwrap();
        let board = Arc::new(LateBoard::new());
        let reply = adopt_job(job(root.path(), &board, "documents", Ok(true), Vec::new()));
        assert_eq!(reply_response(reply).status(), StatusCode::CONFLICT);
        assert!(board.visible_namespaces(&BTreeSet::new()).is_empty());
        assert!(board.hides("/api/v1/documents", &BTreeSet::new()));
    }

    #[test]
    fn disabled_os_json_records_nothing_pending_and_does_not_publish() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("sin90");
        seal_named(&dir, "sin90");
        let registry = root.path().join("os.json");
        std::fs::write(&registry, r#"{"domainOs":{"sin90":{"enabled":false}}}"#).unwrap();
        let board = Arc::new(LateBoard::new());
        board.set_registry_override(registry);
        let provided = BUNDLED_NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        let enabled = load_enabled(&board, &provided, "sin90").unwrap();
        assert!(!enabled);
        let value = ok_body(adopt_job(job(
            root.path(),
            &board,
            "sin90",
            Ok(enabled),
            Vec::new(),
        )));
        assert_eq!(value["status"], "disabled");
        assert!(board.visible_namespaces(&BTreeSet::new()).is_empty());
        assert!(!board.publish("sin90"));
        assert!(board.hides("/api/v1/sin90", &BTreeSet::new()));
    }

    #[test]
    fn unknown_disabled_and_broken_registry_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let board = LateBoard::new();
        let broken = root.path().join("broken.json");
        std::fs::write(&broken, "{").unwrap();
        board.set_registry_override(broken);
        let provided = vec!["sin90".to_owned()];
        assert!(load_enabled(&board, &provided, "sin90").is_err());

        let unknown = root.path().join("os.json");
        std::fs::write(
            &unknown,
            r#"{"domainOs":{"not-a-module":{"enabled":false}}}"#,
        )
        .unwrap();
        board.set_registry_override(unknown);
        let names = BUNDLED_NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        assert!(load_enabled(&board, &names, "sin90").is_err());

        let missing = root.path().join("missing.json");
        board.set_registry_override(missing);
        assert!(load_enabled(&board, &names, "forms").unwrap());
    }

    #[test]
    fn second_adopt_of_the_same_digest_is_idempotent_and_a_published_change_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("forms");
        seal_named(&dir, "forms");
        let board = Arc::new(LateBoard::new());
        board.ensure_slot("forms");
        let first = ok_body(adopt_job(job(
            root.path(),
            &board,
            "forms",
            Ok(true),
            Vec::new(),
        )));
        assert_eq!(first["status"], "registered");
        assert_eq!(first["activation"], "pending");
        let again = ok_body(adopt_job(job(
            root.path(),
            &board,
            "forms",
            Ok(true),
            Vec::new(),
        )));
        assert_eq!(again["status"], "already_registered");
        let current = board.adopted("forms").unwrap().current;
        assert!(board.hides("/api/v1/forms/x", &BTreeSet::new()));
        assert!(board.publish("forms"));
        assert!(Arc::ptr_eq(
            &current,
            &board.adopted("forms").unwrap().current
        ));
        assert!(!board.hides("/api/v1/forms/x", &BTreeSet::new()));
        let live = ok_body(adopt_job(job(
            root.path(),
            &board,
            "forms",
            Ok(true),
            Vec::new(),
        )));
        assert_eq!(live["status"], "already_registered");
        assert_eq!(live["activation"], "live");

        agent24_os_packages::test_support::make_writable(&dir.join("domain-os.yml")).unwrap();
        let text = std::fs::read_to_string(dir.join("domain-os.yml"))
            .unwrap()
            .replace("0.1.0", "0.1.1");
        std::fs::write(dir.join("domain-os.yml"), text).unwrap();
        agent24_os_packages::test_support::seal(&dir, &["bin/mod"]).unwrap();
        let changed = adopt_job(job(root.path(), &board, "forms", Ok(true), Vec::new()));
        assert!(matches!(changed, Reply::Changed));
        assert!(!board.hides("/api/v1/forms", &BTreeSet::new()));
    }

    #[test]
    fn adopt_does_not_make_decide_treat_the_path_as_a_module_until_publish() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("sin90");
        seal_named(&dir, "sin90");
        let board = Arc::new(LateBoard::new());
        board.ensure_slot("sin90");
        let _ = adopt_job(job(root.path(), &board, "sin90", Ok(true), Vec::new()));
        let startup = BTreeSet::new();
        let matched = "/api/v1/sin90/{*rest}";
        let (seen, namespaces) =
            decide_view(&board, &startup, "/api/v1/sin90/health", Some(matched));
        assert!(seen.is_none());
        assert!(matches!(
            decide(
                &axum::http::Method::GET,
                seen,
                "/api/v1/sin90/health",
                &namespaces
            ),
            RouteDecision::UnknownPath
        ));
        assert!(board.publish("sin90"));
        let (seen, namespaces) =
            decide_view(&board, &startup, "/api/v1/sin90/health", Some(matched));
        assert_eq!(seen, Some(matched));
        assert!(matches!(
            decide(
                &axum::http::Method::GET,
                seen,
                "/api/v1/sin90/health",
                &namespaces
            ),
            RouteDecision::Module { .. }
        ));
        let surface = board.surface_named("sin90").unwrap();
        assert_eq!(surface.namespace, "/api/v1/sin90");
        assert_eq!(surface.routes_sha256.len(), 64);
    }

    fn write_serving_package(packages: &Path, name: &str) {
        write_serving_package_gated(packages, name, None);
    }

    fn shell_trampoline(tmp: &Path) -> agent24_os_proto::launch::Trampoline {
        use std::os::unix::fs::PermissionsExt;
        let program = tmp.join("trampoline.sh");
        std::fs::write(
            &program,
            "#!/bin/sh\nwhile [ \"$1\" != \"--a24-exec-module\" ]; do shift; done\nshift\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        agent24_os_proto::launch::Trampoline {
            program,
            args: Vec::new(),
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, value)
    }

    /// The daemon is already serving. Sin90 is installed after that, adopted,
    /// and the first authorized GET is the module's own response. Documents
    /// uses this same adopt path. No restart, and the namespace is not
    /// called by the test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_running_daemon_serves_a_package_installed_after_startup() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        std::fs::create_dir_all(&packages).unwrap();
        let mut state = crate::server::tests::state().await;
        let shutdown = state.shutdown.token().clone();
        let activation = crate::component_activation::ComponentActivation::new(shutdown.clone());
        let supervisors = Arc::new(crate::domain::Supervisors::default());
        state.activation = Some(Arc::clone(&activation));
        state.supervisors = Some(Arc::clone(&supervisors));
        state.packages_root = Arc::new(packages.clone());
        state.os_data_root = Arc::new(tmp.path().join("os"));
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        state.os_spawn = Some(Arc::new(crate::domain::OsSpawn {
            callback_dir: Arc::new(
                agent24_os_proto::endpoint::CallbackDir::create(tmp.path()).unwrap(),
            ),
            trampoline: shell_trampoline(tmp.path()),
            timings: agent24_os_proto::supervisor::Timings {
                stop_grace: std::time::Duration::from_secs(1),
                ..agent24_os_proto::supervisor::Timings::default()
            },
        }));
        state.module_namespaces = Arc::new(BTreeSet::new());
        let board = Arc::clone(&state.late_board);
        let modules = nest_unmounted(Router::new(), &state.module_namespaces, &board);
        let app = crate::server::build_router_with_modules(state, modules);

        let (missing_status, missing) =
            call(&app, "GET", "/api/v1/sin90/hi", Some("testtoken"), "").await;
        assert_eq!(missing_status, StatusCode::NOT_FOUND);
        assert_eq!(missing["error"]["code"], "not_found");
        let (anon_status, _) = call(&app, "GET", "/api/v1/sin90/hi", None, "").await;
        assert_eq!(anon_status, StatusCode::UNAUTHORIZED);

        write_serving_package(&packages, "sin90");
        let (adopt_status, adopt_body) = call(
            &app,
            "POST",
            "/api/v1/os/sin90/adopt",
            Some("testtoken"),
            "{}",
        )
        .await;
        assert_eq!(adopt_status, StatusCode::OK, "{adopt_body}");
        assert_eq!(adopt_body["status"], "registered");
        assert_eq!(adopt_body["activation"], "live");
        assert_eq!(adopt_body["granted"], serde_json::json!([]));
        assert!(activation.knows("sin90"));
        assert!(!board.hides("/api/v1/sin90/hi", &BTreeSet::new()));

        let (got_status, _) = call(&app, "GET", "/api/v1/sin90/hi", Some("testtoken"), "").await;
        assert_eq!(got_status, StatusCode::OK);
        let raw = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/sin90/hi")
                    .header("authorization", "Bearer testtoken")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(raw.status(), StatusCode::OK);
        let text = axum::body::to_bytes(raw.into_body(), 1024).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&text), "hello from sin90");

        let (again_status, again) = call(
            &app,
            "POST",
            "/api/v1/os/sin90/adopt",
            Some("testtoken"),
            "{}",
        )
        .await;
        assert_eq!(again_status, StatusCode::OK, "{again}");
        assert_eq!(again["status"], "already_registered");
        assert_eq!(again["activation"], "live");

        for supervised in supervisors.close().running {
            supervised.handle.stop().await.expect("a clean stop");
        }
    }

    fn sample_report(
        name: &str,
        outcome: crate::domain::MountOutcome,
    ) -> crate::domain::MountReport {
        crate::domain::MountReport {
            name: name.to_owned(),
            namespace: format!("/api/v1/{name}"),
            version: "0.0.1".to_owned(),
            enabled_at_start: Some(true),
            outcome,
            granted: Vec::new(),
            resources: crate::domain::ResourceStatus::NotChecked,
            d9: None,
        }
    }

    #[test]
    fn a_late_report_replaces_every_startup_report_of_the_same_name() {
        let board = LateBoard::new();
        let startup = vec![
            sample_report(
                "documents",
                crate::domain::MountOutcome::Refused("uninstalled".to_owned()),
            ),
            sample_report(
                "documents",
                crate::domain::MountOutcome::RefusedFor(
                    crate::domain::RefusalReason::ReservedComponentName,
                    "squatter".to_owned(),
                ),
            ),
            sample_report("sin90", crate::domain::MountOutcome::Mounted),
        ];
        board.lock().reports.insert(
            "documents".to_owned(),
            sample_report("documents", crate::domain::MountOutcome::Mounted),
        );
        let merged = board.reports(&startup);
        let documents: Vec<_> = merged.iter().filter(|r| r.name == "documents").collect();
        assert_eq!(documents.len(), 1);
        assert!(matches!(
            documents[0].outcome,
            crate::domain::MountOutcome::Mounted
        ));
        assert_eq!(merged.iter().filter(|r| r.name == "sin90").count(), 1);
        let alone = board.reports(&[]);
        assert_eq!(alone.len(), 1);
    }

    async fn running_daemon(
        tmp: &Path,
        reports: Vec<crate::domain::MountReport>,
        timings: agent24_os_proto::supervisor::Timings,
    ) -> (Router, Arc<LateBoard>, Arc<crate::domain::Supervisors>) {
        let packages = tmp.join("packages");
        std::fs::create_dir_all(&packages).unwrap();
        let mut state = crate::server::tests::state().await;
        let shutdown = state.shutdown.token().clone();
        let activation = crate::component_activation::ComponentActivation::new(shutdown);
        let supervisors = Arc::new(crate::domain::Supervisors::default());
        state.activation = Some(activation);
        state.supervisors = Some(Arc::clone(&supervisors));
        state.packages_root = Arc::new(packages);
        state.os_data_root = Arc::new(tmp.join("os"));
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        state.os_spawn = Some(Arc::new(crate::domain::OsSpawn {
            callback_dir: Arc::new(agent24_os_proto::endpoint::CallbackDir::create(tmp).unwrap()),
            trampoline: shell_trampoline(tmp),
            timings,
        }));
        state.os_reports = Arc::new(reports);
        state.module_namespaces = Arc::new(BTreeSet::new());
        let registry = tmp.join("os.json");
        std::fs::write(
            &registry,
            r#"{"domainOs":{"sin90":{"enabled":true},"documents":{"enabled":true},"email":{"enabled":true},"forms":{"enabled":true}}}"#,
        )
        .unwrap();
        state.late_board.set_registry_override(registry);
        let board = Arc::clone(&state.late_board);
        let modules = nest_unmounted(Router::new(), &state.module_namespaces, &board);
        let app = crate::server::build_router_with_modules(state, modules);
        (app, board, supervisors)
    }

    async fn stop_running(supervisors: &crate::domain::Supervisors) {
        for supervised in supervisors.close().running {
            supervised.handle.stop().await.expect("a clean stop");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_adopt_scans_skills_only_after_successful_activation() {
        for live in [false, true] {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let (app, _, supervisors) = running_daemon(
                tmp.path(),
                vec![],
                agent24_os_proto::supervisor::Timings {
                    startup: std::time::Duration::from_secs(if live { 10 } else { 1 }),
                    stop_grace: std::time::Duration::from_secs(1),
                    ..Default::default()
                },
            )
            .await;
            let packages = tmp.path().join("packages");
            let dir = packages.join("sin90");
            crate::skill_routes::module_skills::write_skill(&dir, "pkg-note", "hello");
            if live {
                write_serving_package(&packages, "sin90");
            } else {
                seal_named(&dir, "sin90");
            }
            let token = Some("testtoken");
            let (status, body) = call(&app, "POST", "/api/v1/os/sin90/adopt", token, "{}").await;
            let (list_status, list) = call(&app, "GET", "/api/v1/skills", token, "").await;
            stop_running(&supervisors).await;
            if live {
                assert_eq!(status, StatusCode::OK, "{body}");
                assert_eq!(body["activation"], "live");
            } else {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
                assert_eq!(body["error"]["code"], "activation_failed");
            }
            assert_eq!(list_status, StatusCode::OK, "{list}");
            let scanned = list["skills"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["skill_id"] == "pkg-note" && row["origin"] == "module");
            assert_eq!(scanned, live, "{list}");
        }
    }

    /// The process starts, then the client is gone. Releasing the handshake
    /// still publishes the namespace: registration is not tied to the request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_adopt_still_finishes_the_handshake_and_registers() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let (app, board, supervisors) = running_daemon(
            tmp.path(),
            Vec::new(),
            agent24_os_proto::supervisor::Timings::default(),
        )
        .await;
        let gate = tmp.path().join("gate");
        let release = tmp.path().join("release");
        write_serving_package_gated(
            &tmp.path().join("packages"),
            "sin90",
            Some((&gate, &release)),
        );
        let app_for_call = app.clone();
        let request = tokio::spawn(async move {
            call(
                &app_for_call,
                "POST",
                "/api/v1/os/sin90/adopt",
                Some("testtoken"),
                "{}",
            )
            .await
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while !gate.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the module never reached the handshake"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        request.abort();
        let _ = request.await;
        std::fs::write(&release, b"go").unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while board.hides("/api/v1/sin90/hi", &BTreeSet::new()) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "dropping the client left the namespace hidden"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let (status, _) = call(&app, "GET", "/api/v1/sin90/hi", Some("testtoken"), "").await;
        assert_eq!(status, StatusCode::OK);
        let (stop_status, stop_body) = call(
            &app,
            "POST",
            "/api/v1/os/sin90/stop",
            Some("testtoken"),
            "{}",
        )
        .await;
        assert_ne!(stop_status, StatusCode::NOT_FOUND, "{stop_body}");
        stop_running(&supervisors).await;
    }

    /// Admission succeeded and the process failed its handshake. Stop still
    /// finds the module, and the stale startup refusal is gone. The namespace
    /// stays hidden.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_activation_stays_stoppable_and_replaces_the_startup_report() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let startup = vec![sample_report(
            "sin90",
            crate::domain::MountOutcome::Refused("offline uninstall".to_owned()),
        )];
        let (app, board, supervisors) = running_daemon(
            tmp.path(),
            startup.clone(),
            agent24_os_proto::supervisor::Timings {
                startup: std::time::Duration::from_millis(200),
                stop_grace: std::time::Duration::from_millis(200),
                backoff_base: std::time::Duration::from_millis(20),
                ..agent24_os_proto::supervisor::Timings::default()
            },
        )
        .await;
        seal_named(&tmp.path().join("packages").join("sin90"), "sin90");
        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/os/sin90/adopt",
            Some("testtoken"),
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"]["code"], "activation_failed");
        let merged = board.reports(&startup);
        let named: Vec<_> = merged
            .iter()
            .filter(|report| report.name == "sin90")
            .collect();
        assert_eq!(named.len(), 1);
        assert!(matches!(
            named[0].outcome,
            crate::domain::MountOutcome::Mounted
        ));
        assert!(board.hides("/api/v1/sin90/hi", &BTreeSet::new()));
        let (stop_status, stop_body) = call(
            &app,
            "POST",
            "/api/v1/os/sin90/stop",
            Some("testtoken"),
            "{}",
        )
        .await;
        assert_ne!(stop_status, StatusCode::NOT_FOUND, "{stop_body}");
        assert_ne!(stop_body["error"]["code"], "not_found");
        stop_running(&supervisors).await;
    }

    fn write_serving_package_gated(packages: &Path, name: &str, gate: Option<(&Path, &Path)>) {
        let dir = packages.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/launch\n"
            ),
        )
        .unwrap();
        let prelude = match gate {
            Some((gate, release)) => {
                let gate = serde_json::to_string(&gate.display().to_string()).unwrap();
                let release = serde_json::to_string(&release.display().to_string()).unwrap();
                format!(
                    "open({gate}, 'w').close()\nwhile not os.path.exists({release}):\n    time.sleep(0.02)\n"
                )
            }
            None => String::new(),
        };
        std::fs::write(
            dir.join("mod.py"),
            format!(
                r#"import hashlib, json, os, socket, threading, time
name = {name:?}
{prelude}with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = conn.recv(4096)
            if not chunk:
                break
            head += chunk
        body = ("hello from " + name).encode()
        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {{"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {{
    "protocol_versions": {{"min": 1, "max": 1000}}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
while f.readline():
    pass
"#
            ),
        )
        .unwrap();
        agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
    }
}
