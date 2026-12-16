//! Today's briefing. The daemon fetches that date's mushroom daily briefing
//! (`get_daily_briefing`; Sin90 cannot open a network connection) and forwards
//! its items to `POST /api/v1/sin90/briefings/generate`. The blog already cuts
//! the issue by date, so nothing is filtered by the local calendar again.
//! A day with no items is still forwarded as an empty list; an issue the blog
//! cannot serve yet (its window is still open) is `feed_unavailable`. Sin90's status and body are returned unchanged.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent24_os_proto::drain::DrainState;
use agent24_os_proto::kernel_call::{
    KernelCallError, KernelLimits, KernelRequest, KernelRequestIds, send_kernel_request_body,
};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::server::{AppState, error_response};

/// Public site of the mushroom blog. The daily briefing is `{origin}/api/mcp`.
pub const FEED_ORIGIN: &str = "https://blog.mushroom.cv";
const FEED_PATH: &str = "/api/mcp";
const FEED_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ITEMS: usize = 50;
const MAX_REQUEST_BYTES: usize = 4096;
const SIN90_MODULE: &str = "sin90";
const SIN90_PATH: &str = "/api/v1/sin90/briefings/generate";
/// Sin90 writes need the human actor key. Only the desktop holds it, so the
/// caller's header is passed on unchanged and never stored here.
const ACTOR_KEY_HEADER: &str = "x-sin90-actor-key";
/// Sin90 distills up to 50 posts with a local model in this one call, so it
/// waits longer than a normal kernel round trip.
const SIN90_DEADLINE: Duration = Duration::from_secs(120);

#[derive(Debug, Deserialize)]
struct GenerateRequest {
    date: Option<String>,
}

/// Fields Sin90 accepts on each item. Unknown keys are rejected upstream, so
/// only these are serialized, and optional ones are omitted when absent.
#[derive(Debug, Serialize)]
struct Sin90Item {
    id: String,
    title: String,
    description: String,
    tags: Vec<String>,
    category: String,
    pub_date: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    one_liner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confidence: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DailyBriefing {
    #[serde(default)]
    items: Vec<BriefingItem>,
}

/// One entry from `get_daily_briefing`. Extra keys are ignored.
#[derive(Debug, Deserialize)]
struct BriefingItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    one_liner: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    source_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    confidence: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RpcEnvelope {
    result: Option<RpcResult>,
}

#[derive(Debug, Deserialize)]
struct RpcResult {
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default)]
    content: Vec<RpcContent>,
}

#[derive(Debug, Deserialize)]
struct RpcContent {
    text: String,
}

struct HookInner {
    base: String,
    calls: AtomicUsize,
    last_body: Mutex<Vec<u8>>,
    last_actor_key: Mutex<Option<String>>,
    status: u16,
    response: Vec<u8>,
}

static HOOK: Mutex<Option<Arc<HookInner>>> = Mutex::new(None);

fn hook() -> Option<Arc<HookInner>> {
    HOOK.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn feed_base() -> String {
    hook()
        .map(|hook| hook.base.clone())
        .unwrap_or_else(|| FEED_ORIGIN.to_owned())
}

pub async fn generate(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    let actor_key = headers.get(ACTOR_KEY_HEADER).cloned();
    let bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid_request", "请求体过大");
        }
    };
    let date = match requested_date(&bytes) {
        Ok(date) => date,
        Err(response) => return *response,
    };
    let items = match fetch_items(&date).await {
        Ok(items) => items,
        Err(message) => {
            return error_response(StatusCode::BAD_GATEWAY, "feed_unavailable", &message);
        }
    };
    let payload = json!({
        "date": date,
        "source": "mushroom",
        "items": items,
    });
    let bytes = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not encode the briefing request",
            );
        }
    };
    call_sin90(&state, bytes, actor_key).await
}

fn requested_date(bytes: &[u8]) -> Result<String, Box<Response>> {
    if bytes.is_empty() {
        return Ok(local_today());
    }
    let parsed: GenerateRequest = serde_json::from_slice(bytes).map_err(|_| {
        Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "date must be YYYY-MM-DD",
        ))
    })?;
    match parsed.date {
        None => Ok(local_today()),
        Some(date) if is_date(&date) => Ok(date),
        Some(_) => Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "date must be YYYY-MM-DD",
        ))),
    }
}

