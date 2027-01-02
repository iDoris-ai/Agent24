//! REST resource types (SPEC-002 §1, openapi.yaml components).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// ── System ───────────────────────────────────────────────────────────────────

/// Latest successful sqlx migration on each database the daemon migrates.
///
/// `0` means this process has no successful row to report (the database is
/// not open, or `_sqlx_migrations` has none). A migrated database reports
/// `MAX(version)` where `success = 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthMigrations {
    /// Run database (`agent24.db`).
    pub store: i64,
    /// Memory database (`memory.db`).
    pub memory: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BundledResourcesState {
    Found,
    #[default]
    Missing,
    Empty,
}

/// Result of the startup scan of the app's bundled resources.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BundledResources {
    pub state: BundledResourcesState,
    /// The resolved directory, or null if none was found.
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Health {
    /// Always "ok" for the normal health (HTTP 200). A docked daemon answers
    /// 503 through `DockedHealth` (agent24d) with `migration_failed`.
    pub status: String,
    pub version: String,
    /// Open enum: "node" | "rust" | future backends
    pub backend: String,
    /// `PROTOCOL_VERSION` of this daemon. Shells refuse a different value.
    pub protocol_version: u32,
    /// Migration watermarks of the run database and the memory database.
    pub migrations: HealthMigrations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundled_resources: Option<BundledResources>,
}

/// `GET /api/v1/shutdown` (SHUT-1c): the shutdown budgets this daemon runs
/// with, what it warned about them, and what it found of the daemon before it
/// — so a budget that is too tight can be found and adjusted without reading
/// logs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShutdownReport {
    /// An ephemeral daemon keeps no shutdown evidence.
    pub ephemeral: bool,
    /// Where the evidence lives (`<state dir>/run`), for a daemon that keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_dir: Option<String>,
    /// `A24_MODULE_DRAIN_MS` in effect.
    pub drain_ms: u64,
    /// `A24_COMPONENT_STOP_GRACE_MS` in effect.
    pub stop_grace_ms: u64,
    /// From SIGTERM to the process gone, at the latest (16500 at the defaults, with no managed iDoris holding the shutdown open).
    pub exit_bound_ms: u64,
    /// Values that were rejected (the default used instead), and evidence
    /// that could not be kept.
    #[serde(default)]
    pub config_warnings: Vec<String>,
    /// Open enum: `no_history` | `clean` | `unreadable` | `cleanup_failed` |
    /// `unconfirmed` (the daemon before did not confirm a clean shutdown).
    pub previous: String,
    /// What `previous` means and what to do about it, when there is something
    /// to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_detail: Option<String>,
    /// The summary the daemon before left, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_shutdown: Option<LastShutdown>,
}

/// The gist of `last-shutdown.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LastShutdown {
    /// Open enum: `clean` | `degraded` | `timed_out`.
    pub stop_result: String,
    pub began_at_ms: u64,
    pub took_ms: u64,
    /// Modules whose leader was SIGKILLed after its stop grace — raise
    /// `A24_COMPONENT_STOP_GRACE_MS` if they need longer.
    #[serde(default)]
    pub killed_after_grace: Vec<String>,
    /// Modules whose drain ran out with requests still in flight, as
    /// `name (count)` — raise `A24_MODULE_DRAIN_MS` if requests run longer.
    #[serde(default)]
    pub cut_requests: Vec<String>,
    /// Records the summary left out to stay small.
    #[serde(default)]
    pub omitted_records: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Model {
    pub id: String,
    /// Open enum: omlx | ollama | remote | …
    pub provider: String,
    /// Open enum — routing tier (M-D): local | remote | lora
    pub tier: String,
    pub loaded: bool,
}

// ── Domain OS registry (M-E / ME-2) ──────────────────────────────────────────

/// One domain OS, as `agent24 os list` sees it.
///
/// It carries TWO states on purpose. `enabled` is what the config says now;
/// `state` is what the running daemon is actually doing with the module. They
/// diverge the moment someone toggles a module that needs a restart to follow
/// (any enable; a disable of a compiled-in module) — routes are built once at
/// startup, and hiding that divergence would leave a user staring at a module
/// that says "enabled" while every request 503s. A disable of a running
/// out-of-process module is applied at once (SUP-5), so its two agree — until
/// a later enable, which, like any enable, waits for the next start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DomainOsView {
    /// Verified source of the effective permissions; absent if not classified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PackageSource>,
    pub name: String,
    /// `/api/v1/<name>`, always derived from the kernel's CATALOGUE name — which
    /// exists before any module does. A constructed module whose manifest states a
    /// different name is refused rather than routed, so the two can never disagree
    /// on a mounted module.
    pub namespace: String,
    pub version: String,
    /// What `os.json` says right now.
    pub enabled: bool,
    /// What the RUNNING daemon is doing with it: what it did at startup, or —
    /// for a running module `os disable` stopped since — `disabled`. Open
    /// enum: `mounted` | `disabled` | `degraded` | `refused`.
    pub state: String,
    /// Why, when there is a reason worth acting on — a degradation or a refusal
    /// — or, for a `mounted` out-of-process module, a passing state worth
    /// knowing (`starting`, `standby` while a cold module waits for first use,
    /// `stopping`, and `stop requested` for one `os
    /// disable` asked to stop that still admits requests), and for a module
    /// `disabled` while it ran, `stopping` until it has drained and stopped
    /// (SUP-5). Absent for a
    /// `mounted` module that is simply serving, and for a settled `disabled`,
    /// whose reason is that the user said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Kernel capabilities the module actually GOT: the intersection of what its
    /// manifest asked for and what the kernel offers.
    ///
    /// EMPTY for anything that did not mount, in every case: a module that was
    /// never constructed, one that was refused, and one that failed to open its
    /// store all HOLD nothing — the last had grants computed and then never
    /// received a `KernelCtx`. Empty means "holds nothing", not "not known".
    #[serde(default)]
    pub granted: Vec<String>,
    /// Declared models the daemon could not find. Empty when satisfied, when
    /// nothing was declared, or when the check could not run — `resources` says
    /// which.
    #[serde(default)]
    pub missing_models: Vec<String>,
    /// Open enum: `ok` | `missing` | `unknown` | `not_checked`.
    pub resources: String,
    /// The config says something the running daemon has not applied: this
    /// module will only pick the change up on the next start. A disable that
    /// stopped the running module is applied, so it needs none (SUP-5).
    /// Deliberately not "it is enabled but not running" — a module that is
    /// enabled and merely unhealthy has no pending change, and `detail` is what
    /// the user should act on there. Defaults to `false` when absent, like its
    /// neighbours, so a list from an older daemon still reads (PR#183 approve
    /// Low).
    #[serde(default)]
    pub restart_required: bool,
    /// Installed with `agent24 os install --dev`: unsigned, for local
    /// development only. Comes from the kernel's own install record, never
    /// from the package.
    #[serde(default)]
    pub dev: bool,
    /// Operations the manifest declares (COMPONENT-SPEC-v1 甲.6 #8). `null`
    /// when it declares none: the whole namespace is open, as before. A list
    /// means the namespace is closed to everything else.
    #[serde(default)]
    pub operations: Option<Vec<ModuleOperation>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PackageSource {
    FirstParty,
    Market,
    Development,
    TrustedTeam,
}

