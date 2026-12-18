//! Today's briefing. The daemon fetches that date's mushroom daily briefing
//! (`get_daily_briefing`; Sin90 cannot open a network connection) and forwards
//! its items to `POST /api/v1/sin90/briefings/generate`. The blog already cuts
//! the issue by date, so nothing is filtered by the local calendar again.
//! A day with no items is still forwarded as an empty list; an issue the blog
//! cannot serve yet (its window is still open) is `feed_unavailable`. Sin90's status and body are returned unchanged.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
/// Sin90 distills up to 50 posts with a local model in this one call. Right
/// after a restart the model is still loading from disk, which alone can take
/// minutes, so this only guards against a call that never returns — it is not
/// a performance budget. (Was 120s: a cold start at 2m01s failed for no reason.)
const SIN90_DEADLINE: Duration = Duration::from_secs(30 * 60);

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
    /// Blog `missing[]`. Each entry is `{domain}` or, in older payloads, a bare name.
    #[serde(default)]
    /// Only shown in the progress; read leniently so a malformed list never
    /// fails the briefing itself.
    missing: Option<Vec<serde_json::Value>>,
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
    /// Set when the Sin90 call begins, so a test can read `distilling` first.
    entered: AtomicBool,
    /// Test-only pause inside the Sin90 call. Production hooks leave this empty.
    hold: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

static HOOK: Mutex<Option<Arc<HookInner>>> = Mutex::new(None);

/// Latest generate attempt in this process. Not written to disk.
struct Progress {
    date: String,
    stage: String,
    started_at_ms: u64,
    stage_at_ms: u64,
    total: Option<u32>,
    by_domain: Vec<(String, u32)>,
    missing: Vec<String>,
    error: Option<String>,
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn progress_lock() -> std::sync::MutexGuard<'static, Option<Progress>> {
    PROGRESS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn begin_progress(date: &str) {
    let now = now_ms();
    *progress_lock() = Some(Progress {
        date: date.to_owned(),
        stage: "fetching".to_owned(),
        started_at_ms: now,
        stage_at_ms: now,
        total: None,
        by_domain: Vec::new(),
        missing: Vec::new(),
        error: None,
    });
}

fn note_distilling(total: u32, by_domain: Vec<(String, u32)>, missing: Vec<String>) {
    let mut slot = progress_lock();
    let Some(progress) = slot.as_mut() else {
        return;
    };
    progress.stage = "distilling".to_owned();
    progress.stage_at_ms = now_ms();
    progress.total = Some(total);
    progress.by_domain = by_domain;
    progress.missing = missing;
    progress.error = None;
}

fn note_done() {
    let mut slot = progress_lock();
    let Some(progress) = slot.as_mut() else {
        return;
    };
    progress.stage = "done".to_owned();
    progress.stage_at_ms = now_ms();
    progress.error = None;
}

fn note_failed(code: &str) {
    let mut slot = progress_lock();
    let Some(progress) = slot.as_mut() else {
        return;
    };
    progress.stage = "failed".to_owned();
    progress.stage_at_ms = now_ms();
    progress.error = Some(code.to_owned());
}

fn note_http(status: u16, body: &[u8]) {
    if (200..300).contains(&status) {
        note_done();
    } else {
        note_failed(&upstream_error_code(body));
    }
}

/// Sin90's `error.code`, or `upstream_error` when the body has none.
fn upstream_error_code(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str())
                .map(str::to_owned)
        })
        .filter(|code| !code.is_empty())
        .unwrap_or_else(|| "upstream_error".to_owned())
}

fn progress_body() -> serde_json::Value {
    let now = now_ms();
    let slot = progress_lock();
    let progress = slot.as_ref().map(|progress| {
        json!({
            "date": progress.date,
            "stage": progress.stage,
            "elapsed_ms": now.saturating_sub(progress.started_at_ms),
            "stage_elapsed_ms": now.saturating_sub(progress.stage_at_ms),
            "total": progress.total,
            "by_domain": progress.by_domain.iter().map(|(domain, count)| json!({
                "domain": domain,
                "count": count,
            })).collect::<Vec<_>>(),
            "missing": progress.missing,
            "error": progress.error,
        })
    });
    json!({ "progress": progress })
}

