//! `_a24/net/fetch`: one HTTPS request made by the kernel for a sandboxed
//! module. Default deny: the module must hold the `net` capability, and the
//! URL's origin must be one of the manifest's `requires_apis`. Same floor as
//! the briefing feed client: 15 s timeout, no redirects followed, a response
//! body cap. No streaming, no cache. Every call that reaches the handler with
//! an audit store is audited (origin and path only, never the query or body).
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use agent24_domain::{Capability, Grants};
use agent24_os_proto::drain::Generation;
use agent24_os_proto::rpc::{CallFuture, ErrorKind, Handler, RpcError};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const NET_FETCH: &str = "_a24/net/fetch";
pub(crate) const NET_OFFER_PREFIX: &str = "_a24/net/";
/// Same as the briefing feed client.
pub(crate) const NET_TIMEOUT: Duration = Duration::from_secs(15);
/// The result travels back in ONE RPC frame (`MAX_FRAME_BYTES`, 1 MiB). JSON
/// escapes a control byte as `\u00XX` (6 bytes), so 160 KiB of the worst body
/// is 960 KiB, leaving room for the envelope and `content_type`.
pub(crate) const NET_MAX_RESPONSE_BYTES: usize = 160 * 1024;
const MAX_CONTENT_TYPE_BYTES: usize = 256;
const ALLOWED_HEADERS: [&str; 2] = ["content-type", "accept"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    url: String,
    method: String,
    #[serde(default)]
    headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    body: Option<String>,
}

struct Request {
    url: Url,
    post: bool,
    headers: HeaderMap,
    body: Option<String>,
}

impl Params {
    fn parse(value: Value) -> Result<Request, String> {
        let p: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let post = match p.method.as_str() {
            "GET" => false,
            "POST" => true,
            other => return Err(format!("method {other:?} is not GET or POST")),
        };
        if !post && p.body.is_some() {
            return Err("a GET request carries no body".into());
        }
        let url = Url::parse(&p.url).map_err(|e| format!("invalid url: {e}"))?;
        let mut headers = HeaderMap::new();
        for (name, value) in p.headers {
            let lower = name.to_ascii_lowercase();
            if !ALLOWED_HEADERS.contains(&lower.as_str()) {
                return Err(format!(
                    "header {name:?} is not allowed (only content-type, accept)"
                ));
            }
            let name = HeaderName::from_bytes(lower.as_bytes()).map_err(|e| e.to_string())?;
            let value = HeaderValue::from_str(&value).map_err(|e| e.to_string())?;
            headers.insert(name, value);
        }
        Ok(Request {
            url,
            post,
            headers,
            body: p.body,
        })
    }
}

/// What a mounted module may reach. Built once per mount.
#[derive(Clone)]
pub(crate) struct NetAccess {
    module: String,
    /// `Url::origin().ascii_serialization()` of each allowed site.
    origins: Arc<Vec<String>>,
    audit: agent24_store::Store,
    /// Tests only: lets a plain-http loopback server stand in for a site.
    allow_loopback_http: bool,
}

/// `None` unless the module was granted `net` and the daemon has an audit
/// store. Entries of `requires_apis` that are not absolute URLs are ignored.
pub(crate) fn net_access(
    module: &str,
    requires_apis: &[String],
    granted: &Grants,
    audit: Option<&agent24_store::Store>,
) -> Option<NetAccess> {
    if !granted.has(Capability::Net) {
        return None;
    }
    let origins = requires_apis
        .iter()
        .filter_map(|api| Url::parse(api).ok())
        .filter(|url| url.scheme() == "https")
        .map(|url| url.origin().ascii_serialization())
        .collect();
    Some(NetAccess {
        module: module.to_owned(),
        origins: Arc::new(origins),
        audit: audit?.clone(),
        allow_loopback_http: false,
    })
}

impl NetAccess {
    /// Why this URL may not be fetched, or `None` when it may.
    fn refusal(&self, url: &Url) -> Option<&'static str> {
        let loopback_test = self.allow_loopback_http
            && url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1");
        if url.scheme() != "https" && !loopback_test {
            return Some("only https URLs may be fetched");
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Some("URLs with credentials are refused");
        }
        if !loopback_test && is_private_host(url) {
            return Some("private and loopback addresses are refused");
        }
        if !self.origins.contains(&url.origin().ascii_serialization()) {
            return Some("this origin is not listed in the manifest's requires_apis");
        }
        None
    }
}

fn is_private_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return private_ip(ip);
    }
    let d = host.trim_end_matches('.').to_ascii_lowercase();
    d == "localhost" || d.ends_with(".localhost")
}

fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg & 0xfe00) == 0xfc00
                || (seg & 0xffc0) == 0xfe80
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| private_ip(IpAddr::V4(v4)))
        }
    }
}

fn forbidden(why: &str) -> RpcError {
    RpcError::application(ErrorKind::Forbidden, why)
}

