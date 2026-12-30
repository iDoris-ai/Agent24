//! SW-4b: the generic embeddings forward and its embedding client token.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use super::capability_state;
use crate::enroll_api::EnrollAuthority as _;
use crate::server::{AppState, build_router};

/// What the fake gateway answers and what it was sent.
#[derive(Default)]
struct Fake {
    /// The embed role's `bound_model`; `None` is unbound.
    embed: Option<String>,
    /// Bodies of every `POST /v1/embeddings`.
    sent: Vec<serde_json::Value>,
}

type Shared = Arc<std::sync::Mutex<Fake>>;

struct Source(std::sync::Mutex<agent24_models::GatewayTarget>);

impl agent24_models::GatewaySource for Source {
    fn current(&self) -> agent24_models::GatewayTarget {
        self.0.lock().unwrap().clone()
    }
}

/// A loopback gateway serving roles and embeddings, published on the state's router.
async fn fake_gateway(state: &AppState, embed: Option<&str>) -> (Shared, Arc<Source>) {
    use axum::extract::State as S;
    let fake: Shared = Arc::new(std::sync::Mutex::new(Fake {
        embed: embed.map(str::to_owned),
        sent: Vec::new(),
    }));
    let roles = |S(fake): S<Shared>| async move {
        let embed = fake.lock().unwrap().embed.clone();
        axum::Json(serde_json::json!([
            {"role": "daily", "aliases": ["x/daily"], "bound_model": "d"},
            {"role": "deep", "aliases": ["x/deep"], "bound_model": "p"},
            {"role": "embed", "aliases": ["x/embed"], "bound_model": embed},
        ]))
    };
    let embeddings = |S(fake): S<Shared>, axum::Json(body): axum::Json<serde_json::Value>| async move {
        let count = body["input"].as_array().map_or(1, Vec::len);
        fake.lock().unwrap().sent.push(body);
        let data: Vec<_> = (0..count)
            .map(|index| {
                let mut vector = vec![0.0; agent24_models::EMBED_DIMS];
                vector[0] = index as f64 + 1.0;
                serde_json::json!({"index": index, "embedding": vector})
            })
            .collect();
        (
            [("x-idoris-served-locality", "loopback")],
            axum::Json(serde_json::json!({"data": data})),
        )
    };
    let app = axum::Router::new()
        .route("/admin/api/v1/roles", axum::routing::get(roles))
        .route("/v1/embeddings", axum::routing::post(embeddings))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let source = Arc::new(Source(std::sync::Mutex::new(
        agent24_models::GatewayTarget::Ready {
            base_url: format!("http://{addr}"),
            authorization: Some(reqwest::header::HeaderValue::from_static(
                "Bearer launch-secret",
            )),
            label: "gw".into(),
        },
    )));
    state.router.replace_gateway(
        agent24_models::ModelGateway::from_source(source.clone() as Arc<_>).unwrap(),
    );
    (fake, source)
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

const EMBED: &str = "/api/v1/models/embeddings";
const TOKENS: &str = "/api/v1/models/embeddings/tokens";

/// A host-authorized app with a fake gateway whose embed role is `embed`.
async fn app(embed: Option<&str>) -> (axum::Router, String, Shared, Arc<Source>) {
    let (state, host) = capability_state().await;
    let (fake, source) = fake_gateway(&state, embed).await;
    (build_router(state), host, fake, source)
}

async fn mint(app: &axum::Router, bearer: &str) -> String {
    let (status, body) = call(app, Method::POST, TOKENS, Some(bearer), "").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["model"], "embed");
    assert_eq!(body["dimension"], agent24_models::EMBED_DIMS);
    body["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn forwards_to_the_embed_role_whatever_model_the_caller_names() {
    let (app, host, fake, _source) = app(Some("bge")).await;
    let token = mint(&app, &host).await;
    let (status, body) = call(
        &app,
        Method::POST,
        EMBED,
        Some(&token),
        r#"{"model":"some-other-model","input":["a","b"]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["object"], "list");
    assert_eq!(body["model"], "embed");
    let data = body["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data[1]["index"], 1);
    assert_eq!(data[1]["object"], "embedding");
    assert_eq!(data[1]["embedding"][0], 2.0);
    assert_eq!(
        data[0]["embedding"].as_array().unwrap().len(),
        agent24_models::EMBED_DIMS
    );
    let sent = fake.lock().unwrap().sent.clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["model"], "x/embed",
        "the caller's model is not sent"
    );
    assert_eq!(sent[0]["input"], serde_json::json!(["a", "b"]));

    // A single string is one input.
    let (status, body) = call(
        &app,
        Method::POST,
        EMBED,
        Some(&token),
        r#"{"input":"one"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unbound_embed_role_is_embedding_unbound() {
    let (app, host, fake, _source) = app(None).await;
    let (status, body) = call(&app, Method::POST, EMBED, Some(&host), r#"{"input":"a"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "embedding_unbound");
    // No token is minted while embeddings cannot be served.
    let (status, body) = call(&app, Method::POST, TOKENS, Some(&host), "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "embedding_unbound");
    assert!(fake.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn a_starting_or_stopped_gateway_says_so() {
    let (app, host, fake, source) = app(Some("bge")).await;
    *source.0.lock().unwrap() = agent24_models::GatewayTarget::Starting("installing".into());
    let (status, body) = call(&app, Method::POST, EMBED, Some(&host), r#"{"input":"a"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "starting");
    assert_eq!(body["error"]["details"]["retryable"], true);
    let (status, body) = call(&app, Method::POST, TOKENS, Some(&host), "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "starting");

    *source.0.lock().unwrap() = agent24_models::GatewayTarget::Unavailable("stopped".into());
    let (status, body) = call(&app, Method::POST, EMBED, Some(&host), r#"{"input":"a"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "unavailable");
    assert_eq!(body["error"]["details"]["reason"], "stopped");
    assert!(fake.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn limits_and_bad_bodies_are_refused_before_the_gateway() {
    let (app, host, fake, _source) = app(Some("bge")).await;
    let too_many = serde_json::json!({
        "input": vec!["x"; crate::embedding_routes::MAX_EMBED_INPUTS + 1]
    })
    .to_string();
    let at_limit = serde_json::json!({
        "input": vec!["x"; crate::embedding_routes::MAX_EMBED_INPUTS]
    })
    .to_string();
    for body in [
        too_many.as_str(),
        r#"{"input":[]}"#,
        r#"{"input":""}"#,
        r#"{"input":["a",""]}"#,
        r#"{"input":[1,2]}"#,
        r#"{"model":"embed"}"#,
        r#"{"input":"a","encoding_format":"base64"}"#,
        "not json",
    ] {
        let (status, reply) = call(&app, Method::POST, EMBED, Some(&host), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(reply["error"]["code"], "invalid_request", "{body}");
    }
    let huge = format!(
        r#"{{"input":"{}"}}"#,
        "x".repeat(agent24_domain::http::MAX_BODY_BYTES)
    );
    let (status, reply) = call(&app, Method::POST, EMBED, Some(&host), &huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply["error"]["code"], "payload_too_large");
    assert!(fake.lock().unwrap().sent.is_empty());

    let (status, reply) = call(&app, Method::POST, EMBED, Some(&host), &at_limit).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["data"].as_array().unwrap().len(),
        crate::embedding_routes::MAX_EMBED_INPUTS
    );
}

#[tokio::test]
async fn missing_or_wrong_bearers_are_refused() {
    let (app, _host, fake, _source) = app(Some("bge")).await;
    for bearer in [None, Some("0".repeat(64).as_str()), Some("not-hex")] {
        let (status, _) = call(&app, Method::POST, EMBED, bearer, r#"{"input":"a"}"#).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bearer:?}");
        let (status, _) = call(&app, Method::POST, TOKENS, bearer, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bearer:?}");
    }
    assert!(fake.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn the_embedding_token_reaches_nothing_else() {
    let (app, host, _fake, _source) = app(Some("bge")).await;
    let token = mint(&app, &host).await;
    for (method, uri, body) in [
        (Method::POST, TOKENS, ""),
        (Method::GET, "/api/v1/models", ""),
        (Method::GET, "/api/v1/models/local", ""),
        (Method::PUT, "/api/v1/models/default", r#"{"model":"m"}"#),
        (Method::POST, "/api/v1/chat", r#"{"message":"hi"}"#),
        (Method::GET, "/api/v1/sessions", ""),
        (Method::GET, "/api/v1/components", ""),
        (Method::POST, "/api/v1/capabilities/abc/revoke", ""),
    ] {
        let (status, reply) = call(&app, method.clone(), uri, Some(&token), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {reply}");
    }
    // The bridge mint stays dark (404) without the dev gate, for every live token.
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/capabilities/bridge",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The health route is public, as for every caller.
    let (status, _) = call(&app, Method::GET, "/api/v1/health", Some(&token), "").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn only_the_desktop_host_may_mint() {
    use crate::capabilities::first_party::test_peer_as;
    let (state, _host) = capability_state().await;
    let _gateway = fake_gateway(&state, Some("bge")).await;
    let authority = state.first_party.clone().unwrap();
    let desktop = authority
        .issue(&test_peer_as(
            "daemon-test",
            crate::knowledge_routes::DESKTOP_SHELL_IDENTIFIER,
        ))
        .unwrap();
    let cli = authority
        .issue(&test_peer_as("daemon-test", "agent24"))
        .unwrap();
    let app = build_router(state);
    let token = mint(&app, desktop.secret.as_str()).await;
    let (status, _) = call(&app, Method::POST, EMBED, Some(&token), r#"{"input":"a"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, Method::POST, TOKENS, Some(cli.secret.as_str()), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Legacy mode has no scoped tokens.
    let legacy = build_router(super::state().await);
    let (status, body) = call(&legacy, Method::POST, TOKENS, Some("testtoken"), "").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "capability_mode_required");
}
