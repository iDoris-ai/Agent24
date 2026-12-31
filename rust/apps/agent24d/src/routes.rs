//! v1 REST handlers beyond health (B3: chat / models / usage).

use std::sync::{Arc, Mutex};

use agent24_models::router::{Served, TaskProfile};
use agent24_models::{CompletionRequest, ModelError};
use agent24_protocol::{
    ChatRequest, ChatResponse, ErrorBody, ErrorEnvelope, EventBody, MemoryReceipt, Model,
    ModelDeltaPayload, RunCompletedPayload, RunFailedPayload, RunOutputPayload, RunStartedPayload,
    Usage,
};
use agent24_store::{CallTimingRow, CallTimingSummaryRow, ModelUsageRow};
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{Request, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};

use crate::server::{AppState, error_response};

// The v1 body cap and reader live in the CONTRACT crate since ME-1b: a domain OS
// in its own crate must produce the same envelope and enforce the same limit, and
// two copies would drift. Re-exported (not redefined) so every existing call site
// keeps working and there is exactly ONE definition.
pub use agent24_domain::http::read_body_or_response;

/// Single guarded value (not three independent atomics): record+snapshot are
/// each atomic as a whole, so a snapshot can never observe a torn update where
/// total != prompt + completion (review finding on B3).
#[derive(Default)]
pub struct UsageCounters {
    inner: Mutex<Usage>,
}

impl UsageCounters {
    fn record(&self, usage: &Usage) {
        if let Ok(mut u) = self.inner.lock() {
            u.prompt_tokens = u.prompt_tokens.saturating_add(usage.prompt_tokens);
            u.completion_tokens = u.completion_tokens.saturating_add(usage.completion_tokens);
            u.total_tokens = u.total_tokens.saturating_add(usage.total_tokens);
        }
    }

    fn snapshot(&self) -> Usage {
        self.inner.lock().map(|u| u.clone()).unwrap_or_default()
    }
}

/// `starting` or `unavailable` for a model gateway that is not serving (SW-4):
/// the code the chat answers 503 with.
fn gateway_code(message: &str) -> Option<&'static str> {
    if message
        .strip_prefix(agent24_models::STARTING)
        .is_some_and(|rest| rest.starts_with(':'))
    {
        Some(agent24_models::STARTING)
    } else if message
        .strip_prefix(agent24_models::UNAVAILABLE)
        .is_some_and(|rest| rest.starts_with(':'))
    {
        Some(agent24_models::UNAVAILABLE)
    } else {
        None
    }
}

pub async fn get_models(State(state): State<AppState>) -> Response {
    let cancel = state.shutdown.child_token();
    let models: Vec<Model> = state.router.models(&cancel).await;
    let default_model = if state.router.ordinary_chat_hold().is_some() {
        None
    } else {
        effective_chat_default(&state).await
    };
    Json(serde_json::json!({ "models": models, "default_model": default_model })).into_response()
}

/// Through the gateway, the model the daily role is bound to now (`GET roles`,
/// 5 s); `None` when that cannot be read or nothing is bound. Elsewhere the
/// router's own default.
async fn effective_chat_default(state: &AppState) -> Option<String> {
    if !state.router.routes_chat_via_gateway() {
        return state.router.default_model();
    }
    daily_binding(state).await
}

async fn daily_binding(state: &AppState) -> Option<String> {
    let gateway = state.router.model_gateway().ok()?;
    let roles = gateway.roles(&state.shutdown.child_token()).await.ok()?;
    agent24_models::bound_model(&roles, "daily").map(str::to_owned)
}

#[derive(Debug, Deserialize)]
pub(crate) struct PutDefaultModelBody {
    pub model: String,
}

/// `PUT /api/v1/models/default` — save the default chat model and use it on
/// the next model-less completion. Elevated: ProductHost writes it directly;
/// a service-mode shell confirms presence first.
///
/// Through the model gateway the save happens only after the daily role is
/// bound to the requested model (`PUT /admin/api/v1/roles/daily`, up to 200 s).
pub async fn put_default_model(
    State(state): State<AppState>,
    body: Result<Json<PutDefaultModelBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Some(kv) = state.memory_kv.clone() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "default_model_unavailable",
            "default model store is unavailable",
        );
    };
    let Json(body) = match body {
        Ok(body) => body,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "model is required",
            );
        }
    };
    let model = match crate::default_model::validate_model_id(&body.model) {
        Ok(model) => model,
        Err(message) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid_request", message);
        }
    };
    // Loading a large model takes minutes. A caller that hangs up first must
    // not leave the gateway on the new model with the old one still saved, so the
    // switch runs to its end on its own task.
    match tokio::spawn(switch_default_model(state, kv, model)).await {
        Ok(response) => response,
        Err(err) => {
            tracing::error!("switching the default chat model: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not switch the default model",
            )
        }
    }
}

async fn switch_default_model(
    state: AppState,
    kv: agent24_memory::KvStore,
    model: String,
) -> Response {
    if state.router.routes_chat_via_gateway()
        && let Err(response) = bind_daily(&state, &model).await
    {
        return *response;
    }
    if let Err(err) = crate::default_model::store_default(&kv, &model).await {
        tracing::error!("writing default chat model: {err}");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "could not store the default model",
        );
    }
    state.router.set_default_model(model.clone());
    state.router.release_ordinary_chat();
    Json(serde_json::json!({ "model": model })).into_response()
}

/// Bind the gateway's daily role to `model` unless it already is. A switch whose
/// outcome is unknown (timeout, an answer lost on the way) is settled by reading
/// the roles again.
async fn bind_daily(state: &AppState, model: &str) -> Result<(), Box<Response>> {
    let gateway = state.router.model_gateway().map_err(|error| {
        Box::new(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            agent24_models::UNAVAILABLE,
            &error.to_string(),
        ))
    })?;
    if daily_binding(state).await.as_deref() == Some(model) {
        return Ok(());
    }
    let cancel = state.shutdown.child_token();
    let error = match gateway.switch_daily(model, &cancel).await {
        Ok(_) => return Ok(()),
        Err(error) => error,
    };
    if error.reread_roles() && daily_binding(state).await.as_deref() == Some(model) {
        return Ok(());
    }
    tracing::warn!(
        code = error.code(),
        "switching the daily model failed: {error:?}"
    );
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let message = match &error {
        agent24_models::SwitchError::ModelNotInstalled => "the model is not installed".to_owned(),
        agent24_models::SwitchError::Busy => "another model switch is in progress".to_owned(),
        agent24_models::SwitchError::Timeout | agent24_models::SwitchError::Interrupted => {
            "the model switch could not be confirmed; read the binding again".to_owned()
        }
        agent24_models::SwitchError::Starting(_) => "the model gateway is starting".to_owned(),
        agent24_models::SwitchError::Unavailable(_) => {
            "the model gateway is unavailable".to_owned()
        }
        _ => format!("the model switch failed ({})", error.code()),
    };
    Err(Box::new(error_response(status, error.code(), &message)))
}

/// One `(module, day, served_by)` row's six counters, projected into the
/// wire shape (design §6.5): the store's [`ModelUsageRow`] plus a derived
/// `total_tokens`, never a raw `i64`/negative value (the store already
/// guarantees non-negative `u64`s).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
struct UsageCounts {
    calls_ok: u64,
    calls_failed: u64,
    calls_cancelled: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
}

impl From<&ModelUsageRow> for UsageCounts {
    fn from(row: &ModelUsageRow) -> Self {
        Self {
            calls_ok: row.calls_ok,
            calls_failed: row.calls_failed,
            calls_cancelled: row.calls_cancelled,
            prompt_tokens: row.prompt_tokens,
            completion_tokens: row.completion_tokens,
            // Review, L2: `prompt_tokens`/`completion_tokens` are each
            // independently capped at `i64::MAX` by the store (`ModelUsageRow`
            // already reflects that), so their sum could in principle reach
            // `2 * i64::MAX` — `agent24_store::saturating_add_capped` is the
            // same ceiling the store itself uses, not a second one that could
            // disagree.
            total_tokens: agent24_store::saturating_add_capped(
                row.prompt_tokens,
                row.completion_tokens,
            ),
        }
    }
}

impl UsageCounts {
    /// Adds `by_served`'s (at most three) rows together to build `totals`.
    /// Review, L2: reuses `agent24-store`'s own `saturating_add_capped`
    /// (capped at `i64::MAX`, the same ceiling every stored row is already
    /// individually held to) rather than a second, independent
    /// `u64::saturating_add` (capped at `u64::MAX` instead) — one function
    /// decides what "too big to be real" means for this table, not two that
    /// could silently disagree.
    fn plus(self, other: Self) -> Self {
        use agent24_store::saturating_add_capped as add;
        Self {
            calls_ok: add(self.calls_ok, other.calls_ok),
            calls_failed: add(self.calls_failed, other.calls_failed),
            calls_cancelled: add(self.calls_cancelled, other.calls_cancelled),
            prompt_tokens: add(self.prompt_tokens, other.prompt_tokens),
            completion_tokens: add(self.completion_tokens, other.completion_tokens),
            total_tokens: add(self.total_tokens, other.total_tokens),
        }
    }
}

/// §6.5: `by_served`'s three keys are always present, even at all zero — a
/// module that only ever used one tier must not make readers guess whether a
/// missing key means "zero" or "unsupported".
#[derive(Debug, Clone, Copy, Default, Serialize)]
struct ByServed {
    local: UsageCounts,
    remote: UsageCounts,
    none: UsageCounts,
}

#[derive(Debug, Clone, Serialize)]
struct DailyUsage {
    day: String,
    served_by: String,
    #[serde(flatten)]
    counts: UsageCounts,
}

/// §6.5's response shape for `GET /api/v1/usage?module=<name>`. `cost_usd` is
/// always JSON `null` here — not `0.0` (§6.4): a per-module remote call's
/// true cost is unknown, not free, and a stored `0.0` would be a false
/// statement of fact rather than an honest "we don't have a price list yet".
#[derive(Debug, Clone, Serialize)]
struct ModuleUsageResponse {
    module: String,
    totals: UsageCounts,
    by_served: ByServed,
    daily: Vec<DailyUsage>,
    cost_usd: Option<f64>,
}

