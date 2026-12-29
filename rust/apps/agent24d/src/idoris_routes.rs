//! Host-only managed iDoris lifecycle endpoints.

use crate::server::AppState;
use agent24_idoris::idoris_host::{
    Action, Code, ConnectRequest, InstallRequest, State as LifecycleState, Status,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};

async fn query_idoris<H, HFut, C, CFut>(
    http: H,
    cli: C,
) -> Option<(&'static str, serde_json::Value)>
where
    H: FnOnce() -> HFut,
    HFut: std::future::Future<Output = Option<serde_json::Value>>,
    C: FnOnce() -> CFut,
    CFut: std::future::Future<Output = Option<serde_json::Value>>,
{
    if let Some(value) = http().await {
        return Some(("idoris_http", value));
    }
    cli().await.map(|value| ("idoris_cli", value))
}

/// Machine-local chat model recommendation. iDoris's `/v1/recommendation` is
/// the only source: Agent24 keeps no model table, runs no CLI for it and never
/// names a model of its own when iDoris is not serving.
#[derive(serde::Deserialize)]
pub struct RecommendationQuery {
    role: String,
}

/// The three answers of `GET /api/v1/models/recommendation`.
#[derive(Debug, PartialEq)]
pub(crate) enum Recommendation {
    /// iDoris answered; its document is passed through untouched.
    Ready(serde_json::Value),
    /// iDoris is installing, connecting, starting or recovering: ask again.
    Starting,
    /// iDoris is not serving and is not on its way there. The reason code
    /// says why (`not_installed`, `failed`, `request_failed`, …).
    Unavailable(&'static str),
}

impl Recommendation {
    pub(crate) fn body(self) -> serde_json::Value {
        match self {
            Self::Ready(recommendation) => serde_json::json!({
                "status": "ready", "source": "idoris_http", "recommendation": recommendation,
            }),
            Self::Starting => serde_json::json!({
                "status": "starting", "source": null, "recommendation": null,
            }),
            Self::Unavailable(reason) => serde_json::json!({
                "status": "unavailable", "source": null, "recommendation": null, "reason": reason,
            }),
        }
    }
}

/// Why iDoris did not answer, from its lifecycle status. A setup operation in
/// flight (first-run install, connect, start) counts as starting.
pub(crate) fn not_serving(status: &Status) -> Recommendation {
    let busy = status.current_operation.is_some();
    match status.state {
        LifecycleState::Starting => Recommendation::Starting,
        LifecycleState::NotInstalled | LifecycleState::NotConfigured | LifecycleState::Stopped
            if busy =>
        {
            Recommendation::Starting
        }
        LifecycleState::Degraded if !status.circuit_open => Recommendation::Starting,
        LifecycleState::Degraded => Recommendation::Unavailable("circuit_open"),
        LifecycleState::NotInstalled => Recommendation::Unavailable("not_installed"),
        LifecycleState::NotConfigured => Recommendation::Unavailable("not_configured"),
        LifecycleState::Stopped => Recommendation::Unavailable("stopped"),
        LifecycleState::Failed => Recommendation::Unavailable("failed"),
        LifecycleState::InstanceConflict => Recommendation::Unavailable("instance_conflict"),
        // Running, but the data API did not answer with a document.
        LifecycleState::Running => Recommendation::Unavailable("request_failed"),
    }
}

/// Ask iDoris over HTTP; only when that fails is its status read to say why.
pub(crate) async fn recommend<R, RFut, S, SFut>(read: R, status: S) -> Recommendation
where
    R: FnOnce() -> RFut,
    RFut: std::future::Future<Output = Option<serde_json::Value>>,
    S: FnOnce() -> SFut,
    SFut: std::future::Future<Output = Status>,
{
    match read().await {
        Some(recommendation) => Recommendation::Ready(recommendation),
        None => not_serving(&status().await),
    }
}

/// The chat recommendation from the managed iDoris, or why there is none.
pub(crate) async fn chat_recommendation(state: &AppState) -> Recommendation {
    let read = || async {
        match &state.idoris_host {
            Some(host) => host.read_data_json("/v1/recommendation?role=chat").await,
            None => None,
        }
    };
    recommend(read, || lifecycle_status(state)).await
}

pub async fn model_recommendation(
    State(state): State<AppState>,
    Query(query): Query<RecommendationQuery>,
) -> Response {
    if query.role != "chat" {
        return crate::server::error_response(
            axum::http::StatusCode::BAD_REQUEST,
            "unsupported_role",
            "only chat is supported",
        );
    }
    Json(chat_recommendation(&state).await.body()).into_response()
}

pub async fn local_models(State(state): State<AppState>) -> Response {
    if let Some(host) = state.idoris_host
        && let Some((source, value)) = query_idoris(
            || host.read_data_json("/v1/models/local"),
            || host.read_model_cli(&["models", "local", "--json"]),
        )
        .await
    {
        return Json(serde_json::json!({"source":source, "models":value["models"]}))
            .into_response();
    }
    Json(serde_json::json!({"source":"fallback", "models":null})).into_response()
}

#[cfg(test)]
mod model_query_tests {
    use super::query_idoris;
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[tokio::test]
    async fn http_success_does_not_call_the_cli() {
        let cli_calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&cli_calls);
        let result = query_idoris(
            || async { Some(json!({"model_id":"http-model"})) },
            || async move {
                observed.fetch_add(1, Ordering::SeqCst);
                Some(json!({}))
            },
        )
        .await;
        assert_eq!(
            result,
            Some(("idoris_http", json!({"model_id":"http-model"})))
        );
        assert_eq!(cli_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unavailable_http_falls_back_to_cli_and_then_to_fallback() {
        let result = query_idoris(|| async { None }, || async { Some(json!({"models":[]})) }).await;
        assert_eq!(result, Some(("idoris_cli", json!({"models":[]}))));

        let result = query_idoris(|| async { None }, || async { None }).await;
        assert_eq!(result, None);
    }
}

pub(crate) fn failure(code: Code) -> Response {
    (code.http_status(), Json(serde_json::json!({"error": {
        "code": code, "message": code.message(),
        "retryable": matches!(code, Code::Busy | Code::KeychainLocked | Code::StartFailed),
        "next_action": if code == Code::KeychainLocked { "unlock_keychain" } else { "check_status" }
    }}))).into_response()
}
/// Loop 9 3c: what the desktop's local WeKnora Lite embeds with — the running
/// gateway and an embed-only key (issued once, reused). Host audience only
/// ([`crate::capabilities`] `host_only_route`); the key is never logged.
pub async fn lite_embedding(State(state): State<AppState>) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotInstalled);
    };
    match host.lite_embedding().await {
        Ok(embedding) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({
                "base_url": embedding.base_url,
                "api_key": embedding.api_key.as_str(),
                // The gateway routes by role; a concrete model name is refused (403).
                "model": LITE_EMBED_MODEL,
                "dimension": LITE_EMBED_DIMENSION,
            })),
        )
            .into_response(),
        Err(code) => failure(code),
    }
}
/// The role name the gateway routes embeddings by (agent24-models `embedding.rs`).
const LITE_EMBED_MODEL: &str = "idoris/embed";
const LITE_EMBED_DIMENSION: usize = agent24_models::EMBED_DIMS;
pub async fn status(State(state): State<AppState>) -> Response {
    Json(lifecycle_status(&state).await).into_response()
}
/// The managed instance's status, or the not-installed / failed stand-in when
/// the daemon has no host.
async fn lifecycle_status(state: &AppState) -> Status {
    match &state.idoris_host {
        Some(host) => host.status().await,
        None => Status {
            registered: false,
            instance_id: None,
            crashes: 0,
            hangs: 0,
            circuit_open: false,
            next_retry_at: None,
            state: if state.idoris_unavailable {
                LifecycleState::Failed
            } else {
                LifecycleState::NotInstalled
            },
            version: None,
            data_port: None,
            admin_port: None,
            roles: Vec::new(),
            last_error: state.idoris_unavailable.then_some(Code::PersistenceFailed),
            last_setup_code: None,
            current_operation: None,
            verification: None,
            budget_suggestion: None,
            budget_unavailable_reason: Some("host_unavailable".into()),
            migration_pending: false,
            last_migration_error: None,
        },
    }
}
pub async fn engines(State(state): State<AppState>) -> Response {
    if let Ok(gateway) = state.router.idoris_gateway()
        && let Ok(engines) = gateway
            .engines(&tokio_util::sync::CancellationToken::new())
            .await
    {
        return Json(serde_json::json!({"engines": engines})).into_response();
    }
    crate::server::error_response(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "idoris_unavailable",
        "Could not read health from the iDoris gateway",
    )
}

