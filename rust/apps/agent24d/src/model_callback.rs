//! `_a24/model/complete` (ME4-S2 v3.1, §4–§7). **4.2.2b1a**: constants,
//! admission (§5), the usage sink (§6.3), grants/deps (§5.1), and error
//! mapping (§7). **4.2.2b1b**: the wire types (§4.2/§4.3) and
//! `ModelCompleteHandler` (§4.4). **4.2.2b2** (this increment):
//! [`model_grant`] — built once per mount, outside the `MethodsFor` closure,
//! same shape as `crate::os_memory::memory_grant_name` — and
//! `crate::domain` wires `KERNEL_OOP_GRANTS`, `CallbackDeps.models`,
//! `provides`, and registers `_a24/model/complete` unconditionally (design
//! §2.4). **Not** in this file (see the split in
//! `docs/design/ME4-S2-model-callback.md` §10.2): persisted usage (4.2.3).

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent24_domain::{Capability, Grants, ModelAccess};
use agent24_models::router::{Complexity, ModelRouter, Privacy, TaskProfile, Tier};
use agent24_models::{CompletionRequest, ModelError, Msg, Progress, ResponseFormat};
use agent24_os_proto::drain::{Generation, LifecycleTimeout, bind_to_lifecycle};
use agent24_os_proto::model_budget;
use agent24_os_proto::rpc::{CallFuture, ErrorKind, Handler, RpcError};
use agent24_protocol::{EventBody, ModelCallPayload};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use crate::events_emit::Clock;
use crate::events_emit::{RateLimiter, refused_error};

// ---- §5.2 numbers (⚖️ = chosen, not derived) ----

/// §3 decision M2, ME4-S2a §2.4: this method's own budget, the backstop. A
/// call is bounded by its own deadline (set at admission, from its
/// `max_tokens`), which the provider keeps; this only stops a kernel that hangs.
pub const MODEL_CALL_TIMEOUT: Duration = model_budget::MODEL_CALL_BACKSTOP;
/// ⚖️ §5: per-module in-flight ceiling (PLAN S2-5 suggests 2).
pub const MODEL_MAX_IN_FLIGHT_PER_MODULE: usize = 2;
/// ⚖️ §5: daemon-wide ceiling across ALL modules' model calls.
pub const MODEL_MAX_IN_FLIGHT_GLOBAL: usize = 4;
/// ⚖️ §5: per-module token bucket — burst 30 calls, 30 calls/minute sustained.
pub const MODEL_RATE_CAPACITY: f64 = 30.0;
pub const MODEL_RATE_REFILL_PER_SEC: f64 = 0.5;
/// ⚖️ §4.2: `max_tokens` bounds for a module call. Consumed by
/// `ModelCompleteParams::validate` in 4.2.2b1b.
pub const MODEL_MAX_TOKENS_CEILING: u32 = model_budget::MODEL_MAX_TOKENS_CEILING;
pub const MODEL_DEFAULT_MAX_TOKENS: u32 = 1024;
/// ⚖️ §4.2: message count bound (string bytes are already bounded by
/// `dispatch()`'s 256 KiB params budget). Consumed by 4.2.2b1b.
pub const MODEL_MAX_MESSAGES: usize = 64;
/// §4.3 (v3 N4): the largest SERIALIZED result. The response line is
/// `{"jsonrpc":"2.0","id":<id>,"result":<this>}\n` and must fit the 1 MiB
/// frame. The id is a string of at most `MAX_ID_BYTES` (256) bytes, which
/// JSON-escapes to at most 6 × 256; 4 KiB covers it and the envelope. Checked
/// on the serialized bytes — raw text length undercounts escapes (a quote is
/// 2 bytes, a control character 6).
pub const RESULT_ENVELOPE_MARGIN: usize = 4096;
pub const MODEL_MAX_RESULT_BYTES: usize =
    agent24_os_proto::frame::MAX_FRAME_BYTES - RESULT_ENVELOPE_MARGIN;
const _: () = assert!(6 * agent24_os_proto::rpc::MAX_ID_BYTES + 64 <= RESULT_ENVELOPE_MARGIN);
/// v3 N4: a provider-reported model id longer than this is dropped (`None`),
/// not truncated — a truncated id would name a model that does not exist.
/// Defined in `agentear_timings` so AgentEar's reported id strings share it.
pub use agent24_attach::agentear_timings::MODEL_MAX_MODEL_ID_BYTES;