fn is_date(value: &str) -> bool {
    let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") else {
        return false;
    };
    date.format("%Y-%m-%d").to_string() == value
}

fn local_today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

async fn fetch_items(date: &str) -> Result<Vec<Sin90Item>, String> {
    let client = reqwest::Client::builder()
        .timeout(FEED_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "feed client unavailable".to_owned())?;
    let url = format!("{}{FEED_PATH}", feed_base());
    let response = client
        .post(url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_daily_briefing",
                "arguments": { "date": date }
            }
        }))
        .send()
        .await
        .map_err(|_| "feed request failed".to_owned())?;
    if !response.status().is_success() {
        return Err(format!("feed status {}", response.status().as_u16()));
    }
    let envelope: RpcEnvelope = response
        .json()
        .await
        .map_err(|_| "feed response was not JSON".to_owned())?;
    let Some(result) = envelope.result else {
        return Err("feed response had no text".to_owned());
    };
    // A tool error means the blog could not serve this issue (its window has
    // not closed yet, or the date is invalid). That is not an empty day.
    if result.is_error {
        return Err("the blog has no finished briefing for this date yet".to_owned());
    }
    let text = result
        .content
        .into_iter()
        .next()
        .map(|content| content.text)
        .ok_or_else(|| "feed response had no text".to_owned())?;
    let briefing: DailyBriefing =
        serde_json::from_str(&text).map_err(|_| "feed text was not a daily briefing".to_owned())?;
    Ok(select_items(briefing.items))
}

fn select_items(items: Vec<BriefingItem>) -> Vec<Sin90Item> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.id.clone()))
        .filter_map(to_item)
        .take(MAX_ITEMS)
        .collect()
}