fn unavailable(message: &str, cause: &str, retryable: bool) -> RpcError {
    RpcError::application(ErrorKind::Unavailable, message)
        .with_data("cause", Value::String(cause.to_owned()))
        .with_data("retryable", Value::Bool(retryable))
}

pub(crate) struct NetFetchHandler {
    pub generation: Arc<Generation>,
    pub module: String,
    pub access: Option<NetAccess>,
    /// Audits refusals of a module that holds no `net` access.
    pub audit: Option<agent24_store::Store>,
}

async fn audit(store: &agent24_store::Store, module: &str, url: Option<&Url>, outcome: Value) {
    let detail = json!({
        "module": module,
        "origin": url.map(|u| u.origin().ascii_serialization()),
        "path": url.map(Url::path),
        "outcome": outcome,
    });
    let now = chrono::Utc::now().to_rfc3339();
    if let Err(error) = store
        .append_audit(&now, module, "module.net_fetch", &detail)
        .await
    {
        tracing::error!(module, %error, "a module net fetch could not be audited");
    }
}

async fn send(req: Request) -> Result<Value, RpcError> {
    let client = reqwest::Client::builder()
        .timeout(NET_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| RpcError::internal("net client unavailable"))?;
    let mut builder = if req.post {
        client.post(req.url)
    } else {
        client.get(req.url)
    }
    .headers(req.headers);
    if let Some(body) = req.body {
        builder = builder.body(body);
    }
    let mut response = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            RpcError::application(ErrorKind::Timeout, "the site did not answer in time")
        } else {
            unavailable(
                "the request did not reach the site",
                "request_rejected",
                true,
            )
        }
    })?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= MAX_CONTENT_TYPE_BYTES)
        .map(str::to_owned);
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > NET_MAX_RESPONSE_BYTES {
                    return Err(unavailable(
                        "the response body exceeds 160 KiB",
                        "response_too_large",
                        false,
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) if e.is_timeout() => {
                return Err(RpcError::application(
                    ErrorKind::Timeout,
                    "the site did not answer in time",
                ));
            }
            Err(_) => {
                return Err(unavailable(
                    "the response was cut off",
                    "request_rejected",
                    true,
                ));
            }
        }
    }
    Ok(result_value(status, content_type, &body))
}

fn result_value(status: u16, content_type: Option<String>, body: &[u8]) -> Value {
    json!({
        "status": status,
        "content_type": content_type,
        "body": String::from_utf8_lossy(body),
    })
}

impl Handler for NetFetchHandler {
    fn check_params(&self, params: &Value) -> Result<(), String> {
        Params::parse(params.clone()).map(|_| ())
    }

