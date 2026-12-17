//! Desktop-selected read-only directories belong to the daemon, outside module data.
use std::path::{Path, PathBuf};
use std::{fs, io};

use agent24_domain::http::error_response;
use agent24_os_proto::sandbox::module_state_dir;
use axum::Json;
use axum::extract::{Path as Module, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::server::AppState;

#[derive(Deserialize, Serialize)]
pub(crate) struct ReadDir {
    dir: PathBuf,
}

fn grants_dir(root: &Path) -> PathBuf {
    let state = module_state_dir(root);
    if state != root {
        state.join("module-grants")
    } else {
        // No valid module name starts with a dot.
        root.join(".module-grants")
    }
}

fn load(root: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    match fs::read(grants_dir(root).join(format!("{name}.json"))) {
        Ok(bytes) => Ok(Some(serde_json::from_slice::<ReadDir>(&bytes)?.dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn validate(root: &Path, dir: &Path) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    let dir = dir.canonicalize().ok()?;
    let state = module_state_dir(root).canonicalize().ok()?;
    if !dir.is_dir()
        || dir.parent().is_none()
        || dir.starts_with(state)
        || dir.to_str()?.chars().any(char::is_control)
    {
        return None;
    }
    Some(dir)
}

pub(crate) fn for_launch(root: &Path, name: &str) -> Option<PathBuf> {
    let saved = load(root, name).ok()??;
    validate(root, &saved).filter(|dir| *dir == saved)
}

fn save(root: &Path, name: &str, grant: &ReadDir) -> io::Result<()> {
    let grants = grants_dir(root);
    fs::create_dir_all(&grants)?;
    let tmp = tempfile::NamedTempFile::new_in(&grants)?;
    serde_json::to_writer(tmp.as_file(), grant)?;
    tmp.persist(grants.join(format!("{name}.json")))?;
    Ok(())
}

fn known(state: &AppState, name: &str) -> bool {
    agent24_domain::is_valid_module_name(name)
        && !state.os_data_root.as_os_str().is_empty()
        && (state.package_dirs.contains_key(name) || state.late_board.published_dir(name).is_some())
}

fn unknown() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        "Unknown out-of-process module",
    )
}

pub(crate) async fn get(State(state): State<AppState>, Module(name): Module<String>) -> Response {
    if !known(&state, &name) {
        return unknown();
    }
    match load(&state.os_data_root, &name) {
        Ok(dir) => Json(serde_json::json!({"dir":dir})).into_response(),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read_failed",
            "Cannot read the module grant",
        ),
    }
}

pub(crate) async fn put(
    State(state): State<AppState>,
    Module(name): Module<String>,
    Json(input): Json<ReadDir>,
) -> Response {
    if !known(&state, &name) {
        return unknown();
    }
    let Some(dir) = validate(&state.os_data_root, &input.dir) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_dir",
            "Select an existing absolute directory outside daemon state, excluding /",
        );
    };
    let Some(supervisors) = &state.supervisors else {
        return unavailable();
    };
    if let Some(activation) = &state.activation
        && activation.ensure(&name).await.is_err()
    {
        return unavailable();
    }
    let _control = state.os_control.lock().await;
    if supervisors
        .running_slot(&name)
        .and_then(|slot| slot.status())
        != Some(agent24_os_proto::supervisor::Status::Running)
    {
        return unavailable();
    }
    save_and_restart(&state.os_data_root, &name, ReadDir { dir }, |dir| {
        supervisors.restart_with_read_dir(&name, dir)
    })
    .await
}

fn unavailable() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "module_not_ready",
        "Cannot restart this module",
    )
}