// ---- §4.2 params (deny_unknown_fields + _meta) ----

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelCompleteParams {
    messages: Vec<WireMessage>,
    #[serde(default)]
    response_format: Option<WireResponseFormat>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    complexity: Option<WireComplexity>,
    /// ME4-S2b: the only sampling parameter a module may set, 0..=2.
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    _meta: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireMessage {
    role: WireRole,
    content: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireComplexity {
    Simple,
    Complex,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum WireResponseFormat {
    JsonSchema { json_schema: WireJsonSchema },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireJsonSchema {
    name: String,
    schema: Map<String, Value>,
    #[serde(default)]
    strict: bool,
}

impl ModelCompleteParams {
    fn validate(&self) -> Result<(), String> {
        if self.messages.is_empty() || self.messages.len() > MODEL_MAX_MESSAGES {
            return Err(format!(
                "messages must hold 1..={MODEL_MAX_MESSAGES} entries"
            ));
        }
        if let Some(n) = self.max_tokens
            && !(1..=MODEL_MAX_TOKENS_CEILING).contains(&n)
        {
            return Err(format!(
                "max_tokens must be between 1 and {MODEL_MAX_TOKENS_CEILING}"
            ));
        }
        if let Some(WireResponseFormat::JsonSchema { json_schema }) = &self.response_format
            && json_schema.name.is_empty()
        {
            return Err("response_format.json_schema.name must not be empty".to_owned());
        }
        // JSON holds no NaN or infinity, so only the range can be wrong here.
        if let Some(t) = self.temperature
            && !(0.0..=2.0).contains(&t)
        {
            return Err("temperature must be between 0 and 2".to_owned());
        }
        Ok(())
    }

    fn parse(params: Value) -> Result<Self, String> {
        let p: Self = serde_json::from_value(params).map_err(|e| e.to_string())?;
        p.validate()?;
        Ok(p)
    }

    fn into_request(self) -> (CompletionRequest, Complexity, Option<String>) {
        let max = self.max_tokens.unwrap_or(MODEL_DEFAULT_MAX_TOKENS);
        let complexity = match self.complexity {
            Some(WireComplexity::Complex) => Complexity::Complex,
            Some(WireComplexity::Simple) | None => Complexity::Simple,
        };
        // Review M1: gated on an EXPLICIT `complexity: "simple"` in the wire
        // params, NOT on the derived routing `complexity` above — that
        // derivation defaults an ABSENT complexity to `Simple` for TIER
        // PREFERENCE only (pre-existing, untouched behavior: an old caller
        // that never mentions complexity still gets simple-task routing). A
        // module that says nothing about complexity gets the pre-M4
        // behavior here too: thinking is never touched, only a module that
        // explicitly opts into `simple` does.
        let disable_thinking = matches!(self.complexity, Some(WireComplexity::Simple));
        let request = CompletionRequest {
            messages: self
                .messages
                .into_iter()
                .map(|m| match m.role {
                    WireRole::System => Msg::system(m.content),
                    WireRole::User => Msg::user(m.content),
                    WireRole::Assistant => Msg::assistant(Some(m.content), vec![]),
                })
                .collect(),
            model: None,
            tools: vec![],
            response_format: self.response_format.map(
                |WireResponseFormat::JsonSchema { json_schema }| ResponseFormat::JsonSchema {
                    name: json_schema.name,
                    schema: Value::Object(json_schema.schema),
                    strict: json_schema.strict,
                },
            ),
            max_tokens: NonZeroU32::new(max),
            // ME4-S2-thinking: AgentEar found Qwen3-family reasoning models
            // narrating their whole `<think>` monologue out loud in the voice
            // scene. An explicit `complexity: "simple"` is the module's own
            // signal that a fast, direct answer is wanted — gate on exactly
            // that (see `disable_thinking` above), never on which module is
            // calling, and never on an absent/defaulted complexity.
            disable_thinking,
            headroom_confirmed: false,
            temperature: self.temperature,
            progress: None,
        };
        (request, complexity, self.request_id)
    }
}

/// ME4-S2a §2.2: the call's one deadline, set once it is admitted and before
/// it is routed, from the tokens it may write. Every provider the router
/// tries reads the answer as it is written under it.
fn with_progress(mut request: CompletionRequest, now: std::time::Instant) -> CompletionRequest {
    // `into_request` always sets `max_tokens`; the default here only keeps a
    // request built some other way from getting no deadline.
    let max = request
        .max_tokens
        .map_or(MODEL_DEFAULT_MAX_TOKENS, NonZeroU32::get);
    request.progress = Some(Progress {
        deadline: now + model_budget::model_call_budget(max),
        first_chunk: model_budget::MODEL_FIRST_CHUNK_TIMEOUT,
        stall: model_budget::MODEL_STALL_TIMEOUT,
    });
    request
}

// ---- §4.3 result ----

#[derive(Debug, Serialize)]
struct ModelCompleteResult {
    text: String,
    model_id: Option<String>,
    tier: &'static str,
    usage: ResultUsage,
}

#[derive(Debug, Serialize)]
struct ResultUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
}

// ---- §6 usage: outcomes and the sink (4.2.2b1a). Storage is 4.2.3. ----

/// Which tier actually served a call — the fact the per-module usage ledger
/// (`served_by`) and the LocalOnly tripwire both read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    Local,
    Remote,
}

/// How one call that reached the router ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageOutcome {
    /// Tokens as the provider reported them (0 when it reported none).
    Ok {
        served: Served,
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    /// A provider answered but the KERNEL refused to pass the answer on
    /// (oversize text, LocalOnly tripwire): the tokens were spent.
    FailedAfterServe {
        served: Served,
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    /// No provider produced a completion.
    Failed,
    Cancelled,
}

/// v2 M4: where outcomes go. Synchronous and non-blocking by contract — it
/// will be called from `Drop`, so it must never await or spawn.
pub trait UsageSink: Send + Sync {
    fn record(&self, module: &str, outcome: UsageOutcome);
}

/// 4.2.2b1's sink (and every handler test's): an in-memory list. ME4-4.2.3b
/// replaced it in production with `UsageRecorder` (`server.rs::serve`) — this
/// type is now test-only, gated here (rather than a blanket file-level
/// `allow`, which 4.2.2b2 removed) for the same reason `take` below already
/// was: nothing in the production path constructs it any more.
#[derive(Default)]
#[cfg(test)]
pub struct MemoryUsageSink(Mutex<Vec<(String, UsageOutcome)>>);

#[cfg(test)]
impl MemoryUsageSink {
    pub fn take(&self) -> Vec<(String, UsageOutcome)> {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[cfg(test)]
impl UsageSink for MemoryUsageSink {
    fn record(&self, module: &str, outcome: UsageOutcome) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((module.to_owned(), outcome));
    }
}

/// Exactly one outcome per call that reached the router: `finish` records it;
/// a drop without `finish` records `Cancelled`. Built by the handler
/// (4.2.2b1b) once it is about to route.
pub struct UsageTicket {
    sink: Arc<dyn UsageSink>,
    module: String,
    done: bool,
}

impl UsageTicket {
    pub fn new(sink: Arc<dyn UsageSink>, module: String) -> Self {
        Self {
            sink,
            module,
            done: false,
        }
    }

    pub fn finish(mut self, outcome: UsageOutcome) {
        self.done = true;
        self.sink.record(&self.module, outcome);
    }
}

impl Drop for UsageTicket {
    fn drop(&mut self) {
        if !self.done {
            self.sink.record(&self.module, UsageOutcome::Cancelled);
        }
    }
}

/// The tier a completed call was served from.
fn served_of(t: Tier) -> Served {
    if t.is_local() {
        Served::Local
    } else {
        Served::Remote
    }
}

// ---- §5 admission: per-module cap + a FAIR global cap (v2 M2 / v3 N3) ----

/// Daemon-level. One lock decides both caps, so the fairness rule is exact,
/// not a racy check-then-acquire:
/// - a module's FIRST in-flight call needs `total < GLOBAL`;
/// - any FURTHER call needs `total < GLOBAL - 1` (it may never take the last
///   free slot) and `mine < PER_MODULE`.
///
/// So second-and-later calls fill at most `GLOBAL - 1` slots: two modules can
/// never hold all four. v3 N3 (exact property): a new module's first call
/// finds a slot whenever at most `GLOBAL - 2` OTHER modules are active — with
/// GLOBAL = 4, "at most 2 others". With 3 others it may not (A1, A2, B1, C1 →
/// D busy; not guaranteed, see R3).
pub struct ModelAdmission {
    global: usize,
    per_module: usize,
    state: Mutex<(usize, HashMap<String, usize>)>,
}

pub struct AdmissionGuard {
    admission: Arc<ModelAdmission>,
    module: String,
}

impl ModelAdmission {
    pub fn new(global: usize, per_module: usize) -> Arc<Self> {
        Arc::new(Self {
            global,
            per_module,
            state: Mutex::new((0, HashMap::new())),
        })
    }

    pub fn try_admit(self: &Arc<Self>, module: &str) -> Option<AdmissionGuard> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let total = st.0;
        let mine = st.1.get(module).copied().unwrap_or(0);
        let ok = if mine == 0 {
            total < self.global
        } else {
            mine < self.per_module && total + 1 < self.global
        };
        if !ok {
            return None;
        }
        st.0 += 1;
        *st.1.entry(module.to_owned()).or_insert(0) += 1;
        Some(AdmissionGuard {
            admission: Arc::clone(self),
            module: module.to_owned(),
        })
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut st = self
            .admission
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.0 = st.0.saturating_sub(1);
        if let Some(n) = st.1.get_mut(&self.module) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.1.remove(&self.module);
            }
        }
    }
}

// ---- §3.3 cancel root wiring (serve()) ----

/// §3.3/§3.4: the parent of every in-flight call's cancellation token.
/// `modules_cut_off` is `Shutdown::modules_cut_off()` in production — NOT the
/// start of shutdown, deliberately: a module's in-flight inference is allowed
/// to run to completion through its own drain, and only stops when the
/// module itself is about to be cut off (design §3.3 "为什么不在停机一开始就
/// 中止"). Spawns a task that waits for that future, then fires the token;
/// the returned token is what `ModelCallbackDeps::cancel_root` holds and every
/// call's `cancel_root.child_token()` (§4.4) descends from.
pub(crate) fn spawn_cancel_root(
    modules_cut_off: impl std::future::Future<Output = ()> + Send + 'static,
) -> CancellationToken {
    let root = CancellationToken::new();
    let fire = root.clone();
    tokio::spawn(async move {
        modules_cut_off.await;
        fire.cancel();
    });
    root
}

// ---- §5.1 grants and daemon-level deps ----

/// Daemon-level: built once in `serve()` (4.2.2b2), handed to `mount_all` BY
/// VALUE and dropped when it returns (so the only usage senders left live in
/// grants — §6.3's "writer exits when the channel closes").
#[derive(Clone)]
pub struct ModelCallbackDeps {
    /// `AppState.router` — the KERNEL's router. Never routed through directly
    /// by a module: each grant takes `with_separate_health()` of it (v2 H2).
    pub router: Arc<ModelRouter>,
    pub usage: Arc<dyn UsageSink>,
    /// v2 M1: cancelled at `Shutdown::modules_cut_off()`, not at the start of
    /// the shutdown — a module's in-flight inference lives exactly as long as
    /// the module's own drain allows.
    pub cancel_root: CancellationToken,
    pub admission: Arc<ModelAdmission>,
    /// ME4-desktop-model-ui: broadcast one `EventBody::ModelCall` per
    /// completed `_a24/model/complete` call (ok or failed) — the kernel's
    /// own visibility into which model/tier actually served a module's call,
    /// with NO prompt/response content, so the desktop's "语音" panel and
    /// any other WS client can show it without polling. `EventsHub` is
    /// `Clone` (an `Arc`-backed broadcast sender), so this is cheap to carry
    /// per-grant like every other field here.
    pub events: crate::events::EventsHub,
    /// ME4-desktop-model-ui: the same completed-call facts as `events`
    /// above, ALSO persisted (`agent24-store`'s `model_call_timings`) for
    /// after-the-fact "which step is slow" debugging — a WS event only ever
    /// reaches a client that happens to be connected at that instant, while
    /// this reaches `GET /api/v1/timings` regardless.
    pub timings: Arc<dyn crate::timing_recorder::TimingSink>,
}

/// Mount-level: built once per mounted module (4.2.2b2's `mount_package`),
/// OUTSIDE the `MethodsFor` closure (SPEC §5 "限流桶不能被崩溃重置").
#[derive(Clone)]
pub struct ModelGrant {
    pub module: String,
    pub privacy: Privacy,
    /// v2 H2: this module's OWN health/cooldown table over the kernel's
    /// providers — the failures it provokes steer only its own routing.
    pub router: Arc<ModelRouter>,
    pub limiter: Arc<RateLimiter>,
    pub deps: ModelCallbackDeps,
}

impl ModelGrant {
    pub fn new(module: String, access: ModelAccess, deps: ModelCallbackDeps) -> Self {
        Self::build(
            module,
            access,
            deps,
            RateLimiter::new(MODEL_RATE_CAPACITY, MODEL_RATE_REFILL_PER_SEC),
        )
    }

    /// v2 L6: the same, with an injected clock for the bucket. Test-only —
    /// production always uses the wall clock via `new` (4.2.2b2 note: not
    /// gated at the file level, see `MemoryUsageSink::take`'s comment).
    #[cfg(test)]
    pub fn with_clock(
        module: String,
        access: ModelAccess,
        deps: ModelCallbackDeps,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::build(
            module,
            access,
            deps,
            RateLimiter::with_clock(MODEL_RATE_CAPACITY, MODEL_RATE_REFILL_PER_SEC, clock),
        )
    }

    fn build(
        module: String,
        _access: ModelAccess,
        deps: ModelCallbackDeps,
        limiter: RateLimiter,
    ) -> Self {
        Self {
            module,
            // K1-6b.5g (David 2026-10-27, option C): every callback is routed
            // LocalOnly, whatever `model_access` says. A callback carries no
            // record of the sources its payload came from, and no cloud
            // processing is wired (ADR-K1-02 §1), so it takes the strictest
            // bound (§2.1.1 item 5). `remote_allowed` takes effect again only
            // once an action-level source binding exists.
            privacy: Privacy::LocalOnly,
            router: Arc::new(deps.router.with_separate_health()),
            limiter: Arc::new(limiter),
            deps,
        }
    }
}

/// §2.4: built once per mount, OUTSIDE the `MethodsFor` closure — same shape
/// and reason as `crate::os_memory::memory_grant_name` (a restarted
/// generation must see the same limiter/health-table, not a fresh one).
/// `None` unless BOTH halves hold: the module actually requested and was
/// granted [`Capability::Models`], AND this daemon built model deps at all
/// (`deps` is `None` for a `CallbackDeps` with no router configured — no such
/// daemon exists in production, but tests that don't care about model
/// routing take that shortcut). Never lets a module appear in
/// `granted`/`provides` for a capability it does not actually hold
/// (invariant #134, the same rule `memory` follows).
pub(crate) fn model_grant(
    name: &str,
    access: ModelAccess,
    granted: &Grants,
    deps: Option<&ModelCallbackDeps>,
) -> Option<ModelGrant> {
    match (granted.has(Capability::Models), deps) {
        (true, Some(deps)) => Some(ModelGrant::new(name.to_owned(), access, deps.clone())),
        _ => None,
    }
}

// ---- §7 error mapping ----

/// v2 L3: `data.cause` is a closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableCause {
    NoProvider,
    RequestRejected,
    BackendConfig,
    ResponseTooLarge,
}

impl UnavailableCause {
    /// v3 L-b: the closed set, pinned against the SPEC sentence by a test.
    /// Test-only: nothing in the production path iterates the closed set
    /// (4.2.2b2 note: not gated at the file level, see
    /// `MemoryUsageSink::take`'s comment).
    #[cfg(test)]
    pub const ALL: [UnavailableCause; 4] = [
        Self::NoProvider,
        Self::RequestRejected,
        Self::BackendConfig,
        Self::ResponseTooLarge,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoProvider => "no_provider",
            Self::RequestRejected => "request_rejected",
            Self::BackendConfig => "backend_config",
            Self::ResponseTooLarge => "response_too_large",
        }
    }

    fn retryable(self) -> bool {
        matches!(self, Self::NoProvider)
    }
}

fn unavailable(cause: UnavailableCause, message: &str) -> RpcError {
    RpcError::application(ErrorKind::Unavailable, message)
        .with_data("retryable", Value::Bool(cause.retryable()))
        .with_data("cause", Value::String(cause.as_str().to_owned()))
}

/// Default-deny: nothing from the provider's message reaches the module.
/// `unavailable(ResponseTooLarge, ..)` (the fourth cause) is raised directly
/// by the handler in 4.2.2b1b, once it has measured the serialized result
/// (§4.3, v3 N4) — this function only maps what `ModelRouter` can return.
pub fn map_model_error(module: &str, e: &ModelError) -> RpcError {
    match e {
        ModelError::Unavailable(detail) => {
            tracing::warn!(module, %detail, "model call: no permitted provider available");
            unavailable(
                UnavailableCause::NoProvider,
                "no model this module may use is available right now",
            )
        }
        ModelError::Rejected { status, message } => {
            tracing::warn!(module, status, %message, "model call: provider rejected the request");
            let cause = match status {
                400 | 408 | 409 | 413 | 422 => UnavailableCause::RequestRejected,
                _ => UnavailableCause::BackendConfig,
            };
            unavailable(cause, "the model backend refused this request")
        }
        ModelError::Provider(detail) => {
            tracing::warn!(module, %detail, "model call: backend failed");
            unavailable(
                UnavailableCause::BackendConfig,
                "the model backend failed this request",
            )
        }
        ModelError::GatewaySupervisorBusy => unavailable(
            UnavailableCause::NoProvider,
            "the model lifecycle is busy; retry later",
        ),
        ModelError::GatewayHeadroomConfirmationRequired { .. } => unavailable(
            UnavailableCause::RequestRejected,
            "the model needs user confirmation to use reserved memory headroom",
        ),
        ModelError::Cancelled => {
            RpcError::application(ErrorKind::Cancelled, "the daemon is shutting down")
        }
    }
}

