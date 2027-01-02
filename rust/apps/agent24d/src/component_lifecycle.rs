//! `POST /api/v1/components/{id}/install`, `/start` and `/stop` (R-43): the generic
//! lifecycle for components that have a lock with a resident `run` section. The state
//! machine, download, verification and process handling live in
//! `agent24_components::resident`; this file only registers locks and maps HTTP.
//!
//! Which locks are compiled in is the data list [`LOCKS`].
//!
//! When a component runs is the lock's `start` declaration and nothing else
//! (COMPONENT-SPEC-v1 甲.9): [`spawn_after_ready`] starts the `background` ones once the
//! kernel is ready and stops idle `on_demand` ones; `POST .../ensure` starts an
//! `on_demand` one when a shell needs it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent24_components::{
    ResidentComponent, ResidentError, ResidentOptions, ResidentRegistry, ResidentStatus,
    VerifiedLock,
};
use agent24_domain::http::error_response;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::server::AppState;

/// Hidden subcommand `main` dispatches to `agent24_components::run_install_child`.
pub const INSTALL_CHILD_ARG: &str = "__component-install-child";

/// The locks under `locks/` that the generic lifecycle may run, compiled in. This list
/// is data: a component is added by adding its lock file here, and nothing else in the
/// kernel names it. Locks without a resident `run` section do not belong here.
pub(crate) static LOCKS: &[&str] = &[
    include_str!("../../../../locks/ark.lock.json"),
    include_str!("../../../../locks/hyphae.lock.json"),
    include_str!("../../../../locks/idoris.lock.json"),
    include_str!("../../../../locks/open-design.lock.json"),
];

/// Only constants compiled into this binary become runnable (`VerifiedLock`).
fn embedded_locks() -> Vec<VerifiedLock> {
    LOCKS
        .iter()
        .filter_map(|json| {
            VerifiedLock::embedded(json)
                .inspect_err(|e| tracing::error!("embedded component lock rejected: {e}"))
                .ok()
        })
        .collect()
}

/// The largest `stop_grace_ms` of the compiled-in locks (J-21): the shutdown gives the
/// components at least this long before SIGKILL. Zero when none declares one.
pub fn max_stop_grace() -> Duration {
    max_stop_grace_of(&embedded_locks())
}

fn max_stop_grace_of(locks: &[VerifiedLock]) -> Duration {
    locks
        .iter()
        .filter_map(|lock| lock.stop_grace_ms)
        .max()
        .map_or(Duration::ZERO, Duration::from_millis)
}

/// The embedded locks on a platform none of them has an asset for.
#[cfg(test)]
pub(crate) fn registry_without_assets() -> ResidentRegistry {
    registry_on("none", "/nonexistent/components".into())
}

/// The embedded locks on `platform`, nothing installed under `root`. Nothing is
/// started: `/usr/bin/false` stands in for the install child.
#[cfg(test)]
pub(crate) fn registry_on(platform: &str, root: std::path::PathBuf) -> ResidentRegistry {
    ResidentRegistry::new(
        embedded_locks(),
        &ResidentOptions {
            root,
            child_program: "/usr/bin/false".into(),
            child_args: Vec::new(),
            platform: platform.into(),
            verifier: Arc::new(agent24_components::sign::Unsigned),
            ready_timeout: Duration::from_secs(1),
        },
    )
}

/// The directory under `Contents/Resources` that holds the archives shipped with the
/// app (COMPONENT-SPEC-v1 甲.5, J-18), one per lock asset, named
/// `<sha256>-<asset name>` ([`agent24_components::bundled_archive_name`]).
pub const BUNDLED_COMPONENTS_DIR: &str = "components";

/// Where the archives shipped with the app are. Running from the app, beside this
/// daemon (`Resources/backend/` → `Resources/components`), the way the bundled domain
/// packages are found. The service-mode copy at `<data dir>/bin/agent24d` has no app
/// beside it: there the desktop's `AGENT24_BUNDLED_COMPONENTS`, which `agent24 service
/// install` writes into the LaunchAgent, names it.
pub fn bundled_components_dir() -> Option<std::path::PathBuf> {
    bundled_components_dir_from(
        crate::late_adopt::installer_resources_dir(),
        std::env::var_os("AGENT24_BUNDLED_COMPONENTS"),
    )
}