async fn save_and_restart(
    root: &Path,
    name: &str,
    grant: ReadDir,
    restart: impl FnOnce(PathBuf) -> Option<tokio::sync::oneshot::Receiver<()>>,
) -> Response {
    if save(root, name, &grant).is_err() {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "write_failed",
            "Cannot save the module grant",
        );
    }
    let Some(stopped) = restart(grant.dir.clone()) else {
        return unavailable();
    };
    match tokio::time::timeout(std::time::Duration::from_secs(10), stopped).await {
        Ok(Ok(())) => Json(grant).into_response(),
        _ => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use std::{sync::Arc, time::Duration};
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        token: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> Value {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(if body.is_some() { "PUT" } else { "GET" })
                    .uri("/api/v1/modules/remote/read-dir")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.unwrap_or_default().to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
        assert_eq!(status, expected, "{}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn read_dir_requires_product_host() {
        let app = crate::server::build_router(crate::server::tests::state().await);
        for body in [None, Some(json!({"dir": "/"}))] {
            request(&app, "testtoken", body, StatusCode::FORBIDDEN).await;
        }
    }

    async fn fixture(root: &std::path::Path) -> (crate::server::AppState, String) {
        let (mut state, token, _) = crate::server::tests::capability_state().await;
        state.os_data_root = Arc::new(root.join("os"));
        Arc::make_mut(&mut state.package_dirs)
            .insert("remote".into(), root.join("packages/remote"));
        (state, token)
    }

    #[tokio::test]
    async fn read_dir_rejects_invalid_paths_and_recovers_saved_grants() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state");
        std::fs::create_dir_all(root.join("os")).unwrap();
        let (state, token) = fixture(&root).await;
        let app = crate::server::build_router(state);
        assert_eq!(
            request(&app, &token, None, StatusCode::OK).await,
            json!({"dir":null})
        );
        let file = tmp.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let link = tmp.path().join("alias");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        for dir in [
            "relative".into(),
            tmp.path().join("missing"),
            file,
            "/".into(),
            root.clone(),
            root.join("os"),
            link,
        ] {
            request(
                &app,
                &token,
                Some(json!({"dir":dir})),
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
        assert!(!root.join("module-grants").exists());
        let music = tmp.path().join("music");
        std::fs::create_dir(&music).unwrap();
        let os = root.join("os");
        let grant = super::ReadDir {
            dir: super::validate(&os, &music).unwrap(),
        };
        let expected = json!(grant);
        let response = super::save_and_restart(&os, "remote", grant, |dir| {
            // A replacement must be able to load the new grant at restart time.
            assert_eq!(super::for_launch(&os, "remote"), Some(dir));
            let (ack, stopped) = tokio::sync::oneshot::channel();
            ack.send(()).unwrap();
            Some(stopped)
        })
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
        assert_eq!(super::for_launch(&os, "other"), None);
        assert_eq!(request(&app, &token, None, StatusCode::OK).await, expected);
    }

    #[tokio::test]
    async fn read_dir_put_restarts_the_running_module_and_replaces_the_grant() {
        let tmp = tempfile::Builder::new().prefix("r").tempdir().unwrap();
        let root = tmp.path().join("s");
        std::fs::create_dir(&root).unwrap();
        let running = crate::domain::tests::running_state(&root).await;
        let (mut state, token) = fixture(&root).await;
        let supervisors = running.supervisors.unwrap();
        state.supervisors = Some(supervisors.clone());
        let slot = supervisors.running_slot("remote").unwrap();
        let app = crate::server::build_router(state);
        for name in ["music", "other"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let old = slot.get();
            let expected = json!({"dir":dir.canonicalize().unwrap()});
            assert_eq!(
                request(
                    &app,
                    &token,
                    Some(json!({"dir":dir.join("../").join(name)})),
                    StatusCode::OK
                )
                .await,
                expected
            );
            assert_eq!(request(&app, &token, None, StatusCode::OK).await, expected);
            assert_eq!(
                serde_json::from_slice::<Value>(
                    &std::fs::read(root.join("module-grants/remote.json")).unwrap()
                )
                .unwrap(),
                expected
            );
            let mut status = supervisors.statuses().remove("remote").unwrap();
            tokio::time::timeout(
                Duration::from_secs(15),
                status.wait_for(|s| {
                    *s == agent24_os_proto::supervisor::Status::Running
                        && !Arc::ptr_eq(&old, &slot.get())
                }),
            )
            .await
            .unwrap()
            .unwrap();
        }
        for module in supervisors.close().running {
            module.handle.stop().await.unwrap();
        }
    }
}