/// ME4-desktop-model-ui: build one `ModelCallPayload` for the WS broadcast at
/// the end of a completed call. `served` is `None` when the call failed
/// before any provider ever answered (a router-level `Err`) — there is
/// genuinely no tier/provider to report then, unlike the RPC result's own
/// `tier`/`model_id`, which only exist on the success path. Bounds
/// `model_id` the same way `ModelCompleteResult` does (v3 N4) — a
/// provider-reported id long enough to be suspicious is dropped, not
/// truncated into naming a model that doesn't exist.
fn model_call_payload(
    module: &str,
    served: Option<(Served, &str)>,
    model_id: Option<&str>,
    ok: bool,
    latency_ms: u64,
    tokens: Option<(u64, u64)>,
) -> ModelCallPayload {
    ModelCallPayload {
        module: module.to_owned(),
        model_id: model_id
            .filter(|m| m.len() <= MODEL_MAX_MODEL_ID_BYTES)
            .map(str::to_owned),
        tier: served.map(|(s, _)| match s {
            Served::Local => "local".to_owned(),
            Served::Remote => "remote".to_owned(),
        }),
        served_by: served.map(|(_, provider)| provider.to_owned()),
        ok,
        latency_ms,
        prompt_tokens: tokens.map(|(p, _)| p),
        completion_tokens: tokens.map(|(_, c)| c),
    }
}

/// The persisted-ledger counterpart of [`model_call_payload`] — same facts,
/// same "no content, ever" guarantee, plus `error_kind` (which the WS event
/// doesn't carry) so `GET /api/v1/timings` can distinguish WHY a call
/// failed, not just that it did.
fn timing_observation(
    module: &str,
    served: Option<(Served, &str)>,
    model_id: Option<&str>,
    ok: bool,
    error_kind: Option<&str>,
    latency_ms: u64,
    tokens: Option<(u64, u64)>,
) -> crate::timing_recorder::TimingObservation {
    crate::timing_recorder::TimingObservation {
        source: format!("module:{module}"),
        model_id: model_id
            .filter(|m| m.len() <= MODEL_MAX_MODEL_ID_BYTES)
            .map(str::to_owned),
        tier: served.map(|(s, _)| match s {
            Served::Local => "local".to_owned(),
            Served::Remote => "remote".to_owned(),
        }),
        served_by: served.map(|(_, provider)| provider.to_owned()),
        ok,
        error_kind: error_kind.map(str::to_owned),
        step: None,
        session_id: None,
        seq: None,
        first_token_ms: None,
        total_ms: latency_ms,
        prompt_tokens: tokens.map(|(p, _)| p),
        completion_tokens: tokens.map(|(_, c)| c),
    }
}

fn forbidden() -> RpcError {
    RpcError::application(
        ErrorKind::Forbidden,
        "this module was not granted model access",
    )
}

fn busy() -> RpcError {
    RpcError::application(
        ErrorKind::Busy,
        "too many model calls are already in flight",
    )
}

/// Review (ME4-CODEX-DEBT-10 #3): `error_kind` for a call that never reached
/// the router at all because `bind_to_lifecycle` gave up first — distinct
/// strings for the two [`LifecycleTimeout`] variants, same reasoning as
/// `timing_recorder::timing_error_kind`'s per-`ModelError` breakdown (a
/// reader of `GET /api/v1/timings` can tell "this request's own budget ran
/// out" from "the caller had already ended the request").
fn lifecycle_timeout_error_kind(e: LifecycleTimeout) -> &'static str {
    match e {
        LifecycleTimeout::BudgetExhausted => "timeout_budget_exhausted",
        LifecycleTimeout::RequestEnded => "timeout_request_ended",
    }
}

fn lifecycle_error(e: LifecycleTimeout) -> RpcError {
    match e {
        LifecycleTimeout::BudgetExhausted => RpcError::application(
            ErrorKind::Timeout,
            "this call's request-bound time budget was exhausted",
        ),
        LifecycleTimeout::RequestEnded => RpcError::application(
            ErrorKind::Timeout,
            "the request this call was bound to has already ended",
        ),
    }
}

// ---- §4.4 the handler ----

pub struct ModelCompleteHandler {
    pub generation: Arc<Generation>,
    /// `None` → `forbidden`; the method is registered unconditionally from
    /// 4.2.2b2 on regardless of whether this module holds a grant.
    pub grant: Option<ModelGrant>,
}

impl Handler for ModelCompleteHandler {
    fn check_params(&self, params: &Value) -> Result<(), String> {
        ModelCompleteParams::parse(params.clone()).map(|_| ())
    }

    fn call_timeout(&self) -> Option<Duration> {
        Some(MODEL_CALL_TIMEOUT)
    }

