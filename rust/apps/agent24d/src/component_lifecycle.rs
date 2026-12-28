//! `POST /api/v1/components/{id}/install`, `/start` and `/stop` (R-43): the generic
//! lifecycle for components that have a lock with a resident `run` section. The state
//! machine, download, verification and process handling live in
//! `agent24_components::resident`; this file only registers locks and maps HTTP.
//!
//! iDoris and Hyphae keep their own install and start paths and are not listed here.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent24_components::{
    ComponentLock, ResidentComponent, ResidentError, ResidentOptions, ResidentRegistry,
    ResidentStatus,
};
use agent24_domain::http::error_response;
use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::server::AppState;

/// Hidden subcommand `main` dispatches to `agent24_components::run_install_child`.
pub const INSTALL_CHILD_ARG: &str = "__component-install-child";

/// Signed GitHub releases. Ark carries its own upstream lock.
const LOCKS: &[&str] = &[];

pub fn registry(state_dir: &Path) -> ResidentRegistry {
    let locks: Vec<ComponentLock> = LOCKS
        .iter()
        .filter_map(|json| {
            ComponentLock::parse(json)
                .inspect_err(|e| tracing::error!("embedded component lock rejected: {e}"))
                .ok()
        })
        .collect();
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
        platform: agent24_comm::current_platform(),
        verifier,
        ready_timeout: Duration::from_secs(60),
    };
    let mut registry = ResidentRegistry::new(locks, &options);
    if let Err(e) = registry.register_ark(&options) {
        tracing::error!("embedded Ark lock rejected: {e}");
    }
    if let Err(e) = registry.register_open_design(&options) {
        tracing::error!("embedded Open Design lock rejected: {e}");
    }
    registry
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
        Err(e @ (ResidentError::InvalidState(_) | ResidentError::OpenDesignRunningInDesktop)) => {
            (StatusCode::CONFLICT, "component_invalid_state", e)
        }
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
    Install,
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
    // R-46a: a reporting desktop can still launch its own sidecar.
    if id == "open-design"
        && !matches!(action, Action::Stop)
        && !(matches!(action, Action::Start)
            && component.status().state == agent24_components::ComponentState::Ready)
        && state
            .component_reports
            .current(id, std::time::Instant::now())
            .is_some()
    {
        if component.open_design_running_in_desktop() {
            return respond(Err(ResidentError::OpenDesignRunningInDesktop));
        }
        return error_response(
            StatusCode::CONFLICT,
            "component_invalid_state",
            "Open Design is managed by the desktop",
        );
    }
    respond(match action {
        Action::Install => component.install().await,
        Action::Start => component.start().await,
        Action::Stop => component.stop().await,
    })
}

pub async fn install(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    run(&state, &id, Action::Install).await
}

pub async fn start(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    run(&state, &id, Action::Start).await
}