/// One declared module operation, as the manifest states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModuleOperation {
    pub name: String,
    /// GET | POST | PUT | PATCH | DELETE.
    pub method: String,
    /// Relative to the module namespace; `{param}` matches one segment.
    pub path: String,
    /// `read` | `write` | `confirm`.
    pub access: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DomainOsList {
    pub modules: Vec<DomainOsView>,
    /// Absent on older daemons. Absence does not imply a missing directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundled_resources: Option<BundledResources>,
    /// A problem with the REGISTRY itself rather than with any one module — an
    /// entry that disables something this build does not provide, say.
    ///
    /// Reported separately because it is not a module's fault and no module's
    /// `restart_required` can express it: restarting changes nothing until the file
    /// is fixed, so this is the one instruction that helps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_error: Option<String>,
}

/// Body of `PATCH /api/v1/os/{name}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DomainOsUpdate {
    pub enabled: bool,
}

// ── Attached modules (A3-2a, `docs/design/A3-ATTACHED-MODULE.md` §3) ───────────

/// Body of `POST /api/v1/attached`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedAddRequest {
    /// The exact `domain-os.yml` text (§3.1) — stored verbatim, hashed for
    /// `manifest_digest`, and re-parsed for the facts a re-registration needs
    /// to compare against (§3.4/§3.5).
    pub manifest: String,
    /// Required to be `true` whenever this request would WIDEN the module's
    /// privacy relative to what it holds today (§3.5) — a first-time
    /// `remote_allowed` registration, a `local_only` → `remote_allowed`
    /// change, or a new capability. Absent/`false` otherwise.
    #[serde(default)]
    pub allow_relax: bool,
}

/// `201`/`200` response of `POST /api/v1/attached`, byte-for-byte the same
/// shape `agent24 os attach add --json` prints to stdout (§3.6) — the plain
/// text of the token appears here and NOWHERE else the daemon ever answers
/// (§3.3 C1): not in `GET /api/v1/attached`, not in `attached.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedAddResponse {
    pub name: String,
    /// `sha256:<hex>` of the exact submitted manifest bytes.
    pub manifest_digest: String,
    /// The plaintext handshake token. Save it now — it is never shown again.
    pub token: String,
    /// The attach socket's absolute path (expanded), so a module never
    /// hardcodes it (§4.1).
    pub socket_path: String,
    /// Identifies WHICH token this is, for logs/`GET /api/v1/attached` — never
    /// enough to reconstruct the token itself.
    pub token_id: String,
}

/// One registered attached module, as `GET /api/v1/attached` reports it —
/// NEVER the token or its hash (§3.2/§3.3 C1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedView {
    pub name: String,
    pub manifest_digest: String,
    pub token_id: String,
    pub created_at: String,
    /// Open enum: `detached` | `attached` | `disabled` (§5.1).
    pub attach_status: String,
    /// A3-2b (§5.1): the current generation number while `attach_status ==
    /// "attached"`, monotonic within this daemon's lifetime (reset to 1 on a
    /// restart — it is a log/judgement aid, not a credential). `None` for
    /// `detached`/`disabled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedList {
    pub modules: Vec<AttachedView>,
}

/// `PATCH /api/v1/attached/{name}` (A3-2b, §3.2/§5.3) — same shape as the
/// existing `DomainOsUpdate` used for `PATCH /api/v1/os/{name}`, given its
/// own type because the two registries (`os.json` vs `attached.json`) are
/// unrelated stores with unrelated handlers (`crate::attached_routes`'s own
/// doc explains why attach gets a dedicated `/api/v1/attached` surface
/// instead of widening the `os` one).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedUpdate {
    pub enabled: bool,
}

// ── Errors (SPEC-002 §5) ─────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorBody {
    /// Open enum: invalid_request, unauthorized, not_found, conflict,
    /// approval_already_resolved, provider_unavailable,
    /// run_not_cancellable (reserved), payload_too_large, internal,
    /// admission_refused (T8/ME-3g), module_panicked, module_killed
    /// (the latter two were already in use by ERR-1 but missing from this
    /// list — T8 audited and added them alongside its own new code)
    pub code: String,
    pub message: String,
    /// What to do about it, when there is a concrete next step (ERR-1). Kept
    /// separate from `message` (what happened) rather than folded into it or
    /// into `details`, so a client can render the two differently and a test
    /// can assert on one without parsing the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

/// HTTP 4xx/5xx body: `{ "error": { code, message, hint?, details? } }`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

// ── Chat (M-A compat surface) ────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatMessage {
    /// Open enum: system | user | assistant
    pub role: String,
    pub content: String,
}

/// Per-turn native thinking for one ordinary chat or run.
/// `direct` disables native thinking on this call only.
/// `deep` does not. Omitted keeps today's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatThinking {
    Direct,
    Deep,
}