    fn call(&self, params: Value) -> CallFuture {
        let parsed = ModelCompleteParams::parse(params);
        let grant = self.grant.clone();
        let generation = self.generation.clone();
        Box::pin(async move {
            let parsed = parsed.map_err(|e| {
                RpcError::internal(format!(
                    "params valid at check_params but not at call(): {e}"
                ))
            })?;
            let Some(grant) = grant else {
                return Err(forbidden());
            };
            if crate::kernel_consent::live_denies(&grant.module, "models") {
                return Err(forbidden());
            };
            let (request, complexity, request_id) = parsed.into_request();

            // One lock: admission + the bound request's lifecycle (W4b). Does
            // not repeat FU-70.
            let lifecycle = generation
                .admit_callback_bound(request_id.as_deref())
                .map_err(refused_error)?;
            if request_id.is_some() && lifecycle.is_none() {
                // §3.4: stricter than memory — an id that is not (or no
                // longer) in flight is refused, not silently run unbound.
                return Err(RpcError::application(
                    ErrorKind::Timeout,
                    "request_id is not (or no longer) in flight; send no request_id for background work",
                )
                .with_data("retryable", Value::Bool(false))); // v2 L4
            }

            // §5: fair admission first (no queueing: `busy`), THEN the token
            // bucket — a call refused as busy must not spend a token.
            let Some(_admitted) = grant.deps.admission.try_admit(&grant.module) else {
                return Err(busy());
            };
            if !grant.limiter.try_acquire() {
                return Err(RpcError::application(
                    ErrorKind::RateLimited,
                    "model call rate limit reached",
                ));
            }

            // ME4-S2a §2.2: no `.await` from here until the router has the
            // request. A wait here would eat into the first-chunk window.
            let request = with_progress(request, std::time::Instant::now());
            let profile = TaskProfile {
                privacy: grant.privacy,
                complexity,
            };
            let cancel = grant.deps.cancel_root.child_token(); // v2 M1
            let _cancel_on_drop = cancel.clone().drop_guard(); // §3.3
            let ticket = UsageTicket::new(grant.deps.usage.clone(), grant.module.clone()); // §6.3
            // ME4-desktop-model-ui: measures the router call itself, not the
            // admission/rate-limit checks above it — this is "how long the
            // model took", the number the desktop panel shows.
            let call_start = std::time::Instant::now();

            let served = match bind_to_lifecycle(
                lifecycle,
                grant.router.complete_served_with_request_id(
                    profile,
                    &request,
                    &cancel,
                    request_id.as_deref(),
                ), // v2 H2
            )
            .await
            {
                Err(lt) => {
                    // Review (ME4-CODEX-DEBT-10 #3): this used to `return`
                    // right here with NO timing row and NO `model.call`
                    // event — a call that lost the lifecycle race (its own
                    // budget expired, or the bound request ended first)
                    // simply vanished from both the timeline and the
                    // recent-call feed, even though real wall-clock time was
                    // spent on it. No provider was ever reached (this branch
                    // is `bind_to_lifecycle` itself giving up, before
                    // `grant.router.complete_served` could resolve either
                    // way), so — like the router-level-failure branch below
                    // — `served`/`model_id`/tokens are all `None`.
                    let latency_ms = call_start.elapsed().as_millis() as u64;
                    grant
                        .deps
                        .events
                        .broadcast(EventBody::ModelCall(model_call_payload(
                            &grant.module,
                            None,
                            None,
                            false,
                            latency_ms,
                            None,
                        )));
                    grant.deps.timings.record(timing_observation(
                        &grant.module,
                        None,
                        None,
                        false,
                        Some(lifecycle_timeout_error_kind(lt)),
                        latency_ms,
                        None,
                    ));
                    return Err(lifecycle_error(lt)); // ticket drops → Cancelled
                }
                Ok(Err(e)) => {
                    ticket.finish(match e {
                        ModelError::Cancelled => UsageOutcome::Cancelled,
                        _ => UsageOutcome::Failed,
                    });
                    let latency_ms = call_start.elapsed().as_millis() as u64;
                    grant
                        .deps
                        .events
                        .broadcast(EventBody::ModelCall(model_call_payload(
                            &grant.module,
                            None, // no provider ever answered
                            None,
                            false,
                            latency_ms,
                            None,
                        )));
                    grant.deps.timings.record(timing_observation(
                        &grant.module,
                        None,
                        None,
                        false,
                        Some(crate::timing_recorder::timing_error_kind(&e)),
                        latency_ms,
                        None,
                    ));
                    return Err(map_model_error(&grant.module, &e)); // §7
                }
                Ok(Ok(served)) => served,
            };
            let u = &served.response.usage;
            let (p, c, s) = (u.prompt_tokens, u.completion_tokens, served_of(served.tier));
            // §2.2 tripwire — only catches a `tier_order` regression (L1):
            // it reads the same `Tier` label routing trusted, so it cannot
            // catch a mislabelled provider (that is §2.3/J16's job).
            if grant.privacy == Privacy::LocalOnly && !served.tier.is_local() {
                tracing::error!(
                    module = %grant.module,
                    provider = %served.provider,
                    "LocalOnly model call was served by a non-local tier — router invariant broken"
                );
                ticket.finish(UsageOutcome::FailedAfterServe {
                    served: s,
                    prompt_tokens: p,
                    completion_tokens: c,
                });
                let latency_ms = call_start.elapsed().as_millis() as u64;
                grant
                    .deps
                    .events
                    .broadcast(EventBody::ModelCall(model_call_payload(
                        &grant.module,
                        Some((s, &served.provider)),
                        served.response.model_id.as_deref(),
                        false,
                        latency_ms,
                        Some((p, c)),
                    )));
                grant.deps.timings.record(timing_observation(
                    &grant.module,
                    Some((s, &served.provider)),
                    served.response.model_id.as_deref(),
                    false,
                    Some("local_only_tripwire"),
                    latency_ms,
                    Some((p, c)),
                ));
                return Err(RpcError::internal(
                    "the kernel routed this call incorrectly; the result is withheld",
                ));
            }
            let result = ModelCompleteResult {
                text: served.response.message.content.clone().unwrap_or_default(),
                model_id: served
                    .response
                    .model_id
                    .clone()
                    .filter(|m| m.len() <= MODEL_MAX_MODEL_ID_BYTES),
                tier: if served.tier.is_local() {
                    "local"
                } else {
                    "remote"
                },
                usage: ResultUsage {
                    prompt_tokens: p,
                    completion_tokens: c,
                },
            };
            // v3 N4: measure what will actually be written, THEN record —
            // metering never disagrees with what the module actually got.
            let value = serde_json::to_value(&result)
                .map_err(|e| RpcError::internal(format!("result not serialisable: {e}")))?;
            let size = serde_json::to_vec(&value)
                .map(|v| v.len())
                .unwrap_or(usize::MAX);
            if size > MODEL_MAX_RESULT_BYTES {
                tracing::warn!(
                    module = %grant.module,
                    bytes = size,
                    "model call: answer too large to return"
                );
                ticket.finish(UsageOutcome::FailedAfterServe {
                    served: s,
                    prompt_tokens: p,
                    completion_tokens: c,
                });
                let latency_ms = call_start.elapsed().as_millis() as u64;
                grant
                    .deps
                    .events
                    .broadcast(EventBody::ModelCall(model_call_payload(
                        &grant.module,
                        Some((s, &served.provider)),
                        result.model_id.as_deref(),
                        false,
                        latency_ms,
                        Some((p, c)),
                    )));
                grant.deps.timings.record(timing_observation(
                    &grant.module,
                    Some((s, &served.provider)),
                    result.model_id.as_deref(),
                    false,
                    Some("response_too_large"),
                    latency_ms,
                    Some((p, c)),
                ));
                return Err(unavailable(
                    UnavailableCause::ResponseTooLarge,
                    "the model's answer exceeds the size a callback result may carry; lower max_tokens",
                ));
            }
            ticket.finish(UsageOutcome::Ok {
                served: s,
                prompt_tokens: p,
                completion_tokens: c,
            });
            let latency_ms = call_start.elapsed().as_millis() as u64;
            grant
                .deps
                .events
                .broadcast(EventBody::ModelCall(model_call_payload(
                    &grant.module,
                    Some((s, &served.provider)),
                    result.model_id.as_deref(),
                    true,
                    latency_ms,
                    Some((p, c)),
                )));
            grant.deps.timings.record(timing_observation(
                &grant.module,
                Some((s, &served.provider)),
                result.model_id.as_deref(),
                true,
                None,
                latency_ms,
                Some((p, c)),
            ));
            Ok(value)
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent24_models::router::{Complexity, TaskProfile};
    use agent24_models::{CompletionRequest, CompletionResponse, ModelProvider, Msg};
    use agent24_protocol::{Model, Usage};
    use serde_json::json;

    use super::*;

    /// §5.2: pin the frozen numbers table. `MODEL_CALL_TIMEOUT` feeds
    /// `Handler::call_timeout`, the other three feed
    /// `ModelCompleteParams::validate`/`into_request` — both in 4.2.2b1b,
    /// which does not exist yet in this increment.
    #[test]
    fn design_constants_match_the_frozen_numbers_table() {
        assert_eq!(MODEL_CALL_TIMEOUT, Duration::from_secs(4456));
        // J14 (ME4-S2a §2.6): what a module waits after `no_provider` is the
        // router's longest cooldown, so one wait outlasts any one cooldown.
        assert_eq!(
            agent24_models::router::DEFAULT_MAX_COOLDOWN,
            model_budget::MODEL_ROUTER_MAX_COOLDOWN
        );
        assert_eq!(MODEL_MAX_TOKENS_CEILING, 4096);
        assert_eq!(MODEL_DEFAULT_MAX_TOKENS, 1024);
        assert_eq!(MODEL_MAX_MESSAGES, 64);
    }

    // ---- J13: error mapping never leaks provider detail; cause closed set ----

    #[test]
    fn map_model_error_never_leaks_provider_detail() {
        let e = map_model_error(
            "sin90",
            &ModelError::Unavailable("stub-SECRET HTTP 500 secret-host".into()),
        );
        assert_eq!(e.kind, Some(ErrorKind::Unavailable));
        let data = e.data.clone().unwrap();
        assert_eq!(
            (data["retryable"].clone(), data["cause"].clone()),
            (json!(true), json!("no_provider"))
        );
        assert!(!e.message.contains("SECRET") && !e.message.contains("secret-host"));

        let e = map_model_error(
            "sin90",
            &ModelError::Rejected {
                status: 400,
                message: "stub-SECRET: malformed schema".into(),
            },
        );
        let data = e.data.clone().unwrap();
        assert_eq!(
            (data["retryable"].clone(), data["cause"].clone()),
            (json!(false), json!("request_rejected"))
        );
        assert!(!e.message.contains("SECRET"));

        let e = map_model_error(
            "sin90",
            &ModelError::Rejected {
                status: 401,
                message: "stub-SECRET: bad api key".into(),
            },
        );
        let data = e.data.clone().unwrap();
        assert_eq!(
            (data["retryable"].clone(), data["cause"].clone()),
            (json!(false), json!("backend_config"))
        );
        assert!(!e.message.contains("SECRET"));

        let e = map_model_error(
            "sin90",
            &ModelError::Provider("stub-SECRET: bad json from secret-host".into()),
        );
        let data = e.data.clone().unwrap();
        assert_eq!(
            (data["retryable"].clone(), data["cause"].clone()),
            (json!(false), json!("backend_config"))
        );
        assert!(!e.message.contains("SECRET") && !e.message.contains("secret-host"));

        let e = map_model_error("sin90", &ModelError::Cancelled);
        assert_eq!(e.kind, Some(ErrorKind::Cancelled));
        assert_eq!(e.message, "the daemon is shutting down");
    }

    /// v3 L-b: `data.cause` is exactly the SPEC's closed set.
    #[test]
    fn unavailable_causes_are_exactly_specs_closed_set() {
        const SPEC: &str = "`unavailable` 的 `data` 固定为 `{retryable: bool, cause: no_provider|request_rejected|backend_config|response_too_large}`";
        let spec: std::collections::HashSet<&str> = SPEC
            .split("cause: ")
            .nth(1)
            .unwrap()
            .trim_end_matches(['}', '`'])
            .split('|')
            .collect();
        let ours: std::collections::HashSet<&str> =
            UnavailableCause::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(ours, spec);
        assert_eq!(ours.len(), UnavailableCause::ALL.len());
    }

    // ---- §6.3: the sink's contract — finish records once, drop-without-finish records Cancelled ----

    #[test]
    fn usage_ticket_records_finish_or_drop_as_cancelled() {
        let sink = Arc::new(MemoryUsageSink::default());
        let t = UsageTicket::new(sink.clone(), "sin90".into());
        t.finish(UsageOutcome::Ok {
            served: Served::Local,
            prompt_tokens: 3,
            completion_tokens: 5,
        });
        assert_eq!(
            sink.take(),
            vec![(
                "sin90".to_owned(),
                UsageOutcome::Ok {
                    served: Served::Local,
                    prompt_tokens: 3,
                    completion_tokens: 5
                }
            )]
        );

        let t = UsageTicket::new(sink.clone(), "sin90".into());
        drop(t);
        assert_eq!(
            sink.take(),
            vec![("sin90".to_owned(), UsageOutcome::Cancelled)]
        );
    }

    /// §6.2: the two outcomes a provider-answered-but-kernel-refused call can
    /// record (oversize text, LocalOnly tripwire — both raised by the
    /// handler, 4.2.2b1b) and a router-refused call (`Failed`). Exercised
    /// directly here since b1a has no handler to raise them yet.
    #[test]
    fn failed_and_failed_after_serve_are_recorded_like_any_other_outcome() {
        let sink = Arc::new(MemoryUsageSink::default());
        UsageTicket::new(sink.clone(), "m".into()).finish(UsageOutcome::Failed);
        UsageTicket::new(sink.clone(), "m".into()).finish(UsageOutcome::FailedAfterServe {
            served: Served::Remote,
            prompt_tokens: 9,
            completion_tokens: 1,
        });
        assert_eq!(
            sink.take(),
            vec![
                ("m".to_owned(), UsageOutcome::Failed),
                (
                    "m".to_owned(),
                    UsageOutcome::FailedAfterServe {
                        served: Served::Remote,
                        prompt_tokens: 9,
                        completion_tokens: 1
                    }
                ),
            ]
        );
    }

    /// `served_of`: the tier → `Served` projection the handler (4.2.2b1b)
    /// will use to fill `UsageOutcome`.
    #[test]
    fn served_of_maps_tier_to_served() {
        assert_eq!(served_of(Tier::Local), Served::Local);
        assert_eq!(served_of(Tier::Lora), Served::Local);
        assert_eq!(served_of(Tier::Remote), Served::Remote);
    }

    // ---- J9: ModelAdmission — per-module cap, the fair global cap, and its exact boundary ----

    #[test]
    fn fair_global_admission() {
        let a = ModelAdmission::new(4, 2);
        let a1 = a.try_admit("A").unwrap();
        let a2 = a.try_admit("A").unwrap();
        assert!(a.try_admit("A").is_none(), "per-module cap");
        let b1 = a.try_admit("B").unwrap();
        assert!(
            a.try_admit("B").is_none(),
            "a second call may not take the last free slot"
        );
        let c1 = a.try_admit("C").unwrap();
        assert!(a.try_admit("D").is_none(), "global cap");
        drop((a1, a2, b1, c1));
        // Two modules can never hold all four.
        let x = [
            a.try_admit("A"),
            a.try_admit("A"),
            a.try_admit("B"),
            a.try_admit("B"),
        ];
        assert_eq!(x.iter().filter(|g| g.is_some()).count(), 3);
        assert!(a.try_admit("C").is_some());
    }

    /// v3 N3: the exact property and its boundary counterexample (A1, A2, B1,
    /// C1 → D's first call is `busy`).
    #[test]
    fn fairness_holds_with_two_others_and_not_with_three() {
        let a = ModelAdmission::new(4, 2);
        // Two other modules, as greedy as the rules allow → the newcomer still gets in.
        let g = [
            a.try_admit("A"),
            a.try_admit("A"),
            a.try_admit("B"),
            a.try_admit("B"),
        ];
        assert!(
            a.try_admit("C").is_some(),
            "<= 2 others active: first call admitted"
        );
        drop(g);
        // Three other modules (A twice, B, C) → D's first call is busy.
        let _g = [a.try_admit("A"), a.try_admit("A"), a.try_admit("B")];
        let _c = a.try_admit("C");
        assert!(_c.is_some());
        assert!(
            a.try_admit("D").is_none(),
            "3 others active: the property does not claim D"
        );
    }

    // ---- J17 (grant level): a module's provoked failures do not cool the ----
    // ---- kernel's own router down (v2 H2). Negative control: one shared   ----
    // ---- router DOES let a module's failure steer it.                    ----

    #[derive(Clone, Copy)]
    enum Behave {
        Ok,
        Fail500,
    }

    struct Stub {
        name: &'static str,
        calls: AtomicUsize,
        behave: Mutex<Behave>,
    }

    #[async_trait::async_trait]
    impl ModelProvider for Stub {
        fn name(&self) -> &str {
            self.name
        }
        async fn complete(
            &self,
            _r: &CompletionRequest,
            _cancel: &CancellationToken,
        ) -> Result<CompletionResponse, ModelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match *self.behave.lock().unwrap() {
                Behave::Fail500 => Err(ModelError::Unavailable(format!("{} HTTP 500", self.name))),
                Behave::Ok => Ok(CompletionResponse {
                    message: Msg::assistant(Some("ok".into()), vec![]),
                    usage: Usage {
                        prompt_tokens: 3,
                        completion_tokens: 2,
                        total_tokens: 5,
                        cost_usd: 0.0,
                    },
                    model_id: Some("stub-actual-7b".into()),
                }),
            }
        }
        async fn models(&self, _c: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    fn stub(name: &'static str, b: Behave) -> Arc<Stub> {
        Arc::new(Stub {
            name,
            calls: AtomicUsize::new(0),
            behave: Mutex::new(b),
        })
    }

    fn kernel_deps(router: Arc<ModelRouter>) -> ModelCallbackDeps {
        ModelCallbackDeps {
            router,
            usage: Arc::new(MemoryUsageSink::default()),
            cancel_root: CancellationToken::new(),
            admission: ModelAdmission::new(
                MODEL_MAX_IN_FLIGHT_GLOBAL,
                MODEL_MAX_IN_FLIGHT_PER_MODULE,
            ),
            events: crate::events::EventsHub::default(),
            timings: std::sync::Arc::new(crate::timing_recorder::MemoryTimingSink::default()),
        }
    }

    fn req() -> CompletionRequest {
        CompletionRequest {
            messages: vec![Msg::user("hi")],
            model: None,
            tools: vec![],
            response_format: None,
            max_tokens: None,
            disable_thinking: false,
            headroom_confirmed: false,
            temperature: None,
            progress: None,
        }
    }

    #[tokio::test]
    async fn module_failures_do_not_cool_down_the_kernels_router() {
        let a = stub("a", Behave::Fail500);
        let b = stub("b", Behave::Ok);
        let kernel = Arc::new(ModelRouter::with_defaults(vec![
            (a.clone() as Arc<dyn ModelProvider>, Tier::Local),
            (b.clone() as Arc<dyn ModelProvider>, Tier::Local),
        ]));
        let deps = kernel_deps(kernel.clone());
        let grant = ModelGrant::new("m".into(), ModelAccess::LocalOnly, deps);

        // Through the GRANT's own (separate) health table: a fails, falls through to b.
        let profile = TaskProfile {
            privacy: grant.privacy,
            complexity: Complexity::Simple,
        };
        grant
            .router
            .complete_served(profile, &req(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(a.calls.load(Ordering::SeqCst), 1);

        // `a` recovers; the KERNEL's own router (what /api/v1/chat uses) must
        // still try it next time — the module's failure did not cool it down there.
        *a.behave.lock().unwrap() = Behave::Ok;
        kernel
            .complete(TaskProfile::default(), &req(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            a.calls.load(Ordering::SeqCst),
            2,
            "the kernel's router must still try `a`"
        );

        // Negative control: the SAME sequence through one SHARED router — the
        // failure DOES cool `a` down, and the next call skips it.
        let a2 = stub("a", Behave::Fail500);
        let b2 = stub("b", Behave::Ok);
        let shared = ModelRouter::with_defaults(vec![
            (a2.clone() as Arc<dyn ModelProvider>, Tier::Local),
            (b2.clone() as Arc<dyn ModelProvider>, Tier::Local),
        ]);
        shared
            .complete(TaskProfile::default(), &req(), &CancellationToken::new())
            .await
            .unwrap();
        *a2.behave.lock().unwrap() = Behave::Ok;
        shared
            .complete(TaskProfile::default(), &req(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            a2.calls.load(Ordering::SeqCst),
            1,
            "shared health: `a` is skipped while cooling"
        );
    }

    // ---- ModelGrant::new / with_clock: privacy is the host's, not the manifest's or the caller's ----

    /// K1-6b.5g: a `remote_allowed` manifest no longer widens routing, so the
    /// router's LocalOnly exclusion, and not only its `deny_all` gate, keeps
    /// every callback off remote tiers.
    #[test]
    fn every_grant_routes_local_only_whatever_its_manifest_declares() {
        let kernel = Arc::new(ModelRouter::with_defaults(vec![]));
        let deps = kernel_deps(kernel);
        let local = ModelGrant::new("m".into(), ModelAccess::LocalOnly, deps.clone());
        assert_eq!(local.privacy, Privacy::LocalOnly);
        let remote = ModelGrant::new("m".into(), ModelAccess::RemoteAllowed, deps.clone());
        assert_eq!(remote.privacy, Privacy::LocalOnly);

        struct Frozen(std::time::Instant);
        impl Clock for Frozen {
            fn now(&self) -> std::time::Instant {
                self.0
            }
        }
        let clocked = ModelGrant::with_clock(
            "m".into(),
            ModelAccess::LocalOnly,
            deps,
            Arc::new(Frozen(std::time::Instant::now())),
        );
        assert!(clocked.limiter.try_acquire());
    }

    /// §5.1: `ModelGrant` carries its module name and the daemon-level
    /// `deps` through untouched — `deps.usage`/`deps.cancel_root`/
    /// `deps.admission` are the SAME objects the caller built, not copies.
    /// The handler (4.2.2b1b) reads all three through `grant.deps`.
    #[tokio::test]
    async fn grant_carries_its_module_name_and_deps_through_untouched() {
        let sink = Arc::new(MemoryUsageSink::default());
        let admission =
            ModelAdmission::new(MODEL_MAX_IN_FLIGHT_GLOBAL, MODEL_MAX_IN_FLIGHT_PER_MODULE);
        let cancel_root = CancellationToken::new();
        let deps = ModelCallbackDeps {
            router: Arc::new(ModelRouter::with_defaults(vec![])),
            usage: sink.clone(),
            cancel_root: cancel_root.clone(),
            admission: admission.clone(),
            events: crate::events::EventsHub::default(),
            timings: std::sync::Arc::new(crate::timing_recorder::MemoryTimingSink::default()),
        };
        let grant = ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, deps);
        assert_eq!(grant.module, "sin90");

        // `deps.admission` is the SAME admission table (shared, not per-grant).
        assert!(Arc::ptr_eq(&grant.deps.admission, &admission));
        let g = grant.deps.admission.try_admit("sin90").unwrap();
        assert!(admission.try_admit("sin90").is_some());
        drop(g);

        // `deps.usage` reaches through to the same sink the caller holds.
        grant.deps.usage.record("sin90", UsageOutcome::Failed);
        assert_eq!(
            sink.take(),
            vec![("sin90".to_owned(), UsageOutcome::Failed)]
        );

        // `deps.cancel_root` is the same token: cancelling it externally is
        // visible through the grant (this is how `modules_cut_off()` reaches
        // an in-flight call, v2 M1 — wired up in 4.2.2b2).
        assert!(!grant.deps.cancel_root.is_cancelled());
        cancel_root.cancel();
        assert!(grant.deps.cancel_root.is_cancelled());
    }
}

/// 4.2.2b1b: the handler itself. J3, J6 (call_timeout only — see note below),
/// J7, J8, J9 (handler level), J10 (前半: single-generation rate limiting),
/// J15, J18.
#[cfg(test)]
mod handler_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use agent24_models::{CompletionResponse, ModelProvider};
    use agent24_protocol::{Model, Usage};
    use serde_json::json;

    use super::*;

    fn ok_params() -> Value {
        json!({"messages": [{"role": "user", "content": "hi"}]})
    }

    // ---- §4.2 wire validation ----

    #[test]
    fn params_shape() {
        assert!(ModelCompleteParams::parse(ok_params()).is_ok());
        // Nothing that could change privacy/model/provider exists at all.
        let mut p = ok_params();
        p["privacy"] = json!("any");
        assert!(
            ModelCompleteParams::parse(p)
                .unwrap_err()
                .contains("unknown field")
        );
        let mut p = ok_params();
        p["model"] = json!("gpt-remote");
        assert!(ModelCompleteParams::parse(p).is_err());
        // `_meta` is tolerated and never read.
        let mut p = ok_params();
        p["_meta"] = json!({"privacy": "any", "tier": "remote"});
        assert!(ModelCompleteParams::parse(p).is_ok());
        let mut p = ok_params();
        p["max_tokens"] = json!(0);
        assert!(
            ModelCompleteParams::parse(p)
                .unwrap_err()
                .contains("between 1 and 4096")
        );
        let mut p = ok_params();
        p["max_tokens"] = json!(4097);
        assert!(ModelCompleteParams::parse(p).is_err());
        let mut p = ok_params();
        p["max_tokens"] = json!(4096);
        assert!(ModelCompleteParams::parse(p).is_ok());
        assert!(ModelCompleteParams::parse(json!({"messages": []})).is_err());
        assert!(
            ModelCompleteParams::parse(json!({"messages": [{"role": "tool", "content": "x"}]}))
                .is_err()
        );
        let rf = json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "object"}, "strict": true}});
        let mut p = ok_params();
        p["response_format"] = rf.clone();
        assert!(ModelCompleteParams::parse(p).is_ok());
        let mut p = ok_params();
        let mut bad = rf.clone();
        bad["extra"] = json!(1);
        p["response_format"] = bad;
        assert!(ModelCompleteParams::parse(p).is_err());
        let mut p = ok_params();
        let mut bad = rf;
        bad["json_schema"]["extra"] = json!(1);
        p["response_format"] = bad;
        assert!(ModelCompleteParams::parse(p).is_err());
        let mut p = ok_params();
        p["response_format"] = json!({"type": "json_object"});
        assert!(ModelCompleteParams::parse(p).is_err());
    }

    /// ME4-S2b J2, J3: `temperature` is taken in 0..=2 and carried as given;
    /// no other sampling parameter is.
    #[test]
    fn temperature_is_taken_in_its_range_and_no_other_sampling_parameter_is() {
        let with = |t: Value| {
            let mut p = ok_params();
            p["temperature"] = t;
            ModelCompleteParams::parse(p)
        };
        for t in [json!(-0.1), json!(2.1)] {
            assert_eq!(with(t).unwrap_err(), "temperature must be between 0 and 2");
        }
        assert!(with(json!("0")).unwrap_err().contains("invalid type"));
        // Too large for an f64: the frame itself does not parse (-32700),
        // before any handler sees it.
        assert!(serde_json::from_str::<Value>(r#"{"temperature":1e309}"#).is_err());
        for (t, want) in [
            (json!(0), 0.0),
            (json!(-0.0), 0.0),
            (json!(0.7), 0.7),
            (json!(2), 2.0),
            (json!(1), 1.0),
        ] {
            let (req, _, _) = with(t).unwrap().into_request();
            assert_eq!(req.temperature, Some(want));
        }
        let (req, _, _) = ModelCompleteParams::parse(ok_params())
            .unwrap()
            .into_request();
        assert_eq!(req.temperature, None, "absent → not set");
        for k in ["seed", "top_p", "frequency_penalty"] {
            let mut p = ok_params();
            p[k] = json!(0);
            assert!(
                ModelCompleteParams::parse(p)
                    .unwrap_err()
                    .contains("unknown field"),
                "{k}"
            );
        }
    }

    // ---- review M1: disable_thinking requires an EXPLICIT complexity: "simple" ----

    #[test]
    fn disable_thinking_requires_an_explicit_simple_complexity_not_an_absent_one() {
        // Absent complexity: routing still defaults to Simple (untouched,
        // pre-existing behavior — an old caller that never mentions
        // complexity keeps today's simple-task tier preference), but
        // disable_thinking must stay false — a module that said nothing
        // about complexity gets the pre-M4 behavior: thinking untouched.
        let (req, cx, _) = ModelCompleteParams::parse(ok_params())
            .unwrap()
            .into_request();
        assert!(
            !req.disable_thinking,
            "an absent complexity must NOT disable thinking"
        );
        assert_eq!(
            cx,
            Complexity::Simple,
            "routing default for absent complexity is unchanged"
        );

        // Explicit "simple": disables thinking.
        let mut p = ok_params();
        p["complexity"] = json!("simple");
        let (req, _, _) = ModelCompleteParams::parse(p).unwrap().into_request();
        assert!(
            req.disable_thinking,
            "an explicit complexity: simple must disable thinking"
        );

        // Explicit "complex": never disables thinking.
        let mut p = ok_params();
        p["complexity"] = json!("complex");
        let (req, _, _) = ModelCompleteParams::parse(p).unwrap().into_request();
        assert!(
            !req.disable_thinking,
            "complexity: complex must never disable thinking"
        );
    }

    /// `Handler::call_timeout` reports the RPC backstop, `MODEL_CALL_BACKSTOP`
    /// (ME4-S2a §3): strictly after any call's own deadline. The
    /// end-to-end proof that this OVERRIDES a real connection's 30s default
    /// (J6, `... sleeps 31s → success`) needs a real `serve()`/`Conn` on a
    /// duplex socket, which nothing in this crate's unit tests builds yet;
    /// left to the daemon-level wiring judgement (J19-style) once 4.2.2b2
    /// registers the method. `effective_call_timeout`'s own scaling
    /// (declared vs. connection-level vs. `MAX_METHOD_CALL_TIMEOUT`) is
    /// already pinned by J5 in `agent24-os-proto` (ME4-4.2.2-0).
    #[test]
    fn call_timeout_is_the_backstop() {
        let h = ModelCompleteHandler {
            generation: running(),
            grant: None,
        };
        assert_eq!(h.call_timeout(), Some(MODEL_CALL_TIMEOUT));
    }

    #[derive(Clone, Copy)]
    enum Behave {
        Ok,
        Hang,
        /// L1 (Opus review round on top of `bb6fb0e`): unlike `Hang` (which
        /// never returns on its own — proving DROP-based cancellation, e.g.
        /// `$/cancelRequest`'s `handle.abort()`, reaches the provider), this
        /// mirrors the REAL `OpenAiCompatProvider::complete`'s own
        /// `tokio::select! { .., () = cancel.cancelled() => return
        /// Err(ModelError::Cancelled) }` (`agent24-models/src/lib.rs`): it
        /// resolves BY ITSELF once cancelled, with no external abort needed.
        HangUntilCancelled,
        Big(usize),
        Repeat(char, usize),
    }

    struct Stub {
        name: &'static str,
        calls: AtomicUsize,
        behave: Mutex<Behave>,
        saw_cancel: Arc<AtomicBool>,
        /// ME4-S2a: the timers of the last request it was handed.
        progress: Mutex<Option<agent24_models::Progress>>,
        /// ME4-S2b: the temperature of the last request it was handed.
        temperature: Mutex<Option<f64>>,
    }

    #[async_trait::async_trait]
    impl ModelProvider for Stub {
        fn name(&self) -> &str {
            self.name
        }

        async fn complete(
            &self,
            r: &CompletionRequest,
            cancel: &CancellationToken,
        ) -> Result<CompletionResponse, ModelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.progress.lock().unwrap() = r.progress;
            *self.temperature.lock().unwrap() = r.temperature;
            let b = *self.behave.lock().unwrap();
            let text = match b {
                Behave::Hang => {
                    let c = cancel.clone();
                    let saw = self.saw_cancel.clone();
                    tokio::spawn(async move {
                        c.cancelled().await;
                        saw.store(true, Ordering::SeqCst);
                    });
                    std::future::pending::<()>().await;
                    unreachable!()
                }
                Behave::HangUntilCancelled => {
                    cancel.cancelled().await;
                    self.saw_cancel.store(true, Ordering::SeqCst);
                    return Err(ModelError::Cancelled);
                }
                Behave::Ok => "ok".to_owned(),
                Behave::Big(n) => "x".repeat(n),
                Behave::Repeat(ch, n) => std::iter::repeat_n(ch, n).collect(),
            };
            Ok(CompletionResponse {
                message: Msg::assistant(Some(text), vec![]),
                usage: Usage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    total_tokens: 5,
                    cost_usd: 0.0,
                },
                model_id: Some("stub-actual-7b".into()),
            })
        }

        async fn models(&self, _c: &CancellationToken) -> Result<Vec<Model>, ModelError> {
            Ok(vec![])
        }
    }

    fn stub(name: &'static str, b: Behave) -> Arc<Stub> {
        Arc::new(Stub {
            name,
            calls: AtomicUsize::new(0),
            behave: Mutex::new(b),
            saw_cancel: Arc::default(),
            progress: Mutex::new(None),
            temperature: Mutex::new(None),
        })
    }

    /// J12 (ME4-S2a): a module's call reaches the router with one deadline,
    /// from its own `max_tokens`, and the shared first-chunk and stall timers.
    #[tokio::test]
    async fn a_module_call_is_timed_by_its_progress_from_its_own_tokens() {
        let local = stub("local", Behave::Ok);
        let (d, _sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));
        for (asked, budget) in [(Some(100), 400), (None, 1324)] {
            let mut p = ok_params();
            if let Some(n) = asked {
                p["max_tokens"] = json!(n);
            }
            let before = std::time::Instant::now();
            h.call(p).await.unwrap();
            let after = std::time::Instant::now();
            let got = local.progress.lock().unwrap().expect("progress set");
            let budget = Duration::from_secs(budget);
            assert!(
                got.deadline >= before + budget && got.deadline <= after + budget,
                "{asked:?}"
            );
            assert_eq!(
                (got.first_chunk, got.stall),
                (Duration::from_secs(300), Duration::from_secs(60))
            );
        }
    }

    fn deps(router: Arc<ModelRouter>) -> (ModelCallbackDeps, Arc<MemoryUsageSink>) {
        let sink = Arc::new(MemoryUsageSink::default());
        (
            ModelCallbackDeps {
                router,
                usage: sink.clone(),
                cancel_root: CancellationToken::new(),
                admission: ModelAdmission::new(
                    MODEL_MAX_IN_FLIGHT_GLOBAL,
                    MODEL_MAX_IN_FLIGHT_PER_MODULE,
                ),
                events: crate::events::EventsHub::default(),
                timings: std::sync::Arc::new(crate::timing_recorder::MemoryTimingSink::default()),
            },
            sink,
        )
    }

    /// Like [`deps`], but also hands back the CONCRETE timing sink — needed
    /// only by the ME4-desktop-model-ui test that inspects recorded timing
    /// rows (a `dyn TimingSink` trait object can't be downcast back to
    /// `MemoryTimingSink` without this second, typed handle).
    fn deps_with_timing_sink(
        router: Arc<ModelRouter>,
    ) -> (
        ModelCallbackDeps,
        Arc<MemoryUsageSink>,
        Arc<crate::timing_recorder::MemoryTimingSink>,
    ) {
        let sink = Arc::new(MemoryUsageSink::default());
        let timings = Arc::new(crate::timing_recorder::MemoryTimingSink::default());
        (
            ModelCallbackDeps {
                router,
                usage: sink.clone(),
                cancel_root: CancellationToken::new(),
                admission: ModelAdmission::new(
                    MODEL_MAX_IN_FLIGHT_GLOBAL,
                    MODEL_MAX_IN_FLIGHT_PER_MODULE,
                ),
                events: crate::events::EventsHub::default(),
                timings: timings.clone(),
            },
            sink,
            timings,
        )
    }

    fn router(p: Vec<(Arc<Stub>, Tier)>) -> Arc<ModelRouter> {
        Arc::new(ModelRouter::with_defaults(
            p.into_iter()
                .map(|(s, t)| (s as Arc<dyn ModelProvider>, t))
                .collect(),
        ))
    }

    fn running() -> Arc<Generation> {
        let g = Generation::serving_at("/tmp/me4s2b1b-never-dialled.sock".into());
        assert!(g.ready());
        g
    }

    fn handler(grant: ModelGrant) -> Arc<ModelCompleteHandler> {
        Arc::new(ModelCompleteHandler {
            generation: running(),
            grant: Some(grant),
        })
    }

    #[tokio::test]
    async fn a_revoked_models_grant_forbids_the_next_complete() {
        let name = "kc-models-revoke";
        let local = stub("kc-models-local", Behave::Ok);
        let (d, _) = deps(router(vec![(local, Tier::Local)]));
        let h = handler(ModelGrant::new(name.to_owned(), ModelAccess::LocalOnly, d));
        let until = chrono::Utc::now() + chrono::Duration::days(30);
        crate::kernel_consent::track(name, ["models"], until);
        crate::kernel_consent::track(name, std::iter::empty::<&str>(), until);
        let err = h.call(ok_params()).await.unwrap_err();
        assert_eq!(err.kind, Some(ErrorKind::Forbidden));
    }

    // ---- J3: LocalOnly negative control / positive control ----

    #[tokio::test]
    async fn remote_provider_stays_closed_without_a_host_egress_policy() {
        let remote = stub("stub-SECRET", Behave::Ok);
        let (d, sink) = deps(router(vec![(remote.clone(), Tier::Remote)]));
        let h = handler(ModelGrant::new(
            "sin90".into(),
            ModelAccess::LocalOnly,
            d.clone(),
        ));
        let e = h.call(ok_params()).await.unwrap_err();
        assert_eq!(e.kind, Some(ErrorKind::Unavailable));
        let data = e.data.clone().unwrap();
        assert_eq!(
            (data["retryable"].clone(), data["cause"].clone()),
            (json!(true), json!("no_provider"))
        );
        assert!(!e.message.contains("SECRET"));
        assert_eq!(
            remote.calls.load(Ordering::SeqCst),
            0,
            "remote stub must see ZERO requests"
        );
        // Caller-controlled fields cannot change privacy, and the host has
        // not installed an egress policy for this fixture.
        let mut p = ok_params();
        p["_meta"] = json!({"privacy": "any", "tier": "remote"});
        let e = h.call(p).await.unwrap_err();
        assert_eq!(e.kind, Some(ErrorKind::Unavailable));
        assert_eq!(remote.calls.load(Ordering::SeqCst), 0);

        let h = handler(ModelGrant::new(
            "sin90".into(),
            ModelAccess::RemoteAllowed,
            d,
        ));
        let e = h.call(ok_params()).await.unwrap_err();
        assert_eq!(e.kind, Some(ErrorKind::Unavailable));
        assert_eq!(remote.calls.load(Ordering::SeqCst), 0);
        // A `remote_allowed` manifest routes LocalOnly like any other
        // (K1-6b.5g), so the remote-only router has nothing to offer it.
        let recs = sink.take();
        assert_eq!(recs.len(), 3);
        assert!(
            recs.iter()
                .all(|record| matches!(record.1, UsageOutcome::Failed))
        );
    }

    // ---- ME4-desktop-model-ui: one `model.call` WS event per completed call ----

    #[tokio::test]
    async fn a_successful_call_broadcasts_exactly_one_model_call_event_with_no_content() {
        let local = stub("l", Behave::Ok);
        let (d, _sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let mut rx = d.events.subscribe();
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));
        let v = h.call(ok_params()).await.unwrap();
        assert_eq!(v["tier"], json!("local"));

        let (_, body) = rx.try_recv().expect("one model.call event broadcast");
        assert_eq!(body.wire_type(), "model.call");
        let EventBody::ModelCall(payload) = body else {
            unreachable!("wire_type() just asserted this is ModelCall");
        };
        assert_eq!(payload.module, "sin90");
        assert_eq!(payload.tier.as_deref(), Some("local"));
        assert_eq!(payload.served_by.as_deref(), Some("l"));
        assert_eq!(payload.model_id.as_deref(), Some("stub-actual-7b"));
        assert!(payload.ok);
        assert_eq!(payload.prompt_tokens, Some(3));
        assert_eq!(payload.completion_tokens, Some(2));

        // Exactly one event for this one call.
        assert!(rx.try_recv().is_err(), "no second event for a single call");

        // Privacy: the wire payload carries ONLY these fields — never the
        // call's text/messages, even though the stub's own reply ("ok") and
        // the module's request both flowed through this same handler.
        let json = serde_json::to_value(&payload).unwrap();
        let keys: std::collections::BTreeSet<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "module",
                "model_id",
                "tier",
                "served_by",
                "ok",
                "latency_ms",
                "prompt_tokens",
                "completion_tokens",
            ]
            .into_iter()
            .collect()
        );
    }

    // ---- ME4-desktop-model-ui: the persisted-ledger counterpart ----

    #[tokio::test]
    async fn a_successful_call_also_records_exactly_one_timing_row() {
        let local = stub("l", Behave::Ok);
        let (d, _usage_sink, timings) = deps_with_timing_sink(router(vec![(local, Tier::Local)]));
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));
        h.call(ok_params()).await.unwrap();

        let rows = timings.take();
        assert_eq!(rows.len(), 1, "exactly one timing row per completed call");
        let row = &rows[0];
        assert_eq!(row.source, "module:sin90");
        assert_eq!(row.tier.as_deref(), Some("local"));
        assert_eq!(row.served_by.as_deref(), Some("l"));
        assert_eq!(row.model_id.as_deref(), Some("stub-actual-7b"));
        assert!(row.ok);
        assert!(row.error_kind.is_none());
        assert_eq!(row.prompt_tokens, Some(3));
        assert_eq!(row.completion_tokens, Some(2));
    }

    #[tokio::test]
    async fn a_router_level_failure_records_one_failed_timing_row_with_no_tier() {
        let remote = stub("stub-SECRET", Behave::Ok);
        // LocalOnly against a Remote-only router: the router itself refuses
        // (empty tier_order) before ever reaching a provider — same failure
        // shape `local_only_never_reaches_a_remote_provider_and_remote_allowed_does`
        // exercises for the WS event above.
        let (d, _usage_sink, timings) = deps_with_timing_sink(router(vec![(remote, Tier::Remote)]));
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));
        let err = h.call(ok_params()).await.unwrap_err();
        assert_eq!(err.kind, Some(ErrorKind::Unavailable));

        let rows = timings.take();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.source, "module:sin90");
        assert!(row.tier.is_none(), "no provider ever answered");
        assert!(!row.ok);
        assert_eq!(row.error_kind.as_deref(), Some("unavailable"));
    }

    // ---- review (ME4-CODEX-DEBT-10 #3): a lifecycle timeout must still be
    // recorded, not silently vanish ----

    #[tokio::test]
    async fn a_lifecycle_budget_timeout_still_records_a_timing_row_and_a_model_call_event() {
        // `Behave::Hang` never resolves on its own — the ONLY way this call
        // ends is `bind_to_lifecycle` losing patience once the request's own
        // 20ms budget elapses (`LifecycleTimeout::BudgetExhausted`), exactly
        // the path that used to `return Err(...)` before ever touching
        // `grant.deps.timings`/`grant.deps.events`.
        let local = stub("l", Behave::Hang);
        let (d, _usage_sink, timings) = deps_with_timing_sink(router(vec![(local, Tier::Local)]));
        let mut rx = d.events.subscribe();
        let generation = running();
        // Admitted but never `finish()`ed — the lifecycle only ends via its
        // own budget, not via `RequestEnded`.
        let _in_flight = generation
            .admit_request(
                "req_budget_timeout".into(),
                [0u8; 32],
                std::time::Instant::now(),
                Duration::from_millis(20),
            )
            .unwrap();
        let h = Arc::new(ModelCompleteHandler {
            generation,
            grant: Some(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d)),
        });
        let mut p = ok_params();
        p["request_id"] = json!("req_budget_timeout");
        let err = tokio::time::timeout(Duration::from_secs(2), h.call(p))
            .await
            .expect("bind_to_lifecycle must resolve once the 20ms budget elapses")
            .unwrap_err();
        assert_eq!(err.kind, Some(ErrorKind::Timeout));

        let rows = timings.take();
        assert_eq!(
            rows.len(),
            1,
            "a lifecycle timeout must still leave one row in the recent-call feed"
        );
        assert_eq!(rows[0].source, "module:sin90");
        assert!(!rows[0].ok);
        assert!(
            rows[0].error_kind.is_some(),
            "must carry an error/timeout status, not just ok=false"
        );

        let (_, body) = rx
            .try_recv()
            .expect("a model.call event must still be broadcast onto the timeline");
        assert_eq!(body.wire_type(), "model.call");
        let EventBody::ModelCall(payload) = body else {
            unreachable!("wire_type() just asserted this is ModelCall");
        };
        assert!(!payload.ok);
        assert_eq!(payload.module, "sin90");
        assert!(payload.model_id.is_none(), "no provider ever answered");
    }

    // ---- J7: cancellation reaches the provider; recorded on `MemoryUsageSink` ----

    #[tokio::test]
    async fn dropping_the_call_future_cancels_the_provider_token_and_records_cancelled() {
        let local = stub("l", Behave::Hang);
        let (d, sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));
        let r = tokio::time::timeout(Duration::from_millis(200), h.call(ok_params())).await;
        assert!(r.is_err(), "the call is still pending at 200ms");
        for _ in 0..50 {
            if local.saw_cancel.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(local.saw_cancel.load(Ordering::SeqCst));
        assert_eq!(
            sink.take(),
            vec![("sin90".to_owned(), UsageOutcome::Cancelled)]
        );
    }

    /// v2 M1 / J7(d): cancelling the ROOT (what `modules_cut_off` does in
    /// production, wired up in 4.2.2b2) reaches the provider and is recorded.
    #[tokio::test]
    async fn cancelling_the_root_reaches_the_provider_and_records_it() {
        let local = stub("l", Behave::Hang);
        let (d, sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let root = d.cancel_root.clone();
        let h = handler(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d));
        let call = tokio::spawn(h.call(ok_params()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        root.cancel();
        for _ in 0..50 {
            if local.saw_cancel.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(local.saw_cancel.load(Ordering::SeqCst));
        call.abort();
        let _ = call.await;
        assert_eq!(sink.take(), vec![("m".to_owned(), UsageOutcome::Cancelled)]);
    }

    // ---- J19 (4.2.2b2, "取消部分"): `spawn_cancel_root` — the production
    // cut-off root `serve()` builds from `Shutdown::modules_cut_off()` — is
    // what `ModelCallbackDeps.cancel_root` actually is in production. The
    // test above already proves cancelling `deps.cancel_root` reaches the
    // provider; these two prove `spawn_cancel_root` itself turns "the future
    // resolved" into "the token is cancelled", and that the two compose
    // end-to-end through the real handler. Named with a `model_shutdown_wiring`
    // substring so `cargo test -p agent24d model_shutdown_wiring` (design §8
    // J19's own command) selects both. 4.2.3b upgrades the sink assertion to
    // a real `Store` row; this increment's assertion target is the
    // `MemoryUsageSink` (task scope: "J19 的取消部分，断言对象是内存 sink").

    #[tokio::test]
    async fn model_shutdown_wiring_spawn_cancel_root_only_fires_once_its_future_resolves() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let root = spawn_cancel_root(async move {
            let _ = rx.await;
        });
        assert!(!root.is_cancelled());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !root.is_cancelled(),
            "must not fire before its future resolves"
        );
        tx.send(()).unwrap();
        for _ in 0..50 {
            if root.is_cancelled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(root.is_cancelled());
    }

    /// J19: the SAME wiring `serve()` uses (`spawn_cancel_root` feeding
    /// `ModelCallbackDeps.cancel_root`) reaches a real in-flight call's
    /// provider and lands a `Cancelled` outcome — proving "the daemon cuts
    /// off in-flight model calls at `modules_cut_off()`" end to end, not just
    /// piece by piece.
    #[tokio::test]
    async fn model_shutdown_wiring_cuts_off_an_in_flight_call_and_records_cancelled() {
        let local = stub("l", Behave::HangUntilCancelled);
        let (mut d, sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let (cut_off_tx, cut_off_rx) = tokio::sync::oneshot::channel::<()>();
        d.cancel_root = spawn_cancel_root(async move {
            let _ = cut_off_rx.await;
        });
        let h = handler(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d));
        let call = tokio::spawn(h.call(ok_params()));
        for _ in 0..50 {
            if local.calls.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            local.calls.load(Ordering::SeqCst),
            1,
            "the call must have reached the provider before cut-off"
        );
        cut_off_tx
            .send(())
            .expect("spawn_cancel_root's task must still be waiting on this");
        for _ in 0..50 {
            if local.saw_cancel.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            local.saw_cancel.load(Ordering::SeqCst),
            "the provider must observe the cancellation once modules_cut_off resolves"
        );
        // L1 (Opus review round on top of `bb6fb0e`): `call.abort()` here
        // would make the `Cancelled` outcome near-tautological — the task
        // gets torn down by the abort regardless of what the cancel root
        // did. Instead, let the call's own future resolve on its own terms
        // (bounded, so a regression hangs the test rather than passing it)
        // and assert what it actually returned.
        let outcome = tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .expect("the call must resolve on its own once the cancel root fires")
            .expect("the spawned task must not panic");
        let err = outcome.expect_err("a cut-off call must not succeed");
        assert_eq!(err.kind, Some(ErrorKind::Cancelled), "{err:?}");
        assert_eq!(sink.take(), vec![("m".to_owned(), UsageOutcome::Cancelled)]);
    }

    // ---- J8: lifecycle binding ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn admitted_request_id_reaches_the_actual_gateway_http_request() {
        const TEST: &str = "model_callback::handler_tests::admitted_request_id_reaches_the_actual_gateway_http_request";
        const REQUEST_ID: &str = "req_idoris_lifecycle_09";
        const FIXTURE_KEY: &str = "idk_fixture_only_09";
        if std::env::var("IDORIS_API_KEY").as_deref() == Ok(FIXTURE_KEY) {
            let (d, _) = deps(Arc::new(ModelRouter::from_env()));
            let generation = running();
            let in_flight = generation
                .admit_request(
                    REQUEST_ID.into(),
                    [0u8; 32],
                    std::time::Instant::now(),
                    Duration::from_secs(30),
                )
                .unwrap();
            let h = ModelCompleteHandler {
                generation,
                grant: Some(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d)),
            };
            // One in-flight id binds both calls (`admit_callback_bound` looks up
            // and does not consume). The prompts differ so a replayed body would
            // not satisfy iDoris's idempotency key.
            for prompt in ["prompt-one", "prompt-two"] {
                let mut params = ok_params();
                params["request_id"] = json!(REQUEST_ID);
                params["messages"][0]["content"] = json!(prompt);
                assert!(h.call(params).await.is_ok(), "{prompt}");
            }
            in_flight.finish().unwrap();
            return;
        }
        #[derive(Debug)]
        struct SeenCall {
            request_id: String,
            trace_id: String,
            prompt: String,
        }
        let seen = Arc::new(Mutex::new(Vec::<SeenCall>::new()));
        let captured = seen.clone();
        let app = axum::Router::new()
            .route("/admin/api/v1/roles", axum::routing::get(|| async {
                axum::Json(json!([
                    {"role":"daily", "aliases":["fx/daily"], "bound_model":"fixture-model"},
                    {"role":"deep", "aliases":["fx/deep"], "bound_model":"fixture-model"},
                    {"role":"embed", "aliases":["fx/embed"], "bound_model":null}
                ]))
            }))
            .route("/v1/chat/completions", axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let captured = captured.clone();
                async move {
                    captured.lock().unwrap().push(SeenCall {
                        request_id: headers.get("x-idoris-request-id")
                            .and_then(|v| v.to_str().ok()).unwrap_or("").to_owned(),
                        trace_id: headers.get("x-idoris-trace-id")
                            .and_then(|v| v.to_str().ok()).unwrap_or("").to_owned(),
                        prompt: body["messages"][0]["content"].as_str().unwrap_or("").to_owned(),
                    });
                    ([("x-idoris-served-locality", "loopback"), ("x-idoris-record-id", "fixture_record_09")],
                     axum::Json(json!({"model":"fixture-model", "choices":[{"message":{"role":"assistant", "content":"ok"}}],
                        "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}})))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let child = tokio::task::spawn_blocking(move || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("IDORIS_API_KEY", FIXTURE_KEY)
                .env("AGENT24_DEV_IDORIS_URL", url)
                .env("AGENT24_DEV_IDORIS_KEY", FIXTURE_KEY)
                .args(["--exact", TEST, "--nocapture"])
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        server.abort();
        let _ = server.await;
        assert!(
            child.status.success(),
            "{} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_ne!(seen[0].prompt, seen[1].prompt);
        assert_eq!(
            [seen[0].prompt.as_str(), seen[1].prompt.as_str()],
            ["prompt-one", "prompt-two"]
        );
        assert_ne!(seen[0].request_id, seen[1].request_id);
        assert_ne!(seen[0].request_id, REQUEST_ID);
        assert_ne!(seen[1].request_id, REQUEST_ID);
        assert_eq!(seen[0].trace_id, REQUEST_ID);
        assert_eq!(seen[1].trace_id, REQUEST_ID);
    }

    #[tokio::test]
    async fn an_unknown_request_id_is_refused_not_run_unbound() {
        let local = stub("l", Behave::Ok);
        let (d, _s) = deps(router(vec![(local.clone(), Tier::Local)]));
        let h = handler(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d));
        let mut p = ok_params();
        p["request_id"] = json!("req_not_in_flight");
        let e = h.call(p).await.unwrap_err();
        assert_eq!(e.kind, Some(ErrorKind::Timeout));
        assert_eq!(e.data.unwrap()["retryable"], false);
        assert_eq!(
            local.calls.load(Ordering::SeqCst),
            0,
            "never reached the router"
        );
        // Positive control: no `request_id` at all runs fine.
        assert!(h.call(ok_params()).await.is_ok());
    }

    #[tokio::test]
    async fn a_just_finished_request_id_is_refused_the_same_way() {
        let local = stub("l", Behave::Ok);
        let (d, _s) = deps(router(vec![(local.clone(), Tier::Local)]));
        let generation = running();
        let in_flight = generation
            .admit_request(
                "req_already_finished".into(),
                [0u8; 32],
                std::time::Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        in_flight.finish().unwrap();
        let h = Arc::new(ModelCompleteHandler {
            generation,
            grant: Some(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d)),
        });
        let mut p = ok_params();
        p["request_id"] = json!("req_already_finished");
        let e = h.call(p).await.unwrap_err();
        assert_eq!(e.kind, Some(ErrorKind::Timeout));
        assert_eq!(e.data.unwrap()["retryable"], false);
        assert_eq!(local.calls.load(Ordering::SeqCst), 0);
    }

    // ---- J9 (handler level): busy spends no token ----

    #[tokio::test]
    async fn busy_spends_no_token() {
        struct Frozen(std::time::Instant);
        impl Clock for Frozen {
            fn now(&self) -> std::time::Instant {
                self.0
            }
        }
        let local = stub("l", Behave::Hang);
        let (mut d, _s) = deps(router(vec![(local.clone(), Tier::Local)]));
        d.admission = ModelAdmission::new(8, 2);
        let clock = Arc::new(Frozen(std::time::Instant::now()));
        let mut grant = ModelGrant::with_clock("m".into(), ModelAccess::LocalOnly, d, clock);
        grant.limiter = Arc::new(RateLimiter::with_clock(
            3.0,
            0.0,
            Arc::new(Frozen(std::time::Instant::now())),
        ));
        let h = handler(grant);
        let c1 = tokio::spawn(h.call(ok_params()));
        let c2 = tokio::spawn(h.call(ok_params()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            h.call(ok_params()).await.unwrap_err().kind,
            Some(ErrorKind::Busy),
            "the module's own per-module cap (2) is already at 2 in-flight"
        );
        c1.abort();
        let _ = c1.await;
        *local.behave.lock().unwrap() = Behave::Ok;
        assert!(
            h.call(ok_params()).await.is_ok(),
            "the busy call above must not have spent the 3rd (and last) token"
        );
        c2.abort();
    }

    // ---- J10 (前半): the token bucket itself, and its refill ----

    #[tokio::test]
    async fn the_31st_call_is_rate_limited_and_refill_lets_the_32nd_through() {
        struct Movable(Mutex<std::time::Instant>);
        impl Clock for Movable {
            fn now(&self) -> std::time::Instant {
                *self.0.lock().unwrap()
            }
        }
        let local = stub("l", Behave::Ok);
        let (d, _s) = deps(router(vec![(local.clone(), Tier::Local)]));
        let clock = Arc::new(Movable(Mutex::new(std::time::Instant::now())));
        let grant = ModelGrant::with_clock("m".into(), ModelAccess::LocalOnly, d, clock.clone());
        let h = handler(grant);
        for i in 0..30 {
            assert!(
                h.call(ok_params()).await.is_ok(),
                "call {i} of 30 (capacity)"
            );
        }
        assert_eq!(
            h.call(ok_params()).await.unwrap_err().kind,
            Some(ErrorKind::RateLimited),
            "the 31st call exceeds the burst capacity"
        );
        // MODEL_RATE_REFILL_PER_SEC = 0.5: +2s refills exactly one token.
        *clock.0.lock().unwrap() += Duration::from_secs(2);
        assert!(
            h.call(ok_params()).await.is_ok(),
            "one token refilled after 2s"
        );
    }

    // J15 (the LocalOnly tripwire, `grant.privacy == LocalOnly &&
    // !served.tier.is_local()` in `call()`) cannot be exercised by a normal
    // test: a real LocalOnly `tier_order` never yields `Remote` (that
    // guarantee is §2.3/J16, in `agent24-models`), and J3 above already
    // pins the routing-level behaviour this tripwire backs up. J15 is a
    // `docs/agent/mutate.sh` judgement — widen `tier_order` for
    // `Privacy::LocalOnly` to include `Tier::Remote` and confirm J3's
    // "remote stub must see ZERO requests" assertion turns red AND the
    // module gets `-32603` — not a standing test in this file.

    // ---- J18: result size, judged after serialization ----

    async fn size_case(b: Behave) -> (Result<Value, RpcError>, Vec<(String, UsageOutcome)>) {
        let (d, sink) = deps(router(vec![(stub("l", b), Tier::Local)]));
        let r = handler(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d))
            .call(ok_params())
            .await;
        (r, sink.take())
    }

    #[tokio::test]
    async fn result_size_is_judged_after_serialization() {
        // 2 MiB of plain text → too large, recorded as FailedAfterServe with tokens.
        let (r, recs) = size_case(Behave::Big(2 * 1024 * 1024)).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.kind, e.data.unwrap()["cause"].clone()),
            (Some(ErrorKind::Unavailable), json!("response_too_large"))
        );
        assert!(matches!(
            recs[0].1,
            UsageOutcome::FailedAfterServe {
                prompt_tokens: 3,
                ..
            }
        ));

        // 400 KiB of `"` → 800 KiB serialized: fits, succeeds (positive control).
        let (r, recs) = size_case(Behave::Repeat('"', 400 * 1024)).await;
        assert!(r.is_ok());
        assert!(matches!(recs[0].1, UsageOutcome::Ok { .. }));

        // 200 KiB of U+0001 → 1.2 MiB serialized: a raw-length check (v2)
        // would have passed it and the frame limit would have turned it into
        // -32603 instead.
        let (r, recs) = size_case(Behave::Repeat('\u{1}', 200 * 1024)).await;
        assert_eq!(r.unwrap_err().data.unwrap()["cause"], "response_too_large");
        assert!(matches!(recs[0].1, UsageOutcome::FailedAfterServe { .. }));

        // The boundary itself, measured on the real serializer.
        let overhead = serde_json::to_vec(
            &json!({"text":"","model_id":"stub-actual-7b","tier":"local",
            "usage":{"prompt_tokens":3,"completion_tokens":2}}),
        )
        .unwrap()
        .len();
        let (r, _) = size_case(Behave::Big(MODEL_MAX_RESULT_BYTES - overhead)).await;
        assert!(r.is_ok(), "exactly at the limit passes");
        let (r, _) = size_case(Behave::Big(MODEL_MAX_RESULT_BYTES - overhead + 1)).await;
        assert!(r.is_err(), "one byte over fails");
    }

    #[tokio::test]
    async fn an_overlong_model_id_is_dropped_not_truncated() {
        struct LongId;
        #[async_trait::async_trait]
        impl ModelProvider for LongId {
            fn name(&self) -> &str {
                "l"
            }
            async fn complete(
                &self,
                _r: &CompletionRequest,
                _c: &CancellationToken,
            ) -> Result<CompletionResponse, ModelError> {
                Ok(CompletionResponse {
                    message: Msg::assistant(Some("x".into()), vec![]),
                    usage: Usage {
                        prompt_tokens: 1,
                        completion_tokens: 1,
                        total_tokens: 2,
                        cost_usd: 0.0,
                    },
                    model_id: Some("m".repeat(MODEL_MAX_MODEL_ID_BYTES + 1)),
                })
            }
            async fn models(&self, _c: &CancellationToken) -> Result<Vec<Model>, ModelError> {
                Ok(vec![])
            }
        }
        let r = Arc::new(ModelRouter::with_defaults(vec![(
            Arc::new(LongId) as Arc<dyn ModelProvider>,
            Tier::Local,
        )]));
        let (d, _s) = deps(r);
        let v = handler(ModelGrant::new("m".into(), ModelAccess::LocalOnly, d))
            .call(ok_params())
            .await
            .unwrap();
        assert!(v["model_id"].is_null());
    }

    // ---- forbidden ----

    #[tokio::test]
    async fn no_grant_is_forbidden() {
        let h = ModelCompleteHandler {
            generation: running(),
            grant: None,
        };
        assert_eq!(
            h.call(ok_params()).await.unwrap_err().kind,
            Some(ErrorKind::Forbidden)
        );
    }

    // ── J-S7: SDK wire parity (ME4-S3 §6) ───────────────────────────────
    //
    // The SDK's `ModelClient` runs against `agent24_os_sdk::testing::
    // fake_kernel`; the fake kernel's peer hands the raw params straight to
    // THIS module's real `ModelCompleteHandler::call` (the same fixture the
    // tests above use, over a local-tier stub provider), and the handler's
    // own result is fed back for the SDK to parse.

    async fn respond_rpc_result(
        peer: &mut agent24_os_sdk::testing::FakePeer,
        req: &Value,
        result: Result<Value, RpcError>,
    ) {
        match result {
            Ok(v) => agent24_os_sdk::testing::respond(peer, req, v).await,
            Err(e) => {
                let mut data = e.data.clone().unwrap_or_default();
                if let Some(kind) = e.kind {
                    data.insert("kind".to_owned(), Value::String(kind.as_str().to_owned()));
                }
                if data.is_empty() {
                    agent24_os_sdk::testing::respond_error(
                        peer,
                        req,
                        i64::from(e.code),
                        "",
                        &e.message,
                    )
                    .await;
                } else {
                    agent24_os_sdk::testing::respond_error_with_data(
                        peer,
                        req,
                        i64::from(e.code),
                        &e.message,
                        Value::Object(data),
                    )
                    .await;
                }
            }
        }
    }

    #[tokio::test]
    async fn sdk_wire_parity_model_complete() {
        let local = stub("l", Behave::Ok);
        let (d, _sink) = deps(router(vec![(local.clone(), Tier::Local)]));
        let h = handler(ModelGrant::new("sin90".into(), ModelAccess::LocalOnly, d));

        let (conn, mut peer) =
            agent24_os_sdk::testing::fake_kernel(vec!["_a24/model/".to_owned()]).await;
        let client = agent24_os_sdk::ModelClient::new(&conn).expect("offer covers model");
        let req = agent24_os_sdk::CompleteRequest {
            messages: vec![agent24_os_sdk::ModelMessage {
                role: agent24_os_sdk::ModelRole::User,
                content: "hi".to_owned(),
            }],
            response_format: None,
            max_tokens: None,
            complexity: None,
            // ME4-S2b J10: the SDK's number reaches the provider as that number.
            temperature: Some(0.7),
        };

        let (result, ()) = tokio::join!(client.complete(&req, None), async {
            let req = agent24_os_sdk::testing::read_request(&mut peer).await;
            let result = h.call(req["params"].clone()).await;
            respond_rpc_result(&mut peer, &req, result).await;
        });
        let result = result.expect("SDK complete must succeed against the real handler");
        assert_eq!(result.text, "ok");
        assert_eq!(result.tier, agent24_os_sdk::ServedTier::Local);
        assert_eq!(*local.temperature.lock().unwrap(), Some(0.7));
    }
}