    fn call(&self, params: Value) -> CallFuture {
        let parsed = Params::parse(params);
        let access = self.access.clone();
        let audit_store = self.audit.clone();
        let module = self.module.clone();
        let generation = self.generation.clone();
        Box::pin(async move {
            let req = parsed.map_err(RpcError::invalid_params)?;
            let Some(access) = access else {
                if let Some(store) = &audit_store {
                    audit(
                        store,
                        &module,
                        Some(&req.url),
                        json!({"refused": "no net capability"}),
                    )
                    .await;
                }
                return Err(forbidden("net was not granted"));
            };
            if crate::kernel_consent::live_denies(&access.module, "net") {
                audit(
                    &access.audit,
                    &module,
                    Some(&req.url),
                    json!({"refused": "net was revoked"}),
                )
                .await;
                return Err(forbidden("net was revoked"));
            }
            if let Some(why) = access.refusal(&req.url) {
                audit(
                    &access.audit,
                    &module,
                    Some(&req.url),
                    json!({"refused": why}),
                )
                .await;
                return Err(forbidden(why));
            }
            generation
                .admit_callback_bound(None)
                .map_err(crate::events_emit::refused_error)?;
            let url = req.url.clone();
            let result = send(req).await;
            let outcome = match &result {
                Ok(v) => json!({"status": v["status"]}),
                Err(e) => json!({"error": e.message}),
            };
            audit(&access.audit, &module, Some(&url), outcome).await;
            result
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    async fn store() -> agent24_store::Store {
        agent24_store::Store::open_memory().await.unwrap()
    }

    fn generation() -> Arc<Generation> {
        let generation = Generation::serving_at("/tmp/does-not-need-to-exist".into());
        assert!(generation.ready());
        generation
    }

    fn handler(access: Option<NetAccess>, audit: agent24_store::Store) -> NetFetchHandler {
        NetFetchHandler {
            generation: generation(),
            module: "sin90".into(),
            access,
            audit: Some(audit),
        }
    }

    fn grants(caps: &[Capability]) -> Grants {
        Grants::granting(caps, caps)
    }

    async fn call(h: &NetFetchHandler, params: Value) -> Result<Value, RpcError> {
        h.check_params(&params).map_err(RpcError::invalid_params)?;
        h.call(params).await
    }

    fn kind(e: &RpcError) -> Option<&'static str> {
        e.kind.map(ErrorKind::as_str)
    }

    #[tokio::test]
    async fn net_fetch_is_refused_for_an_origin_outside_requires_apis() {
        let store = store().await;
        let access = net_access(
            "sin90",
            &["https://blog.mushroom.cv".to_owned()],
            &grants(&[Capability::Net]),
            Some(&store),
        );
        assert!(access.is_some());
        let h = handler(access, store.clone());
        for url in [
            "https://example.com/api",
            "https://blog.mushroom.cv.evil.example/api",
            "https://blog.mushroom.cv:8443/api",
            "http://blog.mushroom.cv/api",
            "https://user:pw@blog.mushroom.cv/api",
        ] {
            let err = call(&h, json!({"url": url, "method": "GET"}))
                .await
                .expect_err(url);
            assert_eq!(kind(&err), Some("forbidden"), "{url}: {err:?}");
        }
        let audit = store.list_audit().await.unwrap();
        assert_eq!(audit.len(), 5);
        assert!(audit.iter().all(|a| a.action == "module.net_fetch"));
    }

    #[tokio::test]
    async fn net_fetch_is_refused_without_the_net_capability() {
        let store = store().await;
        let access = net_access(
            "sin90",
            &["https://blog.mushroom.cv".to_owned()],
            &grants(&[Capability::Events]),
            Some(&store),
        );
        assert!(access.is_none());
        let h = handler(access, store.clone());
        let err = call(
            &h,
            json!({"url": "https://blog.mushroom.cv/api/mcp", "method": "GET"}),
        )
        .await
        .unwrap_err();
        assert_eq!(kind(&err), Some("forbidden"));
        assert_eq!(store.list_audit().await.unwrap().len(), 1);
    }

    #[test]
    fn params_allow_only_get_post_and_two_headers() {
        let ok = json!({"url": "https://a.example/", "method": "POST",
            "headers": {"Content-Type": "application/json", "accept": "*/*"}, "body": "{}"});
        assert!(Params::parse(ok).is_ok());
        for bad in [
            json!({"url": "https://a.example/", "method": "PUT"}),
            json!({"url": "https://a.example/", "method": "GET", "body": "x"}),
            json!({"url": "https://a.example/", "method": "GET", "headers": {"authorization": "x"}}),
            json!({"url": "not a url", "method": "GET"}),
        ] {
            assert!(Params::parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn private_addresses_are_refused_even_when_listed() {
        let listed = [
            "https://127.0.0.1",
            "https://10.0.0.1",
            "https://localhost",
            "https://[::1]",
        ];
        let access = net_access(
            "m",
            &listed.map(str::to_owned),
            &grants(&[Capability::Net]),
            Some(&store().await),
        )
        .unwrap();
        for url in listed {
            assert!(access.refusal(&Url::parse(url).unwrap()).is_some(), "{url}");
        }
    }

    /// The largest allowed body, all bytes JSON must escape, with the longest
    /// kept content type, still fits one real RPC frame.
    #[test]
    fn the_worst_case_result_fits_one_rpc_frame() {
        use agent24_os_proto::frame::MAX_FRAME_BYTES;
        let body = vec![0x01_u8; NET_MAX_RESPONSE_BYTES];
        let content_type = Some("\u{1}".repeat(MAX_CONTENT_TYPE_BYTES));
        let response = agent24_os_proto::rpc::Response {
            id: Some("x".repeat(128)),
            outcome: Ok(result_value(599, content_type, &body)),
        };
        let line = response.to_line();
        assert!(
            line.len() > 6 * NET_MAX_RESPONSE_BYTES,
            "control: escaping happened"
        );
        assert!(line.len() <= MAX_FRAME_BYTES + 1, "{} bytes", line.len());
    }

    #[tokio::test]
    async fn net_fetch_returns_status_and_body() {
        use axum::routing::post;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/api/mcp",
            post(|headers: axum::http::HeaderMap, body: String| async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                (
                    axum::http::StatusCode::CREATED,
                    [("content-type", "application/json")],
                    format!("{{\"echo\":{body},\"ct\":\"{ct}\"}}"),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let store = store().await;
        let base = format!("http://{addr}");
        let access = NetAccess {
            module: "sin90".into(),
            origins: Arc::new(vec![
                Url::parse(&base).unwrap().origin().ascii_serialization(),
            ]),
            audit: store.clone(),
            allow_loopback_http: true,
        };
        let h = handler(Some(access), store.clone());
        let v = call(
            &h,
            json!({"url": format!("{base}/api/mcp?x=secret"), "method": "POST",
                "headers": {"content-type": "application/json"}, "body": "{\"a\":1}"}),
        )
        .await
        .unwrap();
        assert_eq!(v["status"], 201);
        assert_eq!(v["content_type"], "application/json");
        let body: Value = serde_json::from_str(v["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["echo"]["a"], 1);
        assert_eq!(body["ct"], "application/json");
        let audit = store.list_audit().await.unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].detail["outcome"]["status"], 201);
        assert_eq!(audit[0].detail["path"], "/api/mcp");
        assert!(!audit[0].detail.to_string().contains("secret"));
        server.abort();
    }
}
