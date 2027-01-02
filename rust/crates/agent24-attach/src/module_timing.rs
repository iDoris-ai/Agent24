//! `module.timing/1` — the kernel-defined generic timing event any attached
//! module can emit (COMPONENT-SPEC-v1 乙.4, J-8): `_a24/events/emit` with
//! `kind: "module.timing"` and a payload whose `schema` is `module.timing/1`.
//! One event describes one processing round (a conversation turn, a task);
//! each entry of its `steps` object becomes one `model_call_timings` row.
//!
//! `events_emit.rs`'s doc comment is explicit: the kernel relays every
//! module's `_a24/events/emit` call verbatim and deliberately does NOT
//! understand any module's payload schema — that stays true here. This file
//! doesn't sit in the RPC path at all; it's a passive OBSERVER on the same
//! WS broadcast bus every connected client already receives
//! ([`ModuleEventBus`], implemented by the daemon's event hub), recognizing
//! exactly ONE shape — the kernel's own `module.timing/1` event — and turning
//! it into [`TimingObservation`]s. The event is still relayed to subscribers
//! exactly as before: validation only decides whether rows are recorded, and
//! a validation failure is a debug log, never an error reported to the module.
//!
//! Never reads or stores transcript/prompt/reply text: only numbers, step
//! names, and the opaque correlation ids below.

use std::sync::Arc;

use agent24_protocol::EventBody;
use serde_json::{Map, Value};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

/// The event `kind` this parser recognizes.
pub const MODULE_TIMING_KIND: &str = "module.timing";
/// The payload `schema` this parser recognizes.
pub const MODULE_TIMING_SCHEMA: &str = "module.timing/1";

/// v3 N4: an id string a module reports (`model` / `served_by` / `session_id`)
/// longer than this is dropped (`None`), not truncated — a truncated id would
/// name a model, path, or session that does not exist. `model_callback`
/// re-exports this for its own provider-reported `model_id`; one definition.
pub const MODEL_MAX_MODEL_ID_BYTES: usize = 256;

/// Contract ceiling on one step's duration: 24 hours in milliseconds.
const MAX_STEP_MS: u64 = 86_400_000;
/// Contract: `steps` holds 1–16 entries.
const MAX_STEPS: usize = 16;

/// One completed model call's timing facts — content-free BY CONSTRUCTION:
/// there is no field here a prompt, a reply, or a transcript could end up
/// in (mirrors `agent24_protocol::ModelCallPayload`'s same guarantee for the
/// WS event this shares its call sites with).
///
/// Defined here so the attach-side bridge and the timing recorder share one
/// type. The recorder re-exports it.
#[derive(Debug, Clone, Default)]
pub struct TimingObservation {
    /// `"chat"` (`/api/v1/chat`) or `"module:<name>"` (`_a24/model/complete`,
    /// or a `module.timing/1` event — the name is the emitting connection's
    /// authenticated registered name, never payload-supplied).
    pub source: String,
    pub model_id: Option<String>,
    /// `"local"` | `"remote"`, or `None` when no provider ever answered.
    pub tier: Option<String>,
    pub served_by: Option<String>,
    pub ok: bool,
    pub error_kind: Option<String>,
    /// A module's own finer-grained sub-step, when it reports one — set by
    /// this bridge, `None` from every other call site.
    pub step: Option<String>,
    /// A module's own per-round correlation ids (opaque identifiers, never
    /// content) — set by this bridge only; every other call site leaves both
    /// `None` (neither `_a24/model/complete` nor `/api/v1/chat` is
    /// round-scoped).
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub total_ms: u64,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

/// Where a completed call's timing goes. Synchronous and non-blocking by
/// contract, same as `model_callback.rs`'s `UsageSink` — it may be called
/// from a context that must never await. The timing recorder re-exports this.
pub trait TimingSink: Send + Sync {
    fn record(&self, obs: TimingObservation);
}

/// The slice of the daemon event hub this bridge needs: subscribe, before
/// the task is spawned, to the same `(timestamp, body)` bus clients receive.
pub trait ModuleEventBus: Send + Sync {
    fn subscribe(&self) -> broadcast::Receiver<(String, EventBody)>;
}

fn str_field<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

fn u64_field(m: &Map<String, Value>, key: &str) -> Option<u64> {
    m.get(key).and_then(Value::as_u64)
}

/// Contract: a step name matches `[a-z0-9][a-z0-9_.-]{0,31}` — lowercase
/// letters, digits and `-` `_` `.`, at most 32 bytes. Step names are open:
/// there is no closed table of them.
fn valid_step_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    alnum(bytes[0])
        && bytes[1..]
            .iter()
            .all(|&c| alnum(c) || matches!(c, b'-' | b'_' | b'.'))
}