/// §6.5 (v2 L5): at most one `module` key in the raw query string decides
/// everything here — the rest of the query, however malformed
/// (`?%zz`, `?a=1&a=2`, …), never affects the answer.
///
/// Review, L1: this used to say `serde_urlencoded`'s parse "fails outright"
/// on bad input and treated that (hypothetical) failure as "no `module`
/// key". That was wrong on two counts, checked empirically: `%zz` does NOT
/// fail to parse — it comes back as a literal one-pair list
/// `[("%zz", "")]` — and even genuinely invalid UTF-8 after percent-decoding
/// (`%FF`) decodes losslessly to U+FFFD rather than erroring. `form_urlencoded`
/// (the crate `serde_urlencoded` itself delegates to, used here directly
/// instead) makes this a property of the type, not an implementation detail
/// to trust: `Parse` is a plain iterator with no `Result` in sight, so there
/// is no error branch left to (mis-)handle, and — the actual risk L1 named —
/// no way for one malformed key/value pair to make an unrelated, well-formed
/// `module=` key elsewhere in the same query string silently disappear: each
/// `&`-separated pair is decoded independently of every other one.
///
/// - `Ok(None)`: no `module` key — read the global in-memory counters.
/// - `Ok(Some(name))`: exactly one `module` key, value `name` (not yet
///   validated as a legal module name — the caller does that).
/// - `Err(())`: two or more `module` keys — `400 invalid_request`.
fn module_selector(raw: Option<&str>) -> Result<Option<String>, ()> {
    let mut modules = form_urlencoded::parse(raw.unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "module")
        .map(|(_, v)| v.into_owned());
    match (modules.next(), modules.next()) {
        (None, _) => Ok(None),
        (Some(name), None) => Ok(Some(name)),
        (Some(_), Some(_)) => Err(()),
    }
}

/// `GET /api/v1/usage?module=<name>` (design §6.5). Without a `module` key
/// this is byte-for-byte the pre-4.2.3b behavior: the global `/api/v1/chat`
/// counters, untouched by module calls. With one, it reads
/// `agent24-store`'s per-module aggregate instead — a module that never
/// called anything (or was uninstalled) gets a legal, all-zero response, not
/// a 404: the table simply has no rows for it yet.
pub async fn get_usage(State(state): State<AppState>, RawQuery(raw): RawQuery) -> Response {
    let module = match module_selector(raw.as_deref()) {
        Ok(None) => return Json(state.usage.snapshot()).into_response(),
        Ok(Some(name)) => name,
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "at most one module query parameter is allowed",
            );
        }
    };
    if !agent24_domain::is_valid_module_name(&module) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "module is not a valid module name",
        );
    }

    let totals = match state.store.module_model_usage_totals(&module).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("reading module usage totals for {module}: {e}");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not read module usage",
            );
        }
    };
    // Newest 30 UTC calendar days, today included (§6.5's "⚖️"): at most 3
    // rows/day (one per served_by), so this is at most 90 rows without any
    // extra LIMIT — the store never materializes empty days, so "only
    // non-empty rows" (§6.5) falls out of the query itself.
    let since_day = (chrono::Utc::now().date_naive() - chrono::Duration::days(29))
        .format("%Y-%m-%d")
        .to_string();
    let daily_rows = match state.store.module_model_usage(&module, &since_day).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("reading module usage detail for {module}: {e}");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not read module usage",
            );
        }
    };

    let mut by_served = ByServed::default();
    for row in &totals {
        let counts = UsageCounts::from(row);
        match row.served_by.as_str() {
            "local" => by_served.local = counts,
            "remote" => by_served.remote = counts,
            "none" => by_served.none = counts,
            other => tracing::warn!(
                served_by = other,
                "module_model_usage_totals returned a served_by outside the closed set"
            ),
        }
    }
    let totals_counts = by_served.local.plus(by_served.remote).plus(by_served.none);
    let daily = daily_rows
        .iter()
        .map(|row| DailyUsage {
            day: row.day.clone(),
            served_by: row.served_by.clone(),
            counts: UsageCounts::from(row),
        })
        .collect();

    Json(ModuleUsageResponse {
        module,
        totals: totals_counts,
        by_served,
        daily,
        cost_usd: None,
    })
    .into_response()
}

// ── ME4-desktop-model-ui: GET /api/v1/timings[/summary] ─────────────────────

/// At most one value for `key`, same at-most-one-key semantics as
/// `module_selector` above (a repeated key is a 400, not "last one wins").
fn single_query_value(raw: Option<&str>, key: &str) -> Result<Option<String>, ()> {
    let mut values = form_urlencoded::parse(raw.unwrap_or("").as_bytes())
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned());
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => Ok(Some(v)),
        (Some(_), Some(_)) => Err(()),
    }
}

const TIMINGS_DEFAULT_LIMIT: u32 = 500;
/// A ceiling independent of the caller's `limit` — the design ask only fixes
/// the default; an unbounded `limit=` would otherwise let a caller force an
/// arbitrarily large response out of a table that can hold up to 100k rows.
const TIMINGS_MAX_LIMIT: u32 = 5_000;

#[derive(Debug, Serialize)]
struct TimingWire {
    id: i64,
    ts: String,
    source: String,
    model_id: Option<String>,
    tier: Option<String>,
    served_by: Option<String>,
    ok: bool,
    error_kind: Option<String>,
    step: Option<String>,
    session_id: Option<String>,
    seq: Option<u64>,
    first_token_ms: Option<u64>,
    total_ms: u64,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
}

impl From<&CallTimingRow> for TimingWire {
    fn from(r: &CallTimingRow) -> Self {
        Self {
            id: r.id,
            ts: r.ts.clone(),
            source: r.source.clone(),
            model_id: r.model_id.clone(),
            tier: r.tier.clone(),
            served_by: r.served_by.clone(),
            ok: r.ok,
            error_kind: r.error_kind.clone(),
            step: r.step.clone(),
            session_id: r.session_id.clone(),
            seq: r.seq,
            first_token_ms: r.first_token_ms,
            total_ms: r.total_ms,
            prompt_tokens: r.prompt_tokens,
            completion_tokens: r.completion_tokens,
        }
    }
}

/// `GET /api/v1/timings?source=&since=&limit=` — raw rows from
/// `model_call_timings` (migration `0013`), newest first, `limit` capped at
/// [`TIMINGS_MAX_LIMIT`] and defaulting to [`TIMINGS_DEFAULT_LIMIT`] when
/// absent or not a valid non-negative integer.
pub async fn get_timings(State(state): State<AppState>, RawQuery(raw): RawQuery) -> Response {
    let source = match single_query_value(raw.as_deref(), "source") {
        Ok(v) => v,
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "at most one source parameter is allowed",
            );
        }
    };
    let since = match single_query_value(raw.as_deref(), "since") {
        Ok(v) => v,
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "at most one since parameter is allowed",
            );
        }
    };
    let limit = match single_query_value(raw.as_deref(), "limit") {
        Ok(None) => TIMINGS_DEFAULT_LIMIT,
        Ok(Some(v)) => match v.parse::<u32>() {
            Ok(n) => n.min(TIMINGS_MAX_LIMIT),
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "limit must be a non-negative integer",
                );
            }
        },
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "at most one limit parameter is allowed",
            );
        }
    };

    match state
        .store
        .query_call_timings(source.as_deref(), since.as_deref(), limit)
        .await
    {
        Ok(rows) => {
            let wire: Vec<TimingWire> = rows.iter().map(TimingWire::from).collect();
            Json(serde_json::json!({ "timings": wire })).into_response()
        }
        Err(e) => {
            tracing::error!("reading model_call_timings: {e}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not read timings",
            )
        }
    }
}

#[derive(Debug, Serialize)]
struct TimingSummaryWire {
    source: String,
    model_id: String,
    /// Review (ME4-CODEX-DEBT-10 #2): new, additive field — `""` for a real
    /// model call (`_a24/model/complete`/`/api/v1/chat`), or AgentEar's own
    /// sub-step name (`"asr"`, `"llm"`, `"total"`, …) for its per-turn
    /// breakdown rows. Existing fields/keys are unchanged, so an old caller
    /// that only reads `p50_ms`/`p95_ms`/`max_ms`/`count` still works; it
    /// just now sees more (correctly separated) groups instead of a few
    /// blended ones. See `CallTimingSummaryRow`'s doc comment.
    step: String,
    count: u64,
    p50_ms: u64,
    p95_ms: u64,
    max_ms: u64,
}

impl From<&CallTimingSummaryRow> for TimingSummaryWire {
    fn from(r: &CallTimingSummaryRow) -> Self {
        Self {
            source: r.source.clone(),
            model_id: r.model_id.clone(),
            step: r.step.clone(),
            count: r.count,
            p50_ms: r.p50_ms,
            p95_ms: r.p95_ms,
            max_ms: r.max_ms,
        }
    }
}

/// `GET /api/v1/timings/summary?since=` — count/p50/p95/max `total_ms`,
/// grouped by (source, model_id, step) (review ME4-CODEX-DEBT-10 #2 — see
/// `CallTimingSummaryRow`'s doc comment for why `step` joined the key).
pub async fn get_timings_summary(
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
) -> Response {
    let since = match single_query_value(raw.as_deref(), "since") {
        Ok(v) => v,
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "at most one since parameter is allowed",
            );
        }
    };
    match state.store.call_timing_summary(since.as_deref()).await {
        Ok(rows) => {
            let wire: Vec<TimingSummaryWire> = rows.iter().map(TimingSummaryWire::from).collect();
            Json(serde_json::json!({ "summary": wire })).into_response()
        }
        Err(e) => {
            tracing::error!("summarizing model_call_timings: {e}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not summarize timings",
            )
        }
    }
}

pub async fn post_chat(State(state): State<AppState>, req: Request<Body>) -> Response {
    let mut context = ChatContext::from(&state);
    if req
        .headers()
        .get(axum::http::header::USER_AGENT)
        .is_some_and(|ua| ua == "agent24-cli")
    {
        context.channel = "cli";
    }
    let request_id = req
        .extensions()
        .get::<crate::request_timing::RequestId>()
        .map(|id| id.0.clone())
        .unwrap_or_else(agent24_core::util::ulid);
    // The third copy of this logic used to live inline here; it is byte-for-byte
    // the shared reader's behavior (413 only on a real length-limit hit, 400 for a
    // disconnect or malformed transfer encoding).
    let bytes = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let parsed: Result<ChatRequest, _> = serde_json::from_slice(&bytes);
    let chat = match parsed {
        Ok(c) if !c.messages.is_empty() => c,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "messages must be a non-empty array of {role, content}",
            );
        }
    };

    let run_id = format!("run_{}", agent24_core::util::ulid());
    let cancel = state.shutdown.child_token();
    chat_response(context, chat, run_id, cancel, None, &request_id).await
}

#[derive(Clone)]
pub(crate) struct ChatContext {
    channel: &'static str,
    store: agent24_store::Store,
    runs: Arc<agent24_agent::RunManager>,
    router: Arc<agent24_models::router::ModelRouter>,
    events: crate::events::EventsHub,
    usage: Arc<UsageCounters>,
    timings: Arc<dyn crate::timing_recorder::TimingSink>,
}