impl ChatThinking {
    /// True only for an explicit `direct` choice. Omitted and `deep` leave the
    /// provider's own thinking default, which is today's behavior.
    pub fn disables_native_thinking(mode: Option<Self>) -> bool {
        matches!(mode, Some(Self::Direct))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatRequest {
    /// Confirmation for this request only; never inherited by later requests.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "idoris_headroom_confirmed"
    )]
    pub headroom_confirmed: bool,
    /// Omit or null to keep today's body. Not persisted, and never a reason
    /// to change the model, the messages, or `max_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ChatThinking>,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub model: Option<String>,
    /// Identifies the conversation and enables daemon-owned personal memory.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Store this turn as a run when a session is present. Independent of memory.
    #[serde(default = "default_true")]
    pub persist: bool,
    /// When true, `POST /api/v1/chat` answers `text/event-stream` instead of one
    /// JSON body. Omitted and false keep the JSON response byte-for-byte.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatResponse {
    pub message: ChatMessage,
    pub usage: Usage,
    /// Review M3: the provider-reported model id that actually served this
    /// call (mirrors `_a24/model/complete`'s own `model_id`, ME4-S2 §4.3) —
    /// `None` when the provider didn't report one. A client must NOT fall
    /// back to guessing a name (e.g. the daemon's own `DEFAULT_MODEL`) when
    /// this is `None` — that would show a model that may not be the one
    /// that actually answered.
    #[serde(default)]
    pub model_id: Option<String>,
    /// Open enum: `"local" | "remote"`; `None` when unknown.
    #[serde(default)]
    pub tier: Option<String>,
    /// Server-measured wall-clock milliseconds for this call (admission to a
    /// complete reply). The desktop's chat suffix prefers this over its own
    /// client-side timing when present.
    #[serde(default)]
    pub latency_ms: Option<u64>,
    /// Milliseconds from the model call starting to the first streamed piece.
    /// `None` for a non-stream response, and omitted from the JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<u64>,
    /// M1-T14: what the daemon ACTUALLY did with an explicit "记住…" turn —
    /// set deterministically by the server, never inferred from the model's
    /// own reply text (the local model has been observed claiming success on
    /// a turn the server skipped). `None` when this prompt was not an
    /// explicit remember, or `session_id` was omitted (no personal memory in
    /// play at all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_receipt: Option<MemoryReceipt>,
    /// P1-02c: why the write failed, whenever `memory_receipt` is `failed`,
    /// `not_saved` or `partial`. The closed `memory_*` code set; never text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_error_code: Option<crate::events::MemoryFailureCode>,
}

/// M1-T14: the deterministic outcome of an explicit "记住…" turn on
/// `/api/v1/chat`. See [`ChatResponse::memory_receipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryReceipt {
    /// The assertion was committed — or was already an identical, currently
    /// active belief (the write-gate's own idempotent reassert/no-op case
    /// counts as saved, not failed).
    Saved,
    /// The prompt matched an explicit remember, but personal memory is
    /// paused — the assertion was never written.
    PausedNotSaved,
    /// The prompt matched an explicit remember and memory is active, but the
    /// write itself failed.
    Failed,
    /// P1-02c: an ordinary (not explicit-remember) turn whose conversation
    /// write failed — this turn is not in the session history.
    NotSaved,
    /// P1-02c: an explicit remember whose conversation turn WAS saved but whose
    /// assertion was not — the conversation is kept, the memory is not.
    Partial,
}

// ── Session ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// Open enum: desktop | cli | tui | schedule | wechat | nostr
    pub channel: String,
    /// Opaque workspace identity when this session is explicitly bound.
    #[schemars(required)]
    pub workspace_id: Option<crate::WorkspaceId>,
    pub created_at: String,
    pub updated_at: String,
    /// When this session was archived. Null while it is active.
    /// Absent on an older payload reads as not archived.
    #[serde(default)]
    #[schemars(required)]
    pub archived_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCreate {
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    /// Omit/null for a legacy-compatible unbound session.
    #[serde(default)]
    pub workspace_id: Option<crate::WorkspaceId>,
}

fn default_channel() -> String {
    "desktop".to_owned()
}

/// `PATCH /api/v1/sessions/{id}`. At least one field is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionPatch {
    #[serde(default)]
    pub title: Option<String>,
    /// `true` archives; `false` clears `archived_at`.
    #[serde(default)]
    pub archived: Option<bool>,
    /// Original archive time for a migrated conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
}

// ── Run ──────────────────────────────────────────────────────────────────────

/// State machine (only legal transitions, SPEC-002 §1.2):
/// queued → running → completed | failed | cancelled;
/// running ⇄ awaiting_approval;
/// queued|running|awaiting_approval → cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    Cancelled,
}

/// H8 plan mode. `plan` starts the run under a read-only tool gate — only
/// Read-class tools and `propose_plan` are advertised — until the model submits
/// a plan the human approves, which unlocks the full tool set for that run.
/// Additive: absent/unknown deserializes to `normal`, so pre-H8 clients are
/// unaffected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    #[default]
    Normal,
    Plan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunInput {
    pub prompt: String,
    /// Explicit workspace identity copied from the run request. This slice does
    /// not establish admission or filesystem authority.
    #[schemars(required)]
    pub workspace_id: Option<crate::WorkspaceId>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub mode: RunMode,
    /// The Knowledge binding copied from the run request; null when the run
    /// has none. Absent in runs stored before it existed, which read as null.
    #[schemars(required)]
    pub knowledge_binding_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunOutput {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Run {
    pub id: String,
    /// Null for transient runs (e.g. created by /chat)
    pub session_id: Option<String>,
    /// Opaque workspace identity; filesystem roots stay outside this public type.
    #[schemars(required)]
    pub workspace_id: Option<crate::WorkspaceId>,
    pub status: RunStatus,
    pub input: RunInput,
    /// Present (non-null) when status=completed
    pub output: Option<RunOutput>,
    /// Present (non-null) when status=failed
    pub error: Option<ErrorBody>,
    pub usage: Usage,
    /// Set when the run was fired by a schedule
    pub schedule_id: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunCreate {
    /// Confirmation for the first model call only; never persisted or resumed.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "idoris_headroom_confirmed"
    )]
    pub headroom_confirmed: bool,
    /// Same choice as [`ChatRequest::thinking`]. Process-local for the run's
    /// main completions; omit or null leaves them as they are today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ChatThinking>,
    /// Omit/null to create a transient run
    #[serde(default)]
    pub session_id: Option<String>,
    /// Omit/null for legacy-compatible runs. Admission is a later slice.
    #[serde(default)]
    pub workspace_id: Option<crate::WorkspaceId>,
    pub prompt: String,
    #[serde(default)]
    pub model_override: Option<String>,
    /// H8: `plan` starts the run read-only until a submitted plan is approved.
    #[serde(default)]
    pub mode: RunMode,
    /// KB-HOST-01: a Knowledge binding the product host activated over its
    /// private interface. A selector, not an authority; omit/null for none.
    #[serde(default)]
    pub knowledge_binding_id: Option<String>,
    /// SL-5: a skill (its id, the manifest `name`) to run under. Only the
    /// id: the server reads the current activation pointer when the run is
    /// admitted and pins that revision. There is no version field.
    /// Omit/null for a run without a skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// M1 retrieval first (David 2026-11-21): with a Knowledge binding, the
    /// run searches the bound knowledge bases with this text before its first
    /// model call; hits go in as that search's result, none leaves the run
    /// as it was. Ignored without a binding and on a 「记住…」 turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_query: Option<String>,
    /// UI-23 (David 2026-12-02): what the user said, to ask the model once,
    /// on its own, whether `knowledge_query` is worth searching. The search
    /// first runs only on a 「查」. No answer, or none that can be read,
    /// leaves the run as without `knowledge_query`. Omit/null: always search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_judge: Option<String>,
}

/// K1-6b.5c-2 (ADR-K1-02 §2.4): a run as a peer bridge (the MCP server, the
/// ACP bridge) may relay it. Content is present only when `withheld` is false
/// and the run has ended. Any other run — a source that is not Ordinary,
/// sources that cannot be read, a tool call without its own result tag
/// (K1-6b.5f-3), or a run that may have taken in an earlier run's tool
/// results (it recalled a memory, was started by a kernel-created schedule,
/// or has session context) — carries only its id, status and `notice`.
/// An allowlist, not a filtered [`Run`]: a field added to `Run` later never
/// reaches a peer by default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeerRun {
    pub id: String,
    pub status: RunStatus,
    /// True unless every source tagged on the run so far is Ordinary, each
    /// tool call it made has its own result tag (K1-6b.5f-3), and it recalled
    /// no memory, was not started by a kernel-created schedule and has no
    /// session context (no session, or it ran — and the daemon runs — without
    /// session memory). Sources are tagged before the first model call and a
    /// tool's result before the model sees it, so afterwards the value only
    /// changes while a tool runs (true from its start until its result is
    /// tagged, then as that tag says) or when the daemon restarts with
    /// session memory turned on or off.
    pub withheld: bool,
    /// Present only for an ended run that is not withheld
    pub prompt: Option<String>,
    /// Present only for a completed run that is not withheld
    pub output: Option<RunOutput>,
    /// Present only for a failed run that is not withheld
    pub error: Option<ErrorBody>,
    /// Fixed explanation, present exactly when `withheld` is true
    pub notice: Option<String>,
}