/// Pure form of [`bundled_components_dir`]. Only an existing directory is returned; an
/// environment value must be an absolute path.
fn bundled_components_dir_from(
    resources: Option<std::path::PathBuf>,
    env: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    resources
        .map(|dir| dir.join(BUNDLED_COMPONENTS_DIR))
        .filter(|dir| dir.is_dir())
        .or_else(|| {
            env.map(std::path::PathBuf::from)
                .filter(|dir| dir.is_absolute() && dir.is_dir())
        })
}

/// Returns the current platform in the lock's `<os>-<arch>` key format
/// (`darwin-arm64`, `linux-x64`, ...).
pub fn current_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

pub fn registry(state_dir: &Path) -> ResidentRegistry {
    let locks = embedded_locks();
    let Ok(child_program) = std::env::current_exe() else {
        tracing::error!("generic components are unavailable: no path to this executable");
        return ResidentRegistry::default();
    };
    let verifier: agent24_components::resident::SharedVerifier = if cfg!(target_os = "macos") {
        Arc::new(agent24_components::sign::Codesign)
    } else {
        Arc::new(agent24_components::sign::Unsigned)
    };
    let options = ResidentOptions {
        root: state_dir.join("components"),
        child_program,
        child_args: vec![INSTALL_CHILD_ARG.to_owned()],
        platform: current_platform(),
        verifier,
        ready_timeout: Duration::from_secs(60),
    };
    ResidentRegistry::with_bundled_dir(locks, &options, bundled_components_dir())
}

/// What the presence dialog shows for an elevated lifecycle call. The id is only
/// shown when it has the shape of a lock id; an unknown one is a 404 at the route.
pub(crate) fn elevation_summary(template: &str, path: &str) -> Option<String> {
    let (id, action) = path.strip_prefix("/api/v1/components/")?.split_once('/')?;
    if !(1..=32).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(match (template, action) {
        ("/api/v1/components/{id}/install", "install") => {
            format!("download, verify and set up the pinned {id} component")
        }
        ("/api/v1/components/{id}/start", "start") => format!("start the {id} component"),
        ("/api/v1/components/{id}/stop", "stop") => format!("stop the {id} component"),
        _ => return None,
    })
}

fn respond(result: Result<ResidentStatus, ResidentError>) -> Response {
    let (status, code, error) = match result {
        Ok(status) => return Json(status).into_response(),
        Err(e @ ResidentError::InvalidState(_)) => {
            (StatusCode::CONFLICT, "component_invalid_state", e)
        }
        Err(e @ ResidentError::NoContent) => (
            StatusCode::CONFLICT,
            agent24_components::resident::NO_CONTENT,
            e,
        ),
        Err(e @ ResidentError::Download(_)) => {
            (StatusCode::BAD_GATEWAY, "component_download_failed", e)
        }
        Err(e @ ResidentError::Install(_)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "component_install_failed",
            e,
        ),
        Err(e @ ResidentError::ShuttingDown) => {
            (StatusCode::SERVICE_UNAVAILABLE, "shutting_down", e)
        }
        // The fixed reason (`service_mismatch`, `contract_mismatch`) is the code.
        Err(e @ ResidentError::Contract(code)) => (StatusCode::INTERNAL_SERVER_ERROR, code, e),
        Err(e @ (ResidentError::Start(_) | ResidentError::Stop)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            if matches!(e, ResidentError::Stop) {
                "component_stop_failed"
            } else {
                "component_start_failed"
            },
            e,
        ),
    };
    error_response(status, code, &error.to_string())
}

enum Action {
    Start,
    Stop,
}

async fn run(state: &AppState, id: &str, action: Action) -> Response {
    let Some(component): Option<Arc<ResidentComponent>> =
        state.resident_components.get(id).cloned()
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "No component with a resident lock has this id",
        );
    };
    respond(match action {
        Action::Start => component.start().await,
        Action::Stop => component.stop().await,
    })
}

