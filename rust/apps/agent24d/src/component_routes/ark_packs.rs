//! The pack routes that predate the generic content routes
//! ([`super::content`]). They run on the same engine and keep the old response
//! shape until the desktop has moved over.

use agent24_components::resident::{ContentError, ContentStatus, ResidentComponent};
use agent24_domain::http::error_response;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use std::sync::Arc;

use crate::server::AppState;

#[derive(Serialize)]
struct Text {
    en: String,
    th: String,
    zh: String,
}

#[derive(Serialize)]
struct Row {
    id: String,
    file: String,
    lang: String,
    default: bool,
    title: Text,
    summary: Text,
    bytes: u64,
    installed: bool,
}

#[derive(Serialize)]
struct Transfer {
    pack: String,
    received_bytes: u64,
    total_bytes: u64,
}

#[derive(Serialize)]
struct Failure {
    pack: String,
    message: String,
}

#[derive(Serialize)]
struct Status {
    packs: Vec<Row>,
    needs_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    download: Option<Transfer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<Failure>,
}

/// The generic engine's wording, in the words these routes used before.
fn old_wording(message: &str) -> String {
    if message.contains("content item") {
        message.replacen("content item", "Ark pack", 1)
    } else {
        message.replacen("content", "Ark pack", 1)
    }
}

fn old_shape(status: ContentStatus) -> Status {
    let text = |t: agent24_components::lock::Localized| Text {
        en: t.en,
        th: t.th,
        zh: t.zh,
    };
    Status {
        packs: status
            .items
            .into_iter()
            .map(|item| Row {
                id: item.id,
                file: item.file,
                lang: item.lang.unwrap_or_default(),
                default: item.default,
                title: text(item.name),
                summary: text(item.summary),
                bytes: item.bytes,
                installed: item.installed,
            })
            .collect(),
        needs_restart: status.needs_restart,
        download: status.download.map(|d| Transfer {
            pack: d.item,
            received_bytes: d.received_bytes,
            total_bytes: d.total_bytes,
        }),
        last_error: status.last_error.map(|e| Failure {
            pack: e.item,
            message: old_wording(&e.message),
        }),
    }
}

fn unavailable() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        "Ark is not managed on this platform",
    )
}

fn component(state: &AppState) -> Option<&Arc<ResidentComponent>> {
    state.resident_components.get("ark")
}

pub async fn list(State(state): State<AppState>) -> Response {
    match component(&state).and_then(|c| c.content_status()) {
        Some(status) => Json(old_shape(status)).into_response(),
        None => unavailable(),
    }
}