impl From<&AppState> for ChatContext {
    fn from(state: &AppState) -> Self {
        Self {
            channel: "desktop",
            store: state.store.clone(),
            runs: state.runs.clone(),
            router: state.router.clone(),
            events: state.events.clone(),
            usage: state.usage.clone(),
            timings: state.timings.clone(),
        }
    }
}

impl ChatContext {
    async fn record_turn(
        &self,
        chat: &ChatRequest,
        run_id: &str,
        started_at: &str,
        prompt: Option<&str>,
        outcome: Result<(&str, &Usage), &ErrorBody>,
    ) -> Result<(), Box<ChatSettled>> {
        let (true, Some(sid), Some(prompt)) = (chat.persist, chat.session_id.as_deref(), prompt)
        else {
            return Ok(());
        };
        self.store
            .record_chat_turn(
                (sid, self.channel),
                run_id,
                prompt,
                chat.model.clone(),
                started_at,
                outcome,
            )
            .await
            .map_err(|err| {
                tracing::error!(%run_id, %err, "could not store chat turn");
                let error = ErrorBody {
                    code: "internal".into(),
                    message: "could not store chat turn".into(),
                    hint: None,
                    details: None,
                };
                self.events
                    .broadcast(EventBody::RunFailed(RunFailedPayload {
                        run_id: run_id.to_owned(),
                        error: error.clone(),
                    }));
                Box::new(ChatSettled::Failed {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    envelope: ErrorEnvelope { error },
                })
            })
    }
}

pub(crate) async fn chat_response(
    state: ChatContext,
    chat: ChatRequest,
    run_id: String,
    cancel: tokio_util::sync::CancellationToken,
    system: Option<String>,
    request_id: &str,
) -> Response {
    let started = std::time::Instant::now();
    let started_at = agent24_core::util::now_iso8601();
    // Memory and the stored run use the original prompt, before normalization.
    let latest_user_message = chat
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.clone());
    let base_messages: Vec<agent24_models::Msg> = chat
        .messages
        .iter()
        .map(|m| agent24_models::Msg {
            role: m.role.clone(),
            content: Some(m.content.clone()),
            tool_calls: vec![],
            tool_call_id: None,
        })
        .collect();
    // Without `session_id` the message list is untouched — byte-for-byte
    // the same request this endpoint always sent. With it, reuse the SAME
    // SessionMemory recall/pause-notice machinery the agent loop uses
    // (`RunManager::chat_memory_prelude`, not duplicated here) and the SAME
    // `normalize_for_provider` ordering rules (system first, merge adjacent
    // `user` turns) the run loop's first call applies.
    // M1-T14: captured here (alongside the messages to prepend) so the
    // response built below can report a deterministic `memory_receipt` —
    // never inferred from the model's own reply text.
    let mut explicit_remember_state: Option<agent24_agent::ExplicitRememberState> = None;
    let mut memory_source_ref = agent24_store::AssertionSourceRef::from_sources([]);
    let messages = match (chat.session_id.as_deref(), latest_user_message.as_deref()) {
        (Some(sid), Some(prompt)) => {
            let prelude = state
                .runs
                .chat_memory_prelude(
                    &run_id,
                    Some(sid),
                    prompt,
                    chat.messages.iter().any(|m| m.role != "user"),
                )
                .await;
            // K1-6b.4c: the session floor could not be recorded, so this
            // turn's sources are unknown; fail before the model call. The
            // store error stays in the daemon log, not the response.
            let (prelude, remember_state, source_ref) = match prelude {
                Ok(prelude) => prelude,
                Err(err) => {
                    tracing::error!(run_id = %run_id, error = %err, "chat session source floor not recorded");
                    let elapsed = started.elapsed().as_millis() as u64;
                    crate::request_timing::log_chat(crate::request_timing::ChatLog {
                        request_id,
                        run_id: &run_id,
                        prep_ms: elapsed,
                        infer_ms: None,
                        total_ms: elapsed,
                        error_kind: Some("source_policy"),
                        model_id: None,
                        prompt_tokens: None,
                        completion_tokens: None,
                        gateway_record_id: None,
                        first_token_ms: None,
                    });
                    let error = ErrorBody {
                        code: "source_policy_unavailable".into(),
                        message: "failed to persist session source policy".into(),
                        hint: None,
                        details: None,
                    };
                    if let Err(failure) = state
                        .record_turn(&chat, &run_id, &started_at, Some(prompt), Err(&error))
                        .await
                    {
                        return chat_http(*failure);
                    }
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(ErrorEnvelope { error }),
                    )
                        .into_response();
                }
            };
            explicit_remember_state = remember_state;
            memory_source_ref = source_ref;
            let combined: Vec<agent24_models::Msg> =
                prelude.into_iter().chain(base_messages.clone()).collect();
            agent24_agent::normalize_for_provider(&combined)
        }
        _ => base_messages,
    };
    let messages = if let Some(system) = system {
        agent24_agent::normalize_for_provider(
            &std::iter::once(agent24_models::Msg::system(system))
                .chain(messages)
                .collect::<Vec<_>>(),
        )
    } else {
        messages
    };
    let request = CompletionRequest {
        // /chat is the plain conversational surface — no tools offered here;
        // tool-using work goes through /runs (the agent loop)
        messages,
        model: chat.model.clone(),
        tools: vec![],
        response_format: None,
        max_tokens: None,
        disable_thinking: agent24_protocol::ChatThinking::disables_native_thinking(chat.thinking),
        headroom_confirmed: chat.headroom_confirmed,
        temperature: None,
        progress: None,
    };
    state
        .events
        .broadcast(EventBody::RunStarted(RunStartedPayload {
            run_id: run_id.clone(),
            session_id: chat.session_id.clone(),
            schedule_id: None,
        }));

    // Child of the daemon shutdown token — shutdown cancels in-flight provider
    // calls; run-level cancellation joins this in C2.
    // Timed the same way `_a24/model/complete` is: one measurement feeds the
    // timing row and `ChatResponse`.
    let prep_ms = started.elapsed().as_millis() as u64;
    let call_start = std::time::Instant::now();
    let streaming = chat.stream;
    let turn = ChatTurn {
        state,
        chat,
        run_id,
        request_id: request_id.to_owned(),
        started,
        started_at,
        prep_ms,
        call_start,
        latest_user_message,
        explicit_remember_state,
        memory_source_ref,
        request,
    };
    if streaming {
        return stream_turn(turn, cancel);
    }
    // An untagged transient chat run resolves to LocalOnly; message text cannot widen it.
    let profile = turn
        .state
        .runs
        .task_profile_for_run(&turn.run_id, TaskProfile::default())
        .await;
    let outcome = turn
        .state
        .router
        .complete_served(profile, &turn.request, &cancel)
        .await;
    chat_http(settle_turn(turn, outcome, None).await)
}

struct ChatTurn {
    state: ChatContext,
    chat: ChatRequest,
    run_id: String,
    request_id: String,
    started: std::time::Instant,
    started_at: String,
    prep_ms: u64,
    call_start: std::time::Instant,
    latest_user_message: Option<String>,
    explicit_remember_state: Option<agent24_agent::ExplicitRememberState>,
    memory_source_ref: agent24_store::AssertionSourceRef,
    request: CompletionRequest,
}

enum ChatSettled {
    Done {
        response: ChatResponse,
        record_id: Option<String>,
    },
    Failed {
        status: StatusCode,
        envelope: ErrorEnvelope,
    },
}

fn chat_http(settled: ChatSettled) -> Response {
    match settled {
        ChatSettled::Done {
            response,
            record_id,
        } => {
            let response = Json(response).into_response();
            match record_id {
                Some(record_id) => ([("x-idoris-record-id", record_id)], response).into_response(),
                None => response,
            }
        }
        ChatSettled::Failed { status, envelope } => (status, Json(envelope)).into_response(),
    }
}