/// After the ready line, and awaited by nothing: start what declares
/// `start: background`, and from now on stop `on_demand` components nobody uses.
/// `serve` calls it once.
pub fn spawn_after_ready(
    registry: &Arc<ResidentRegistry>,
    cancel: tokio_util::sync::CancellationToken,
) {
    if cancel.is_cancelled() {
        return;
    }
    drop(registry.start_background());
    drop(registry.spawn_idle_monitor(cancel));
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct EnsureBody {
    /// A lease this caller already holds: renew it instead of taking a new one.
    lease: Option<String>,
    /// Give `lease` back. Starts nothing.
    #[serde(default)]
    release: bool,
}

/// `POST /api/v1/components/{id}/ensure`: returns at once with `not_installed`,
/// `starting` or `ready`. Never installs and never waits for the component.
pub async fn ensure(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Some(component) = state.resident_components.get(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "No component with a resident lock has this id",
        );
    };
    let invalid =
        |message: &str| error_response(StatusCode::BAD_REQUEST, "invalid_request", message);
    let body: EnsureBody = if body.is_empty() {
        EnsureBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(e) => return invalid(&format!("invalid body: {e}")),
        }
    };
    if body
        .lease
        .as_deref()
        .is_some_and(|lease| !agent24_components::resident::lease_id_ok(lease))
    {
        return invalid("invalid lease");
    }
    if body.release {
        return match body.lease.as_deref() {
            Some(lease) => Json(component.release_lease(lease)).into_response(),
            None => invalid("release needs a lease"),
        };
    }
    match component.ensure(body.lease.as_deref()) {
        Ok(ensured) => Json(ensured).into_response(),
        Err(e) => respond(Err(e)),
    }
}

/// `POST /api/v1/components/{id}/install`: starts the install in the background and
/// answers at once, 202 with `installing` (and progress); 200 with the current state
/// when the component is already installed. Follow it in `GET /api/v1/components`.
pub async fn install(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(component) = state.resident_components.get(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "No component with a resident lock has this id",
        );
    };
    match component.begin_install() {
        Ok(status) if status.state == agent24_components::ComponentState::Installing => {
            (StatusCode::ACCEPTED, Json(status)).into_response()
        }
        result => respond(result),
    }
}

pub async fn start(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    run(&state, &id, Action::Start).await
}

pub async fn stop(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    run(&state, &id, Action::Stop).await
}