/// Receipt stored on a run outcome once a delivery tool call has finished.
/// Both the implicit skill signal and an approved dormant draft write this shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutcomeDelivery {
    pub tool_call_id: String,
    /// `tool_calls.ended_at` of that call.
    pub completed_at: String,
}

// ── ToolCall ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Running,
    Completed,
    Failed,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolCall {
    pub id: String,
    pub run_id: String,
    pub tool: String,
    /// Full detail persisted for audit; summarized externally
    pub input: Map<String, Value>,
    pub status: ToolCallStatus,
    /// Null while running
    pub output_summary: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

// ── Approval (fail-closed, SPEC-002 §1.4) ────────────────────────────────────

/// timed_out is equivalent to a denial (fail-closed)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Aborted,
    TimedOut,
}

/// OPEN SET, server-driven: valid `type` values for a given approval are
/// exactly its `available_decisions`. Known: approve, approve_for_session,
/// deny (reason required), abort. Future types may carry extra fields (kept
/// in `extra` via flatten). Fail-closed: the implementation default (broken
/// channel, cancelled run, daemon restart) is equivalent to abort/deny.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    #[serde(rename = "type")]
    pub kind: String,
    /// Required when kind == "deny"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Approval {
    pub id: String,
    pub run_id: String,
    pub tool_call_id: String,
    /// Open enum: exec | fs_write | network | module | scheduled_draft
    pub kind: String,
    pub summary: String,
    /// Kind-specific detail (e.g. command argv, cwd, reason)
    pub payload: Map<String, Value>,
    /// Server-driven open set — UIs render exactly this list
    pub available_decisions: Vec<String>,
    /// The exact target a `approve_for_target` decision would bind to (H4):
    /// the channel address, recipient, or repository this call names. Present
    /// only when `available_decisions` offers that decision, so a UI can label
    /// the button with what it actually authorises ("always allow → #ops")
    /// rather than an unqualified "always allow".
    #[serde(default)]
    pub standing_target: Option<String>,
    /// The definition fingerprint of the tool as it was when this was asked
    /// (D③-S1). Only tools that have one (external MCP tools) set it. A
    /// parked approval is void once the tool's current fingerprint differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_fingerprint: Option<String>,
    /// True when this call is being asked because the tool's definition
    /// changed after the user gave it a standing grant or a risk override
    /// (D③-S1). Lets a card say why an already-allowed tool asks again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub definition_changed: bool,
    pub status: ApprovalStatus,
    /// Set once resolved
    pub decision: Option<Decision>,
    /// Ordinary approvals time out here. Scheduled drafts stay pending.
    pub expires_at: String,
    pub created_at: String,
    pub decided_at: Option<String>,
}

impl Approval {
    pub const SCHEDULED_DRAFT: &str = "scheduled_draft";
}

// ── Module approval (T7b/ME-3e, `docs/design/T7b-ME3e-approvals.md`) ─────────
//
// A PARALLEL, independent type from `Approval`/`ApprovalBroker` above (design
// doc §"现状"4): `run_id` is not required, the interaction model is async
// submit-then-poll rather than synchronous blocking wait, and there is no
// "delivery" concept — a decision is a terminal fact the instant it is made,
// queried by `approval_id` as many times as a module likes.

/// Which of the two protocol methods a [`ModuleApproval`] was submitted
/// through. Carried explicitly on [`ApprovalAnswer`] too (design doc decision
/// 6, Codex round 5 High 4) so a caller can never mistake an `Advise` result
/// for a `Gate` one — the two differ by an order of magnitude in what they
/// guarantee, and `decision == Approved` alone does not say which this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModuleApprovalKind {
    /// A kernel-EXECUTED action. T7b shipped this with an EMPTY closed set
    /// (every `gate` submission was `forbidden` before a row was ever
    /// written). T7c/ME-3e adds the first entry, `schedule_callback` — see
    /// `docs/design/T7c-ME3e-gate-execution.md`; any other `action` is still
    /// `forbidden`.
    Gate,
    /// A module-domain action: the kernel records and presents it, but does
    /// not execute it and does not guarantee the module honors the answer
    /// (SPEC §6.1 — knowledge, not a safety control).
    Advise,
}

/// The one decision dimension a [`ModuleApproval`] has (design doc decision
/// 3) — there is no separate "delivered" state, because the async
/// submit-then-poll model has no delivery step to fail or get stuck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModuleApprovalDecision {
    Pending,
    Approved,
    Denied,
    /// Set by the periodic scan (design doc decision 5) once `expires_at`
    /// passes while still `Pending` — equivalent to a denial, fail-closed.
    TimedOut,
}