/// Bookkeeping shared by the JSON and SSE paths. Runs to completion before
/// the caller writes the JSON body or the `done` / `error` frame.
async fn settle_turn(
    turn: ChatTurn,
    outcome: Result<Served, ModelError>,
    first_token_ms: Option<u64>,
) -> ChatSettled {
    let ChatTurn {
        state,
        chat,
        run_id,
        request_id,
        started,
        started_at,
        prep_ms,
        call_start,
        latest_user_message,
        explicit_remember_state,
        memory_source_ref,
        request: _,
    } = turn;
    let prompt = latest_user_message.as_deref();
    match outcome {
        Ok(served) => {
            let gateway_record_id = served.gateway.map(|evidence| evidence.record_id);
            let provider = served.provider;
            let res = served.response;
            let tier = if served.tier.is_local() {
                "local"
            } else {
                "remote"
            };
            tracing::debug!("chat served by {provider}");
            state.usage.record(&res.usage);
            let latency_ms = call_start.elapsed().as_millis() as u64;
            let reported_model_id = res
                .model_id
                .clone()
                .filter(|m| m.len() <= crate::model_callback::MODEL_MAX_MODEL_ID_BYTES);
            state
                .timings
                .record(crate::timing_recorder::TimingObservation {
                    source: "chat".to_owned(),
                    model_id: reported_model_id.clone(),
                    tier: Some(tier.to_owned()),
                    served_by: Some(provider.clone()),
                    ok: true,
                    total_ms: latency_ms,
                    prompt_tokens: Some(res.usage.prompt_tokens),
                    completion_tokens: Some(res.usage.completion_tokens),
                    first_token_ms,
                    ..Default::default()
                });
            let text = res.message.content.clone().unwrap_or_default();
            if let Err(failure) = state
                .record_turn(&chat, &run_id, &started_at, prompt, Ok((&text, &res.usage)))
                .await
            {
                return *failure;
            }
            // One whole-answer delta on the bus, for a stream and for JSON.
            state
                .events
                .broadcast(EventBody::ModelDelta(ModelDeltaPayload {
                    run_id: run_id.clone(),
                    text: text.clone(),
                }));
            let (memory_receipt, memory_error_code, memory_persisted) =
                if let (Some(sid), Some(prompt)) =
                    (chat.session_id.as_deref(), latest_user_message.as_deref())
                {
                    let outcome = state
                        .runs
                        .chat_remember_turn(&run_id, sid, prompt, &text, memory_source_ref)
                        .await;
                    let explicit = explicit_remember_state.is_some();
                    let (receipt, failure) = match outcome {
                        agent24_agent::MemoryWriteOutcome::Saved => {
                            (explicit.then_some(MemoryReceipt::Saved), None)
                        }
                        agent24_agent::MemoryWriteOutcome::SkippedPaused => {
                            (explicit.then_some(MemoryReceipt::PausedNotSaved), None)
                        }
                        agent24_agent::MemoryWriteOutcome::Failed(f) => (
                            Some(if explicit {
                                MemoryReceipt::Failed
                            } else {
                                MemoryReceipt::NotSaved
                            }),
                            Some(f),
                        ),
                        agent24_agent::MemoryWriteOutcome::Partial(f) => {
                            (Some(MemoryReceipt::Partial), Some(f))
                        }
                        agent24_agent::MemoryWriteOutcome::NotApplicable => (None, None),
                    };
                    (
                        receipt,
                        failure.map(agent24_agent::MemoryFailure::wire_code),
                        Some(outcome.persisted()),
                    )
                } else {
                    (None, None, Some(true))
                };
            crate::request_timing::log_chat(crate::request_timing::ChatLog {
                request_id: &request_id,
                run_id: &run_id,
                prep_ms,
                infer_ms: Some(latency_ms),
                total_ms: started.elapsed().as_millis() as u64,
                error_kind: None,
                model_id: reported_model_id.as_deref(),
                prompt_tokens: Some(res.usage.prompt_tokens),
                completion_tokens: Some(res.usage.completion_tokens),
                gateway_record_id: gateway_record_id.as_deref(),
                first_token_ms,
            });
            state
                .events
                .broadcast(EventBody::RunCompleted(RunCompletedPayload {
                    run_id,
                    output: RunOutputPayload { text: text.clone() },
                    usage: res.usage.clone(),
                    memory_persisted,
                }));
            ChatSettled::Done {
                response: ChatResponse {
                    message: agent24_protocol::ChatMessage {
                        role: res.message.role,
                        content: text,
                    },
                    usage: res.usage,
                    model_id: reported_model_id,
                    tier: Some(tier.to_owned()),
                    latency_ms: Some(latency_ms),
                    first_token_ms,
                    memory_receipt,
                    memory_error_code,
                },
                record_id: gateway_record_id,
            }
        }
        Err(err) => {
            let infer_ms = call_start.elapsed().as_millis() as u64;
            crate::request_timing::log_chat(crate::request_timing::ChatLog {
                request_id: &request_id,
                run_id: &run_id,
                prep_ms,
                infer_ms: Some(infer_ms),
                total_ms: started.elapsed().as_millis() as u64,
                error_kind: Some(crate::timing_recorder::timing_error_kind(&err)),
                model_id: None,
                prompt_tokens: None,
                completion_tokens: None,
                gateway_record_id: None,
                first_token_ms,
            });
            state
                .timings
                .record(crate::timing_recorder::TimingObservation {
                    source: "chat".to_owned(),
                    ok: false,
                    error_kind: Some(crate::timing_recorder::timing_error_kind(&err).to_owned()),
                    total_ms: infer_ms,
                    first_token_ms,
                    ..Default::default()
                });
            let details = match &err {
                ModelError::Unavailable(reason) if gateway_code(reason).is_some() => Some(
                    serde_json::Map::from_iter([("retry_after".into(), serde_json::json!(5))]),
                ),
                ModelError::GatewayHeadroomConfirmationRequired { role, remediation } => {
                    Some(serde_json::Map::from_iter([
                        ("role".into(), serde_json::json!(role)),
                        ("remediation".into(), serde_json::json!(remediation)),
                    ]))
                }
                _ => None,
            };
            let (status, code, message) = match err {
                ModelError::Unavailable(msg) if gateway_code(&msg).is_some() => {
                    let code = gateway_code(&msg).unwrap_or(agent24_models::UNAVAILABLE);
                    (StatusCode::SERVICE_UNAVAILABLE, code, msg)
                }
                ModelError::Unavailable(msg) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "provider_unavailable",
                    format!("All LLM providers unavailable. Last error: {msg}"),
                ),
                ModelError::GatewayHeadroomConfirmationRequired { .. } => (
                    StatusCode::CONFLICT,
                    "idoris_headroom_confirmation_required",
                    err.to_string(),
                ),
                ModelError::GatewaySupervisorBusy => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "idoris_supervisor_busy",
                    err.to_string(),
                ),
                ModelError::Cancelled => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "request cancelled".to_owned(),
                ),
                ModelError::Provider(msg) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", msg),
                ModelError::Rejected { message, .. } => {
                    (StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
                }
            };
            let error = ErrorBody {
                code: code.to_owned(),
                message,
                hint: None,
                details,
            };
            if let Err(failure) = state
                .record_turn(&chat, &run_id, &started_at, prompt, Err(&error))
                .await
            {
                return *failure;
            }
            state
                .events
                .broadcast(EventBody::RunFailed(RunFailedPayload {
                    run_id,
                    error: error.clone(),
                }));
            ChatSettled::Failed {
                status,
                envelope: ErrorEnvelope { error },
            }
        }
    }
}

fn delta_event(text: &str) -> Event {
    Event::default()
        .event("delta")
        .data(serde_json::json!({ "text": text }).to_string())
}

fn settled_event(settled: &ChatSettled) -> Event {
    match settled {
        ChatSettled::Done { response, .. } => match serde_json::to_string(response) {
            Ok(data) => Event::default().event("done").data(data),
            Err(err) => {
                tracing::error!(error = %err, "encoding the streamed chat response");
                Event::default().event("error").data(
                    serde_json::json!({
                        "error": {
                            "code": "internal",
                            "message": "could not encode the chat response"
                        }
                    })
                    .to_string(),
                )
            }
        },
        ChatSettled::Failed { envelope, .. } => match serde_json::to_string(envelope) {
            Ok(data) => Event::default().event("error").data(data),
            Err(err) => {
                tracing::error!(error = %err, "encoding the streamed chat error");
                Event::default().event("error").data(
                    serde_json::json!({
                        "error": {
                            "code": "internal",
                            "message": "could not encode the error"
                        }
                    })
                    .to_string(),
                )
            }
        },
    }
}

fn note_delta(
    text: &str,
    call_start: std::time::Instant,
    first_token_ms: &mut Option<u64>,
    client_gone: &mut bool,
    cancel: &tokio_util::sync::CancellationToken,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    if first_token_ms.is_none() {
        *first_token_ms = Some(call_start.elapsed().as_millis() as u64);
    }
    if !*client_gone && tx.send(delta_event(text)).is_err() {
        *client_gone = true;
        cancel.cancel();
    }
}

/// SSE body. Dropping it (the client went away) cancels the model call.
struct StreamTail {
    rx: tokio::sync::mpsc::UnboundedReceiver<Event>,
    cancel: tokio_util::sync::CancellationToken,
}

impl Drop for StreamTail {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn stream_turn(turn: ChatTurn, cancel: tokio_util::sync::CancellationToken) -> Response {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let body_cancel = cancel.clone();
    drop(tokio::spawn(async move {
        drive_stream(turn, cancel, tx).await;
    }));
    let body = futures::stream::unfold(
        StreamTail {
            rx,
            cancel: body_cancel,
        },
        |mut tail| async move {
            tail.rx
                .recv()
                .await
                .map(|event| (Ok::<Event, std::convert::Infallible>(event), tail))
        },
    );
    Sse::new(body).into_response()
}

async fn drive_stream(
    turn: ChatTurn,
    cancel: tokio_util::sync::CancellationToken,
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel();
    let profile = turn
        .state
        .runs
        .task_profile_for_run(&turn.run_id, TaskProfile::default())
        .await;
    let call_start = turn.call_start;
    let (outcome, first_token_ms) = {
        let call_cancel = cancel.clone();
        let call = turn.state.router.complete_served_streamed(
            profile,
            &turn.request,
            &call_cancel,
            &delta_tx,
        );
        tokio::pin!(call);
        let mut first_token_ms = None;
        let mut client_gone = false;
        let mut outcome = None;
        loop {
            tokio::select! {
                biased;
                piece = delta_rx.recv() => {
                    match piece {
                        Some(text) => note_delta(
                            &text,
                            call_start,
                            &mut first_token_ms,
                            &mut client_gone,
                            &cancel,
                            &tx,
                        ),
                        None => break,
                    }
                }
                result = &mut call => {
                    outcome = Some(result);
                    break;
                }
            }
        }
        let outcome = match outcome {
            Some(result) => result,
            None => call.await,
        };
        while let Ok(text) = delta_rx.try_recv() {
            note_delta(
                &text,
                call_start,
                &mut first_token_ms,
                &mut client_gone,
                &cancel,
                &tx,
            );
        }
        (outcome, first_token_ms)
    };
    let settled = settle_turn(turn, outcome, first_token_ms).await;
    if tx.send(settled_event(&settled)).is_err() {
        tracing::debug!("chat stream closed before the final event");
    }
}

/// `GET /api/v1/tools` — the registered tool list (builtin/mcp/module).
///
/// Reports each tool's EFFECTIVE risk class (declared, as adjusted by the
/// user's H2 overrides) rather than the declared one: the endpoint answers
/// "what happens if this is called", and showing a declared `external` for a
/// tool the user relaxed to `read` would misdescribe the next dispatch.
pub async fn get_tools(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({ "tools": state.tools.list() })).into_response()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use agent24_models::ModelProvider;
    use agent24_models::router::{ModelRouter, Tier};
    use axum::http::Request;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    // ── module_selector (§6.5, unit level) ──────────────────────────────────

    #[test]
    fn usage_by_module_api_no_module_key_selects_the_global_counters() {
        assert_eq!(module_selector(None), Ok(None));
        assert_eq!(module_selector(Some("")), Ok(None));
        assert_eq!(
            module_selector(Some("a=1&b=2")),
            Ok(None),
            "keys other than 'module', however many, never select a module"
        );
    }

    #[test]
    fn usage_by_module_api_malformed_query_falls_back_to_the_global_counters_not_an_error() {
        // Review, L1: `%zz` is not valid percent-encoding, but
        // `form_urlencoded::parse` does not error on it — it decodes
        // losslessly to the literal pair `("%zz", "")` (verified
        // empirically). That key is simply not `"module"`, so this falls to
        // the global-counters branch for the same reason any query without a
        // `module` key does — never a 400 (v2 L5), and never because of a
        // parse failure that does not actually occur.
        assert_eq!(module_selector(Some("%zz")), Ok(None));
    }

    #[test]
    fn usage_by_module_api_exactly_one_module_key_selects_it() {
        assert_eq!(
            module_selector(Some("module=sin90")),
            Ok(Some("sin90".to_owned()))
        );
        assert_eq!(
            module_selector(Some("a=1&module=sin90&b=2")),
            Ok(Some("sin90".to_owned())),
            "other keys around it are ignored"
        );
    }

    #[test]
    fn usage_by_module_api_two_or_more_module_keys_is_rejected() {
        assert_eq!(module_selector(Some("module=a&module=b")), Err(()));
    }

    // ── J12: GET /api/v1/usage?module= (HTTP level) ─────────────────────────

    /// Always answers with the golden usage `{prompt_tokens:3,
    /// completion_tokens:2, total_tokens:5}` (v3 L-d) — the same numbers
    /// `model_callback.rs`'s own handler-level `Stub` uses, chosen there for
    /// the same reason: an unmistakable, non-symmetric fingerprint.
    struct Stub;