#[cfg(test)]
mod ensure_tests;
#[cfg(test)]
mod install_cli_run;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::capabilities::{AssuranceLevel, Operation, required_operation};
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    fn fixture_registry(dir: &Path) -> ResidentRegistry {
        let mut value: serde_json::Value =
            serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
        value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
        ResidentRegistry::new(
            vec![VerifiedLock::for_test(
                agent24_components::ComponentLock::parse(&value.to_string()).unwrap(),
            )],
            &ResidentOptions {
                root: dir.join("components"),
                child_program: "/usr/bin/false".into(),
                child_args: Vec::new(),
                platform: "darwin-arm64".into(),
                verifier: Arc::new(agent24_components::sign::Unsigned),
                ready_timeout: Duration::from_secs(1),
            },
        )
    }

    /// Every lock in the data list is registered by the one generic path: runnable
    /// where it has an asset for the platform, listed as unsupported where it has none.
    #[test]
    fn every_embedded_lock_is_registered_by_the_generic_lifecycle() {
        assert!(!LOCKS.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let platform = current_platform();
        for json in LOCKS {
            let lock = VerifiedLock::embedded(json).unwrap();
            assert!(lock.run.is_some(), "{} has no run section", lock.id);
            let supported = lock.asset_for(&platform).is_some();
            assert_eq!(registry.get(&lock.id).is_some(), supported, "{}", lock.id);
            assert_eq!(
                registry.unsupported().any(|id| id == lock.id),
                !supported,
                "{}",
                lock.id
            );
            if let Some(component) = registry.get(&lock.id) {
                assert_eq!(component.lock().version, lock.version);
                assert_eq!(
                    component.content_status().is_some(),
                    !lock.content.is_empty()
                );
            }
        }
        // Control: a registry given nothing has nothing.
        assert_eq!(ResidentRegistry::default().iter().count(), 0);
    }

    /// Reverse control for the list: the same registry code with a lock that has no
    /// asset for the platform, and a start that the lock's content rule refuses.
    #[tokio::test]
    async fn an_unsupported_platform_and_a_start_without_content_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut value: serde_json::Value =
            serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
        value["run"] = serde_json::json!({
            "form": "resident", "args": ["{content_files}"], "ready_http_path": "/"
        });
        value["content"] = serde_json::json!([{
            "id": "item-1", "file": "item-1.bin", "url": "https://example.invalid/item-1.bin",
            "bytes": 4, "sha256": "0".repeat(64), "default": true,
            "name": { "zh": "a", "en": "a", "th": "a" },
            "summary": { "zh": "a", "en": "a", "th": "a" }
        }]);
        let lock = || {
            VerifiedLock::for_test(
                agent24_components::ComponentLock::parse(&value.to_string()).unwrap(),
            )
        };
        let options = |platform: &str| ResidentOptions {
            root: dir.path().join("components"),
            child_program: "/usr/bin/false".into(),
            child_args: Vec::new(),
            platform: platform.into(),
            verifier: Arc::new(agent24_components::sign::Unsigned),
            ready_timeout: Duration::from_secs(1),
        };
        let mut state = crate::server::tests::state().await;
        state.resident_components =
            Arc::new(ResidentRegistry::new(vec![lock()], &options("linux-x64")));
        let listed = crate::component_routes::host_components_json(&state).await;
        let row = listed["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "demo")
            .unwrap();
        assert_eq!(
            (
                row["state"].as_str(),
                row["reason"].as_str(),
                row["form"].as_str()
            ),
            (
                Some("absent"),
                Some("platform_unsupported"),
                Some("resident")
            )
        );

        std::fs::create_dir_all(dir.path().join("components/demo/releases/1.2.3")).unwrap();
        let registry = ResidentRegistry::new(vec![lock()], &options("darwin-arm64"));
        let demo = registry.get("demo").unwrap();
        let response = respond(demo.start().await);
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body.to_string().contains("no_content"), "{body}");
    }

    /// Open Design comes from its lock by the same path as Ark (OD-4a). Where the lock
    /// has an asset it is registered, `on_demand`, absent until installed, and `ensure`
    /// answers `not_installed` without downloading anything. Everywhere else its row is
    /// `platform_unsupported` and there is nothing to install or ensure.
    #[tokio::test]
    async fn open_design_is_listed_from_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let options = |platform: &str| ResidentOptions {
            root: dir.path().join("components"),
            child_program: "/usr/bin/false".into(),
            child_args: Vec::new(),
            platform: platform.into(),
            verifier: Arc::new(agent24_components::sign::Unsigned),
            ready_timeout: Duration::from_secs(1),
        };
        let row_of = |listed: &serde_json::Value| {
            listed["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == "open-design")
                .cloned()
                .unwrap()
        };
        let mut state = crate::server::tests::state().await;
        state.resident_components = Arc::new(ResidentRegistry::new(
            embedded_locks(),
            &options("darwin-arm64"),
        ));
        let od = state.resident_components.get("open-design").unwrap();
        assert_eq!(od.lock().start, agent24_components::lock::Start::OnDemand);
        assert!(od.content_status().is_none());
        let row = row_of(&crate::component_routes::host_components_json(&state).await);
        assert_eq!(
            (
                row["state"].as_str(),
                row["form"].as_str(),
                row["version"].as_str(),
                row["reason"].as_str()
            ),
            (Some("absent"), Some("resident"), Some("v0.26.1"), None),
            "{row}"
        );
        let ensured = serde_json::to_value(od.ensure(None).unwrap()).unwrap();
        assert_eq!(ensured["state"], "not_installed", "{ensured}");
        assert_eq!(ensured["started"], false, "{ensured}");
        assert!(
            !dir.path().join("components/open-design/cache").exists(),
            "ensure downloaded something"
        );

        for platform in ["linux-x64", "linux-arm64", "darwin-x64", "windows-x64"] {
            state.resident_components =
                Arc::new(ResidentRegistry::new(embedded_locks(), &options(platform)));
            assert!(
                state.resident_components.get("open-design").is_none(),
                "{platform}"
            );
            let row = row_of(&crate::component_routes::host_components_json(&state).await);
            assert_eq!(
                (
                    row["state"].as_str(),
                    row["form"].as_str(),
                    row["reason"].as_str()
                ),
                (
                    Some("absent"),
                    Some("resident"),
                    Some("platform_unsupported")
                ),
                "{platform}: {row}"
            );
        }
    }

    /// J-14 at the route: `install` answers at once (202 `installing` with progress);
    /// the list row follows the install and ends `failed` with a fixed reason; a failed
    /// install can be asked for again; an installed component answers 200.
    #[tokio::test]
    async fn install_answers_at_once_and_the_row_follows_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut value: serde_json::Value =
            serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
        value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
        // An address nothing answers: the download fails at once, without a network.
        value["signing"] = serde_json::json!({ "unsigned": "fixture" });
        value["assets"]["darwin-arm64"]["url"] = "https://127.0.0.1:1/demo.tar.gz".into();
        value["assets"]["darwin-arm64"]["bytes"] = 1000.into();
        let registry = || {
            Arc::new(ResidentRegistry::new(
                vec![VerifiedLock::for_test(
                    agent24_components::ComponentLock::parse(&value.to_string()).unwrap(),
                )],
                &ResidentOptions {
                    root: dir.path().join("components"),
                    child_program: "/usr/bin/false".into(),
                    child_args: Vec::new(),
                    platform: "darwin-arm64".into(),
                    verifier: Arc::new(agent24_components::sign::Unsigned),
                    ready_timeout: Duration::from_secs(1),
                },
            ))
        };
        let mut state = crate::server::tests::state().await;
        state.resident_components = registry();
        let app = crate::server::build_router(state.clone());
        let install = || async {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v1/components/demo/install")
                        .header("authorization", format!("Bearer {}", state.token))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            )
        };
        let row_until_done = |state: AppState| async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let listed = crate::component_routes::host_components_json(&state).await;
                let row = listed["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == "demo")
                    .cloned()
                    .unwrap();
                if row["state"] != "installing" {
                    return row;
                }
                assert!(row["progress"]["phase"].is_string(), "{row}");
                assert!(std::time::Instant::now() < deadline, "{row}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        for _attempt in 0..2 {
            let started = std::time::Instant::now();
            let (status, body) = install().await;
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(body["state"], "installing", "{body}");
            assert_eq!(
                body["progress"],
                serde_json::json!({ "phase": "downloading", "total_bytes": 1000 })
            );
            let row = row_until_done(state.clone()).await;
            assert_eq!(
                (row["state"].as_str(), row["reason"].as_str()),
                (Some("failed"), Some("download_failed")),
                "{row}"
            );
            assert!(row.get("progress").is_none(), "{row}");
        }

        // Already installed: nothing starts, 200 with the state.
        std::fs::create_dir_all(dir.path().join("components/demo/releases/1.2.3")).unwrap();
        state.resident_components = registry();
        let app = crate::server::build_router(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/components/demo/install")
                    .header("authorization", format!("Bearer {}", state.token))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["state"], "installed", "{body}");
    }

    /// J-21: the largest grace of the registered locks. iDoris's lock asks for 20 s
    /// (SW-4), more than the environment's 15 s default, so it sets the shutdown's.
    #[test]
    fn the_largest_lock_stop_grace_is_what_the_shutdown_gives() {
        assert_eq!(max_stop_grace(), Duration::from_millis(20_000));
        let lock = |grace: Option<u64>| {
            let mut value: serde_json::Value =
                serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
            if let Some(grace) = grace {
                value["stop_grace_ms"] = grace.into();
            }
            VerifiedLock::for_test(
                agent24_components::ComponentLock::parse(&value.to_string()).unwrap(),
            )
        };
        assert_eq!(
            max_stop_grace_of(&[lock(Some(15_000)), lock(Some(20_000)), lock(None)]),
            Duration::from_millis(20_000)
        );
        assert_eq!(max_stop_grace_of(&[lock(None)]), Duration::ZERO);
        assert_eq!(max_stop_grace_of(&[]), Duration::ZERO);
    }

    #[test]
    fn lifecycle_routes_are_elevated_component_operations() {
        for action in ["install", "start", "stop"] {
            let path = format!("/api/v1/components/{{id}}/{action}");
            assert_eq!(
                required_operation(&Method::POST, &path),
                Some(Operation::ComponentInstall),
                "{path}"
            );
        }
        assert_eq!(
            Operation::ComponentInstall.assurance_level(),
            Some(AssuranceLevel::Elevated)
        );
    }

    #[test]
    fn summaries_name_the_component() {
        assert_eq!(
            elevation_summary(
                "/api/v1/components/{id}/install",
                "/api/v1/components/demo/install"
            )
            .as_deref(),
            Some("download, verify and set up the pinned demo component")
        );
        assert_eq!(
            elevation_summary(
                "/api/v1/components/{id}/stop",
                "/api/v1/components/demo/stop"
            )
            .as_deref(),
            Some("stop the demo component")
        );
        assert!(
            elevation_summary(
                "/api/v1/components/{id}/start",
                "/api/v1/components/Bad Id/start"
            )
            .is_none()
        );
    }

    /// J-18: where the kernel finds the archives shipped with the app. From the app
    /// (`Resources/backend/agent24d`) it is `Resources/components`, as the bundled domain
    /// packages are found beside the daemon. The service-mode copy at
    /// `<data dir>/bin/agent24d` has no app beside it and takes the directory the
    /// LaunchAgent's environment names; without either there is none.
    #[test]
    fn the_bundled_directory_is_found_from_the_app_and_in_service_mode() {
        let dir = tempfile::tempdir().unwrap();
        let resources = dir.path().join("Agent24.app/Contents/Resources");
        let components = resources.join(BUNDLED_COMPONENTS_DIR);
        std::fs::create_dir_all(resources.join("backend")).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        let app_daemon = resources.join("backend/agent24d");
        let service_daemon = dir.path().join("data/bin/agent24d");

        // From the app.
        let from_app = crate::late_adopt::resources_dir_of(&app_daemon);
        assert_eq!(from_app.as_deref(), Some(resources.as_path()));
        assert_eq!(
            bundled_components_dir_from(from_app.clone(), None),
            Some(components.clone())
        );
        // Service mode: no app beside the copy, so only the environment can name it.
        let from_copy = crate::late_adopt::resources_dir_of(&service_daemon);
        assert_eq!(from_copy, None);
        assert_eq!(bundled_components_dir_from(from_copy.clone(), None), None);
        assert_eq!(
            bundled_components_dir_from(from_copy.clone(), Some(components.clone().into())),
            Some(components.clone())
        );
        // A relative or missing directory is no directory.
        for env in ["components", "/nonexistent/components", ""] {
            assert_eq!(
                bundled_components_dir_from(None, Some(env.into())),
                None,
                "{env:?}"
            );
        }
        // An app without the directory falls back to the environment.
        std::fs::remove_dir(&components).unwrap();
        let other = dir.path().join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(
            bundled_components_dir_from(from_app, Some(other.clone().into())),
            Some(other)
        );
    }

    #[test]
    fn start_while_ready_returns_http_conflict() {
        let error = ResidentError::InvalidState(agent24_components::ComponentState::Ready);
        assert_eq!(respond(Err(error)).status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn http_maps_unknown_ids_and_wrong_states_and_lists_the_component() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        state.resident_components = Arc::new(fixture_registry(dir.path()));
        let app = crate::server::build_router(state.clone());
        let post = |path: &str| {
            Request::builder()
                .method("POST")
                .uri(path)
                .header("authorization", format!("Bearer {}", state.token))
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let unknown = app
            .clone()
            .oneshot(post("/api/v1/components/nope/start"))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        // Not installed yet: start and stop are refused by the state machine.
        for action in ["start", "stop"] {
            let refused = app
                .clone()
                .oneshot(post(&format!("/api/v1/components/demo/{action}")))
                .await
                .unwrap();
            assert_eq!(refused.status(), StatusCode::CONFLICT, "{action}");
        }
        let listed = crate::component_routes::host_components_json(&state).await;
        let row = listed["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "demo")
            .unwrap();
        assert_eq!(row["state"], "absent");
        assert_eq!(row["form"], "resident");
        assert_eq!(row["version"], "v1.2.3");
    }
}