pub async fn progress(State(_state): State<AppState>) -> Response {
    let bytes =
        serde_json::to_vec(&progress_body()).unwrap_or_else(|_| br#"{"progress":null}"#.to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not build the progress response",
            )
        })
}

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
    begin_progress(&date);
    let fetched = match fetch_items(&date).await {
        Ok(fetched) => fetched,
        Err(message) => {
            note_failed("feed_unavailable");
            return error_response(StatusCode::BAD_GATEWAY, "feed_unavailable", &message);
        }
    };
    let total = u32::try_from(fetched.items.len()).unwrap_or(u32::MAX);
    note_distilling(total, domain_counts(&fetched.items), fetched.missing);
    let payload = json!({
        "date": date,
        "source": "mushroom",
        "items": fetched.items,
    });
    let bytes = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(_) => {
            note_failed("internal");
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

struct FetchedBriefing {
    items: Vec<Sin90Item>,
    missing: Vec<String>,
}

fn missing_domains(entries: Option<Vec<serde_json::Value>>) -> Vec<String> {
    entries
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| match entry {
            serde_json::Value::String(name) => Some(name.as_str()),
            serde_json::Value::Object(map) => map.get("domain").and_then(|domain| domain.as_str()),
            _ => None,
        })
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn domain_key(domain: &Option<String>) -> String {
    match domain.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => "other".to_owned(),
    }
}

/// Counts by domain in the order the blog returned the forwarded items.
fn domain_counts(items: &[Sin90Item]) -> Vec<(String, u32)> {
    let mut counts = Vec::<(String, u32)>::new();
    for item in items {
        let key = domain_key(&item.domain);
        if let Some((_, count)) = counts.iter_mut().find(|(name, _)| name == &key) {
            *count = count.saturating_add(1);
        } else {
            counts.push((key, 1));
        }
    }
    counts
}