    #[async_trait::async_trait]
    impl ModelProvider for Stub {
        fn name(&self) -> &str {
            "stub"
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            Ok(agent24_models::CompletionResponse {
                message: agent24_models::Msg::assistant(Some("ok".into()), vec![]),
                usage: Usage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    total_tokens: 5,
                    cost_usd: 0.0,
                },
                model_id: None,
            })
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    /// A daemon state with `Stub` as its only (Local) provider, and a real
    /// `Store` — everything `GET /api/v1/usage?module=` and `POST
    /// /api/v1/chat` need, wired the same way `crate::server::tests::state`
    /// wires an empty router (that helper takes no provider list, so this is
    /// its own small builder rather than a parameter added to a
    /// widely-shared one).
    async fn state_with_stub() -> AppState {
        crate::server::AppState::new(crate::server::AppDeps {
            token: "testtoken".to_owned(),
            router: std::sync::Arc::new(ModelRouter::with_defaults(vec![(
                std::sync::Arc::new(Stub),
                Tier::Local,
            )])),
            tools: agent24_tools::ToolRegistry::new(),
            store: agent24_store::Store::open_memory().await.unwrap(),
            shutdown: crate::server::Shutdown::new(CancellationToken::new()),
            guardian: None,
            memory: None,
            workspace_service: None,
            mcp_servers: Vec::new(),
            risk_overrides: std::sync::Arc::new(
                agent24_policy::overrides::RiskOverrideStore::from_rows(Vec::new()),
            ),
            packages_root: std::sync::Arc::new(
                tempfile::tempdir().expect("tempdir").path().to_path_buf(),
            ),
        })
    }

    fn router(state: AppState) -> axum::Router {
        crate::server::build_router_with_modules(state, axum::Router::new())
    }

    mod chat_storage {
        use super::*;
        use serde_json::{Value, json};

        async fn request(state: &AppState, req: Request<Body>, status: StatusCode) -> String {
            let res = router(state.clone()).oneshot(req).await.unwrap();
            assert_eq!(res.status(), status);
            let bytes = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        }

        fn turn(text: &str) -> Value {
            json!({"session_id":"chat_x","messages":[{"role":"user","content":text}]})
        }

        async fn chat(state: &AppState, body: Value, status: StatusCode) -> String {
            let req = Request::post("/api/v1/chat")
                .header("authorization", "Bearer testtoken")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            request(state, req, status).await
        }

        async fn get(state: &AppState, path: &str) -> Value {
            let req = Request::get(path)
                .header("authorization", "Bearer testtoken")
                .body(Body::empty())
                .unwrap();
            serde_json::from_str(&request(state, req, StatusCode::OK).await).unwrap()
        }

        #[tokio::test]
        async fn record_turn_returns_a_small_internal_error_when_storage_fails() {
            let state = state_with_stub().await;
            let context = ChatContext::from(&state);
            state.store.close().await.unwrap();
            let chat = serde_json::from_value(turn("hi")).unwrap();
            let failure = context
                .record_turn(
                    &chat,
                    "r",
                    "2026-09-19T00:00:00Z",
                    Some("hi"),
                    Ok(("ok", &Usage::default())),
                )
                .await
                .unwrap_err();
            let bytes = std::mem::size_of_val(&failure);
            assert!(bytes < 128, "record_turn error occupies {bytes} bytes");
            let settled: &ChatSettled = &failure;
            let ChatSettled::Failed { status, envelope } = settled else {
                panic!("expected a failed turn");
            };
            assert_eq!(*status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(envelope.error.code, "internal");
        }

        #[tokio::test]
        async fn a_chat_turn_with_a_session_is_stored_as_a_run_with_two_messages() {
            let state = state_with_stub().await;
            chat(&state, turn("你好"), StatusCode::OK).await;
            let session = state.store.get_session("chat_x").await.unwrap().unwrap();
            assert_eq!(session.channel, "desktop");
            let runs = state.store.list_runs(None).await.unwrap();
            assert_eq!(runs.len(), 1);
            let run = &runs[0];
            assert_eq!(run.session_id.as_deref(), Some("chat_x"));
            assert_eq!(run.status, agent24_protocol::RunStatus::Completed);
            assert_eq!(run.input.prompt, "你好");
            assert_eq!(run.output.as_ref().unwrap().text, "ok");
            assert_eq!(run.usage.total_tokens, 5);
            assert!(run.started_at.is_some() && run.ended_at >= run.started_at);
            let export = get(&state, &format!("/api/v1/runs/{}/trajectory", run.id)).await;
            assert_eq!(export["messages"].as_array().unwrap().len(), 2);
            assert_eq!(export["messages"][0]["content"], "你好");
            assert_eq!(export["messages"][1]["content"], "ok");
        }

        #[tokio::test]
        async fn cli_chat_adds_one_listed_session_and_desktop_can_continue_it() {
            let state = state_with_stub().await;
            let req = Request::post("/api/v1/chat")
                .header("authorization", "Bearer testtoken")
                .header("content-type", "application/json")
                .header("user-agent", "agent24-cli")
                .body(Body::from(turn("你好").to_string()))
                .unwrap();
            request(&state, req, StatusCode::OK).await;
            let list = get(&state, "/api/v1/sessions").await;
            assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(list["sessions"][0]["id"], "chat_x");
            assert_eq!(list["sessions"][0]["channel"], "cli");

            chat(&state, turn("继续"), StatusCode::OK).await;
            let list = get(&state, "/api/v1/sessions").await;
            assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(list["sessions"][0]["channel"], "cli");
            let history = get(&state, "/api/v1/sessions/chat_x/messages").await;
            assert_eq!(history["messages"][0]["content"], "你好");
            assert_eq!(history["messages"][2]["content"], "继续");
        }

        #[tokio::test]
        async fn session_messages_include_json_and_streamed_chat_without_replayed_history() {
            let state = state_with_stub().await;
            chat(&state, turn("one"), StatusCode::OK).await;
            let next = json!({"session_id":"chat_x","stream":true,"messages":[
                {"role":"user","content":"one"},{"role":"assistant","content":"ok"},
                {"role":"user","content":"two"}]});
            let frames = chat(&state, next, StatusCode::OK).await;
            assert!(frames.contains("event: done"));
            let body = get(&state, "/api/v1/sessions/chat_x/messages").await;
            let rows = body["messages"].as_array().unwrap();
            let turns: Vec<_> = rows.iter().map(|m| (&m["role"], &m["content"])).collect();
            let expected = json!([
                ["user", "one"],
                ["assistant", "ok"],
                ["user", "two"],
                ["assistant", "ok"]
            ]);
            assert_eq!(json!(turns), expected);
            assert_ne!(rows[0]["run_id"], rows[2]["run_id"]);
        }

        #[tokio::test]
        async fn a_titling_call_without_session_is_not_stored() {
            let state = state_with_stub().await;
            let body = json!({"messages":[{"role":"user","content":"title"}]});
            chat(&state, body, StatusCode::OK).await;
            assert!(state.store.list_sessions().await.unwrap().is_empty());
            assert!(state.store.list_runs(None).await.unwrap().is_empty());
        }

        #[tokio::test]
        async fn persist_false_skips_chat_storage() {
            let state = state_with_stub().await;
            let mut body = turn("hi");
            body["persist"] = json!(false);
            chat(&state, body, StatusCode::OK).await;
            assert!(state.store.list_sessions().await.unwrap().is_empty());
            assert!(state.store.list_runs(None).await.unwrap().is_empty());
        }

        #[tokio::test]
        async fn a_failed_chat_has_an_error_and_two_messages() {
            let state = state_with_failing_provider().await;
            chat(&state, turn("hi"), StatusCode::SERVICE_UNAVAILABLE).await;
            let runs = state.store.list_runs(None).await.unwrap();
            assert_eq!(runs.len(), 1);
            let run = &runs[0];
            assert_eq!(run.status, agent24_protocol::RunStatus::Failed);
            assert_eq!(run.error.as_ref().unwrap().code, "provider_unavailable");
            assert!(run.output.is_none() && run.ended_at.is_some());
            let rows = state.store.list_run_messages(&run.id).await.unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].content.as_deref(), Some("hi"));
            assert_eq!(rows[1].role, "assistant");
            assert_eq!(rows[1].content.as_deref(), Some(""));
        }
    }

