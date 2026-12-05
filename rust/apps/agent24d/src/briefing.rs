//! Today's briefing. The daemon fetches the mushroom feed (Sin90 cannot open
//! a network connection) and forwards the day's items to
//! `POST /api/v1/sin90/briefings/generate`. Sin90's status and body are
//! returned unchanged.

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

/// Public site. Relative feed urls are completed against this host.
pub const FEED_ORIGIN: &str = "https://blog.mushroom.cv";
const FEED_PATH: &str = "/api/mcp";
const FEED_LIMIT: u32 = 50;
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

#[derive(Debug, Serialize)]
struct Sin90Item {
    id: String,
    title: String,
    description: String,
    tags: Vec<String>,
    category: String,
    pub_date: String,
    url: String,
}

#[derive(Debug, Deserialize)]
struct FeedFile {
    results: Vec<FeedItem>,
}

#[derive(Debug, Deserialize)]
struct FeedItem {
    id: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    category: Option<String>,
    #[serde(rename = "pubDate")]
    pub_date: String,
    /// When the post went live. Absent on posts older than the field.
    #[serde(rename = "publishedAt", default)]
    published_at: Option<String>,
    url: String,
}

#[derive(Debug, Deserialize)]
struct RpcEnvelope {
    result: Option<RpcResult>,
}

#[derive(Debug, Deserialize)]
struct RpcResult {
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
            "params": { "name": "list_recent", "arguments": { "limit": FEED_LIMIT } }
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
    let text = envelope
        .result
        .and_then(|result| result.content.into_iter().next())
        .map(|content| content.text)
        .ok_or_else(|| "feed response had no text".to_owned())?;
    let feed: FeedFile =
        serde_json::from_str(&text).map_err(|_| "feed text was not a result list".to_owned())?;
    Ok(select_items(date, feed.results))
}

fn select_items(date: &str, results: Vec<FeedItem>) -> Vec<Sin90Item> {
    let mut seen = std::collections::HashSet::new();
    results
        .into_iter()
        .filter(|item| published_day(item) == date)
        .filter(|item| seen.insert(item.id.clone()))
        .filter_map(to_item)
        .take(MAX_ITEMS)
        .collect()
}

/// The user's local day the post went live. `pubDate` is a bare date at UTC
/// midnight, so it is used as written when `publishedAt` is missing or unreadable.
fn published_day(item: &FeedItem) -> String {
    item.published_at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|| {
            item.pub_date
                .split('T')
                .next()
                .unwrap_or(&item.pub_date)
                .to_owned()
        })
}

fn to_item(item: FeedItem) -> Option<Sin90Item> {
    if item.id.is_empty() || item.title.is_empty() || item.url.is_empty() {
        return None;
    }
    Some(Sin90Item {
        id: item.id,
        title: item.title,
        description: item.description.unwrap_or_default(),
        tags: item.tags.unwrap_or_default(),
        category: item.category.unwrap_or_default(),
        pub_date: item.pub_date,
        url: absolute_url(&item.url),
    })
}