/// One module approval record (design doc decision 3). `(module, request_id,
/// kind)` is UNIQUE at the storage layer — both a data-integrity constraint
/// and the mechanism a resubmitted `{request_id, approval_token, action,
/// target, payload}` relies on to be idempotent (a lost response, retried by
/// the module, lands on the same row rather than a second one).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModuleApproval {
    /// Minted at submission time: 32 bytes random, hex-encoded. The only
    /// credential needed to query this record — NOT derived from
    /// `request_id` or anything else predictable, and treated as a secret
    /// worth withholding from an unrelated caller (it discloses `action`/
    /// `target`/`payload` to anyone who has it).
    pub id: String,
    /// From the callback connection's identity (the closure that built this
    /// module's `MethodsFor`) — never self-reported by the module.
    pub module: String,
    /// The proxied request's correlation id — one of the two halves of the
    /// idempotent submission key (with `module`/`kind`).
    pub request_id: String,
    pub kind: ModuleApprovalKind,
    /// Always `false` when `kind == Advise`; always `true` when
    /// `kind == Gate` (T7c/ME-3e: `binding == (kind == Gate)`) — a real
    /// column rather than a value derived from `kind` alone at read time, so
    /// the wire shape never had to change between T7b's empty closed set and
    /// T7c's first entry.
    pub binding: bool,
    pub action: String,
    pub target: Option<String>,
    /// The kernel's own record of what it received at submission time — NOT
    /// a promise that the module will act on exactly this (SPEC §6.1: for
    /// `Advise`, this is knowledge, not a safety control). Never accepted as
    /// an "update" after submission; see [`approval_digest`].
    pub payload: Value,
    /// `approval_digest(&payload)`, computed ONCE at submission by the
    /// kernel — never self-reported by the module.
    pub payload_digest: String,
    pub decision: ModuleApprovalDecision,
    pub created_at: String,
    pub decided_at: Option<String>,
    /// After this instant a `Pending` record resolves to `TimedOut` (design
    /// doc decision 5's periodic scan judges this field).
    pub expires_at: String,
    /// `None` until the periodic scan (T7c/ME-3e design doc, decision "批准即
    /// 生效") marks this row as executed — which can only ever happen for a
    /// `kind == Gate`, `decision == Approved` row whose `action` is in the
    /// kernel-executable closed set (this round: `schedule_callback`, once
    /// its canonicalized `target` has been reached). `Advise` rows and any
    /// `Gate` row that is not `Approved` stay `None` forever. `Some(ts)` is
    /// the scan's own `now_iso` reading at the instant it flipped this row,
    /// not a promise about `target` itself.
    pub executed_at: Option<String>,
}

/// The FROZEN `module-approval.required` WS event payload (T7c/ME-3e design
/// doc criterion 18): everything [`ModuleApproval`] carries at the instant a
/// `Pending` row is first inserted, EXCEPT `executed_at` — that field is
/// state a caller can only learn by querying AFTER submission (REST
/// `GET`/wire `status`/in-process `ApprovalRequester::status`), so it must
/// never appear on the one-shot event that announces the submission itself.
/// A deliberately separate type, not `#[serde(skip)]` on `ModuleApproval`,
/// so the WS wire shape and the REST/status wire shape can never accidentally
/// be forced to agree again by a future edit to the shared struct.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModuleApprovalSubmitted {
    pub id: String,
    pub module: String,
    pub request_id: String,
    pub kind: ModuleApprovalKind,
    pub binding: bool,
    pub action: String,
    pub target: Option<String>,
    pub payload: Value,
    pub payload_digest: String,
    pub decision: ModuleApprovalDecision,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub expires_at: String,
}

impl From<&ModuleApproval> for ModuleApprovalSubmitted {
    fn from(row: &ModuleApproval) -> Self {
        Self {
            id: row.id.clone(),
            module: row.module.clone(),
            request_id: row.request_id.clone(),
            kind: row.kind,
            binding: row.binding,
            action: row.action.clone(),
            target: row.target.clone(),
            payload: row.payload.clone(),
            payload_digest: row.payload_digest.clone(),
            decision: row.decision,
            created_at: row.created_at.clone(),
            decided_at: row.decided_at.clone(),
            expires_at: row.expires_at.clone(),
            // `executed_at` deliberately dropped — see the type's doc comment.
        }
    }
}

/// What a `submit`/`status` call on [`agent24_domain`]'s in-process
/// `ApprovalRequester` (design doc decision 6) gets back. A trimmed
/// projection of [`ModuleApproval`] — a module needs the decision and enough
/// to interpret it, not the full record (which also carries data another
/// module's `payload` should not casually flow through).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalAnswer {
    pub approval_id: String,
    pub kind: ModuleApprovalKind,
    /// `false` for `Advise`; `true` for `Gate` (T7c/ME-3e).
    pub binding: bool,
    /// `Pending` immediately after a `submit`; the current value on `status`.
    pub decision: ModuleApprovalDecision,
    /// Mirrors [`ModuleApproval::executed_at`] (T7c/ME-3e) — `null` on the
    /// wire until the periodic scan marks the row executed. Always present
    /// (never omitted), matching this repo's "nullable fields are always
    /// present as null" convention. NOT built by struct-to-struct mapping:
    /// see `to_answer` in `agent24d::module_approval_broker`, which is the
    /// one place that must be kept in sync with this field by hand.
    pub executed_at: Option<String>,
}

/// Failure modes of the in-process `ApprovalRequester`'s `submit`/`status`
/// (design doc decision 6).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalRequestError {
    /// Only `submit(Gate, …)` can hit this: `action` itself is not in the
    /// kernel-executable closed set (T7c/ME-3e: `"schedule_callback"` is the
    /// only member; matching is exact — no trim, no case-insensitivity).
    /// Mapped to the wire's existing `Forbidden` kind (design doc decision 4
    /// — SPEC §6.1's wording is literal about reusing it, not inventing a
    /// more precise kind).
    #[error("action not in the kernel-executable closed set")]
    ActionNotInClosedSet,
    /// Only `submit(Gate, "schedule_callback", …)` can hit this: `action` IS
    /// in the closed set, but `target` is missing, or is not a `target` this
    /// closed-set entry accepts (T7c/ME-3e decision "闭集匹配" — a legal
    /// RFC3339 timestamp that `canonicalize_schedule_target` can normalize).
    /// Distinct from [`Self::ActionNotInClosedSet`] on the wire: mapped to
    /// `-32602`/invalid params, not `forbidden` — this is "in the closed set,
    /// bad arguments", not "not in the closed set".
    #[error("invalid target for schedule_callback: {0}")]
    InvalidTarget(String),
    /// `status` was asked for an `approval_id` that does not exist, or exists
    /// but belongs to a different module. Mapped to the wire's
    /// `agent24_os_proto::rpc::ErrorKind::NotFound` (design doc decision 2;
    /// not named as a doc link — this crate does not depend on
    /// `agent24-os-proto`) — deliberately one outcome for both (decision 4),
    /// so a caller cannot enumerate other modules' approval ids.
    #[error("approval not found")]
    NotFound,
    /// The storage layer failed. REST maps this to 503; the wire boundary
    /// maps it to `agent24-os-proto`'s existing internal-error kind. Does not
    /// apply to the periodic timeout scan (design doc decision 5) — that has
    /// no caller waiting on an answer, and simply retries next cycle.
    #[error("approval backend unavailable: {0}")]
    BackendUnavailable(String),
}