    #[tokio::test]
    async fn ic3a_chat_reports_service_recovery_as_503() {
        use http_body_util::BodyExt;
        for reason in ["circuit_open", "stopped"] {
            let mut state = state_with_stub().await;
            state.router = std::sync::Arc::new(ModelRouter::gateway_unavailable(reason));
            let response = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                router(state).oneshot(
                    Request::post("/api/v1/chat")
                        .header("authorization", "Bearer testtoken")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            r#"{"messages":[{"role":"user","content":"test"}]}"#,
                        ))
                        .unwrap(),
                ),
            )
            .await
            .expect("unavailable services fail immediately")
            .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"]["code"], "unavailable");
            assert_eq!(body["error"]["details"]["retry_after"], 5);
            assert_eq!(body["error"]["message"], format!("unavailable: {reason}"));
        }
    }

    #[tokio::test]
    async fn headroom_chat_and_run_requests_keep_confirmation_scoped() {
        struct Gateway {
            busy: bool,
            seen: std::sync::Arc<Mutex<Vec<bool>>>,
        }
        #[async_trait::async_trait]
        impl ModelProvider for Gateway {
            fn name(&self) -> &str {
                "gateway"
            }
            async fn complete(
                &self,
                req: &CompletionRequest,
                cancel: &CancellationToken,
            ) -> Result<agent24_models::CompletionResponse, ModelError> {
                self.seen.lock().unwrap().push(req.headroom_confirmed);
                if self.busy {
                    return Err(ModelError::GatewaySupervisorBusy);
                }
                if !req.headroom_confirmed {
                    return Err(ModelError::GatewayHeadroomConfirmationRequired {
                        role: "stub/daily".into(),
                        remediation: Some("Confirm reserved memory headroom.".into()),
                    });
                }
                Stub.complete(req, cancel).await
            }
            async fn models(&self, _: &CancellationToken) -> Result<Vec<Model>, ModelError> {
                Ok(vec![])
            }
        }
        for busy in [false, true] {
            let seen = std::sync::Arc::new(Mutex::new(vec![]));
            let mut state = state_with_stub().await;
            state.router = std::sync::Arc::new(ModelRouter::with_defaults(vec![(
                std::sync::Arc::new(Gateway {
                    busy,
                    seen: seen.clone(),
                }),
                Tier::Local,
            )]));
            // Rebuild the run manager with the same provider as /chat.
            state.runs = agent24_agent::RunManager::new(
                state.store.clone(),
                state.router.clone(),
                std::sync::Arc::new(agent24_tools::ToolRegistry::new()),
                std::sync::Arc::new(state.events.clone()),
                CancellationToken::new(),
            );
            let app = router(state.clone());
            for confirmed in [None, Some(true), None] {
                let mut body = serde_json::json!({"messages":[{"role":"user","content":"probe"}]});
                if let Some(confirmed) = confirmed {
                    body["headroom_confirmed"] = confirmed.into();
                }
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/chat")
                            .header("authorization", "Bearer testtoken")
                            .header("content-type", "application/json")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if busy {
                    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                    assert_eq!(body["error"]["code"], "idoris_supervisor_busy");
                } else if confirmed == Some(true) {
                    assert_eq!(status, StatusCode::OK);
                } else {
                    assert_eq!(status, StatusCode::CONFLICT);
                    assert_eq!(
                        body["error"]["code"],
                        "idoris_headroom_confirmation_required"
                    );
                    assert_eq!(body["error"]["details"]["role"], "stub/daily");
                    assert_eq!(
                        body["error"]["details"]["remediation"],
                        "Confirm reserved memory headroom."
                    );
                }
            }
            for confirmed in [false, true] {
                let body = serde_json::json!({"prompt":"probe", "headroom_confirmed":confirmed});
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/runs")
                            .header("authorization", "Bearer testtoken")
                            .header("content-type", "application/json")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::ACCEPTED);
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let run: agent24_protocol::Run = serde_json::from_slice(&bytes).unwrap();
                let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        let run = state.store.get_run(&run.id).await.unwrap().unwrap();
                        if matches!(
                            run.status,
                            agent24_protocol::RunStatus::Completed
                                | agent24_protocol::RunStatus::Failed
                        ) {
                            break run;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                if busy {
                    assert_eq!(done.error.unwrap().code, "idoris_supervisor_busy");
                } else if confirmed {
                    assert_eq!(done.status, agent24_protocol::RunStatus::Completed);
                } else {
                    assert_eq!(
                        done.error.unwrap().code,
                        "idoris_headroom_confirmation_required"
                    );
                }
                assert!(
                    serde_json::to_value(done.input)
                        .unwrap()
                        .get("headroom_confirmed")
                        .is_none()
                );
            }
            assert_eq!(*seen.lock().unwrap(), [false, true, false, false, true]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chat_forwards_validated_gateway_receipt() {
        use http_body_util::BodyExt;
        const RECORD: &str = "00000000-0000-4000-8000-000000000003";
        if std::env::vars_os().any(|(k, v)| k == "A24_RECEIPT_PROBE_CHILD" && v == "1") {
            let mut state = state_with_stub().await;
            state.router = std::sync::Arc::new(ModelRouter::from_env());
            let response = router(state).oneshot(Request::builder()
                .method("POST").uri("/api/v1/chat")
                .header("authorization", "Bearer testtoken")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"messages":[{"role":"user","content":"probe"}],"model":"fixture-real"}"#)).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("x-idoris-record-id")
                    .and_then(|v| v.to_str().ok()),
                Some(RECORD)
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model_id"], "fixture-real");
            assert_eq!(body["message"]["content"], "receipt answer");
            return;
        }
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let fixture = axum::Router::new()
            .route("/admin/api/v1/roles", axum::routing::get(|| async { Json(serde_json::json!([{"role":"daily","aliases":["fx/daily"],"bound_model":"fixture-real"},{"role":"deep","aliases":["fx/deep"],"bound_model":"fixture-real"},{"role":"embed","aliases":["fx/embed"],"bound_model":null}])) }))
            .route("/v1/chat/completions", axum::routing::post(move || { let count=count.clone(); async move {
                count.fetch_add(1, Ordering::SeqCst);
                ([("x-idoris-record-id", RECORD),("x-idoris-served-locality","loopback")], Json(serde_json::json!({"model":"fixture-real","choices":[{"message":{"role":"assistant","content":"receipt answer"}}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}})))
            }}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, fixture).await.unwrap();
        });
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "routes::tests::chat_forwards_validated_gateway_receipt",
                    "--nocapture",
                ])
                .env("A24_RECEIPT_PROBE_CHILD", "1")
                .env("AGENT24_DEV_IDORIS_URL", url)
                .env("AGENT24_DEV_IDORIS_KEY", "idk_nonsecret_receipt_fixture")
                .env_remove("DEFAULT_MODEL")
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        server.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn direct_chat_does_not_fabricate_gateway_receipt() {
        let state = state_with_stub().await;
        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", "Bearer testtoken")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"probe"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key("x-idoris-record-id"));
    }

    // ── ME4-desktop-model-ui: /api/v1/chat and /api/v1/timings[/summary] ────

    /// A provider that always fails — the negative control for
    /// `post_chat_records_a_timing_row_on_failure_too`.
    struct FailingStub;

    #[async_trait::async_trait]
    impl ModelProvider for FailingStub {
        fn name(&self) -> &str {
            "failing"
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            Err(ModelError::Unavailable("stub always fails".into()))
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    async fn state_with_failing_provider() -> AppState {
        crate::server::AppState::new(crate::server::AppDeps {
            token: "testtoken".to_owned(),
            router: std::sync::Arc::new(ModelRouter::with_defaults(vec![(
                std::sync::Arc::new(FailingStub),
                Tier::Local,
            )])),
            tools: agent24_tools::ToolRegistry::new(),
            store: agent24_store::Store::open_memory().await.unwrap(),
            shutdown: crate::server::Shutdown::new(CancellationToken::new()),
            guardian: None,
            memory: None,
            workspace_service: None,
            mcp_servers: Vec::new(),
            risk_overrides: std::sync::Arc::new(
                agent24_policy::overrides::RiskOverrideStore::from_rows(Vec::new()),
            ),
            packages_root: std::sync::Arc::new(
                tempfile::tempdir().expect("tempdir").path().to_path_buf(),
            ),
        })
    }

    /// K1-6b.5b: a remote provider that counts every call, and the only one
    /// the daemon has.
    struct CountingRemote(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl ModelProvider for CountingRemote {
        fn name(&self) -> &str {
            "counting-remote"
        }
        fn outbound_destination(&self) -> Option<String> {
            Some("https://models.example/v1".to_owned())
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(ModelError::Unavailable("must not be called".into()))
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![])
        }
    }

    async fn state_with_remote_only(remote: std::sync::Arc<CountingRemote>) -> AppState {
        crate::server::AppState::new(crate::server::AppDeps {
            token: "testtoken".to_owned(),
            router: std::sync::Arc::new(ModelRouter::with_defaults(vec![(remote, Tier::Remote)])),
            tools: agent24_tools::ToolRegistry::new(),
            store: agent24_store::Store::open_memory().await.unwrap(),
            shutdown: crate::server::Shutdown::new(CancellationToken::new()),
            guardian: None,
            memory: None,
            workspace_service: None,
            mcp_servers: Vec::new(),
            risk_overrides: std::sync::Arc::new(
                agent24_policy::overrides::RiskOverrideStore::from_rows(Vec::new()),
            ),
            packages_root: std::sync::Arc::new(
                tempfile::tempdir().expect("tempdir").path().to_path_buf(),
            ),
        })
    }

    /// K1-6b.5b (ADR-K1-02 §2.4 (a)): `/api/v1/chat` routes local-only, so a
    /// daemon whose only provider is remote answers 503 and the remote
    /// provider is never called.
    #[tokio::test]
    async fn post_chat_never_reaches_a_remote_only_provider() {
        let remote = std::sync::Arc::new(CountingRemote(std::sync::atomic::AtomicUsize::new(0)));
        let state = state_with_remote_only(remote.clone()).await;
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"my private note"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "provider_unavailable", "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("local-only")),
            "{body}"
        );
        assert_eq!(remote.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// Review M3: a provider that DOES report a `model_id` — `Stub` above
    /// deliberately reports `None` (so tests using it also cover "the
    /// provider didn't say"), so this is a separate type rather than
    /// changing `Stub` and risking every other test that already depends on
    /// its exact shape.
    struct StubWithModelId;

    #[async_trait::async_trait]
    impl ModelProvider for StubWithModelId {
        fn name(&self) -> &str {
            "stub-with-model"
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            Ok(agent24_models::CompletionResponse {
                message: agent24_models::Msg::assistant(Some("ok".into()), vec![]),
                usage: Usage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    total_tokens: 5,
                    cost_usd: 0.0,
                },
                model_id: Some("Qwen3.6-35B-A3B-MLX-8bit".to_owned()),
            })
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    async fn state_with_model_id_stub() -> AppState {
        crate::server::AppState::new(crate::server::AppDeps {
            token: "testtoken".to_owned(),
            router: std::sync::Arc::new(ModelRouter::with_defaults(vec![(
                std::sync::Arc::new(StubWithModelId),
                Tier::Local,
            )])),
            tools: agent24_tools::ToolRegistry::new(),
            store: agent24_store::Store::open_memory().await.unwrap(),
            shutdown: crate::server::Shutdown::new(CancellationToken::new()),
            guardian: None,
            memory: None,
            workspace_service: None,
            mcp_servers: Vec::new(),
            risk_overrides: std::sync::Arc::new(
                agent24_policy::overrides::RiskOverrideStore::from_rows(Vec::new()),
            ),
            packages_root: std::sync::Arc::new(
                tempfile::tempdir().expect("tempdir").path().to_path_buf(),
            ),
        })
    }

    /// Polls `query_call_timings` until at least one row for `source`
    /// appears — the timing writer is a background task (`timing_recorder.rs`),
    /// same reasoning as `timing_recorder::tests::spawn_writes_every_recorded_observation_to_the_store`.
    async fn wait_for_timing_rows(
        store: &agent24_store::Store,
        source: &str,
    ) -> Vec<CallTimingRow> {
        for _ in 0..50 {
            let rows = store
                .query_call_timings(Some(source), None, 10)
                .await
                .unwrap();
            if !rows.is_empty() {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        store
            .query_call_timings(Some(source), None, 10)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn post_chat_records_a_timing_row_on_success() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let store = state.store.clone();
        post_chat_once(router(state), &token).await;

        let rows = wait_for_timing_rows(&store, "chat").await;
        assert_eq!(
            rows.len(),
            1,
            "exactly one row for this one /api/v1/chat call"
        );
        let row = &rows[0];
        assert!(row.ok);
        assert_eq!(row.tier.as_deref(), Some("local"));
        assert_eq!(row.served_by.as_deref(), Some("stub"));
        assert_eq!(row.prompt_tokens, Some(3));
        assert_eq!(row.completion_tokens, Some(2));
        assert!(row.error_kind.is_none());
    }

    /// Review M3: `ChatResponse` carries the server-measured `model_id`/
    /// `tier`/`latency_ms` when the provider reported a model id.
    #[tokio::test]
    async fn post_chat_response_reports_model_id_tier_and_latency_when_the_provider_says_one() {
        let state = state_with_model_id_stub().await;
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model_id"], "Qwen3.6-35B-A3B-MLX-8bit");
        assert_eq!(body["tier"], "local");
        assert!(body["latency_ms"].as_u64().is_some());
    }

    /// Review M3 (negative control): when the provider does NOT report a
    /// model id, `ChatResponse.model_id` must be `null` — never a guessed
    /// name (e.g. the daemon's own `DEFAULT_MODEL`) standing in for it.
    #[tokio::test]
    async fn post_chat_response_model_id_is_null_not_guessed_when_the_provider_reports_none() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model_id"], serde_json::Value::Null);
        assert_eq!(
            body["tier"], "local",
            "tier is still reported — only model_id is unknown"
        );
        assert!(body["latency_ms"].as_u64().is_some());
        assert!(
            body.get("first_token_ms").is_none(),
            "a non-stream response omits first_token_ms: {body}"
        );
    }

    struct Chunked;

    #[async_trait::async_trait]
    impl ModelProvider for Chunked {
        fn name(&self) -> &str {
            "chunked"
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            Ok(agent24_models::CompletionResponse {
                message: agent24_models::Msg::assistant(Some("hello".into()), vec![]),
                usage: Usage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    total_tokens: 5,
                    cost_usd: 0.0,
                },
                model_id: Some("chunked-model".into()),
            })
        }
        async fn complete_with_deltas(
            &self,
            req: &agent24_models::CompletionRequest,
            cancel: &CancellationToken,
            deltas: Option<&tokio::sync::mpsc::UnboundedSender<String>>,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            if let Some(tx) = deltas {
                tx.send("hel".into()).map_err(|_| ModelError::Cancelled)?;
                tx.send("lo".into()).map_err(|_| ModelError::Cancelled)?;
            }
            self.complete(req, cancel).await
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    fn sse_frames(raw: &str) -> Vec<(String, serde_json::Value)> {
        raw.split("\n\n")
            .filter(|block| !block.trim().is_empty())
            .map(|block| {
                let mut event = String::new();
                let mut data = String::new();
                for line in block.lines() {
                    let line = line.trim_end_matches('\r');
                    if let Some(rest) = line.strip_prefix("event:") {
                        event = rest.trim().to_owned();
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        if !data.is_empty() {
                            data.push('\n');
                        }
                        data.push_str(rest.trim_start());
                    }
                }
                (event, serde_json::from_str(&data).unwrap())
            })
            .collect()
    }

    async fn state_with_provider(provider: std::sync::Arc<dyn ModelProvider>) -> AppState {
        crate::server::AppState::new(crate::server::AppDeps {
            token: "testtoken".to_owned(),
            router: std::sync::Arc::new(ModelRouter::with_defaults(vec![(provider, Tier::Local)])),
            tools: agent24_tools::ToolRegistry::new(),
            store: agent24_store::Store::open_memory().await.unwrap(),
            shutdown: crate::server::Shutdown::new(CancellationToken::new()),
            guardian: None,
            memory: None,
            workspace_service: None,
            mcp_servers: Vec::new(),
            risk_overrides: std::sync::Arc::new(
                agent24_policy::overrides::RiskOverrideStore::from_rows(Vec::new()),
            ),
            packages_root: std::sync::Arc::new(
                tempfile::tempdir().expect("tempdir").path().to_path_buf(),
            ),
        })
    }

    fn chat_ws_kinds(
        rx: &mut tokio::sync::broadcast::Receiver<(String, EventBody)>,
    ) -> (Vec<&'static str>, Vec<String>) {
        let mut kinds = Vec::new();
        let mut deltas = Vec::new();
        while let Ok((_ts, body)) = rx.try_recv() {
            match body {
                EventBody::RunStarted(_) => kinds.push("started"),
                EventBody::ModelDelta(payload) => {
                    kinds.push("delta");
                    deltas.push(payload.text);
                }
                EventBody::RunCompleted(_) => kinds.push("completed"),
                EventBody::RunFailed(_) => kinds.push("failed"),
                _ => {}
            }
        }
        (kinds, deltas)
    }

    #[tokio::test]
    async fn post_chat_stream_emits_deltas_then_a_done_frame() {
        let state = state_with_provider(std::sync::Arc::new(Chunked)).await;
        let store = state.store.clone();
        let mut events = state.events.subscribe();
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let content_type = res
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.starts_with("text/event-stream"),
            "{content_type}"
        );
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let frames = sse_frames(std::str::from_utf8(&bytes).unwrap());
        let deltas: String = frames
            .iter()
            .filter(|(event, _)| event == "delta")
            .map(|(_, data)| data["text"].as_str().unwrap().to_owned())
            .collect();
        assert!(frames.len() >= 3, "{frames:?}");
        let done = frames.iter().find(|(event, _)| event == "done").unwrap();
        assert_eq!(deltas, done.1["message"]["content"].as_str().unwrap());
        assert_eq!(done.1["message"]["content"], "hello");
        assert_eq!(done.1["model_id"], "chunked-model");
        assert!(done.1["latency_ms"].as_u64().is_some());
        assert!(done.1["first_token_ms"].as_u64().is_some());
        let (kinds, ws_deltas) = chat_ws_kinds(&mut events);
        assert_eq!(kinds, ["started", "delta", "completed"], "{kinds:?}");
        assert_eq!(ws_deltas, vec!["hello".to_owned()]);
        let rows = wait_for_timing_rows(&store, "chat").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].first_token_ms.is_some());
    }

    #[tokio::test]
    async fn post_chat_stream_model_failure_is_an_error_event() {
        let state = state_with_failing_provider().await;
        let mut events = state.events.subscribe();
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let frames = sse_frames(std::str::from_utf8(&bytes).unwrap());
        assert!(
            frames.iter().all(|(event, _)| event != "done"),
            "{frames:?}"
        );
        let error = frames.iter().find(|(event, _)| event == "error").unwrap();
        assert_eq!(error.1["error"]["code"], "provider_unavailable");
        let (kinds, _) = chat_ws_kinds(&mut events);
        assert_eq!(kinds, ["started", "failed"], "{kinds:?}");
    }

    #[tokio::test]
    async fn post_chat_stream_rejects_an_empty_message_list_as_json() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"stream":true,"messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let content_type = res
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.starts_with("application/json"),
            "{content_type}"
        );
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "invalid_request");
    }

    struct CancelWait(std::sync::Arc<std::sync::atomic::AtomicBool>);

    #[async_trait::async_trait]
    impl ModelProvider for CancelWait {
        fn name(&self) -> &str {
            "cancel-wait"
        }
        async fn complete(
            &self,
            _req: &agent24_models::CompletionRequest,
            cancel: &CancellationToken,
        ) -> Result<agent24_models::CompletionResponse, ModelError> {
            cancel.cancelled().await;
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Err(ModelError::Cancelled)
        }
        async fn models(&self, _cancel: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn post_chat_stream_drop_cancels_the_model_call() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state = state_with_provider(std::sync::Arc::new(CancelWait(flag.clone()))).await;
        let token = state.token.to_string();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        drop(res);
        for _ in 0..50 {
            if flag.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn post_chat_records_a_failed_timing_row_too() {
        let state = state_with_failing_provider().await;
        let token = state.token.to_string();
        let store = state.store.clone();
        let res = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

        let rows = wait_for_timing_rows(&store, "chat").await;
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].ok);
        assert_eq!(rows[0].error_kind.as_deref(), Some("unavailable"));
        assert!(rows[0].tier.is_none());
    }

    /// A row's `ts` `days` before now: the recorder `state_with_stub` spawns
    /// prunes rows older than `RETENTION_MAX_AGE_DAYS` as it starts, so a
    /// fixed date stops being returned once it is that old.
    fn days_ago(days: u64) -> String {
        agent24_core::util::iso8601_before(std::time::Duration::from_secs(days * 86_400))
    }

    #[tokio::test]
    async fn get_timings_returns_recorded_rows_filtered_by_source_and_since() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        state
            .store
            .record_call_timing(&agent24_store::NewCallTiming {
                ts: days_ago(2),
                source: "chat".to_owned(),
                total_ms: 100,
                ok: true,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .store
            .record_call_timing(&agent24_store::NewCallTiming {
                ts: days_ago(1),
                source: "module:agentear".to_owned(),
                model_id: Some("Qwen3.6-35B-A3B-MLX-8bit".to_owned()),
                tier: Some("local".to_owned()),
                total_ms: 842,
                ok: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let (status, body) = get(router(state), &token, "/api/v1/timings").await;
        assert_eq!(status, StatusCode::OK);
        let timings = body["timings"].as_array().unwrap();
        assert_eq!(timings.len(), 2, "both rows, no filter applied");
        // Newest (module:agentear) first.
        assert_eq!(timings[0]["source"], "module:agentear");
        assert_eq!(timings[0]["model_id"], "Qwen3.6-35B-A3B-MLX-8bit");
        assert_eq!(timings[0]["total_ms"], 842);
        // Structural privacy check: the wire shape carries ONLY these keys —
        // never a prompt/response/transcript field.
        let keys: std::collections::BTreeSet<&str> = timings[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "ts",
                "source",
                "model_id",
                "tier",
                "served_by",
                "ok",
                "error_kind",
                "step",
                "session_id",
                "seq",
                "first_token_ms",
                "total_ms",
                "prompt_tokens",
                "completion_tokens",
            ]
            .into_iter()
            .collect()
        );
    }

    #[tokio::test]
    async fn get_timings_source_filter_selects_only_that_source() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        for (source, ms) in [("chat", 100u64), ("module:agentear", 200), ("chat", 300)] {
            state
                .store
                .record_call_timing(&agent24_store::NewCallTiming {
                    ts: days_ago(1),
                    source: source.to_owned(),
                    total_ms: ms,
                    ok: true,
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let (status, body) = get(router(state), &token, "/api/v1/timings?source=chat").await;
        assert_eq!(status, StatusCode::OK);
        let timings = body["timings"].as_array().unwrap();
        assert_eq!(timings.len(), 2);
        assert!(timings.iter().all(|t| t["source"] == "chat"));
    }

    #[tokio::test]
    async fn get_timings_summary_groups_by_source_and_model_with_percentiles() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        for ms in [100u64, 200, 300, 400, 500] {
            state
                .store
                .record_call_timing(&agent24_store::NewCallTiming {
                    ts: days_ago(1),
                    source: "chat".to_owned(),
                    model_id: Some("m1".to_owned()),
                    total_ms: ms,
                    ok: true,
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let (status, body) = get(router(state), &token, "/api/v1/timings/summary").await;
        assert_eq!(status, StatusCode::OK);
        let summary = body["summary"].as_array().unwrap();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0]["source"], "chat");
        assert_eq!(summary[0]["model_id"], "m1");
        assert_eq!(summary[0]["count"], 5);
        assert_eq!(summary[0]["p50_ms"], 300);
        assert_eq!(summary[0]["max_ms"], 500);
    }

    async fn get(router: axum::Router, token: &str, uri: &str) -> (StatusCode, serde_json::Value) {
        let res = router
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn post_chat_once(router: axum::Router, token: &str) {
        let res = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/chat")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"hi"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "the stub /chat call must succeed"
        );
    }

    /// The golden literal (v3 L-d): unchanged by 4.2.3b, byte-for-byte.
    fn golden_global_usage() -> serde_json::Value {
        serde_json::json!({
            "prompt_tokens": 3,
            "completion_tokens": 2,
            "total_tokens": 5,
            "cost_usd": 0.0
        })
    }

    /// ME4-desktop-model-ui: `default_model` rides alongside `models` so the
    /// desktop topbar can ask the daemon what actually answers a model-less
    /// chat. `state_with_stub`'s router is built with `with_defaults` (never
    /// `from_env`) and has no iDoris gateway, so a router with no configured
    /// default reports an explicit `null`, not a missing key and not
    /// `models[0]`.
    #[tokio::test]
    async fn get_models_includes_the_daemons_default_model_field() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let (status, body) = get(router(state), &token, "/api/v1/models").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["models"].is_array());
        assert_eq!(body["default_model"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn usage_by_module_api_no_module_key_returns_the_unchanged_global_counters() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        post_chat_once(router(state.clone()), &token).await;

        let (status, body) = get(router(state.clone()), &token, "/api/v1/usage").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, golden_global_usage());
    }

    #[tokio::test]
    async fn usage_by_module_api_a_malformed_query_still_returns_the_same_golden_global_literal() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        post_chat_once(router(state.clone()), &token).await;

        let (status, body) = get(router(state.clone()), &token, "/api/v1/usage?%zz").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, golden_global_usage());

        let (status, body) = get(router(state.clone()), &token, "/api/v1/usage?a=1&a=2").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            golden_global_usage(),
            "repeated, non-module keys never affect the global answer either"
        );
    }

    #[tokio::test]
    async fn usage_by_module_api_module_calls_never_add_to_the_global_counter() {
        // §6.5: "模块调用不加进全局计数器" — a module-scoped GET does not itself
        // call /chat, so this asserts the negative the other way round: a
        // module name that was never called stays at all zero even though
        // the global counter (checked above) is non-zero from /chat.
        let state = state_with_stub().await;
        let token = state.token.to_string();
        post_chat_once(router(state.clone()), &token).await;

        let (status, body) = get(
            router(state.clone()),
            &token,
            "/api/v1/usage?module=never_called",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["module"], "never_called");
        assert_eq!(body["totals"]["calls_ok"], 0);
        assert_eq!(body["totals"]["prompt_tokens"], 0);
        assert_eq!(body["cost_usd"], serde_json::Value::Null);
        for tier in ["local", "remote", "none"] {
            assert!(
                body["by_served"].get(tier).is_some(),
                "by_served must always carry all three keys, tier {tier} missing"
            );
        }
        assert_eq!(body["daily"], serde_json::json!([]));

        // Positive control: the global counter this same daemon serves is
        // NOT all-zero, so an all-zero module response above is really about
        // the module never having called anything — not a daemon that
        // recorded nothing at all.
        let (_, global) = get(router(state), &token, "/api/v1/usage").await;
        assert_eq!(global, golden_global_usage());
    }

    #[tokio::test]
    async fn usage_by_module_api_an_invalid_module_name_is_400_invalid_request() {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let (status, body) = get(router(state), &token, "/api/v1/usage?module=../x").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_request");
    }

    #[tokio::test]
    async fn usage_by_module_api_two_module_keys_is_400_invalid_request_json_not_axums_plain_text()
    {
        let state = state_with_stub().await;
        let token = state.token.to_string();
        let (status, body) = get(router(state), &token, "/api/v1/usage?module=a&module=b").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_request");
    }

    // ── H1 (review): the actual positive path — real per-module data, ───────
    // ── isolation, windowing and the totals/by_served/daily shapes ──────────

    /// Review, H1: `module_calls_never_add_to_the_global_counter` above only
    /// ever exercised the ALL-ZERO case (`?module=never_called`) — which
    /// passes identically whether `get_usage` reads the module the caller
    /// asked for or a hardcoded, always-empty one. This test seeds REAL,
    /// distinguishable rows for two modules across multiple days and all
    /// three `served_by` tiers — one row deliberately a day outside the
    /// `daily` window — directly through `Store::record_module_model_usage`
    /// (bypassing `/api/v1/chat` entirely, so the numbers are exact and
    /// under this test's own control), then asserts on the full response
    /// shape: module isolation (both directions), `daily`'s exact newest-
    /// first order and its exclusion of the out-of-window row, `totals`/
    /// `by_served`'s ALL-TIME correctness (which must still include that same
    /// out-of-window row — §6.5: "totals/by_served 为全期"), and
    /// `total_tokens` being `prompt_tokens + completion_tokens`.
    ///
    /// Mutation (verified): changing the two `state.store.module_model_usage*`
    /// calls in `get_usage` to query a hardcoded `"zzz"` instead of `&module`
    /// turns this test red (module "a"'s non-zero totals/daily all come back
    /// zero/empty) — the OLD test suite (only ever asserting all-zero
    /// responses) did not catch that mutation at all.
    #[tokio::test]
    async fn usage_by_module_api_totals_and_daily_are_module_scoped_and_windowed() {
        let state = state_with_stub().await;
        let token = state.token.to_string();

        let day = |offset_days: i64| {
            (chrono::Utc::now().date_naive() - chrono::Duration::days(offset_days))
                .format("%Y-%m-%d")
                .to_string()
        };
        let t0 = day(0);
        let t1 = day(1);
        let t29 = day(29); // the OLDEST day still inside the 30-day daily window
        let t31 = day(31); // outside the daily window, but still counted in totals

        async fn record(
            state: &AppState,
            module: &str,
            day: &str,
            served_by: agent24_store::ServedBy,
            delta: agent24_store::ModelUsageDelta,
        ) {
            state
                .store
                .record_module_model_usage(module, day, served_by, delta)
                .await
                .unwrap();
        }

        fn delta(
            calls_ok: u64,
            calls_failed: u64,
            prompt_tokens: u64,
            completion_tokens: u64,
        ) -> agent24_store::ModelUsageDelta {
            agent24_store::ModelUsageDelta {
                calls_ok,
                calls_failed,
                prompt_tokens,
                completion_tokens,
                ..Default::default()
            }
        }

        // Module "a": five rows, three tiers, four distinct days.
        record(
            &state,
            "a",
            &t0,
            agent24_store::ServedBy::Local,
            delta(2, 0, 20, 10),
        )
        .await;
        record(
            &state,
            "a",
            &t1,
            agent24_store::ServedBy::Remote,
            delta(1, 0, 5, 1),
        )
        .await;
        record(
            &state,
            "a",
            &t1,
            agent24_store::ServedBy::None,
            delta(0, 1, 0, 0),
        )
        .await;
        record(
            &state,
            "a",
            &t29,
            agent24_store::ServedBy::Local,
            delta(1, 0, 1, 1),
        )
        .await;
        record(
            &state,
            "a",
            &t31,
            agent24_store::ServedBy::Local,
            delta(100, 0, 1000, 1000),
        )
        .await;

        // Module "b": isolation control — large-looking numbers of its own
        // that must never leak into "a"'s response, and vice versa.
        record(
            &state,
            "b",
            &t0,
            agent24_store::ServedBy::Remote,
            delta(5, 0, 50, 5),
        )
        .await;

        let (status, a) = get(router(state.clone()), &token, "/api/v1/usage?module=a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(a["module"], "a");
        assert_eq!(a["cost_usd"], serde_json::Value::Null);
        assert_eq!(
            a["totals"],
            serde_json::json!({
                "calls_ok": 104, "calls_failed": 1, "calls_cancelled": 0,
                "prompt_tokens": 1026, "completion_tokens": 1012, "total_tokens": 2038
            }),
            "totals must be ALL-TIME — including the day-31 row outside the daily window"
        );
        assert_eq!(
            a["by_served"],
            serde_json::json!({
                "local": {"calls_ok": 103, "calls_failed": 0, "calls_cancelled": 0,
                           "prompt_tokens": 1021, "completion_tokens": 1011, "total_tokens": 2032},
                "remote": {"calls_ok": 1, "calls_failed": 0, "calls_cancelled": 0,
                            "prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6},
                "none": {"calls_ok": 0, "calls_failed": 1, "calls_cancelled": 0,
                          "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
            })
        );
        assert_eq!(
            a["daily"],
            serde_json::json!([
                {"day": t0, "served_by": "local", "calls_ok": 2, "calls_failed": 0,
                 "calls_cancelled": 0, "prompt_tokens": 20, "completion_tokens": 10,
                 "total_tokens": 30},
                {"day": t1, "served_by": "none", "calls_ok": 0, "calls_failed": 1,
                 "calls_cancelled": 0, "prompt_tokens": 0, "completion_tokens": 0,
                 "total_tokens": 0},
                {"day": t1, "served_by": "remote", "calls_ok": 1, "calls_failed": 0,
                 "calls_cancelled": 0, "prompt_tokens": 5, "completion_tokens": 1,
                 "total_tokens": 6},
                {"day": t29, "served_by": "local", "calls_ok": 1, "calls_failed": 0,
                 "calls_cancelled": 0, "prompt_tokens": 1, "completion_tokens": 1,
                 "total_tokens": 2}
            ]),
            "daily must be newest-first, at most the last 30 UTC days (today included), \
             and exclude the day-31 row entirely — it must still count in totals/by_served \
             (checked above)"
        );

        // Module "b": isolation the other way, and its own correctness.
        let (status, b) = get(router(state.clone()), &token, "/api/v1/usage?module=b").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(b["module"], "b");
        assert_eq!(
            b["totals"],
            serde_json::json!({
                "calls_ok": 5, "calls_failed": 0, "calls_cancelled": 0,
                "prompt_tokens": 50, "completion_tokens": 5, "total_tokens": 55
            }),
            "module b's totals must not include any of module a's rows"
        );
        assert_eq!(
            b["daily"],
            serde_json::json!([
                {"day": t0, "served_by": "remote", "calls_ok": 5, "calls_failed": 0,
                 "calls_cancelled": 0, "prompt_tokens": 50, "completion_tokens": 5,
                 "total_tokens": 55}
            ])
        );
    }
}
