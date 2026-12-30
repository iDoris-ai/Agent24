//! HTTP timings use registered route templates and component namespaces only.
use std::{collections::BTreeSet, sync::Arc, time::Instant};

use axum::extract::{MatchedPath, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;

#[derive(Clone)]
pub(crate) struct RequestId(pub String);

fn namespace(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/")?
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
}

#[derive(Clone)]
pub(crate) struct TimingState {
    pub namespaces: Arc<BTreeSet<String>>,
    pub bundled: Arc<crate::late_adopt::BundledCatalog>,
}

fn module(
    registered: &BTreeSet<String>,
    bundled: &crate::late_adopt::BundledCatalog,
    path: &str,
    template: &str,
) -> String {
    // Nested fallbacks can omit MatchedPath. Only take a name from the trusted
    // registry or bundled catalog, never from a caller's unknown path.
    if let Some(name) = crate::late_adopt::bundled_name_of_path(path, bundled) {
        return name.to_owned();
    }
    if let Some(name) = namespace(path) {
        let prefix = &path[.."/api/v1/".len() + name.len()];
        if let Some(known) = registered.get(prefix) {
            return namespace(known).unwrap_or("other").to_owned();
        }
    }
    if template.starts_with("/api/v1/host/knowledge/") {
        return "knowledge".to_owned();
    }
    namespace(template)
        .filter(|name| !name.starts_with('{'))
        .unwrap_or("other")
        .to_owned()
}

pub(crate) async fn record(
    State(timing): State<TimingState>,
    mut req: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let matched = req.extensions().get::<MatchedPath>().cloned();
    let route = matched.as_ref().map_or("unmatched", MatchedPath::as_str);
    let module = module(&timing.namespaces, &timing.bundled, req.uri().path(), route);
    let method = match *req.method() {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    };
    let long_poll = method == "GET" && route == "/api/v1/presence/challenges/next";
    let request_id = agent24_core::util::ulid();
    req.extensions_mut().insert(RequestId(request_id.clone()));
    let response = next.run(req).await;
    let status = response.status().as_u16();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    macro_rules! log_request {
        ($level:expr) => {
            tracing::event!(target: "agent24d::http_timing", $level, module, route,
                method, status, elapsed_ms, %request_id, "request")
        };
    }
    if status >= 400 || (elapsed_ms >= 1_000 && !long_poll) {
        log_request!(tracing::Level::INFO);
    } else {
        log_request!(tracing::Level::DEBUG);
    }
    response
}

fn safe_meta(value: &str) -> Option<&str> {
    (value.len() <= 128
        && !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._/:".contains(&b)))
    .then_some(value)
}

pub(crate) struct ChatLog<'a> {
    pub request_id: &'a str,
    pub run_id: &'a str,
    pub prep_ms: u64,
    pub infer_ms: Option<u64>,
    pub total_ms: u64,
    pub error_kind: Option<&'static str>,
    pub model_id: Option<&'a str>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub gateway_record_id: Option<&'a str>,
    /// Model-call start to the first streamed piece. `None` when the request
    /// was not streamed, or no piece arrived.
    pub first_token_ms: Option<u64>,
}

pub(crate) fn log_chat(entry: ChatLog<'_>) {
    let model_id = entry
        .model_id
        .filter(|value| value.len() <= crate::model_callback::MODEL_MAX_MODEL_ID_BYTES)
        .and_then(safe_meta);
    let gateway_record_id = entry.gateway_record_id.and_then(safe_meta);
    tracing::info!(
        target: "agent24d::chat_timing",
        request_id = %entry.request_id,
        run_id = %entry.run_id,
        prep_ms = entry.prep_ms,
        infer_ms = ?entry.infer_ms,
        total_ms = entry.total_ms,
        outcome = if entry.error_kind.is_some() { "error" } else { "ok" },
        error_kind = ?entry.error_kind,
        model_id = ?model_id,
        prompt_tokens = ?entry.prompt_tokens,
        completion_tokens = ?entry.completion_tokens,
        gateway_record_id = ?gateway_record_id,
        first_token_ms = ?entry.first_token_ms,
        "chat timing"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timing_uses_registered_names_and_templates_without_path_parameters() {
        let known = BTreeSet::from(["/api/v1/invoices".to_owned()]);
        let bundled = crate::late_adopt::BundledCatalog::from_names(["sin90"]);
        assert_eq!(
            module(
                &known,
                &bundled,
                "/api/v1/invoices/private-item",
                "unmatched"
            ),
            "invoices"
        );
        assert_eq!(
            module(&known, &bundled, "/api/v1/sin90/private-item", "unmatched"),
            "sin90"
        );
        assert_eq!(
            module(&known, &bundled, "/api/v1/private-item", "unmatched"),
            "other"
        );
        assert_eq!(
            module(
                &known,
                &bundled,
                "/api/v1/runs/private-id",
                "/api/v1/runs/{id}"
            ),
            "runs"
        );
        assert_eq!(safe_meta("model\nprivate"), None);
    }
}