fn to_item(item: BriefingItem) -> Option<Sin90Item> {
    if item.id.is_empty() || item.title.is_empty() || !is_http_url(&item.source_url) {
        return None;
    }
    Some(Sin90Item {
        id: item.id,
        title: item.title,
        description: item.detail.unwrap_or_default(),
        tags: item.tags.unwrap_or_default(),
        category: String::new(),
        pub_date: item.published_at.unwrap_or_default(),
        url: item.source_url,
        one_liner: item.one_liner,
        domain: item.domain,
        confidence: accepted_confidence(item.confidence),
    })
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn accepted_confidence(value: Option<String>) -> Option<String> {
    match value.as_deref() {
        Some("verified" | "reported") => value,
        _ => None,
    }
}

async fn call_sin90(state: &AppState, body: Vec<u8>, actor_key: Option<HeaderValue>) -> Response {
    if let Some(hook) = hook() {
        hook.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut last) = hook.last_body.lock() {
            *last = body;
        }
        if let Ok(mut last) = hook.last_actor_key.lock() {
            *last = actor_key.and_then(|key| key.to_str().ok().map(str::to_owned));
        }
        return Response::builder()
            .status(hook.status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(hook.response.clone()))
            .unwrap_or_else(|_| {
                error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "could not build the briefing response",
                )
            });
    }
    let Some(current) = state
        .supervisors
        .as_ref()
        .and_then(|supervisors| supervisors.running_slot(SIN90_MODULE))
    else {
        return agent24_domain::http::module_unavailable(SIN90_MODULE);
    };
    let generation = current.get();
    if generation.state() != DrainState::Running {
        return agent24_domain::http::module_unavailable(SIN90_MODULE);
    }
    let request = KernelRequest {
        path: SIN90_PATH.to_owned(),
        extra_headers: actor_key
            .map(|key| (HeaderName::from_static(ACTOR_KEY_HEADER), key))
            .into_iter()
            .collect(),
        body: axum::body::Bytes::from(body),
    };
    let limits = KernelLimits {
        total: SIN90_DEADLINE,
        max_response_bytes: agent24_domain::http::MAX_BODY_BYTES,
    };
    let ids = KernelRequestIds::new_random();
    let started = std::time::Instant::now();
    let result = send_kernel_request_body(&generation, &ids, request, limits).await;
    tracing::info!(
        elapsed_ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        "briefing: sin90 generate returned"
    );
    match result {
        Ok(response) => Response::builder()
            .status(response.status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(response.body))
            .unwrap_or_else(|_| {
                error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "could not build the briefing response",
                )
            }),
        // Sin90 may still finish and save after this; the next read of today's briefing shows it.
        Err(KernelCallError::Timeout) => error_response(
            StatusCode::GATEWAY_TIMEOUT,
            "upstream_timeout",
            "Sin90 did not finish the briefing in time",
        ),
        Err(_) => agent24_domain::http::module_unavailable(SIN90_MODULE),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use axum::Router;
    use axum::http::Request;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            *HOOK.lock().unwrap() = None;
        }
    }

    fn install_hook(base: &str, status: u16, response: Vec<u8>) -> (Reset, Arc<HookInner>) {
        let inner = Arc::new(HookInner {
            base: base.to_owned(),
            calls: AtomicUsize::new(0),
            last_body: Mutex::new(Vec::new()),
            last_actor_key: Mutex::new(None),
            status,
            response,
        });
        *HOOK.lock().unwrap() = Some(Arc::clone(&inner));
        (Reset, inner)
    }

    fn briefing_item(
        id: &str,
        domain: Option<&str>,
        url: &str,
        confidence: Option<&str>,
    ) -> BriefingItem {
        BriefingItem {
            id: id.to_owned(),
            domain: domain.map(str::to_owned),
            title: format!("title {id}"),
            one_liner: Some(format!("line {id}")),
            detail: Some("detail".to_owned()),
            source_url: url.to_owned(),
            published_at: Some("2026-12-16T01:00:00Z".to_owned()),
            tags: Some(vec!["news".to_owned()]),
            confidence: confidence.map(str::to_owned),
        }
    }

    #[test]
    fn select_keeps_blog_order_drops_bad_rows_and_stops_at_50() {
        let mut items = vec![
            briefing_item(
                "world",
                Some("world"),
                "https://example.com/world",
                Some("verified"),
            ),
            briefing_item(
                "tech",
                Some("tech"),
                "http://example.com/tech",
                Some("reported"),
            ),
            briefing_item(
                "world",
                Some("world"),
                "https://example.com/dup",
                Some("verified"),
            ),
            briefing_item(
                "ftp",
                Some("world"),
                "ftp://example.com/x",
                Some("verified"),
            ),
            briefing_item("rel", Some("world"), "/blog/rel/", Some("verified")),
        ];
        let mut empty_id = briefing_item("", Some("world"), "https://example.com/empty", None);
        empty_id.id.clear();
        empty_id.title = "empty".to_owned();
        items.push(empty_id);
        let mut empty_title =
            briefing_item("notitle", Some("world"), "https://example.com/t", None);
        empty_title.title.clear();
        items.push(empty_title);
        for n in 0..60 {
            items.push(briefing_item(
                &format!("n{n}"),
                Some("tech"),
                &format!("https://example.com/n{n}"),
                Some("verified"),
            ));
        }
        let selected = select_items(items);
        assert_eq!(selected.len(), 50);
        assert_eq!(selected[0].id, "world");
        assert_eq!(selected[0].domain.as_deref(), Some("world"));
        assert_eq!(selected[0].url, "https://example.com/world");
        assert_eq!(selected[0].confidence.as_deref(), Some("verified"));
        assert_eq!(selected[1].id, "tech");
        assert_eq!(selected[1].url, "http://example.com/tech");
        assert!(
            selected
                .iter()
                .all(|item| item.id != "ftp" && item.id != "rel")
        );
        assert_eq!(selected.last().unwrap().id, "n47");
    }

    #[test]
    fn an_illegal_confidence_is_omitted_and_an_id_is_sent_once() {
        let mut odd = briefing_item("ok", Some("world"), "https://example.com/ok", Some("high"));
        odd.one_liner = None;
        odd.domain = None;
        odd.detail = None;
        odd.tags = None;
        odd.published_at = None;
        let again = briefing_item(
            "ok",
            Some("world"),
            "https://example.com/again",
            Some("verified"),
        );
        let selected = select_items(vec![odd, again]);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "ok");
        assert!(selected[0].confidence.is_none());
        assert!(selected[0].one_liner.is_none());
        assert!(selected[0].domain.is_none());
        assert_eq!(selected[0].description, "");
        assert!(selected[0].tags.is_empty());
        assert_eq!(selected[0].category, "");
        assert_eq!(selected[0].pub_date, "");
        let sent = serde_json::to_value(&selected[0]).unwrap();
        assert!(sent.get("confidence").is_none());
        assert!(sent.get("one_liner").is_none());
        assert!(sent.get("domain").is_none());
        assert!(sent.get("detail").is_none());
        assert!(sent.get("source_url").is_none());
        assert!(sent.get("published_at").is_none());
    }

    fn daily_body(items: Value) -> String {
        let text = serde_json::to_string(&json!({
            "date": "2026-12-16",
            "general": ["world-1"],
            "items": items,
            "missing": ["markets"],
            "dropped": ["old"],
            "note": "ignored"
        }))
        .unwrap();
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": text }] }
        })
        .to_string()
    }

    async fn post(state: &AppState, body: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/briefings/generate")
            .header("authorization", "Bearer testtoken")
            .header("content-type", "application/json")
            .header(ACTOR_KEY_HEADER, "human-key")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = crate::server::build_router_with_modules(state.clone(), Router::new())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, value)
    }

    async fn serve_feed(status: StatusCode, body: String) -> (String, Arc<Mutex<String>>) {
        let seen = Arc::new(Mutex::new(String::new()));
        let record = Arc::clone(&seen);
        let app = Router::new().route(
            "/api/mcp",
            axum::routing::post(move |request: Request<Body>| {
                let body = body.clone();
                let record = Arc::clone(&record);
                async move {
                    let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap_or_default();
                    *record.lock().unwrap() = String::from_utf8_lossy(&bytes).into_owned();
                    (status, body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    #[tokio::test]
    async fn a_feed_failure_is_502_and_does_not_call_sin90() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let (base, _) = serve_feed(StatusCode::INTERNAL_SERVER_ERROR, "nope".to_owned()).await;
        let (_reset, hook) =
            install_hook(&base, 200, br#"{"date":"2026-12-03","items":[]}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "feed_unavailable");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);

        let (_reset, hook) = install_hook("http://127.0.0.1:1", 200, br#"{"ok":true}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "feed_unavailable");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_daily_briefing_is_forwarded_and_the_sin90_body_is_returned() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let items = json!([
            {
                "id": "world-1",
                "domain": "world",
                "title": "世界",
                "one_liner": "一句世界",
                "detail": "世界详情",
                "source_url": "https://example.com/world",
                "published_at": "2026-01-02T00:00:00Z",
                "tags": ["news"],
                "confidence": "verified",
                "ignored_field": true
            },
            {
                "id": "tech-1",
                "domain": "tech",
                "title": "技术",
                "one_liner": "一句技术",
                "detail": "技术详情",
                "source_url": "http://example.com/tech",
                "published_at": "2026-12-16T02:00:00Z",
                "tags": ["ai"],
                "confidence": "reported"
            }
        ]);
        let (base, seen) = serve_feed(StatusCode::OK, daily_body(items)).await;
        let sin90 = json!({
            "date": "2026-12-16",
            "opening": "今天 2 条。",
            "items": [],
            "model": "test",
            "generated_at": "2026-12-16T08:00:00+07:00",
            "reason": null
        });
        let (_reset, hook) = install_hook(&base, 200, serde_json::to_vec(&sin90).unwrap());
        let (status, body) = post(&state, r#"{"date":"2026-12-16"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, sin90);
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            hook.last_actor_key.lock().unwrap().as_deref(),
            Some("human-key")
        );
        let asked: Value = serde_json::from_str(&seen.lock().unwrap()).unwrap();
        assert_eq!(asked["method"], "tools/call");
        assert_eq!(asked["params"]["name"], "get_daily_briefing");
        assert_eq!(asked["params"]["arguments"]["date"], "2026-12-16");
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(sent["source"], "mushroom");
        assert_eq!(sent["date"], "2026-12-16");
        assert!(sent.get("general").is_none());
        assert_eq!(
            sent["items"],
            json!([
                {
                    "id": "world-1",
                    "title": "世界",
                    "description": "世界详情",
                    "tags": ["news"],
                    "category": "",
                    "pub_date": "2026-01-02T00:00:00Z",
                    "url": "https://example.com/world",
                    "one_liner": "一句世界",
                    "domain": "world",
                    "confidence": "verified"
                },
                {
                    "id": "tech-1",
                    "title": "技术",
                    "description": "技术详情",
                    "tags": ["ai"],
                    "category": "",
                    "pub_date": "2026-12-16T02:00:00Z",
                    "url": "http://example.com/tech",
                    "one_liner": "一句技术",
                    "domain": "tech",
                    "confidence": "reported"
                }
            ])
        );

        let (empty, _) = serve_feed(StatusCode::OK, daily_body(json!([]))).await;
        let (_reset, hook) = install_hook(&empty, 200, br#"{"reason":"no_new_items"}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-16"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reason"], "no_new_items");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(sent["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn an_unfinished_issue_is_502_and_does_not_call_sin90() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "isError": true, "content": [{ "type": "text", "text": "briefing 2026-12-16 is not closed yet" }] }
        })
        .to_string();
        let (base, _) = serve_feed(StatusCode::OK, body).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"reason":"no_new_items"}"#.to_vec());
        let (status, response) = post(&state, r#"{"date":"2026-12-16"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(response["error"]["code"], "feed_unavailable");
        assert!(
            !response["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("not closed yet")
        );
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_day_without_items_forwards_an_empty_list() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let text = json!({
            "date": "2026-12-16",
            "general": [],
            "items": [],
            "missing": [{ "domain": "world", "reason": "HTTP 404" }]
        })
        .to_string();
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": text }] }
        })
        .to_string();
        let (base, _) = serve_feed(StatusCode::OK, body).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"reason":"no_new_items"}"#.to_vec());
        let (status, response) = post(&state, r#"{"date":"2026-12-16"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["reason"], "no_new_items");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(sent["date"], "2026-12-16");
        assert_eq!(sent["source"], "mushroom");
        assert_eq!(sent["items"], json!([]));
    }

    #[tokio::test]
    async fn bad_rows_are_not_forwarded() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let items = json!([
            {
                "id": "ok",
                "domain": "world",
                "title": "留下",
                "one_liner": "一句",
                "detail": "详情",
                "source_url": "https://example.com/ok",
                "published_at": "2026-12-16T03:00:00Z",
                "tags": ["news"],
                "confidence": "high"
            },
            {
                "id": "ok",
                "domain": "world",
                "title": "重复",
                "detail": "不应出现",
                "source_url": "https://example.com/dup",
                "confidence": "verified"
            },
            {
                "id": "mail",
                "title": "丢掉",
                "detail": "非 http",
                "source_url": "mailto:ed@example.com"
            },
            {
                "id": "rel",
                "title": "相对",
                "source_url": "/blog/rel/"
            }
        ]);
        let (base, _) = serve_feed(StatusCode::OK, daily_body(items)).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"ok":true}"#.to_vec());
        let (status, _) = post(&state, r#"{"date":"2026-12-16"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(
            sent["items"],
            json!([
                {
                    "id": "ok",
                    "title": "留下",
                    "description": "详情",
                    "tags": ["news"],
                    "category": "",
                    "pub_date": "2026-12-16T03:00:00Z",
                    "url": "https://example.com/ok",
                    "one_liner": "一句",
                    "domain": "world"
                }
            ])
        );
    }

    #[tokio::test]
    async fn an_unparseable_feed_is_502_and_does_not_call_sin90() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let (base, _) = serve_feed(StatusCode::OK, "not-json".to_owned()).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"ok":true}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "feed_unavailable");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);

        let text = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": "not-json" }] }
        })
        .to_string();
        let (base, _) = serve_feed(StatusCode::OK, text).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"ok":true}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "feed_unavailable");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
    }
}