/// Bounds an id string a module reported to [`MODEL_MAX_MODEL_ID_BYTES`] —
/// the same ceiling `model_callback.rs` already holds a provider-reported
/// `model_id` to, reused rather than inventing a second, possibly-disagreeing
/// limit for "an id string a module reported". An over-limit value is DROPPED
/// (`None`), never truncated — same reasoning as `model_callback.rs`'s own
/// `model_id` handling: a truncated id could name a round/model/provider that
/// doesn't exist, which is worse than reporting nothing. Per the contract an
/// over-limit optional field is treated as missing; the drop is a debug log,
/// not an error reported to the module.
fn bounded(field: &'static str, value: Option<&str>) -> Option<String> {
    let v = value?;
    if v.len() <= MODEL_MAX_MODEL_ID_BYTES {
        return Some(v.to_owned());
    }
    tracing::debug!(
        field,
        len = v.len(),
        max = MODEL_MAX_MODEL_ID_BYTES,
        "module.timing: treating an over-limit {field} as missing rather than truncating it"
    );
    None
}

/// Pure extraction (no I/O, no clock) — zero rows unless `kind` is
/// [`MODULE_TIMING_KIND`], the payload's `schema` is [`MODULE_TIMING_SCHEMA`],
/// `ok` is a boolean, and `steps` is an object of 1–16 entries. Any module
/// may emit the event; `module` is the emitting connection's authenticated
/// registered name (the envelope's, never the payload's) and becomes each
/// row's `source`. Per the contract table: a bad `schema`/`ok`/`steps` drops
/// the WHOLE event; a bad single step name or value drops only that step; an
/// over-limit or mistyped optional field is treated as missing; fields
/// outside the table are ignored.
pub fn extract_module_timing_rows(
    module: &str,
    kind: &str,
    payload: &Map<String, Value>,
) -> Vec<TimingObservation> {
    if kind != MODULE_TIMING_KIND || str_field(payload, "schema") != Some(MODULE_TIMING_SCHEMA) {
        return Vec::new();
    }
    let Some(ok) = payload.get("ok").and_then(Value::as_bool) else {
        tracing::debug!(%module, "module.timing dropped: `ok` is missing or not a boolean");
        return Vec::new();
    };
    let Some(steps) = payload.get("steps").and_then(Value::as_object) else {
        tracing::debug!(%module, "module.timing dropped: `steps` is missing or not an object");
        return Vec::new();
    };
    if steps.is_empty() || steps.len() > MAX_STEPS {
        tracing::debug!(
            %module,
            len = steps.len(),
            "module.timing dropped: `steps` must hold 1-{MAX_STEPS} entries"
        );
        return Vec::new();
    }

    let session_id = bounded("session_id", str_field(payload, "session_id"));
    let seq = u64_field(payload, "seq");
    let model = bounded("model", str_field(payload, "model"));
    let tier = str_field(payload, "tier")
        .filter(|t| *t == "local" || *t == "remote")
        .map(str::to_owned);
    let served_by = bounded("served_by", str_field(payload, "served_by"));
    let prompt_tokens = u64_field(payload, "prompt_tokens");
    let completion_tokens = u64_field(payload, "completion_tokens");

    steps
        .iter()
        .filter_map(|(name, value)| {
            if !valid_step_name(name) {
                tracing::debug!(
                    %module,
                    %name,
                    "module.timing: dropping a step whose name is outside the contract"
                );
                return None;
            }
            let Some(ms) = value.as_u64().filter(|ms| *ms <= MAX_STEP_MS) else {
                tracing::debug!(
                    %module,
                    %name,
                    "module.timing: dropping a step whose duration is outside the contract"
                );
                return None;
            };
            Some(TimingObservation {
                source: format!("module:{module}"),
                model_id: model.clone(),
                tier: tier.clone(),
                served_by: served_by.clone(),
                ok,
                error_kind: None,
                step: Some(name.clone()),
                session_id: session_id.clone(),
                seq,
                first_token_ms: None,
                total_ms: ms,
                prompt_tokens,
                completion_tokens,
            })
        })
        .collect()
}

