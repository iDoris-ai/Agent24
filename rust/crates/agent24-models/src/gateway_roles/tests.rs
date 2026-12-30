#![allow(clippy::unwrap_used, clippy::expect_used)]
//! SW-2: the capability path against an in-process fake gateway that checks the
//! Bearer secret and the Host header of every request.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde_json::{Value, json};

use super::*;
use crate::router::{Complexity, TaskProfile};
use crate::{CompletionRequest, Msg, ToolSpec};

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Clone)]
enum Chat {
    Json(&'static str),
    Sse(&'static str),
    Status(u16, Value),
}

#[derive(Clone)]
struct Fake {
    port: u16,
    roles: Arc<Mutex<(u16, Value)>>,
    roles_hits: Arc<AtomicUsize>,
    hits: Arc<AtomicUsize>,
    chat: Arc<Mutex<Chat>>,
    chat_bodies: Arc<Mutex<Vec<Value>>>,
    put: Arc<Mutex<(u16, Value)>>,
    put_delay: Arc<Mutex<Duration>>,
    puts: Arc<Mutex<Vec<(String, Value)>>>,
    queries: Arc<Mutex<Vec<String>>>,
}

fn roles_body(prefix: &str) -> Value {
    json!([
        {"role":"fast","aliases":[format!("{prefix}/fast")],"catalog_role":true,"bound_model":null},
        {"role":"daily","aliases":[format!("{prefix}/daily")],"catalog_role":true,"bound_model":"daily-model"},
        {"role":"deep","aliases":[format!("{prefix}/deep")],"catalog_role":true,"bound_model":null},
    ])
}

const ANSWER: &str = r#"{"model":"served-model","choices":[{"message":{"role":"assistant","content":"hello"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

/// Every request must carry the start's secret and name this server as Host.
async fn guard(State(fake): State<Fake>, request: Request, next: Next) -> Response {
    fake.hits.fetch_add(1, Ordering::SeqCst);
    let headers = request.headers();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth != format!("Bearer {SECRET}") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if host != format!("127.0.0.1:{}", fake.port) {
        return (StatusCode::MISDIRECTED_REQUEST, "wrong host").into_response();
    }
    next.run(request).await
}

fn json_response(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn roles(State(fake): State<Fake>) -> Response {
    fake.roles_hits.fetch_add(1, Ordering::SeqCst);
    let (status, body) = fake.roles.lock().unwrap().clone();
    json_response(status, &body)
}

async fn chat(State(fake): State<Fake>, body: Bytes) -> Response {
    fake.chat_bodies
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap());
    let evidence = [
        ("x-idoris-served-locality", "loopback"),
        ("x-idoris-record-id", "rec-1"),
    ];
    match fake.chat.lock().unwrap().clone() {
        Chat::Json(text) => (
            evidence,
            [("content-type", "application/json")],
            text.to_owned(),
        )
            .into_response(),
        Chat::Sse(text) => (
            evidence,
            [("content-type", "text/event-stream")],
            text.to_owned(),
        )
            .into_response(),
        Chat::Status(status, body) => json_response(status, &body),
    }
}

async fn switch(State(fake): State<Fake>, uri: Uri, body: Bytes) -> Response {
    fake.puts.lock().unwrap().push((
        uri.path().to_owned(),
        serde_json::from_slice(&body).unwrap(),
    ));
    let delay = *fake.put_delay.lock().unwrap();
    tokio::time::sleep(delay).await;
    let (status, body) = fake.put.lock().unwrap().clone();
    json_response(status, &body)
}

async fn data(State(fake): State<Fake>, uri: Uri, _headers: HeaderMap) -> Response {
    fake.queries
        .lock()
        .unwrap()
        .push(uri.path_and_query().unwrap().to_string());
    json_response(200, &json!({"path": uri.path()}))
}

async fn fake(prefix: &str) -> Fake {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake = Fake {
        port,
        roles: Arc::new(Mutex::new((200, roles_body(prefix)))),
        roles_hits: Arc::default(),
        hits: Arc::default(),
        chat: Arc::new(Mutex::new(Chat::Json(ANSWER))),
        chat_bodies: Arc::default(),
        put: Arc::new(Mutex::new((
            200,
            json!({"role":"daily","model":"m","previous":"old","already_loaded":false,"load_ms":12}),
        ))),
        put_delay: Arc::new(Mutex::new(Duration::ZERO)),
        puts: Arc::default(),
        queries: Arc::default(),
    };
    let app = Router::new()
        .route("/admin/api/v1/roles", get(roles))
        .route("/admin/api/v1/roles/{role}", put(switch))
        .route("/v1/chat/completions", post(chat))
        .route("/v1/recommendation", get(data))
        .route("/v1/models/local", get(data))
        .layer(middleware::from_fn_with_state(fake.clone(), guard))
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    fake
}

struct Switchable(Mutex<GatewayTarget>);

impl GatewaySource for Switchable {
    fn current(&self) -> GatewayTarget {
        self.0.lock().unwrap().clone()
    }
}

fn ready_at(port: u16, secret: &str) -> GatewayTarget {
    let mut value = HeaderValue::from_str(&format!("Bearer {secret}")).unwrap();
    value.set_sensitive(true);
    GatewayTarget::Ready {
        base_url: format!("http://127.0.0.1:{port}"),
        authorization: Some(value),
        label: "fixture-gw".into(),
    }
}

fn capability_gateway(target: GatewayTarget) -> (ModelGateway, Arc<Switchable>) {
    let source = Arc::new(Switchable(Mutex::new(target)));
    let gateway = ModelGateway::from_source(source.clone()).unwrap();
    (gateway, source)
}

fn request(tools: Vec<ToolSpec>) -> CompletionRequest {
    CompletionRequest {
        messages: vec![Msg::user("hi")],
        model: Some("caller-choice".into()),
        tools,
        response_format: None,
        max_tokens: None,
        disable_thinking: false,
        idoris_headroom_confirmed: false,
        progress: None,
        temperature: None,
    }
}

fn profile(complexity: Complexity) -> TaskProfile {
    TaskProfile {
        complexity,
        ..TaskProfile::default()
    }
}

async fn chat_once(
    gateway: &ModelGateway,
    complexity: Complexity,
) -> Result<crate::router::Served, ModelError> {
    gateway
        .complete(
            profile(complexity),
            &request(vec![]),
            &CancellationToken::new(),
            None,
            &uuid::Uuid::new_v4().to_string(),
        )
        .await
}

async fn stream_once(
    gateway: &ModelGateway,
    req: &CompletionRequest,
) -> (Result<crate::router::Served, ModelError>, Vec<String>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let result = gateway
        .complete_streamed(
            TaskProfile::default(),
            req,
            &CancellationToken::new(),
            None,
            "inf-1",
            &tx,
        )
        .await;
    drop(tx);
    let mut deltas = Vec::new();
    while let Some(piece) = rx.recv().await {
        deltas.push(piece);
    }
    (result, deltas)
}

#[tokio::test]
async fn chat_names_the_listed_alias_and_the_cache_follows_the_port() {
    let a = fake("pa").await;
    let b = fake("pb").await;
    let (gateway, source) = capability_gateway(ready_at(a.port, SECRET));

    let served = chat_once(&gateway, Complexity::Simple).await.unwrap();
    assert_eq!(served.provider, "fixture-gw-local");
    assert_eq!(served.response.model_id.as_deref(), Some("served-model"));
    assert_eq!(served.gateway.unwrap().record_id, "rec-1");
    chat_once(&gateway, Complexity::Complex).await.unwrap();
    assert_eq!(a.roles_hits.load(Ordering::SeqCst), 1, "aliases are cached");
    let models: Vec<Value> = a
        .chat_bodies
        .lock()
        .unwrap()
        .iter()
        .map(|b| b["model"].clone())
        .collect();
    assert_eq!(models, vec![json!("pa/daily"), json!("pa/deep")]);

    // A restart on another port: the old aliases are not reused.
    *source.0.lock().unwrap() = ready_at(b.port, SECRET);
    chat_once(&gateway, Complexity::Simple).await.unwrap();
    assert_eq!(b.roles_hits.load(Ordering::SeqCst), 1);
    assert_eq!(b.chat_bodies.lock().unwrap()[0]["model"], "pb/daily");

    // Back on the first port: read again, since only the last origin is kept.
    *source.0.lock().unwrap() = ready_at(a.port, SECRET);
    chat_once(&gateway, Complexity::Simple).await.unwrap();
    assert_eq!(a.roles_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn roles_read_aliases_and_bound_models() {
    let a = fake("pa").await;
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let roles = gateway.roles(&CancellationToken::new()).await.unwrap();
    assert_eq!(bound_model(&roles, "daily"), Some("daily-model"));
    assert_eq!(bound_model(&roles, "deep"), None);
    assert_eq!(roles[1].aliases, vec!["pa/daily".to_owned()]);
    // Not cached: every call asks.
    gateway.roles(&CancellationToken::new()).await.unwrap();
    assert_eq!(a.roles_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn recommendation_and_local_models_are_read_through() {
    let a = fake("pa").await;
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let cancel = CancellationToken::new();
    let rec = gateway.chat_recommendation(&cancel).await.unwrap();
    assert_eq!(rec["path"], "/v1/recommendation");
    let local = gateway.local_models(&cancel).await.unwrap();
    assert_eq!(local["path"], "/v1/models/local");
    assert_eq!(
        *a.queries.lock().unwrap(),
        vec![
            "/v1/recommendation?role=chat".to_owned(),
            "/v1/models/local".to_owned()
        ]
    );
}

#[tokio::test]
async fn role_switch_maps_every_answer() {
    let a = fake("pa").await;
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let cancel = CancellationToken::new();

    let done = gateway.switch_daily("m", &cancel).await.unwrap();
    assert_eq!(done.model, "m");
    assert_eq!(done.previous.as_deref(), Some("old"));
    assert_eq!(done.load_ms, 12);
    assert_eq!(
        a.puts.lock().unwrap()[0],
        (
            "/admin/api/v1/roles/daily".to_owned(),
            json!({"model": "m"})
        )
    );

    let envelope = |t: &str, r: &str| json!({"error":{"type":t,"rule_id":null,"reason_code":r,"evidence":null,"remediation":"x"}});
    let cases: Vec<(u16, Value, SwitchError, u16, &str)> = vec![
        (
            400,
            envelope("model_not_installed", "model_not_installed"),
            SwitchError::ModelNotInstalled,
            400,
            "model_not_installed",
        ),
        (
            400,
            envelope("unsupported_field", "unsupported_parameter"),
            SwitchError::Internal("role switch refused (HTTP 400: unsupported_parameter)".into()),
            500,
            "internal",
        ),
        (
            409,
            envelope("role_switch_in_progress", "role_switch_in_progress"),
            SwitchError::Busy,
            409,
            "busy",
        ),
        (
            503,
            envelope("local_only_unavailable", "supervisor_busy"),
            SwitchError::SupervisorBusy,
            503,
            "supervisor_busy",
        ),
        (
            503,
            envelope("local_only_unavailable", "oom"),
            SwitchError::LoadFailed {
                status: 503,
                code: "oom".into(),
            },
            503,
            "oom",
        ),
        (
            504,
            envelope("warmup_timeout", "warmup_timeout"),
            SwitchError::LoadFailed {
                status: 504,
                code: "warmup_timeout".into(),
            },
            504,
            "warmup_timeout",
        ),
        (
            404,
            envelope("model_not_found", "model_not_found"),
            SwitchError::LoadFailed {
                status: 404,
                code: "model_not_found".into(),
            },
            404,
            "model_not_found",
        ),
        (
            500,
            envelope("role_persist_failed", "role_persist_failed"),
            SwitchError::PersistFailed,
            500,
            "role_persist_failed",
        ),
        (
            503,
            json!({"error":{"type":"idoris_starting","reason_code":"idoris_starting"}}),
            SwitchError::Starting("starting: idoris_starting".into()),
            503,
            "starting",
        ),
    ];
    for (status, body, expected, kernel_status, code) in cases {
        *a.put.lock().unwrap() = (status, body.clone());
        let error = gateway.switch_daily("m", &cancel).await.unwrap_err();
        assert_eq!(error, expected, "{status} {body}");
        assert_eq!(error.status(), kernel_status, "{status} {body}");
        assert_eq!(error.code(), code, "{status} {body}");
    }
    assert!(SwitchError::SupervisorBusy.retryable());
    assert!(!SwitchError::Busy.retryable());
}

#[tokio::test]
async fn role_switch_without_an_answer_in_time_is_504_and_rereads() {
    let a = fake("pa").await;
    *a.put_delay.lock().unwrap() = Duration::from_secs(5);
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let started = Instant::now();
    let error = gateway
        .switch_role_within(
            "daily",
            "m",
            Duration::from_millis(300),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(error, SwitchError::Timeout);
    assert_eq!((error.status(), error.code()), (504, "timeout"));
    assert!(error.reread_roles());
    assert_eq!(ROLE_SWITCH_TIMEOUT, Duration::from_secs(200));
}

#[tokio::test]
async fn upstream_starting_maps_to_starting() {
    let a = fake("pa").await;
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    *a.chat.lock().unwrap() = Chat::Status(
        503,
        json!({"error":{"type":"idoris_starting","reason_code":"idoris_starting","remediation":"wait"}}),
    );
    let error = chat_once(&gateway, Complexity::Simple).await.unwrap_err();
    assert!(is_starting(&error), "{error}");

    // Roles still starting: the chat is starting too, and nothing is cached.
    let b = fake("pb").await;
    *b.roles.lock().unwrap() = (
        503,
        json!({"error":{"type":"idoris_starting","reason_code":"idoris_starting"}}),
    );
    let (gateway, _) = capability_gateway(ready_at(b.port, SECRET));
    let error = chat_once(&gateway, Complexity::Simple).await.unwrap_err();
    assert!(is_starting(&error), "{error}");
    assert!(b.chat_bodies.lock().unwrap().is_empty());
    let error = gateway.roles(&CancellationToken::new()).await.unwrap_err();
    assert!(is_starting(&error), "{error}");
    *b.roles.lock().unwrap() = (200, roles_body("pb"));
    chat_once(&gateway, Complexity::Simple).await.unwrap();

    // Any other 503 stays unavailable, not starting.
    *a.chat.lock().unwrap() = Chat::Status(
        503,
        json!({"error":{"type":"local_only_unavailable","reason_code":"oom"}}),
    );
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let error = chat_once(&gateway, Complexity::Simple).await.unwrap_err();
    assert!(matches!(error, ModelError::Unavailable(_)) && !is_starting(&error));
}

#[tokio::test]
async fn a_provider_not_ready_fails_at_once_without_a_request() {
    let a = fake("pa").await;
    for (target, starting_expected) in [
        (GatewayTarget::Starting("installing".into()), true),
        (GatewayTarget::Unavailable("stopped".into()), false),
    ] {
        let (gateway, _) = capability_gateway(target);
        let started = Instant::now();
        let error = chat_once(&gateway, Complexity::Simple).await.unwrap_err();
        assert_eq!(is_starting(&error), starting_expected, "{error}");
        let (streamed, _) = stream_once(&gateway, &request(vec![])).await;
        assert_eq!(is_starting(&streamed.unwrap_err()), starting_expected);
        assert_eq!(
            is_starting(&gateway.roles(&CancellationToken::new()).await.unwrap_err()),
            starting_expected
        );
        let switch = gateway
            .switch_daily("m", &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            switch.code(),
            if starting_expected {
                "starting"
            } else {
                "unavailable"
            }
        );
        assert!(
            gateway
                .check_health(&CancellationToken::new())
                .await
                .is_err()
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "no readiness wait"
        );
        if !starting_expected {
            assert!(
                error.to_string().contains("unavailable: stopped"),
                "{error}"
            );
        }
    }
    assert_eq!(a.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_refused_secret_is_unavailable_and_a_bad_address_is_refused() {
    let a = fake("pa").await;
    let (gateway, _) = capability_gateway(ready_at(a.port, "not-the-secret"));
    let error = gateway.roles(&CancellationToken::new()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "provider unavailable: unavailable: unauthorized"
    );

    let (gateway, _) = capability_gateway(GatewayTarget::Ready {
        base_url: "http://192.0.2.1:9".into(),
        authorization: None,
        label: "x".into(),
    });
    let error = chat_once(&gateway, Complexity::Simple).await.unwrap_err();
    assert!(
        error.to_string().contains("provider_address_rejected"),
        "{error}"
    );
}

#[tokio::test]
async fn streaming_sends_each_piece_with_the_alias() {
    let a = fake("pa").await;
    *a.chat.lock().unwrap() = Chat::Sse(concat!(
        "data: {\"model\":\"served-model\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n",
        "data: [DONE]\n\n",
    ));
    let (gateway, _) = capability_gateway(ready_at(a.port, SECRET));
    let (result, deltas) = stream_once(&gateway, &request(vec![])).await;
    let served = result.unwrap();
    assert_eq!(deltas, vec!["Hel".to_owned(), "lo".to_owned()]);
    assert_eq!(served.response.message.content.as_deref(), Some("Hello"));
    assert_eq!(served.response.usage.total_tokens, 6);
    assert_eq!(served.provider, "fixture-gw-local");
    let body = a.chat_bodies.lock().unwrap()[0].clone();
    assert_eq!(body["stream"], true);
    assert_eq!(body["model"], "pa/daily");

    // Tools stay on one buffered request, as on the fixed origin.
    *a.chat.lock().unwrap() = Chat::Json(ANSWER);
    let tools = vec![ToolSpec {
        name: "lookup".into(),
        description: "lookup".into(),
        parameters: json!({"type": "object"}),
    }];
    let (result, deltas) = stream_once(&gateway, &request(tools)).await;
    result.unwrap();
    assert_eq!(deltas, vec!["hello".to_owned()]);
    assert_eq!(a.chat_bodies.lock().unwrap()[1]["stream"], false);
}

#[test]
fn embeddings_stay_off_and_the_capability_has_its_name() {
    let (gateway, _) = capability_gateway(GatewayTarget::Starting("x".into()));
    assert!(gateway.embedding_available().is_err());
    assert!(gateway.data_key().is_err());
    assert_eq!(MODEL_GATEWAY, "model-gateway");
}