pub async fn stop(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    run(&state, &id, Action::Stop).await
}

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
            vec![ComponentLock::parse(&value.to_string()).unwrap()],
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
    fn production_registry_selects_ark_and_summaries_name_the_component() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let supported = matches!(
            agent24_comm::current_platform().as_str(),
            "darwin-arm64" | "darwin-x64"
        );
        assert_eq!(registry.get("ark").is_some(), supported);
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

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn ark_u6_http_reuses_desktop_runtime_and_zim_in_one_list_entry() {
        use agent24_components::{ComponentState, integrity::set_unix_mode};
        let dir = tempfile::tempdir().unwrap();
        let lock: serde_json::Value = serde_json::from_str(include_str!(
            "../../../crates/agent24-components/ark.lock.json"
        ))
        .unwrap();
        let runtime = dir.path().join("components/ark/runtime");
        let asset = &lock["assets"][agent24_comm::current_platform()];
        let binary = runtime.join(asset["serve_binary"].as_str().unwrap());
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(
            &binary,
            r#"#!/bin/sh
printf '%s' "$3" > loaded-zim
exec python3 - "${2#--port=}" <<'PY'
import http.server, socketserver, sys
# 不用 HTTPServer：它监听前会 socket.getfqdn()，mac CI 上要几十秒。
class Server(socketserver.TCPServer):
    allow_reuse_address = True
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok")
    def log_message(self, *args):
        pass
Server(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY
"#,
        )
        .unwrap();
        set_unix_mode(&binary, 0o755).unwrap();
        std::fs::write(
            runtime.join(".installed.json"),
            serde_json::json!({"sha256":asset["sha256"]}).to_string(),
        )
        .unwrap();
        let pack = &lock["content"][0];
        let library = dir.path().join("components/ark/library");
        std::fs::create_dir(&library).unwrap();
        let zim = library.join(pack["file"].as_str().unwrap());
        std::fs::File::create(&zim)
            .unwrap()
            .set_len(pack["bytes"].as_u64().unwrap())
            .unwrap();
        let mut state = crate::server::tests::state().await;
        state.resident_components = Arc::new(registry(dir.path()));
        assert_eq!(
            state.resident_components.get("ark").unwrap().status().state,
            ComponentState::Installed
        );
        let app = crate::server::build_router(state.clone());
        let post = |action: &str| {
            app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/components/ark/{action}"))
                    .header("authorization", format!("Bearer {}", state.token))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
        };
        assert_eq!(post("install").await.unwrap().status(), StatusCode::OK);
        let start = post("start").await.unwrap();
        let listed = crate::component_routes::host_components_json(&state).await;
        let stop = post("stop").await.unwrap();
        assert_eq!(start.status(), StatusCode::OK);
        assert_eq!(stop.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("components/ark/data/loaded-zim")).unwrap(),
            zim.to_string_lossy()
        );
        let rows: Vec<_> = listed["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["id"] == "ark" || row["reason"] == "duplicate")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["state"], "ready");
        assert_eq!(rows[0]["form"], "resident");
        assert!(rows[0]["detail"]["port"].as_u64().is_some());
    }

    #[tokio::test]
    async fn open_design_registers_idle_and_respects_desktop_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, host, _) = crate::server::tests::capability_state().await;
        state.resident_components = Arc::new(registry(dir.path()));
        let component = state.resident_components.get("open-design").unwrap();
        assert_eq!(
            component.status().state,
            agent24_components::ComponentState::Absent
        );
        let app = crate::server::build_router(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/components/open-design/report")
                    .header("authorization", format!("Bearer {host}"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"state":"ready"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success());
        let listed = crate::component_routes::host_components_json(&state).await;
        let rows: Vec<_> = listed["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["id"] == "open-design" || row["reason"] == "duplicate")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["state"], "ready");
        for action in [Action::Install, Action::Start] {
            assert_eq!(
                run(&state, "open-design", action).await.status(),
                StatusCode::CONFLICT
            );
        }
        assert_eq!(
            component.status().state,
            agent24_components::ComponentState::Absent
        );
    }

    #[tokio::test]
    async fn open_design_live_desktop_group_blocks_start_and_install_without_state_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        state.resident_components =
            Arc::new(ResidentRegistry::with_installed_open_design(dir.path()));
        let component = state.resident_components.get("open-design").unwrap();
        let before = component.status();
        assert_eq!(before.state, agent24_components::ComponentState::Installed);
        let runtime = dir.path().join("creative/open-design/runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let pgid = runtime.join("open-design.pgid");
        let group = rustix::process::getpgrp().as_raw_nonzero().to_string();
        std::fs::write(&pgid, &group).unwrap();
        let app = crate::server::build_router(state.clone());
        for reported in [false, true] {
            if reported {
                let report = crate::component_routes::report(
                    State(state.clone()),
                    UrlPath("open-design".into()),
                    Request::new(axum::body::Body::from(r#"{"state":"ready"}"#)),
                )
                .await;
                assert_eq!(report.status(), StatusCode::NO_CONTENT);
            }
            for action in ["start", "install"] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(format!("/api/v1/components/open-design/{action}"))
                            .header("authorization", format!("Bearer {}", state.token))
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(status, StatusCode::CONFLICT, "{action}: {json}");
                assert_eq!(json["error"]["code"], "component_invalid_state");
                assert_eq!(json["error"]["message"], "Open Design 正由桌面应用运行");
                assert_eq!(component.status(), before);
                assert_eq!(std::fs::read_to_string(&pgid).unwrap(), group);
            }
        }
    }

    #[test]
    fn invalid_state_still_returns_http_conflict() {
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
