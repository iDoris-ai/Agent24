//! Passive reads can only issue the corresponding provider GETs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use agent24_comm::{
    Provider, Transport, TransportError, UpstreamAnswer, UpstreamRequest, http_router,
};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const SAMPLES: &str = include_str!("fixtures/comm_inbound_six.json");

struct Reads;

#[async_trait::async_trait]
impl Transport for Reads {
    async fn send(&self, req: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        assert_eq!(req.method, "GET");
        let data = match req.path_and_query.split('?').next().unwrap() {
            "/v1/identities" | "/v1/contacts" | "/v1/outbox" => json!([]),
            "/v1/relays" => json!({"relays": [], "source": "config"}),
            "/v1/inbox" => {
                json!({"messages": serde_json::from_str::<Value>(SAMPLES).unwrap()["samples"]})
            }
            path => panic!("unexpected provider call {path}"),
        };
        Ok(UpstreamAnswer {
            status: 200,
            body: json!({"ok":true, "data":data}).to_string().into_bytes(),
        })
    }
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .expect("build GET");
    let response = app.clone().oneshot(request).await.expect("route GET");
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read response");
    (
        status,
        serde_json::from_slice(&body).expect("JSON response"),
    )
}

#[tokio::test]
async fn six_inbound_shapes_and_read_routes_do_not_dispatch_work() {
    let app = http_router(|| Provider::Ready {
        transport: Arc::new(Reads),
        data_dir: "/".into(),
    });
    let fixture: Value = serde_json::from_str(SAMPLES).unwrap();
    assert_eq!(fixture["samples"].as_array().unwrap().len(), 6);
    for path in [
        "/identity",
        "/contact",
        "/relay",
        "/history?as=alice&limit=20",
        "/outbox",
    ] {
        let (status, body) = get(&app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        if path.starts_with("/history") {
            assert_eq!(body["data"], fixture["samples"]);
        }
    }
}