/// Subscribes to `events` and hands whatever [`extract_module_timing_rows`]
/// finds in each broadcast `EventBody::Module` event to `timings` — the SAME
/// sink `_a24/model/complete`/`/api/v1/chat` use, so writes are serialized
/// through one writer task and periodic pruning already covers these rows
/// too. Best-effort, same posture as `timing_recorder.rs`: a lagged/closed
/// bus just ends this task quietly.
pub fn spawn_module_timing_bridge(
    events: &impl ModuleEventBus,
    timings: Arc<dyn TimingSink>,
) -> JoinHandle<()> {
    // Subscribed HERE, synchronously, before this function returns — not
    // inside the spawned task. `tokio::spawn` only SCHEDULES the task; if
    // the subscribe happened inside it, a caller that broadcasts right after
    // calling this function could race it (a `broadcast` channel only
    // delivers to receivers that already exist at send time, so a message
    // broadcast before the task gets to run its first line is silently
    // missed — exactly what the retry-loop in this file's own test caught).
    let mut rx = events.subscribe();
    tokio::spawn(async move {
        loop {
            let (_, body) = match rx.recv().await {
                Ok(v) => v,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let EventBody::Module(m) = body else { continue };
            for obs in extract_module_timing_rows(&m.module, &m.kind, &m.payload) {
                timings.record(obs);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// In-memory [`TimingSink`]. The daemon's `MemoryTimingSink` is the same
    /// shape and stays next to the production writer; this copy exists so the
    /// bridge test does not depend on the daemon crate.
    #[derive(Default)]
    struct MemoryTimingSink(Mutex<Vec<TimingObservation>>);

    impl MemoryTimingSink {
        fn take(&self) -> Vec<TimingObservation> {
            std::mem::take(
                &mut *self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        }
    }

    impl TimingSink for MemoryTimingSink {
        fn record(&self, obs: TimingObservation) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(obs);
        }
    }

    /// The slice of `EventsHub` the bridge test broadcasts on.
    struct EventBus {
        tx: broadcast::Sender<(String, EventBody)>,
    }

    impl EventBus {
        fn new() -> Self {
            let (tx, _) = broadcast::channel(16);
            Self { tx }
        }

        fn broadcast(&self, body: EventBody) {
            let _ = self.tx.send((String::new(), body));
        }
    }

    impl ModuleEventBus for EventBus {
        fn subscribe(&self) -> broadcast::Receiver<(String, EventBody)> {
            self.tx.subscribe()
        }
    }

    const MODULE: &str = "voice-mod";

    /// A well-formed `module.timing/1` payload: every contract field present,
    /// eight steps.
    fn timing_fixture() -> Map<String, Value> {
        json!({
            "schema": "module.timing/1",
            "session_id": "ses_1",
            "seq": 7,
            "ok": true,
            "steps": {
                "record": 300,
                "asr": 150,
                "llm_first": 200,
                "llm": 900,
                "tts_first": 100,
                "to_first_audio": 1400,
                "play": 2000,
                "total": 3500
            },
            "model": "Qwen3.6-35B-A3B-MLX-8bit",
            "tier": "local",
            "served_by": "omlx",
            "prompt_tokens": 12,
            "completion_tokens": 8
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn rows(payload: &Map<String, Value>) -> Vec<TimingObservation> {
        extract_module_timing_rows(MODULE, MODULE_TIMING_KIND, payload)
    }

    #[test]
    fn a_well_formed_event_yields_one_row_per_step() {
        let rows = rows(&timing_fixture());
        assert_eq!(rows.len(), 8, "one row per entry of `steps`");

        let steps: std::collections::BTreeSet<&str> =
            rows.iter().map(|r| r.step.as_deref().unwrap()).collect();
        assert_eq!(
            steps,
            [
                "record",
                "asr",
                "llm_first",
                "llm",
                "tts_first",
                "to_first_audio",
                "play",
                "total",
            ]
            .into_iter()
            .collect()
        );

        let total = rows
            .iter()
            .find(|r| r.step.as_deref() == Some("total"))
            .unwrap();
        assert_eq!(total.total_ms, 3500);
        assert!(total.ok);
        assert_eq!(total.source, "module:voice-mod");
        assert_eq!(total.model_id.as_deref(), Some("Qwen3.6-35B-A3B-MLX-8bit"));
        assert_eq!(total.tier.as_deref(), Some("local"));
        assert_eq!(total.served_by.as_deref(), Some("omlx"));
        assert_eq!(total.session_id.as_deref(), Some("ses_1"));
        assert_eq!(total.seq, Some(7));
        assert_eq!(total.prompt_tokens, Some(12));
        assert_eq!(total.completion_tokens, Some(8));
    }

    #[test]
    fn a_failed_round_yields_rows_marked_not_ok() {
        let mut fixture = timing_fixture();
        fixture.insert("ok".to_owned(), json!(false));
        let rows = rows(&fixture);
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r| !r.ok));
    }

    #[test]
    fn an_absent_step_is_simply_skipped_not_a_zero_row() {
        let mut fixture = timing_fixture();
        fixture
            .get_mut("steps")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("llm_first");
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 7);
        assert!(rows.iter().all(|r| r.step.as_deref() != Some("llm_first")));
    }

    #[test]
    fn another_kind_or_schema_never_matches() {
        let fixture = timing_fixture();
        // A different kind — including a module's own private event shape —
        // is not this contract.
        assert!(extract_module_timing_rows(MODULE, "voice-mod.event", &fixture).is_empty());

        let mut wrong_schema = fixture.clone();
        wrong_schema.insert("schema".to_owned(), json!("module.timing/2"));
        assert!(rows(&wrong_schema).is_empty());

        // The old per-module shape (a private schema carrying a `timings`
        // object of `*_ms` fields) is no longer recognized, even when it
        // arrives under this contract's kind.
        let old_shape = json!({
            "schema": "voice-mod.event/1",
            "type": "turn",
            "payload": { "phase": "idle", "timings": { "total_ms": 3500 } }
        });
        assert!(
            extract_module_timing_rows(MODULE, MODULE_TIMING_KIND, old_shape.as_object().unwrap())
                .is_empty()
        );
    }

    #[test]
    fn a_step_with_a_non_contract_name_is_dropped_alone() {
        let mut fixture = timing_fixture();
        let steps = fixture.get_mut("steps").unwrap().as_object_mut().unwrap();
        steps.clear();
        steps.insert("Good".to_owned(), json!(1)); // uppercase
        steps.insert("_lead".to_owned(), json!(2)); // bad first byte
        steps.insert("a".repeat(33), json!(3)); // over 32 bytes
        steps.insert("valid-step_1.2".to_owned(), json!(4));
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1, "only the well-formed step survives");
        assert_eq!(rows[0].step.as_deref(), Some("valid-step_1.2"));
        assert_eq!(rows[0].total_ms, 4);
    }

    #[test]
    fn a_step_with_a_non_contract_duration_is_dropped_alone() {
        let mut fixture = timing_fixture();
        let steps = fixture.get_mut("steps").unwrap().as_object_mut().unwrap();
        steps.clear();
        steps.insert("negative".to_owned(), json!(-5));
        steps.insert("over".to_owned(), json!(86_400_001));
        steps.insert("text".to_owned(), json!("abc"));
        steps.insert("at_limit".to_owned(), json!(86_400_000));
        steps.insert("fine".to_owned(), json!(100));
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 2, "only the in-contract durations survive");
        assert!(
            rows.iter()
                .any(|r| r.step.as_deref() == Some("at_limit") && r.total_ms == 86_400_000)
        );
        assert!(
            rows.iter()
                .any(|r| r.step.as_deref() == Some("fine") && r.total_ms == 100)
        );
    }

    #[test]
    fn more_than_sixteen_steps_drops_the_whole_event() {
        let mut fixture = timing_fixture();
        let steps = fixture.get_mut("steps").unwrap().as_object_mut().unwrap();
        steps.clear();
        for i in 0..17 {
            steps.insert(format!("step_{i}"), json!(i));
        }
        assert!(rows(&fixture).is_empty(), "17 steps: whole event dropped");

        let mut fixture = timing_fixture();
        let steps = fixture.get_mut("steps").unwrap().as_object_mut().unwrap();
        steps.clear();
        for i in 0..16 {
            steps.insert(format!("step_{i}"), json!(i));
        }
        assert_eq!(rows(&fixture).len(), 16, "exactly 16 steps is allowed");
    }

    #[test]
    fn a_missing_empty_or_non_object_steps_drops_the_whole_event() {
        let mut missing = timing_fixture();
        missing.remove("steps");
        assert!(rows(&missing).is_empty());

        let mut empty = timing_fixture();
        empty.insert("steps".to_owned(), json!({}));
        assert!(rows(&empty).is_empty(), "0 steps violates the 1-16 rule");

        let mut not_object = timing_fixture();
        not_object.insert("steps".to_owned(), json!([1, 2, 3]));
        assert!(rows(&not_object).is_empty());
    }

    #[test]
    fn a_missing_or_mistyped_ok_drops_the_whole_event() {
        let mut missing = timing_fixture();
        missing.remove("ok");
        assert!(rows(&missing).is_empty());

        let mut mistyped = timing_fixture();
        mistyped.insert("ok".to_owned(), json!("yes"));
        assert!(rows(&mistyped).is_empty());
    }

    #[test]
    fn an_over_limit_model_session_id_or_served_by_is_dropped_not_truncated() {
        let mut fixture = timing_fixture();
        let too_long = "x".repeat(MODEL_MAX_MODEL_ID_BYTES + 1);
        fixture.insert("session_id".to_owned(), json!(too_long.clone()));
        fixture.insert("model".to_owned(), json!(too_long.clone()));
        fixture.insert("served_by".to_owned(), json!(too_long));

        let rows = rows(&fixture);
        assert!(!rows.is_empty());
        for r in &rows {
            assert!(
                r.session_id.is_none(),
                "over-limit session_id must be dropped"
            );
            assert!(r.model_id.is_none(), "over-limit model must be dropped");
            assert!(
                r.served_by.is_none(),
                "over-limit served_by must be dropped"
            );
        }
    }

    #[test]
    fn fields_exactly_at_the_limit_are_kept() {
        let mut fixture = timing_fixture();
        let exactly = "x".repeat(MODEL_MAX_MODEL_ID_BYTES);
        fixture.insert("session_id".to_owned(), json!(exactly.clone()));
        fixture.insert("model".to_owned(), json!(exactly.clone()));

        let rows = rows(&fixture);
        assert!(
            rows.iter()
                .all(|r| r.session_id.as_deref() == Some(exactly.as_str()))
        );
        assert!(
            rows.iter()
                .all(|r| r.model_id.as_deref() == Some(exactly.as_str()))
        );
    }

    #[test]
    fn mistyped_optional_fields_are_treated_as_missing() {
        let mut fixture = timing_fixture();
        fixture.insert("tier".to_owned(), json!("edge"));
        fixture.insert("seq".to_owned(), json!(-1));
        fixture.insert("prompt_tokens".to_owned(), json!("many"));
        fixture.insert("completion_tokens".to_owned(), json!(1.5));

        let rows = rows(&fixture);
        assert!(!rows.is_empty());
        for r in &rows {
            assert!(r.tier.is_none(), "a tier outside local/remote is missing");
            assert!(r.seq.is_none(), "a negative seq is missing");
            assert!(r.prompt_tokens.is_none());
            assert!(r.completion_tokens.is_none());
        }
    }

    #[test]
    fn fields_outside_the_table_are_ignored_and_cannot_set_the_source() {
        let mut fixture = timing_fixture();
        fixture.insert("text".to_owned(), json!("a prompt body"));
        fixture.insert("module".to_owned(), json!("spoofed"));
        fixture.insert("source".to_owned(), json!("chat"));
        fixture.insert("extra".to_owned(), json!({ "anything": true }));

        let rows = rows(&fixture);
        assert_eq!(rows.len(), 8, "extra fields do not break parsing");
        assert!(
            rows.iter().all(|r| r.source == "module:voice-mod"),
            "the source is the envelope's authenticated name, never the payload's"
        );
    }

    #[tokio::test]
    async fn the_bridge_records_through_the_shared_timing_sink_for_a_broadcast_timing_event() {
        let sink = Arc::new(MemoryTimingSink::default());
        let hub = EventBus::new();
        let _handle = spawn_module_timing_bridge(&hub, sink.clone() as Arc<dyn TimingSink>);

        hub.broadcast(EventBody::Module(agent24_protocol::ModuleEventPayload {
            module: MODULE.to_owned(),
            kind: MODULE_TIMING_KIND.to_owned(),
            payload: timing_fixture(),
        }));

        let mut recorded = Vec::new();
        for _ in 0..50 {
            recorded = sink.take();
            if recorded.len() >= 8 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(recorded.len(), 8);
        assert!(recorded.iter().all(|o| o.source == "module:voice-mod"));
    }
}