fn absolute_url(url: &str) -> String {
    if url.starts_with("https://") || url.starts_with("http://") {
        url.to_owned()
    } else if let Some(rest) = url.strip_prefix('/') {
        format!("{FEED_ORIGIN}/{rest}")
    } else {
        format!("{FEED_ORIGIN}/{url}")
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

    fn item(id: &str, day: &str, url: &str) -> FeedItem {
        FeedItem {
            id: id.to_owned(),
            title: format!("title {id}"),
            description: Some("desc".to_owned()),
            tags: Some(vec!["mcp".to_owned()]),
            category: Some("Tech-News".to_owned()),
            pub_date: format!("{day}T00:00:00.000Z"),
            published_at: None,
            url: url.to_owned(),
        }
    }

    #[test]
    fn select_keeps_the_day_completes_urls_and_stops_at_50() {
        let mut results = vec![
            item("other", "2026-12-02", "/blog/other/"),
            item("keep", "2026-12-03", "/blog/keep/"),
            item("abs", "2026-12-03", "https://blog.mushroom.cv/blog/abs/"),
        ];
        for n in 0..60 {
            results.push(item(
                &format!("n{n}"),
                "2026-12-03",
                &format!("/blog/n{n}/"),
            ));
        }
        let selected = select_items("2026-12-03", results);
        assert_eq!(selected.len(), 50);
        assert_eq!(selected[0].id, "keep");
        assert_eq!(selected[0].url, "https://blog.mushroom.cv/blog/keep/");
        assert_eq!(selected[0].pub_date, "2026-12-03T00:00:00.000Z");
        assert_eq!(selected[0].description, "desc");
        assert_eq!(selected[1].id, "abs");
        assert_eq!(selected[1].url, "https://blog.mushroom.cv/blog/abs/");
        assert!(selected.iter().all(|item| item.id != "other"));
        assert_eq!(selected.last().unwrap().id, "n47");
    }

    #[test]
    fn the_day_is_when_the_post_went_live_and_an_id_is_sent_once() {
        // Noon UTC is the same calendar day in every zone from -11 to +11.
        let mut live = item("live", "2026-12-02", "/blog/live/");
        live.published_at = Some("2026-12-03T12:00:00.000Z".to_owned());
        let mut again = item("live", "2026-12-02", "/blog/live/");
        again.published_at = Some("2026-12-03T12:30:00.000Z".to_owned());
        let mut earlier = item("earlier", "2026-12-03", "/blog/earlier/");
        earlier.published_at = Some("2026-12-02T12:00:00.000Z".to_owned());
        let selected = select_items("2026-12-03", vec![live, again, earlier]);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "live");
    }

    #[test]
    fn a_date_only_pub_date_matches_and_an_empty_id_is_dropped() {
        let mut bare = item("bare", "2026-12-04", "blog/bare/");
        bare.pub_date = "2026-12-04".to_owned();
        let mut empty = item("", "2026-12-04", "/blog/x/");
        empty.id.clear();
        let selected = select_items("2026-12-04", vec![bare, empty]);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].url, "https://blog.mushroom.cv/blog/bare/");
    }

    fn feed_body(results: Value) -> String {
        let text = serde_json::to_string(&json!({ "results": results })).unwrap();
        serde_json::json!({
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

    async fn serve_feed(status: StatusCode, body: String) -> String {
        let app = Router::new().route(
            "/api/mcp",
            axum::routing::post(move || {
                let body = body.clone();
                async move { (status, body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn a_feed_failure_is_502_and_does_not_call_sin90() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let base = serve_feed(StatusCode::INTERNAL_SERVER_ERROR, "nope".to_owned()).await;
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
    async fn a_parsed_day_is_forwarded_and_the_sin90_body_is_returned() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let results = json!([
            {
                "id": "keep",
                "title": "标题",
                "description": "摘要",
                "tags": ["mcp"],
                "category": "Tech-News",
                "pubDate": "2026-12-03T00:00:00.000Z",
                "url": "/blog/keep/",
                "titleEn": "en",
                "updatedDate": "2026-12-03T01:00:00.000Z"
            },
            {
                "id": "other-day",
                "title": "别的",
                "description": "",
                "tags": [],
                "category": "Tech-News",
                "pubDate": "2026-12-02T00:00:00.000Z",
                "url": "/blog/other/"
            }
        ]);
        let base = serve_feed(StatusCode::OK, feed_body(results)).await;
        let sin90 = json!({
            "date": "2026-12-03",
            "opening": "今天 1 条。",
            "items": [{"id": "keep", "sentence": "一句。", "title": "标题", "url": "https://blog.mushroom.cv/blog/keep/", "heard": false}],
            "model": "test",
            "generated_at": "2026-12-03T08:00:00+07:00",
            "reason": null
        });
        let (_reset, hook) = install_hook(&base, 200, serde_json::to_vec(&sin90).unwrap());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, sin90);
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            hook.last_actor_key.lock().unwrap().as_deref(),
            Some("human-key")
        );
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(sent["source"], "mushroom");
        assert_eq!(sent["date"], "2026-12-03");
        let items = sent["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "keep");
        assert_eq!(items[0]["url"], "https://blog.mushroom.cv/blog/keep/");
        assert!(items[0].get("titleEn").is_none());

        let empty = serve_feed(StatusCode::OK, feed_body(json!([]))).await;
        let (_reset, hook) = install_hook(&empty, 200, br#"{"reason":"no_new_items"}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reason"], "no_new_items");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
        assert_eq!(sent["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn an_unparseable_feed_is_502_and_does_not_call_sin90() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let base = serve_feed(StatusCode::OK, "not-json".to_owned()).await;
        let (_reset, hook) = install_hook(&base, 200, br#"{"ok":true}"#.to_vec());
        let (status, body) = post(&state, r#"{"date":"2026-12-03"}"#).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "feed_unavailable");
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
    }
}