/// Recursively rebuild `value` with every object's keys inserted in SORTED
/// order — a `BTreeMap` intermediate guarantees this regardless of whether
/// `serde_json::Map` itself is a `BTreeMap` (the default) or an `IndexMap`
/// (the `preserve_order` feature, not enabled anywhere in this workspace
/// today, but [`approval_digest`] must not silently start disagreeing with
/// itself the day something enables it transitively).
fn sort_object_keys_recursively(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<&String, &Value> = map.iter().collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), sort_object_keys_recursively(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(sort_object_keys_recursively).collect())
        }
        other => other.clone(),
    }
}

/// The one place a [`ModuleApproval`]'s `payload_digest` is computed (design
/// doc decision 6) — the wire handler (via `ModuleApprovalBroker::submit`)
/// and `PolicyApprovalBackend` both go through it rather than each hashing
/// their own copy. Keys are sorted recursively before hashing so the digest
/// does not depend on `serde_json`'s internal `Map` ordering.
#[must_use]
pub fn approval_digest(payload: &Value) -> String {
    use sha2::Digest;
    let canonical = sort_object_keys_recursively(payload);
    #[allow(
        clippy::expect_used,
        reason = "a Value that parsed can always be re-serialized"
    )]
    let bytes = serde_json::to_vec(&canonical).expect("Value serialization cannot fail");
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(&bytes)))
}

// ── Schedule (SPEC-002 §1.5) ─────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// 5/6-field cron expression; tz is an IANA timezone (default UTC)
    Cron {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// 60 ≤ secs ≤ 86400
    Every { secs: u32 },
    /// One-shot
    At { ts: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleAction {
    AgentRun {
        prompt: String,
        /// Omitted or null reuses the schedule's own session across firings.
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        model_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill_id: Option<String>,
    },
}

/// Open set — M-F adds channel/webhook/email targets
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryTarget {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Who owns a module-delivery row (design §8.1). `Some` exactly when the row
/// is a module row (`owner_module`/`module_key` set on the storage row);
/// `None` for a user (AgentRun) row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleOwner {
    pub module: String,
    pub key: String,
}

/// Design §8.1 (v3 L-D): which layer is holding a schedule from firing.
/// Priority: `user_suspended` → `User`, then `system_disabled_reason` →
/// `System`, then `!enabled` → `Module` (module row) / `User` (user row).
/// `None` means the schedule is currently eligible to fire
/// (`effective_enabled == true`); always present on the wire as `null`
/// rather than omitted (SPEC-002 §0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DisabledBy {
    Module,
    User,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub spec: ScheduleSpec,
    /// `None` exactly when `owner` is `Some` (design §8.1): module rows carry
    /// no `AgentRun` action — the row's meaning comes entirely from `owner`.
    /// REST-created rows always decode to `Some`: `ScheduleCreate` has no
    /// `owner` field and `ScheduleAction` has exactly one variant, so a
    /// client can never construct a module row through this type (S1-2).
    /// Present on the wire as `null`, never omitted (SPEC-002 §0).
    pub action: Option<ScheduleAction>,
    pub delivery: Vec<DeliveryTarget>,
    pub last_run_at: Option<String>,
    /// Null when disabled or one-shot already fired
    pub next_run_at: Option<String>,
    /// Auto-disables the schedule at 5 (emits schedule.disabled)
    pub consecutive_failures: u32,
    /// `Some` for a module row, `None` for a user (AgentRun) row (§8.1).
    pub owner: Option<ScheduleOwner>,
    /// Only ever `true` on a module row (migration 0007's CHECK forbids it
    /// on a user row); set by `POST .../suspend` and cleared by
    /// `POST .../resume` (§8.2, ME4-1.2.2c).
    pub user_suspended: bool,
    /// Only ever `Some` on a module row (same CHECK); set when the kernel
    /// disables a row after `MAX_CONSECUTIVE_FAILURES` (ME4-1.2.2b).
    pub system_disabled_reason: Option<String>,
    /// Whether this row will actually fire right now: for a user row this is
    /// exactly `enabled`; for a module row it is `enabled && !user_suspended
    /// && system_disabled_reason.is_none()` (§8.1).
    pub effective_enabled: bool,
    /// Why `effective_enabled` is `false`, or `null` when it's `true` (§8.1,
    /// v3 L-D). Priority: `user_suspended` → `User`, then
    /// `system_disabled_reason` → `System`, then `!enabled` → `Module` for a
    /// module row / `User` for a user row.
    pub disabled_by: Option<DisabledBy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleCreate {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub spec: ScheduleSpec,
    pub action: ScheduleAction,
    #[serde(default)]
    pub delivery: Vec<DeliveryTarget>,
}

fn default_true() -> bool {
    true
}

/// Partial update (openapi ScheduleUpdate: any non-empty subset). A field
/// present-and-null is meaningful only where the wire allows null; for these
/// fields "absent" = leave unchanged. Changing `spec` recomputes next_run_at.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<ScheduleSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ScheduleAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Vec<DeliveryTarget>>,
}

impl ScheduleUpdate {
    /// True when no field is set (openapi: ScheduleUpdate is `minProperties: 1`,
    /// so an empty update is a 400, not a silent no-op).
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.enabled.is_none()
            && self.spec.is_none()
            && self.action.is_none()
            && self.delivery.is_none()
    }
}