fn respond(result: Result<ContentStatus, ContentError>, starting: bool) -> Response {
    let (code, kind, error) = match result {
        Ok(status) => {
            let code = if starting && status.download.is_some() {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            return (code, Json(old_shape(status))).into_response();
        }
        Err(e @ (ContentError::UnknownItem(_) | ContentError::NotDeclared)) => {
            (StatusCode::NOT_FOUND, "not_found", e)
        }
        Err(e @ ContentError::Busy) => (StatusCode::CONFLICT, "pack_download_in_progress", e),
        Err(e @ ContentError::ShuttingDown) => {
            (StatusCode::SERVICE_UNAVAILABLE, "shutting_down", e)
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, "pack_storage_failed", e),
    };
    error_response(code, kind, &old_wording(&error.to_string()))
}

pub async fn download(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = component(&state) else {
        return unavailable();
    };
    respond(ark.start_content_download(&pack), true)
}

pub async fn cancel(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = component(&state) else {
        return unavailable();
    };
    respond(ark.cancel_content_download(&pack), false)
}

pub async fn remove(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = component(&state) else {
        return unavailable();
    };
    respond(ark.remove_content(&pack), false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::capabilities::{bridge, first_party::test_peer, unix_now};
    use crate::enroll_api::{BridgeRole, EnrollAuthority};
    use agent24_components::{ResidentOptions, ResidentRegistry, sign::Unsigned};
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use std::{fs, sync::Arc, time::Duration};
    use tower::ServiceExt;

    #[tokio::test]
    async fn ark_pack_routes_use_the_registered_library_without_fetching() {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = ResidentRegistry::default();
        registry
            .register_ark(&ResidentOptions {
                root: dir.path().into(),
                child_program: "/usr/bin/false".into(),
                child_args: vec![],
                platform: "darwin-arm64".into(),
                verifier: Arc::new(Unsigned),
                ready_timeout: Duration::from_secs(1),
            })
            .unwrap();
        let (mut state, host, creative) = crate::server::tests::capability_state().await;
        state.resident_components = Arc::new(registry);
        let issue = |role| {
            let mut peer = test_peer("daemon-test");
            peer.bridge = role;
            state.first_party.as_ref().unwrap().issue(&peer).unwrap()
        };
        let shell = issue(None);
        let acp = issue(Some(BridgeRole::Acp));
        let mcp = issue(Some(BridgeRole::Mcp));
        let store = state.capabilities.as_ref().unwrap();
        let auth = store
            .authenticate_bearer(&shell.secret, unix_now())
            .unwrap();
        let (module, _, _) =
            bridge::issue_wechat_bridge(store, &auth, unix_now(), |_| async { Ok(()) })
                .await
                .unwrap()
                .into_bearer_parts();
        let app = crate::server::build_router(state);
        let call = |token: &str, method: &str, suffix: &str| {
            app.clone().oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/api/v1/components/ark/packs{suffix}"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let list = call(&shell.secret, "GET", "").await.unwrap();
        assert_eq!(list.status(), StatusCode::OK);
        let listed = to_bytes(list.into_body(), 65536).await.unwrap();
        // Byte for byte what these routes answered before they moved onto the
        // generic engine: the old field order, rebuilt here from the lock.
        let lock: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../crates/agent24-components/ark.lock.json"
        ))
        .unwrap();
        let quoted = |v: &serde_json::Value| serde_json::to_string(v).unwrap();
        let texts = |v: &serde_json::Value| {
            format!(
                r#"{{"en":{},"th":{},"zh":{}}}"#,
                quoted(&v["en"]),
                quoted(&v["th"]),
                quoted(&v["zh"])
            )
        };
        let rows: Vec<String> = lock["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                format!(
                    r#"{{"id":{},"file":{},"lang":{},"default":{},"title":{},"summary":{},"bytes":{},"installed":false}}"#,
                    quoted(&p["id"]),
                    quoted(&p["file"]),
                    quoted(&p["lang"]),
                    p["default"],
                    texts(&p["title"]),
                    texts(&p["summary"]),
                    p["bytes"]
                )
            })
            .collect();
        assert_eq!(rows.len(), 8);
        assert_eq!(
            std::str::from_utf8(&listed).unwrap(),
            format!(r#"{{"packs":[{}],"needs_restart":false}}"#, rows.join(","))
        );
        let status: serde_json::Value = serde_json::from_slice(&listed).unwrap();
        let water = status["packs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "water")
            .unwrap();
        assert_eq!(water["title"]["zh"], "净水");
        assert_eq!(water["installed"], false);
        assert!(water.get("url").is_none());
        let library = dir.path().join("ark/library");
        fs::create_dir_all(&library).unwrap();
        let file = library.join(water["file"].as_str().unwrap());
        fs::File::create(&file)
            .unwrap()
            .set_len(water["bytes"].as_u64().unwrap())
            .unwrap();
        for (role, token) in [
            ("acp-bridge", acp.secret.as_str()),
            ("mcp-bridge", mcp.secret.as_str()),
            ("component", module.as_str()),
            ("creative", creative.as_str()),
        ] {
            for (method, suffix) in [
                ("POST", "/water/download"),
                ("POST", "/water/cancel"),
                ("DELETE", "/water"),
            ] {
                let res = call(token, method, suffix).await.unwrap();
                assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role} {suffix}");
                let body: serde_json::Value =
                    serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(body["error"]["code"], "forbidden", "{role} {suffix}");
            }
        }
        for (suffix, expected) in [
            ("/water/download", StatusCode::OK),
            ("/water/cancel", StatusCode::OK),
            ("/nope/download", StatusCode::NOT_FOUND),
        ] {
            let res = call(&shell.secret, "POST", suffix).await.unwrap();
            assert_eq!(res.status(), expected, "{suffix}");
            if expected == StatusCode::NOT_FOUND {
                let body = to_bytes(res.into_body(), 4096).await.unwrap();
                assert_eq!(
                    std::str::from_utf8(&body).unwrap(),
                    r#"{"error":{"code":"not_found","message":"unknown Ark pack: nope"}}"#
                );
            }
        }
        let remove = call(&shell.secret, "DELETE", "/water").await.unwrap();
        assert_eq!(remove.status(), StatusCode::FORBIDDEN);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(remove.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "presence_required");
        assert!(file.exists());
        let removed = call(&host, "DELETE", "/water").await.unwrap();
        assert_eq!(removed.status(), StatusCode::OK);
        assert!(!file.exists());
    }

    /// Every failure keeps the code and the sentence it had before.
    #[tokio::test]
    async fn failures_keep_the_old_codes_and_wording() {
        use std::io;
        for (error, status, code, message) in [
            (
                ContentError::UnknownItem("nope".into()),
                StatusCode::NOT_FOUND,
                "not_found",
                "unknown Ark pack: nope",
            ),
            (
                ContentError::Busy,
                StatusCode::CONFLICT,
                "pack_download_in_progress",
                "another Ark pack download is in progress",
            ),
            (
                ContentError::ShuttingDown,
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "daemon is shutting down",
            ),
            (
                ContentError::Network("request failed"),
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack download failed: request failed",
            ),
            (
                ContentError::Redirect,
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack download requires HTTPS and allows at most 5 redirects",
            ),
            (
                ContentError::IdleTimeout,
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack download received no data for 30 s",
            ),
            (
                ContentError::SizeMismatch,
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack size does not match the lock",
            ),
            (
                ContentError::HashMismatch,
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack does not match the locked SHA-256",
            ),
            (
                ContentError::Io(io::Error::other("no content here")),
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack storage failed: no content here",
            ),
            (
                ContentError::Cancelled,
                StatusCode::INTERNAL_SERVER_ERROR,
                "pack_storage_failed",
                "Ark pack download cancelled",
            ),
        ] {
            let res = respond(Err(error), false);
            assert_eq!(res.status(), status, "{message}");
            let body = to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(
                std::str::from_utf8(&body).unwrap(),
                format!(r#"{{"error":{{"code":"{code}","message":"{message}"}}}}"#)
            );
        }
    }

    #[test]
    fn transfer_and_failure_keep_the_old_field_names() {
        use agent24_components::resident::{ContentDownload, ContentFailure};
        let status = ContentStatus {
            items: vec![],
            needs_restart: true,
            download: Some(ContentDownload {
                item: "water".into(),
                received_bytes: 1,
                total_bytes: 2,
            }),
            last_error: Some(ContentFailure {
                item: "water".into(),
                message: ContentError::SizeMismatch.to_string(),
            }),
        };
        assert_eq!(
            serde_json::to_string(&old_shape(status)).unwrap(),
            r#"{"packs":[],"needs_restart":true,"download":{"pack":"water","received_bytes":1,"total_bytes":2},"last_error":{"pack":"water","message":"Ark pack size does not match the lock"}}"#
        );
    }
}