async fn submit(state: AppState, headers: HeaderMap, action: Action) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(if state.idoris_unavailable {
            Code::PersistenceFailed
        } else {
            Code::NotInstalled
        });
    };
    let key = match headers
        .get("Idempotency-Key")
        .map(|h| h.to_str())
        .transpose()
    {
        Ok(key) => key,
        Err(_) => return failure(Code::InvalidRequest),
    };
    match host.submit(action, key).await {
        Ok(op) => (axum::http::StatusCode::ACCEPTED, Json(op.view())).into_response(),
        Err(code) => failure(code),
    }
}
pub async fn start(State(state): State<AppState>, headers: HeaderMap) -> Response {
    submit(state, headers, Action::Start).await
}
pub async fn stop(State(state): State<AppState>, headers: HeaderMap) -> Response {
    submit(state, headers, Action::Stop).await
}
pub async fn install(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Result<Json<InstallRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotInstalled);
    };
    let Ok(Json(request)) = request else {
        return failure(Code::InvalidRequest);
    };
    let key = headers.get("Idempotency-Key").and_then(|k| k.to_str().ok());
    match host.install(request, key).await {
        Ok(op) => (axum::http::StatusCode::ACCEPTED, Json(op.view())).into_response(),
        Err(code) => failure(code),
    }
}
pub async fn connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Result<Json<ConnectRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotInstalled);
    };
    let Ok(Json(request)) = request else {
        return failure(Code::InvalidRequest);
    };
    let key = headers.get("Idempotency-Key").and_then(|k| k.to_str().ok());
    match host.connect(request, key).await {
        Ok(op) => (axum::http::StatusCode::ACCEPTED, Json(op.view())).into_response(),
        Err(code) => failure(code),
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateQuery {
    endpoint: Option<String>,
}
pub async fn candidates(
    State(state): State<AppState>,
    Query(query): Query<CandidateQuery>,
) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotInstalled);
    };
    match host.candidates(query.endpoint.as_deref()).await {
        Ok(candidates) => Json(candidates).into_response(),
        Err(code) => failure(code),
    }
}
pub async fn operation(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotFound);
    };
    match host.operation(&id).await {
        Ok(op) => Json(op.view()).into_response(),
        Err(code) => failure(code),
    }
}
pub async fn cancel(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(host) = state.idoris_host else {
        return failure(Code::NotFound);
    };
    match host.cancel(&id).await {
        Ok(op) => Json(op.view()).into_response(),
        Err(code) => failure(code),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use tower::ServiceExt;

    /// Model names Agent24 used to write in itself. None may appear in a
    /// recommendation iDoris did not send.
    const BUILT_IN_NAMES: [&str; 4] = ["Qwen3", "MiniCPM", "Ornith", "model_id"];

    fn assert_names_no_model(body: &serde_json::Value) {
        let text = body.to_string();
        for name in BUILT_IN_NAMES {
            assert!(!text.contains(name), "{name} in {text}");
        }
    }

    fn status(state: &str, operation: Option<&str>, circuit_open: bool) -> super::Status {
        serde_json::from_value(serde_json::json!({
            "state": state, "roles": [], "current_operation": operation,
            "circuit_open": circuit_open,
        }))
        .unwrap()
    }

    async fn answer(
        read: Option<serde_json::Value>,
        status: super::Status,
    ) -> super::Recommendation {
        super::recommend(|| async move { read }, || async move { status }).await
    }

    #[tokio::test]
    async fn ready_idoris_recommendation_is_passed_through_untouched() {
        let document = serde_json::json!({
            "role":"chat", "model_id":"from-idoris", "installed":true,
            "alternatives":[{"model_id":"alt", "installed":false}], "extra":{"kept":1}
        });
        // The status is never consulted once iDoris answered.
        let body = answer(Some(document.clone()), status("failed", None, false))
            .await
            .body();
        assert_eq!(body["status"], "ready");
        assert_eq!(body["source"], "idoris_http");
        assert_eq!(body["recommendation"], document);
    }

    #[tokio::test]
    async fn starting_idoris_answers_starting_without_any_model() {
        for status in [
            status("starting", None, false),
            status("not_installed", Some("op-install"), false),
            status("not_configured", Some("op-connect"), false),
            status("stopped", Some("op-start"), false),
            status("degraded", None, false),
        ] {
            let body = answer(None, status).await.body();
            assert_eq!(body["status"], "starting", "{body}");
            assert!(body["recommendation"].is_null());
            assert!(body["source"].is_null());
            assert!(body.get("reason").is_none());
            assert_names_no_model(&body);
        }
    }

    #[tokio::test]
    async fn unavailable_idoris_answers_unavailable_with_a_reason() {
        for (status, reason) in [
            (status("not_installed", None, false), "not_installed"),
            (status("not_configured", None, false), "not_configured"),
            (status("stopped", None, false), "stopped"),
            (status("failed", None, false), "failed"),
            (
                status("instance_conflict", None, false),
                "instance_conflict",
            ),
            (status("degraded", None, true), "circuit_open"),
            (status("running", None, false), "request_failed"),
        ] {
            let body = answer(None, status).await.body();
            assert_eq!(body["status"], "unavailable", "{body}");
            assert_eq!(body["reason"], reason);
            assert!(body["recommendation"].is_null());
            assert_names_no_model(&body);
        }
    }

    #[tokio::test]
    async fn route_without_a_managed_idoris_names_no_model() {
        let (state, _, _) = crate::server::tests::capability_state().await;
        let response = super::model_recommendation(
            axum::extract::State(state),
            axum::extract::Query(super::RecommendationQuery {
                role: "chat".into(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["status"], "unavailable");
        assert_names_no_model(&value);
    }

    #[tokio::test]
    async fn lifecycle_routes_exist_and_creative_is_forbidden() {
        let (state, host, creative) = crate::server::tests::capability_state().await;
        let app = crate::server::build_router(state);
        for (method, path) in [
            (Method::GET, "/api/v1/idoris/status"),
            (Method::GET, "/api/v1/idoris/engines"),
            (Method::POST, "/api/v1/idoris/install"),
            (Method::GET, "/api/v1/idoris/omlx/candidates"),
            (Method::POST, "/api/v1/idoris/connect"),
            (Method::POST, "/api/v1/idoris/start"),
            (Method::POST, "/api/v1/idoris/stop"),
            (Method::GET, "/api/v1/idoris/operations/missing"),
            (Method::POST, "/api/v1/idoris/operations/missing/cancel"),
        ] {
            let request = |token: &str| {
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap()
            };
            assert_eq!(
                app.clone()
                    .oneshot(request(&creative))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            let response = app.clone().oneshot(request(&host)).await.unwrap();
            if !path.contains("/operations/") {
                assert_ne!(response.status(), StatusCode::NOT_FOUND, "{path}");
            }
            if path.ends_with("/status") {
                assert_eq!(response.status(), StatusCode::OK);
            }
            assert_eq!(
                crate::capabilities::required_operation(
                    &method,
                    &path
                        .split('?')
                        .next()
                        .unwrap()
                        .replace("operations/missing", "operations/{id}"),
                ),
                crate::capabilities::Operation::from_action(
                    if method == Method::GET && !path.ends_with("/candidates") {
                        "idoris.read"
                    } else {
                        "idoris.lifecycle"
                    }
                )
            );
        }
    }
    #[tokio::test]
    async fn engines_report_upstream_health_even_when_idoris_is_degraded() {
        use serde_json::{Value, json};

        let (state, host, _) = crate::server::tests::capability_state().await;
        let request = || {
            Request::builder()
                .uri("/api/v1/idoris/engines")
                .header("authorization", format!("Bearer {host}"))
                .body(Body::empty())
                .unwrap()
        };
        let app = crate::server::build_router(state.clone());
        let response = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "idoris_unavailable"
        );

        let engines = json!([
            {"id":"omlx","engine_kind":"omlx","state":"restarting","managed":true,"owned":true},
            {"id":"local","engine_kind":"local","state":"absent","reason":"engine_verify_timeout","managed":true,"owned":true},
            {"id":"external","engine_kind":"openai_compat","state":"unavailable","reason":"connection refused","managed":false,"owned":false}
        ]);
        let health = json!({
            "service":"idoris", "version":"0.7.3", "contract_version":"1.5.0",
            "instance_id":"test", "dev_no_key_enabled":false, "phase":"degraded",
            "ready":false, "upstreams":engines
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = agent24_models::IdorisGateway::from_credentials(
            &format!("http://{}", listener.local_addr().unwrap()),
            zeroize::Zeroizing::new("idk_test".into()),
        )
        .unwrap();
        let upstream = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/health",
                axum::routing::get(move || async move { axum::Json(health) }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        state.router.replace_idoris(gateway);

        let response = app.oneshot(request()).await.unwrap();
        upstream.abort();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"engines":engines})
        );
    }

    #[tokio::test]
    async fn core_connect_does_not_require_consent_and_plaintext_credentials_are_rejected() {
        use agent24_idoris::{idoris_host::IdorisHost, managed_idoris::ManagedIdoris};
        use std::sync::Arc;
        let (mut state, host, creative) = crate::server::tests::capability_state().await;
        let temp = tempfile::tempdir().unwrap();
        let managed = Arc::new(
            ManagedIdoris::new(state.router.clone(), temp.path().join("connection.json")).unwrap(),
        );
        state.idoris_host = Some(
            IdorisHost::system(
                temp.path().to_path_buf(),
                temp.path().to_path_buf(),
                managed,
                state.router.clone(),
            )
            .unwrap(),
        );
        let app = crate::server::build_router(state);
        for (path, body, expected, code) in [
            (
                "connect",
                serde_json::json!({"daily_model":"real-model"}),
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_installed",
            ),
            (
                "connect",
                serde_json::json!({"daily_model":"real-model", "omlx_key":"sk-request-sentinel"}),
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
        ] {
            for (token, expected_status) in [(&host, expected), (&creative, StatusCode::FORBIDDEN)]
            {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(Method::POST)
                            .uri(format!("/api/v1/idoris/{path}"))
                            .header("authorization", format!("Bearer {token}"))
                            .header("content-type", "application/json")
                            .header("Idempotency-Key", "contract-test")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected_status);
                let bytes = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if expected_status != StatusCode::FORBIDDEN {
                    assert_eq!(value["error"]["code"], code);
                }
                assert!(!String::from_utf8_lossy(&bytes).contains("sk-request-sentinel"));
            }
        }
    }
}