async fn fetch_items(date: &str) -> Result<FetchedBriefing, String> {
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
    let missing = missing_domains(briefing.missing);
    Ok(FetchedBriefing {
        items: select_items(briefing.items),
        missing,
    })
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
        hook.entered.store(true, Ordering::SeqCst);
        let hold = hook
            .hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(release) = hold {
            let _ = release.await;
        }
        note_http(hook.status, &hook.response);
        return Response::builder()
            .status(hook.status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(hook.response.clone()))
            .unwrap_or_else(|_| {
                note_failed("internal");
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
        note_failed("module_unavailable");
        return agent24_domain::http::module_unavailable(SIN90_MODULE);
    };
    let generation = current.get();
    if generation.state() != DrainState::Running {
        note_failed("module_unavailable");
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
        Ok(response) => {
            note_http(response.status.as_u16(), &response.body);
            Response::builder()
                .status(response.status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(response.body))
                .unwrap_or_else(|_| {
                    note_failed("internal");
                    error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal",
                        "could not build the briefing response",
                    )
                })
        }
        // Sin90 may still finish and save after this; the next read of today's briefing shows it.
        Err(KernelCallError::Timeout) => {
            note_failed("upstream_timeout");
            error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "Sin90 did not finish the briefing in time",
            )
        }
        Err(_) => {
            note_failed("module_unavailable");
            agent24_domain::http::module_unavailable(SIN90_MODULE)
        }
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
            *PROGRESS.lock().unwrap() = None;
        }
    }

    fn install_hook(base: &str, status: u16, response: Vec<u8>) -> (Reset, Arc<HookInner>) {
        install_hook_with(base, status, response, None)
    }

    fn install_hook_with(
        base: &str,
        status: u16,
        response: Vec<u8>,
        hold: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> (Reset, Arc<HookInner>) {
        let inner = Arc::new(HookInner {
            base: base.to_owned(),
            calls: AtomicUsize::new(0),
            last_body: Mutex::new(Vec::new()),
            last_actor_key: Mutex::new(None),
            status,
            response,
            entered: AtomicBool::new(false),
            hold: Mutex::new(hold),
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

    async fn get_progress(state: &AppState) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("GET")
            .uri("/api/v1/briefings/progress")
            .header("authorization", "Bearer testtoken")
            .body(Body::empty())
            .unwrap();
        let response = crate::server::build_router_with_modules(state.clone(), Router::new())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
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
        let (_, progress) = get_progress(&state).await;
        assert_eq!(progress["progress"]["stage"], "failed");
        assert_eq!(progress["progress"]["error"], "feed_unavailable");
        assert!(progress["progress"]["total"].is_null());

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
    async fn a_malformed_missing_list_does_not_fail_the_briefing() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        for missing in [json!(null), json!([{ "domain": 5 }, "local-llm", 7])] {
            let text = json!({
                "date": "2026-12-16",
                "items": [{
                    "id": "w1",
                    "domain": "world",
                    "title": "标题",
                    "one_liner": "一句",
                    "source_url": "https://example.com/w1"
                }],
                "missing": missing
            })
            .to_string();
            let body = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "content": [{ "type": "text", "text": text }] }
            })
            .to_string();
            let (base, _) = serve_feed(StatusCode::OK, body).await;
            let (_reset, hook) = install_hook(&base, 200, br#"{"items":[]}"#.to_vec());
            let (status, _) = post(&state, r#"{"date":"2026-12-16"}"#).await;
            assert_eq!(status, StatusCode::OK);
            let sent: Value = serde_json::from_slice(&hook.last_body.lock().unwrap()).unwrap();
            assert_eq!(sent["items"].as_array().unwrap().len(), 1);
        }
        assert_eq!(
            missing_domains(Some(vec![
                json!({ "domain": 5 }),
                json!("local-llm"),
                json!(7)
            ])),
            vec!["local-llm".to_owned()]
        );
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

    #[tokio::test]
    async fn progress_is_null_until_generate_runs() {
        let _gate = GATE.lock().await;
        *PROGRESS.lock().unwrap() = None;
        let state = crate::server::tests::state().await;
        let (status, body) = get_progress(&state).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["progress"].is_null());
    }

    #[tokio::test]
    async fn a_successful_generate_shows_distilling_counts_then_done() {
        let _gate = GATE.lock().await;
        let state = crate::server::tests::state().await;
        let items = json!([
            {
                "id": "w1",
                "domain": "world",
                "title": "世界",
                "detail": "详情",
                "source_url": "https://example.com/w1",
                "published_at": "2026-12-16T01:00:00Z",
                "tags": ["news"],
                "confidence": "verified"
            },
            {
                "id": "blank",
                "domain": "",
                "title": "未分栏",
                "detail": "详情",
                "source_url": "https://example.com/blank",
                "published_at": "2026-12-16T01:00:00Z",
                "tags": [],
                "confidence": "reported"
            },
            {
                "id": "eth",
                "domain": "ethereum",
                "title": "以太坊",
                "detail": "详情",
                "source_url": "https://example.com/eth",
                "published_at": "2026-12-16T01:00:00Z",
                "tags": [],
                "confidence": "reported"
            },
            {
                "id": "w2",
                "domain": "world",
                "title": "世界二",
                "detail": "详情",
                "source_url": "https://example.com/w2",
                "published_at": "2026-12-16T01:00:00Z",
                "tags": [],
                "confidence": "verified"
            }
        ]);
        let text = serde_json::to_string(&json!({
            "date": "2026-12-16",
            "items": items,
            "missing": [{ "domain": "markets" }, { "domain": " " }, { "domain": "world" }]
        }))
        .unwrap();
        let feed = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": text }] }
        })
        .to_string();
        let (base, _) = serve_feed(StatusCode::OK, feed).await;
        let (release, hold) = tokio::sync::oneshot::channel::<()>();
        let sin90 = br#"{"date":"2026-12-16","opening":"ok","items":[]}"#.to_vec();
        let (_reset, hook) = install_hook_with(&base, 200, sin90, Some(hold));
        let task_state = state.clone();
        let job = tokio::spawn(async move { post(&task_state, r#"{"date":"2026-12-16"}"#).await });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !hook.entered.load(Ordering::SeqCst) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "sin90 was not called"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, progress) = get_progress(&state).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(progress["progress"]["stage"], "distilling");
        assert_eq!(progress["progress"]["date"], "2026-12-16");
        assert_eq!(progress["progress"]["total"], 4);
        assert!(progress["progress"]["error"].is_null());
        assert_eq!(
            progress["progress"]["by_domain"],
            json!([
                { "domain": "world", "count": 2 },
                { "domain": "other", "count": 1 },
                { "domain": "ethereum", "count": 1 }
            ])
        );
        assert_eq!(progress["progress"]["missing"], json!(["markets", "world"]));
        release.send(()).unwrap();
        let (status, body) = job.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["opening"], "ok");
        let (_, progress) = get_progress(&state).await;
        assert_eq!(progress["progress"]["stage"], "done");
        assert!(progress["progress"]["error"].is_null());
        assert_eq!(progress["progress"]["total"], 4);
    }
}