#[cfg(test)]
mod schedule_view_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::collections::BTreeSet;

    fn user_row() -> Schedule {
        Schedule {
            id: "sch_1".to_owned(),
            name: "digest".to_owned(),
            enabled: true,
            spec: ScheduleSpec::Every { secs: 3600 },
            action: Some(ScheduleAction::AgentRun {
                prompt: "digest".to_owned(),
                session_id: None,
                model_override: None,
                skill_id: None,
            }),
            delivery: vec![],
            last_run_at: None,
            next_run_at: Some("2026-09-24T00:00:00Z".to_owned()),
            consecutive_failures: 0,
            owner: None,
            user_suspended: false,
            system_disabled_reason: None,
            effective_enabled: true,
            disabled_by: None,
        }
    }

    /// Design §8.1 / §13 acceptance: "用户行的 JSON 只多五个字段" — a user
    /// row's wire shape must be exactly the pre-ME4-1.2.2a field set plus
    /// `owner`/`user_suspended`/`system_disabled_reason`/`effective_enabled`/
    /// `disabled_by`, and `action`'s VALUE is unchanged (still the object,
    /// never omitted/null for a user row).
    #[test]
    fn user_row_json_only_gains_the_five_view_fields() {
        const OLD_FIELDS: &[&str] = &[
            "id",
            "name",
            "enabled",
            "spec",
            "action",
            "delivery",
            "last_run_at",
            "next_run_at",
            "consecutive_failures",
        ];
        const NEW_FIELDS: &[&str] = &[
            "owner",
            "user_suspended",
            "system_disabled_reason",
            "effective_enabled",
            "disabled_by",
        ];
        let json = serde_json::to_value(user_row()).unwrap();
        let obj = json.as_object().unwrap();
        let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = OLD_FIELDS.iter().chain(NEW_FIELDS).copied().collect();
        assert_eq!(actual, expected);

        // action's value is untouched (present, non-null, same shape as before)
        assert_eq!(json["action"]["type"], "agent_run");
        assert_eq!(json["action"]["prompt"], "digest");
        // the five new fields on a user row
        assert_eq!(json["owner"], Value::Null);
        assert_eq!(json["user_suspended"], false);
        assert_eq!(json["system_disabled_reason"], Value::Null);
        assert_eq!(json["effective_enabled"], true);
        assert_eq!(json["disabled_by"], Value::Null);
    }

    /// A module row's `action` is `null` on the wire (§8.1: "恰在 owner 为
    /// Some 时为 null"), never omitted, and round-trips.
    #[test]
    fn module_row_action_is_null_not_omitted_and_roundtrips() {
        let schedule = Schedule {
            action: None,
            owner: Some(ScheduleOwner {
                module: "sin90".to_owned(),
                key: "daily-digest".to_owned(),
            }),
            user_suspended: false,
            system_disabled_reason: None,
            effective_enabled: true,
            disabled_by: None,
            ..user_row()
        };
        let json = serde_json::to_value(&schedule).unwrap();
        assert!(json.as_object().unwrap().contains_key("action"));
        assert_eq!(json["action"], Value::Null);
        assert_eq!(json["owner"]["module"], "sin90");
        assert_eq!(json["owner"]["key"], "daily-digest");
        let back: Schedule = serde_json::from_value(json).unwrap();
        assert_eq!(back, schedule);
    }
}

// ── Tools ────────────────────────────────────────────────────────────────────

/// The intrinsic side-effect category of a tool (H1) — the single declared
/// property the approval path reads, replacing the hardcoded name sets the
/// policy layer used to carry inline.
///
/// The point of the split is NOT finer labelling: it is that each class earns a
/// different exemption path. Only [`RiskClass::External`] is eligible for a
/// target-scoped standing grant (H4); `Exec` asks every single time, forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    /// No side effects — always allowed.
    ///
    /// Note this covers *network reads* (`http_fetch`): a GET changes nothing.
    /// Its danger is exfiltration, which is a taint-propagation problem, not a
    /// side-effect class — filing it under `External` would wrongly make it
    /// eligible for standing grants.
    Read,
    /// Mutates the local workspace — path-scoped and gated.
    WriteLocal,
    /// Runs commands. Always gated, never eligible for a standing grant.
    Exec,
    /// Side effects that leave this machine — the unattended-inbox hook and the
    /// only class a target-scoped standing grant may cover.
    External,
}

impl RiskClass {
    /// Anything but a pure read needs the approval path's attention.
    ///
    /// This is the ONLY definition of "needs approval" in the system:
    /// [`ToolInfo::requires_approval`] is derived from it so the two can never
    /// drift apart the way two hand-maintained lists do.
    pub const fn requires_approval(self) -> bool {
        !matches!(self, RiskClass::Read)
    }

    /// Whether a target-scoped standing grant (H4) may ever cover this class.
    pub const fn standing_grant_eligible(self) -> bool {
        matches!(self, RiskClass::External)
    }

    /// How far this class can escape human review — the axis a user-local
    /// override (H2) is allowed to move a tool *down* but not *up*.
    ///
    /// This is deliberately NOT a "how scary is it" ranking: `write_local` and
    /// `exec` are not comparable that way. It orders the classes by the only
    /// thing an override can abuse, namely how much review the class lets a
    /// call skip:
    ///
    /// - `Read` (3) — skips the gate entirely
    /// - `External` (2) — gated, but a standing grant can pre-answer it (H4)
    /// - `WriteLocal` (1) — gated, never grant-eligible
    /// - `Exec` (0) — gated, never grant-eligible, asked every single time
    pub const fn escape_rank(self) -> u8 {
        match self {
            RiskClass::Read => 3,
            RiskClass::External => 2,
            RiskClass::WriteLocal => 1,
            RiskClass::Exec => 0,
        }
    }
}

/// Non-exhaustive on purpose: construction must go through [`ToolInfo::new`],
/// which is what makes `requires_approval` a derived value rather than a second
/// thing to remember to set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ToolInfo {
    pub name: String,
    /// Open enum: builtin | mcp | module
    pub source: String,
    pub description: String,
    /// Declared side-effect class (H1). Additive field: absent in payloads from
    /// a pre-H1 daemon, where it defaults to the most conservative class rather
    /// than the most permissive one — an unlabelled tool is treated as if it
    /// reaches off the machine.
    #[serde(default = "default_risk_class")]
    pub risk_class: RiskClass,
    /// DERIVED from `risk_class` — kept as a wire field for pre-H1 clients.
    /// Never set it independently; [`ToolInfo::new`] is the only writer.
    #[serde(default)]
    pub requires_approval: bool,
    /// Fingerprint of the tool's definition and of the configuration of the
    /// server it comes from (D③-S1). Only external MCP tools have one; a
    /// standing grant or risk override given to such a tool holds only while
    /// this value stays the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_fingerprint: Option<String>,
}

const fn default_risk_class() -> RiskClass {
    RiskClass::External
}

impl ToolInfo {
    pub fn new(
        name: impl Into<String>,
        source: impl Into<String>,
        description: impl Into<String>,
        risk_class: RiskClass,
    ) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
            description: description.into(),
            risk_class,
            requires_approval: risk_class.requires_approval(),
            definition_fingerprint: None,
        }
    }

    #[must_use]
    pub fn with_definition_fingerprint(mut self, fingerprint: Option<String>) -> Self {
        self.definition_fingerprint = fingerprint;
        self
    }
}

