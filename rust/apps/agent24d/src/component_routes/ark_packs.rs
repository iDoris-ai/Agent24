//! The daemon owns each download. Clients poll the collection for progress.

use agent24_components::resident::{PackError, PacksStatus};
use agent24_domain::http::error_response;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::server::AppState;

fn unavailable() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        "Ark is not managed on this platform",
    )
}

pub async fn list(State(state): State<AppState>) -> Response {
    match state
        .resident_components
        .get("ark")
        .and_then(|c| c.ark_packs_status())
    {
        Some(status) => Json(status).into_response(),
        None => unavailable(),
    }
}

fn respond(result: Result<PacksStatus, PackError>, starting: bool) -> Response {
    let (code, kind, error) = match result {
        Ok(status) => {
            let code = if starting && status.download.is_some() {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            return (code, Json(status)).into_response();
        }
        Err(e @ PackError::UnknownPack(_)) => (StatusCode::NOT_FOUND, "not_found", e),
        Err(e @ PackError::Busy) => (StatusCode::CONFLICT, "pack_download_in_progress", e),
        Err(e @ PackError::ShuttingDown) => (StatusCode::SERVICE_UNAVAILABLE, "shutting_down", e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, "pack_storage_failed", e),
    };
    error_response(code, kind, &error.to_string())
}

pub async fn download(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = state.resident_components.get("ark") else {
        return unavailable();
    };
    respond(ark.ark_start_pack_download(&pack), true)
}

pub async fn cancel(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = state.resident_components.get("ark") else {
        return unavailable();
    };
    respond(ark.ark_cancel_pack_download(&pack), false)
}

pub async fn remove(State(state): State<AppState>, Path(pack): Path<String>) -> Response {
    let Some(ark) = state.resident_components.get("ark") else {
        return unavailable();
    };
    respond(ark.ark_remove_pack(&pack), false)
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
        let status: serde_json::Value =
            serde_json::from_slice(&to_bytes(list.into_body(), 65536).await.unwrap()).unwrap();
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
}