#[cfg(test)]
mod risk_class_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn requires_approval_is_read_vs_everything_else() {
        assert!(!RiskClass::Read.requires_approval());
        assert!(RiskClass::WriteLocal.requires_approval());
        assert!(RiskClass::Exec.requires_approval());
        assert!(RiskClass::External.requires_approval());
    }

    /// H4's eligibility rule, asserted at its definition so a later edit that
    /// widens it has to delete a test that says why it is narrow.
    #[test]
    fn only_external_may_hold_a_standing_grant() {
        assert!(RiskClass::External.standing_grant_eligible());
        for class in [RiskClass::Read, RiskClass::WriteLocal, RiskClass::Exec] {
            assert!(
                !class.standing_grant_eligible(),
                "{class:?} must never be eligible — exec/write ask every time"
            );
        }
    }

    #[test]
    fn constructor_derives_the_wire_field() {
        for (class, expected) in [
            (RiskClass::Read, false),
            (RiskClass::WriteLocal, true),
            (RiskClass::Exec, true),
            (RiskClass::External, true),
        ] {
            let info = ToolInfo::new("t", "builtin", "d", class);
            assert_eq!(info.requires_approval, expected, "{class:?}");
            assert_eq!(info.risk_class, class);
        }
    }

    #[test]
    fn wire_names_are_snake_case() {
        let json = serde_json::to_value(ToolInfo::new(
            "fs_write",
            "builtin",
            "d",
            RiskClass::WriteLocal,
        ))
        .unwrap();
        assert_eq!(json["risk_class"], "write_local");
        assert_eq!(json["requires_approval"], true);
    }

    /// A payload from a pre-H1 daemon carries no `risk_class`. It must land on
    /// the most conservative class, NOT the most permissive one — an unlabelled
    /// tool is treated as if it reaches off the machine.
    #[test]
    fn missing_risk_class_defaults_fail_closed() {
        let info: ToolInfo = serde_json::from_value(serde_json::json!({
            "name": "legacy",
            "source": "mcp",
            "description": "",
            "requires_approval": false
        }))
        .unwrap();
        assert_eq!(info.risk_class, RiskClass::External);
        // The wire field deserializes as it was sent (false), which is exactly
        // why every decision point must read `risk_class`, never this field.
        assert!(!info.requires_approval);
        assert!(info.risk_class.requires_approval());
    }
}

#[cfg(test)]
mod chat_thinking_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn omitted_thinking_stays_off_the_wire_and_does_not_disable() {
        let raw = r#"{"messages":[{"role":"user","content":"你现在用的什么模型"}]}"#;
        let chat: ChatRequest = serde_json::from_str(raw).unwrap();
        assert!(chat.thinking.is_none());
        assert!(!ChatThinking::disables_native_thinking(chat.thinking));
        let value = serde_json::to_value(&chat).unwrap();
        assert!(value.get("thinking").is_none());
        assert_eq!(value["messages"][0]["content"], "你现在用的什么模型");

        let run: RunCreate = serde_json::from_str(r#"{"prompt":"你现在用的什么模型"}"#).unwrap();
        assert!(run.thinking.is_none());
        assert!(!ChatThinking::disables_native_thinking(run.thinking));
        assert!(
            serde_json::to_value(&run)
                .unwrap()
                .get("thinking")
                .is_none()
        );
    }

    #[test]
    fn direct_disables_native_thinking_and_deep_does_not() {
        let direct: ChatRequest = serde_json::from_str(
            r#"{"messages":[{"role":"user","content":"hi"}],"thinking":"direct"}"#,
        )
        .unwrap();
        assert_eq!(direct.thinking, Some(ChatThinking::Direct));
        assert!(ChatThinking::disables_native_thinking(direct.thinking));
        let deep: RunCreate = serde_json::from_str(r#"{"prompt":"hi","thinking":"deep"}"#).unwrap();
        assert_eq!(deep.thinking, Some(ChatThinking::Deep));
        assert!(!ChatThinking::disables_native_thinking(deep.thinking));
        assert_eq!(deep.prompt, "hi");
    }

    #[test]
    fn an_unknown_thinking_value_is_rejected() {
        assert!(
            serde_json::from_str::<ChatRequest>(
                r#"{"messages":[{"role":"user","content":"hi"}],"thinking":"fast"}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<RunCreate>(r#"{"prompt":"hi","thinking":null}"#).is_ok());
    }

    #[test]
    fn omitted_stream_stays_off_the_wire() {
        let chat: ChatRequest =
            serde_json::from_str(r#"{"messages":[{"role":"user","content":"hi"}]}"#).unwrap();
        assert!(!chat.stream);
        assert!(serde_json::to_value(&chat).unwrap().get("stream").is_none());

        let on: ChatRequest =
            serde_json::from_str(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true}"#)
                .unwrap();
        assert!(on.stream);
        assert_eq!(serde_json::to_value(on).unwrap()["stream"], true);
    }

    #[test]
    fn a_non_stream_response_omits_first_token_ms() {
        let response = ChatResponse {
            message: ChatMessage {
                role: "assistant".to_owned(),
                content: "ok".to_owned(),
            },
            usage: Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
                cost_usd: 0.0,
            },
            model_id: None,
            tier: None,
            latency_ms: Some(3),
            first_token_ms: None,
            memory_receipt: None,
            memory_error_code: None,
        };
        assert!(
            serde_json::to_value(response)
                .unwrap()
                .get("first_token_ms")
                .is_none()
        );
    }

    /// SW-3: the confirmation field was renamed `idoris_headroom_confirmed` →
    /// `headroom_confirmed`. Old clients still send the old name, accepted via
    /// `#[serde(alias)]`; serialization always emits the new name.
    #[test]
    fn headroom_confirmed_accepts_the_old_idoris_field_name() {
        let chat: ChatRequest = serde_json::from_str(
            r#"{"messages":[{"role":"user","content":"hi"}],"idoris_headroom_confirmed":true}"#,
        )
        .unwrap();
        assert!(chat.headroom_confirmed);

        let run: RunCreate =
            serde_json::from_str(r#"{"prompt":"hi","idoris_headroom_confirmed":true}"#).unwrap();
        assert!(run.headroom_confirmed);

        let body = serde_json::to_value(&run).unwrap();
        assert_eq!(body["headroom_confirmed"], true);
        assert!(body.get("idoris_headroom_confirmed").is_none());
    }
}
