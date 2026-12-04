//! Agent24 memory (M-D / D1).
//!
//! Two layers, both persisted in one SQLite file:
//! - **L0 KV store** ([`KvStore`]): a namespaced key/value store holding
//!   arbitrary JSON. Replaces the ad-hoc `module-state.ts` and is the
//!   substrate for higher layers.
//! - **Canonical session** ([`session`]): a session's conversation with
//!   threshold-triggered LLM-summary compaction, so an unbounded chat stays a
//!   bounded prompt.

pub mod artifact;
pub mod assertion;
pub mod condenser;
mod conn_phase;
pub mod consolidator;
pub mod disk_gate;
pub mod embedder;
pub mod eval;
#[cfg(test)]
mod eval_m1;
pub mod event;
pub mod hybrid;
pub mod knowledge;
pub mod reconcile;
pub mod rejections;
pub mod replay;
pub mod retriever;
pub mod session;
pub mod session_log;
pub mod trace;
pub mod vector;
pub mod wal_maintenance;
pub mod writer;

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use agent24_core::util::now_iso8601;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::Row;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("summarizer: {0}")]
    Summarizer(String),
    /// A stored event could not be decoded during replay. Carries the offending
    /// event's id + seq so one bad row is diagnosable, not an anonymous failure
    /// of a whole owner's history (review #116 B2).
    #[error("replay: {0}")]
    Replay(String),
    /// A [`condenser::Condenser`] returned an error (its error type is a bare
    /// `String`); the eval harness wraps it so a condense failure is a typed
    /// `MemoryError` like the rest.
    #[error("condenser: {0}")]
    Condenser(String),
    /// An [`vector::Embedder`] misbehaved — returned an identity that disagrees
    /// with its declared one, a vector whose length differs from `dims`, or a
    /// non-finite component (review #123 M1/M2/M3).
    #[error("embedder: {0}")]
    Embedder(String),
    /// T8.5b: `owner` is at its `mem_owner_quota` limit on the given
    /// `dimension` (`"rows"` or `"bytes"`). Raised by the `mem_events_bi_quota`
    /// trigger (migration 0014) as `RAISE(ABORT, 'mem_quota:rows'|'mem_quota:bytes')`
    /// and mapped here from the raw `sqlx::Error::Database` — see
    /// `event::map_quota_error` — so a caller can match this instead of parsing
    /// a SQLite error message. A precise replay of an id that already exists
    /// never reaches this: the trigger's `WHEN NOT EXISTS(...)` guard makes a
    /// true no-op replay skip the quota check entirely, at any usage level.
    #[error("quota exceeded for owner {owner:?}: {dimension} limit reached")]
    QuotaExceeded {
        owner: String,
        dimension: &'static str,
    },
    /// P1-02c (c2): a retraction was refused on a full partition because the
    /// serialized retraction payload `{"assertion_id":…}` exceeds the 256-byte
    /// cap of the retraction quota exemption (migration 0019). The test is on the
    /// SERIALIZED bytes, not the id length: a plain id is exempt up to 237 bytes,
    /// but an id with characters JSON escapes (`"`, `\`, control characters)
    /// crosses the cap sooner. Carries no owner key and no id on purpose.
    #[error("assertion id is too long to retract while the partition is full")]
    RetractIdTooLong,
    /// P1-02c (c4): the pre-write disk check refused the write — free space on
    /// the memory database's volume is under the floor for this write class
    /// (see [`disk_gate`]). Nothing was written.
    #[error("not enough free disk space on the memory volume")]
    DiskLow,
    /// P1-02c (c2b, W3): importing a session's legacy KV blob into the event log
    /// failed. The import is one transaction, so nothing was written and the
    /// session still has no events: the next call retries it from scratch (that
    /// absence IS the "import incomplete" mark — no extra state is needed).
    /// Wraps the cause so [`MemoryError::code`] still classifies it (the import
    /// writes N+2 rows and can hit the quota), while callers can tell "history
    /// could not be loaded" from "the history is empty".
    #[error("session import incomplete: {0}")]
    SessionImportIncomplete(Box<MemoryError>),
}

pub type Result<T> = std::result::Result<T, MemoryError>;

pub use conn_phase::{MemoryConn, OBSERVE_UNCLOSED, PhaseError, PhaseFault, embedded_version};

/// P1-02c (c2): the closed set of externally visible memory-failure codes.
///
/// This is the ONLY thing a failed write may reveal to an event stream, an HTTP
/// body or a module: a stable code, never the partition key and never
/// `MemoryError`'s `Display` (which spells the owner key out with `{owner:?}`).
/// `memory_disk_low` is produced by the pre-write disk check ([`disk_gate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryErrorCode {
    QuotaRows,
    QuotaBytes,
    DiskLow,
    DiskFull,
    ReservedKind,
    /// A retraction whose serialized `assertion.retracted` payload exceeds the
    /// 256-byte quota-exemption cap (migration 0019), so on a full
    /// partition it is charged as ordinary content and refused.
    RetractIdTooLong,
    Internal,
}

impl MemoryErrorCode {
    pub const ALL: [Self; 7] = [
        Self::QuotaRows,
        Self::QuotaBytes,
        Self::DiskLow,
        Self::DiskFull,
        Self::ReservedKind,
        Self::RetractIdTooLong,
        Self::Internal,
    ];

    /// The wire string. Stable: clients match on it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuotaRows => "memory_quota_rows",
            Self::QuotaBytes => "memory_quota_bytes",
            Self::DiskLow => "memory_disk_low",
            Self::DiskFull => "memory_disk_full",
            Self::ReservedKind => "memory_reserved_kind",
            Self::RetractIdTooLong => "memory_retract_id_too_long",
            Self::Internal => "memory_internal",
        }
    }

    /// The quota dimension (`"rows"` / `"bytes"`) when this is a quota code.
    pub fn dimension(self) -> Option<&'static str> {
        match self {
            Self::QuotaRows => Some("rows"),
            Self::QuotaBytes => Some("bytes"),
            _ => None,
        }
    }
}

impl std::fmt::Display for MemoryErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SQLite primary result code `SQLITE_FULL`: the disk (or `max_page_count`) is full.
const SQLITE_FULL: &str = "13";

impl MemoryError {
    /// Classify into the closed [`MemoryErrorCode`] set. Total: anything that is
    /// not a recognised quota / disk / reserved-kind failure is `Internal`.
    pub fn code(&self) -> MemoryErrorCode {
        match self {
            Self::QuotaExceeded { dimension, .. } if *dimension == "rows" => {
                MemoryErrorCode::QuotaRows
            }
            Self::QuotaExceeded { .. } => MemoryErrorCode::QuotaBytes,
            Self::RetractIdTooLong => MemoryErrorCode::RetractIdTooLong,
            Self::DiskLow => MemoryErrorCode::DiskLow,
            Self::SessionImportIncomplete(cause) => cause.code(),
            Self::Sqlx(sqlx::Error::Database(db))
                if db.code().as_deref() == Some(SQLITE_FULL)
                    || db.message().contains("database or disk is full") =>
            {
                MemoryErrorCode::DiskFull
            }
            _ => MemoryErrorCode::Internal,
        }
    }
}

/// T8.5c-P (design §3.2, v2 "sqlx 预取 High", v4 "常量口径 Medium" M1): the
/// SQLite connection option `SqliteConnectOptions::row_buffer_size` — the
/// capacity of the bounded channel sqlx-sqlite's worker thread blocking-sends
/// rows into ahead of a consumer's `.next()`. Deliberately smaller than the
/// sqlx default (50): it bounds how many rows [`event::EventLog::scan_stream`]
/// can have "in flight" (read from SQLite, not yet observed by the consumer)
/// at once, which is what keeps a cancelled or early-returning scan's
/// unobserved-row count small (see `event::ROW_BUFFER_MARGIN` in
/// `agent24d::os_memory_page`, which is this constant plus one — the extra
/// one is the row sqlx's worker thread may be blocked mid-send on when a
/// consumer stops pulling).
///
/// **The single shared source for this value.** Every pool that can produce an
/// [`event::EventLog`] — today [`KvStore::open`] and [`KvStore::open_memory`] —
/// MUST configure this same constant, and nowhere else may hardcode `8` (or
/// whatever this is changed to): a second call site that drifted from this one
/// would silently change the worker-thread lead behind `EventLog::scan_stream`
/// without changing the downstream `ROW_BUFFER_MARGIN` that accounts for it,
/// which is exactly the two-independent-configuration-sources bug T8.5c-P's
/// design doc (§3.2/§6.4, M4) requires this constant to make impossible.
pub const MEMORY_SQLITE_ROW_BUFFER_SIZE: usize = 8;

/// T8.5c-W-mount 决策 4: `KvStore::open`'s `max_connections` — the ONE source
/// this crate and `agent24d`'s OOP connection-admission `Semaphore`
/// (`KvStore::oop_admission`) both read to agree on how much headroom the
/// in-process path needs kept back. `u32` because that is what
/// `SqlitePoolOptions::max_connections` requires on sqlx 0.8; a permit count
/// is `usize`, so the one subtraction this constant feeds
/// (`KVSTORE_MAX_CONNECTIONS - 1`) is done in `u32` (no underflow: `5 - 1`)
/// and widened with `as usize` (lossless on every target this crate runs on).
pub const KVSTORE_MAX_CONNECTIONS: u32 = 5;

/// A clock `agent24-memory` can be told the time by, so a caller that needs to
/// verify "did this write really just happen" can hand it a controlled value
/// instead of racing `SystemTime::now()`. Same shape as
/// `agent24d::events_emit::Clock`/`agent24d::module_approval_broker::Clock` —
/// not shared code, but the same already-established answer to the same
/// problem, so [`touch_os_partition_last_seen`](KvStore::touch_os_partition_last_seen)
/// is not inventing a fourth one.
pub trait Clock: Send + Sync {
    fn now_epoch_secs(&self) -> u64;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_epoch_secs(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// One durably recorded domain-OS memory partition.
///
/// See `mem_os_partitions` (migrations 0012 and 0013) for why each field is
/// kept, and in particular why `module_name` and `first_seen_at` are write-once.
///
/// The row separates the LOGICAL identity (`org_id`, `space_id`) from the
/// PHYSICAL string it is stored under (`owner_key`) and from the encoding of
/// that string (`key_version`). Those are three different facts: the physical
/// key may be rewritten — that is what a key-version migration IS — while the
/// logical identity may not, because it is what the key encodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsPartitionRow {
    pub owner_key: String,
    pub key_version: String,
    pub org_id: String,
    pub space_id: String,
    pub logical_user: String,
    pub module_name: String,
    pub first_seen_at: String,
    /// `None`: this identity has been recorded (`record_os_partition`) but no
    /// mount has ever been confirmed successful for it
    /// (`touch_os_partition_last_seen`) — T8.5c-W-mount decision 5. Migration
    /// 0015 made the column nullable for exactly this state.
    pub last_seen_at: Option<String>,
    /// Distinguishes module-local spaces from the agent's personal space.
    pub space_kind: String,
}

/// The identity of a partition, as the kernel states it when recording one.
///
/// A struct rather than six `&str` parameters. Every field is a string and
/// several are plausible in each other's position, so a positional call is one
/// transposition away from attributing a partition to the wrong org — and the
/// catalog's whole job is attribution. The compiler cannot catch that; a named
/// field can.
#[derive(Debug, Clone, Copy)]
pub struct OsPartitionIdentity<'a> {
    /// The physical `scope_owner` string.
    pub owner_key: &'a str,
    /// The encoding of `owner_key`.
    pub key_version: &'a str,
    /// The organisation, from `mem_orgs`. Opaque — never parsed.
    pub org_id: &'a str,
    /// The container within that org.
    pub space_id: &'a str,
    /// The user this partition was created for.
    pub user: &'a str,
    /// The module's manifest name at first sight.
    pub module: &'a str,
}

/// Every table keyed by `scope_owner` that [`KvStore::rekey_os_partition`] does
/// NOT move — so it can refuse instead of orphaning them.
///
/// `mem_events` and `mem_checkpoints` are absent because they ARE moved. The
/// assertion FTS shadow is absent because it is trigger-maintained from
/// `mem_assertions`, which is here.
///
/// T8.5b's `mem_owner_usage` (migration 0014) is ALSO deliberately absent, for
/// the same "it is moved, not checked" reason — but it earns its own line
/// because the failure mode of getting this wrong is worse than for the tables
/// above. `mem_owner_usage` gets a row for essentially every `owner` that has
/// EVER written an event (the `mem_events_ai_usage` trigger creates one on
/// first insert), so almost every legacy partition already has one. Adding it
/// here would make rekey refuse almost every partition it is ever asked to
/// move, not just the rare one that genuinely still holds orphanable data. It
/// does not need checking because it is not orphanable: `mem_events_au_owner_usage`
/// (0014) is an `AFTER UPDATE OF scope_owner ON mem_events` trigger, so it
/// fires automatically, row by row, as part of `rekey_os_partition`'s own
/// `UPDATE mem_events SET scope_owner = ?` — the usage counters follow the
/// events they describe without `rekey_os_partition` knowing this table
/// exists. Do not "fix" this by adding `mem_owner_usage` here; that would
/// re-break the thing this comment exists to prevent.
///
/// A new owner-scoped table must be added to this list or explicitly moved.
/// Nothing enforces that mechanically — a schema-introspecting test was
/// considered and would have to encode the same list to know what to expect, so
/// it would restate this constant rather than check it.
const OTHER_OWNER_SCOPED_TABLES: &[&str] = &[
    "mem_artifacts",
    "mem_artifact_versions",
    "mem_assertions",
    "mem_consolidations",
    "mem_embeddings",
    "mem_instructions",
    "mem_trace_refs",
    "mem_trace_nodes",
];

/// One catalog row, read in the one place so two readers cannot disagree about
/// which column is which.
fn os_partition_row(r: &sqlx::sqlite::SqliteRow) -> OsPartitionRow {
    OsPartitionRow {
        owner_key: r.get("owner_key"),
        key_version: r.get("key_version"),
        org_id: r.get("org_id"),
        space_id: r.get("space_id"),
        logical_user: r.get("logical_user"),
        module_name: r.get("module_name"),
        first_seen_at: r.get("first_seen_at"),
        last_seen_at: r.get::<Option<String>, _>("last_seen_at"),
        space_kind: r.get("space_kind"),
    }
}

/// M1-T10: the `kv` namespace [`KvStore::memory_enabled`]/[`KvStore::set_memory_enabled`]
/// store the personal-memory switch under, keyed by owner.
pub const MEMORY_SETTINGS_NAMESPACE: &str = "memory_settings";

/// `owner`'s persistent personal-memory switch (M1-T10). Round-tripped
/// through the generic `kv` table via [`KvStore::fetch`]/[`KvStore::put`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySettings {
    pub enabled: bool,
}

/// Test-only pool access so `/health` can be checked against the migration
/// table without making the pool part of the supported API.
#[doc(hidden)]
pub mod test_hooks {
    pub fn pool(store: &super::KvStore) -> &sqlx::SqlitePool {
        &store.pool
    }

    /// Hybrid retriever with a test embedder. Production code uses
    /// [`super::KvStore::local_hybrid`], which only accepts the loopback embedder.
    pub fn hybrid_retriever(
        store: &super::KvStore,
        embedder: std::sync::Arc<dyn super::vector::Embedder>,
    ) -> super::hybrid::HybridRetriever {
        store.hybrid_retriever(embedder)
    }
}

/// L0: a namespaced JSON key-value store over SQLite (WAL, 5s busy timeout).
#[derive(Clone)]
pub struct KvStore {
    pool: SqlitePool,
    /// `Some` iff this store came from [`KvStore::open`] (file-backed,
    /// multiple connections, WAL). [`KvStore::open_memory`] is always `None`
    /// — NOT because its pool "is not a shared pool" (it is: one `SqlitePool`,
    /// every `KvStore` clone's handle points at it, and callers queue on its
    /// one connection) but because that shared pool has exactly one
    /// connection, the in-process path already needs it, and
    /// `max_connections - 1 = 0` leaves nothing to lend an out-of-process
    /// caller (T8.5c-P-pagination-cursor.md §13). `0` permits is not "less
    /// headroom", it is "no headroom exists to give".
    ///
    /// Private: the only way to read it is [`KvStore::oop_admission`] — this
    /// is T8.5c-W-mount decision 4's fix for the earlier design (where a
    /// caller passed a `Semaphore` in and nothing stopped it from pairing the
    /// wrong one with the wrong pool). The ephemeral/file-backed split is now
    /// guaranteed by the two constructors below, not by caller convention.
    oop_admission: Option<Arc<tokio::sync::Semaphore>>,
    /// P1-02c c3: lazily started bounded audit queue (shared by every clone).
    rejection_queue: Arc<std::sync::OnceLock<Arc<rejections::QueuedRejections>>>,
    /// P1-02c c4: pre-write disk check, bound to this database's volume.
    /// Disabled for [`KvStore::open_memory`].
    disk: disk_gate::DiskGate,
}

impl KvStore {
    /// Open (creating if needed) a database file and run migrations.
    pub async fn open(path: &Path) -> Result<Self> {
        MemoryConn::migrate(path, PhaseFault::none())
            .await
            .map(MemoryConn::into_kv)
            .map_err(|err| err.source)
    }

    /// In-memory database for tests. A single connection: every `:memory:`
    /// connection is a distinct database.
    pub async fn open_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")?
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5))
            // Same shared constant as `open` — see its comment there. Tests
            // that exercise `EventLog::scan_stream`'s row-lookahead bound
            // (T8.5c-P judgement 9c-adjacent behaviour) run against
            // `open_memory`, so this path must not silently default to 50.
            .row_buffer_size(MEMORY_SQLITE_ROW_BUFFER_SIZE);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Self::rebuild_fts_if_needed(&pool).await?;
        // T8.5c-W-mount decision 4: this pool's one connection is already
        // needed by the in-process path, so there is no headroom to lend an
        // out-of-process caller — `oop_admission` stays `None`, not
        // `Some(Semaphore::new(0))` (a permit count of zero would make every
        // OOP memory call hang at `acquire()` instead of being told plainly
        // there is no capability).
        Ok(Self {
            pool,
            oop_admission: None,
            rejection_queue: Default::default(),
            disk: disk_gate::DiskGate::disabled(),
        })
    }

    /// Latest successful migration in `_sqlx_migrations`, or 0 when none
    /// has been applied. This is the memory-database watermark `/health` reports.
    pub async fn latest_applied_migration(&self) -> Result<i64> {
        let version: Option<i64> =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&self.pool)
                .await?;
        Ok(version.unwrap_or(0))
    }

    /// Replace the disk gate (tests inject a fake probe and clock here).
    pub fn with_disk_gate(mut self, gate: disk_gate::DiskGate) -> Self {
        self.disk = gate;
        self
    }

    /// Crate-internal pool, so a caller can hold one `BEGIN IMMEDIATE` across
    /// a read and the write of the same row.
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub(crate) async fn rebuild_fts_if_needed(pool: &SqlitePool) -> Result<()> {
        let marker: Option<String> =
            sqlx::query_scalar("SELECT v FROM mem_fts_state WHERE k = 'needs_rebuild'")
                .fetch_optional(pool)
                .await?;
        if marker.as_deref() == Some("1") {
            retriever::FtsRetriever::new(pool.clone()).rebuild().await?;
        }
        Ok(())
    }

    /// T8.5c-W-mount decision 4: the daemon-level connection-admission
    /// permit for out-of-process `_a24/memory/private/*` calls — `Some` iff
    /// this store is file-backed. Returns a clone (it is an `Arc`) because
    /// the caller (`agent24d::MemoryLease::admission`) needs an owned handle
    /// it can hold across an `.await`.
    pub fn oop_admission(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        self.oop_admission.clone()
    }

    /// An [`event::EventLog`] over the SAME database file — MD-2's append-only
    /// episodic authority shares the KV store's pool. (Same file, NOT the same
    /// transaction: `EventLog` runs its own statements on the pool, so a caller
    /// cannot yet atomically commit a KV write and an append together — that
    /// cross-store transaction seam is MD-2b work.)
    pub fn events(&self) -> event::EventLog {
        event::EventLog::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// P1-02c c3: the failed-write audit trail and session-gap ranges.
    pub fn rejections(&self) -> rejections::Rejections {
        rejections::Rejections::new(self.pool.clone())
    }

    /// The bounded, asynchronous audit queue: callers `enqueue` and never wait
    /// on the audit write. Must first be called from inside a tokio runtime.
    pub fn queued_rejections(&self) -> Arc<rejections::QueuedRejections> {
        if tokio::runtime::Handle::try_current().is_err() {
            // No runtime to host the worker: hand back an inert queue (every
            // enqueue is counted as dropped) and do not cache it.
            return Arc::new(
                self.rejections()
                    .spawn_queue(rejections::QUEUE_CAPACITY, self.oop_admission.clone()),
            );
        }
        self.rejection_queue
            .get_or_init(|| {
                Arc::new(
                    self.rejections()
                        .spawn_queue(rejections::QUEUE_CAPACITY, self.oop_admission.clone()),
                )
            })
            .clone()
    }

    /// A session event-log writer over this store's database.
    pub fn session_log(&self) -> session_log::SessionLog {
        session_log::SessionLog::new(self.pool.clone(), self.disk.clone())
    }

    /// An [`artifact::ArtifactCas`] over the SAME database file — MD-2b's
    /// CAS-versioned editable-content authority shares the KV store's pool.
    pub fn artifacts(&self) -> artifact::ArtifactCas {
        artifact::ArtifactCas::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// An [`assertion::AssertionLedger`] over the SAME database file — MD-3a's
    /// bi-temporal semantic authority shares the KV store's pool.
    pub fn assertions(&self) -> assertion::AssertionLedger {
        assertion::AssertionLedger::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// Retract an assertion and append its event in the same transaction.
    pub async fn forget(&self, owner: &str, id: &str, at: &str) -> Result<assertion::Forget> {
        // Retraction has its own, lower floor (16 MiB) — see `disk_gate`.
        self.disk.check(disk_gate::WriteClass::Retract)?;
        assertion::forget(&self.pool, owner, id, at).await
    }

    /// M1-T10: `owner`'s persistent personal-memory switch. `Ok(true)` (the
    /// default) when the owner has never set one — a fresh owner's memory is
    /// ON, never silently paused. Stored in the generic `kv` table (namespace
    /// [`MEMORY_SETTINGS_NAMESPACE`]), so it survives a daemon restart the
    /// same way every other `kv` row does.
    pub async fn memory_enabled(&self, owner: &str) -> Result<bool> {
        Ok(self
            .fetch::<MemorySettings>(MEMORY_SETTINGS_NAMESPACE, owner)
            .await?
            .is_none_or(|s| s.enabled))
    }

    /// Set `owner`'s persistent personal-memory switch (M1-T10). Turning it
    /// off stops new writes and cross-session recall from the moment this
    /// returns — the two gates that check it are `agent24_agent::retain::persist`
    /// (writes) and `agent24_agent::SessionMemory::recall` (cross-session
    /// recall), neither of which lives in this crate — but never touches
    /// existing assertions: the switch is a gate on future reads/writes, not
    /// a purge.
    pub async fn set_memory_enabled(&self, owner: &str, enabled: bool) -> Result<()> {
        self.put(
            MEMORY_SETTINGS_NAMESPACE,
            owner,
            &MemorySettings { enabled },
        )
        .await
    }

    /// An [`retriever::FtsRetriever`] over the SAME database file — MD-3b's
    /// full-text projection over the assertion ledger.
    pub fn retriever(&self) -> retriever::FtsRetriever {
        retriever::FtsRetriever::new(self.pool.clone())
    }

    /// A [`writer::WriteGate`] over the SAME database file — MD-4's governance
    /// write-gate, committing an assertion and its audit event atomically.
    pub fn write_gate(&self) -> writer::WriteGate {
        writer::WriteGate::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// An [`consolidator::EventConsolidator`] over the SAME database file — MD-5's
    /// consolidation loop, with the default deterministic [`consolidator::CountSynth`].
    pub fn consolidator(&self) -> consolidator::EventConsolidator<consolidator::CountSynth> {
        consolidator::EventConsolidator::new(self.pool.clone(), consolidator::CountSynth)
            .with_gate(self.disk.clone())
    }

    /// An [`knowledge::InstructionStore`] over the SAME database file — MD-7's
    /// layered instruction/knowledge layer with a review-gated auto-memory inbox.
    pub fn knowledge(&self) -> knowledge::InstructionStore {
        knowledge::InstructionStore::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// A [`trace::SymbolicTrace`] over the SAME database file — MD-8's symbolic
    /// task trace (full bodies spilled to refs, prompt keeps symbols + drill-down).
    pub fn trace(&self) -> trace::SymbolicTrace {
        trace::SymbolicTrace::new(self.pool.clone()).with_gate(self.disk.clone())
    }

    /// A [`vector::VectorRetriever`] over the SAME database file with a chosen
    /// [`vector::Embedder`] (MD-6). The embedder is caller-supplied
    /// ([`embedder::LocalEmbedder`] once the daemon wires it) so the store never
    /// hard-depends on a model process being up.
    pub fn vector_retriever<E: vector::Embedder + Clone>(
        &self,
        embedder: E,
    ) -> vector::VectorRetriever<E> {
        vector::VectorRetriever::new(self.pool.clone(), embedder)
    }

    /// Hybrid recall bound to the loopback embedder. The breaker state lives in
    /// the returned value, so keep one per owner rather than one per query.
    pub fn local_hybrid(
        &self,
        embedder: std::sync::Arc<embedder::LocalEmbedder>,
    ) -> hybrid::HybridRetriever {
        use vector::Embedder;
        let embedder: std::sync::Arc<dyn Embedder> = embedder;
        self.hybrid_retriever(embedder)
    }

    /// A [`hybrid::HybridRetriever`] (FTS + vector, RRF) over the SAME database
    /// file. Crate-private so a caller outside this crate cannot pass an
    /// arbitrary embedder (review #1847 M1). Production uses [`Self::local_hybrid`].
    pub(crate) fn hybrid_retriever(
        &self,
        embedder: std::sync::Arc<dyn vector::Embedder>,
    ) -> hybrid::HybridRetriever {
        hybrid::HybridRetriever::new(self.pool.clone(), embedder)
    }

    /// Delete every embedding row stored for `owner`, across models and
    /// revisions. A later [`vector::VectorRetriever::reindex`] fills the
    /// current key back in. This is a standalone statement and there is no
    /// `AFTER DELETE` trigger on `mem_assertions`, so full-account purge must
    /// fence the owner first and delete the facts and their vectors in one
    /// transaction; otherwise a concurrent reindex can re-insert rows that
    /// nothing later removes. The purge body itself is a separate change.
    pub async fn delete_owner_embeddings(&self, owner: &str) -> Result<u64> {
        vector::delete_owner_rows(&self.pool, owner).await
    }

    /// Ensure that `owner_key` is durably recorded as the memory partition of
    /// `(user, module)`. Does **not** advance `last_seen_at` — T8.5c-W-mount
    /// decision 5: this call happens before the kernel knows whether the
    /// module will actually mount successfully, so it must not make the
    /// durable catalog claim a partition is "just seen active" until
    /// [`touch_os_partition_last_seen`](Self::touch_os_partition_last_seen)
    /// says so for real. A first-time identity gets `last_seen_at = NULL`
    /// (migration 0015 made the column nullable for exactly this); a repeat
    /// call leaves an existing `last_seen_at` exactly as it was.
    ///
    /// Idempotent, and **write-once on the immutable columns**: a repeat call
    /// with the same identity is a no-op on every column, because
    /// `first_seen_at` and `module_name` exist to say what a partition
    /// ORIGINALLY was. A module rename must leave the old row intact — that
    /// row is the only thing that can tell a later migration what
    /// `…os:calendar` used to mean.
    ///
    /// A repeat call that DISAGREES about `key_version`, `org_id`, `space_id` or
    /// `module_name` is a [`MemoryError::Conflict`], not an update and not a
    /// silent success. The first version treated every conflict as success and
    /// updated only `last_seen_at`, so a key whose stored identity had drifted —
    /// through a future key-encoder change, another kernel caller, or corruption —
    /// would still return `Ok`, the kernel would hand out the handle, and the
    /// catalog would go on attributing new rows to the old identity. A catalog
    /// that reports success while disagreeing with itself is worse than no
    /// catalog, because the caller is entitled to believe it.
    ///
    /// # `logical_user` is NOT part of that identity, and cannot be
    ///
    /// It records which user first caused the partition to exist, write-once
    /// like `module_name` and `first_seen_at`. Guarding on it looked right and
    /// broke the entire point of F8, which review caught: a partition is owned
    /// by an (org, space), so every member of that org derives the SAME key. If
    /// the upsert demanded that the mounting user match the creator, then the
    /// day an org gained a second member, that member's mount would affect zero
    /// rows, return a conflict, and be refused the memory capability for good —
    /// while the code claimed to have made a second member cheap.
    ///
    /// The identity a key encodes is `(org_id, space_id)`. Who walked up to it
    /// is not part of it.
    pub async fn record_os_partition(&self, id: OsPartitionIdentity<'_>) -> Result<()> {
        self.record_partition(id, "module").await
    }

    /// Record the authenticated user's personal partition. Its reserved module
    /// name is intentionally outside the manifest-name grammar.
    pub async fn record_personal_partition(&self, id: OsPartitionIdentity<'_>) -> Result<()> {
        if id.module != "@agent" {
            return Err(MemoryError::Conflict(
                "personal partition module must be @agent".into(),
            ));
        }
        self.record_partition(id, "personal").await
    }

    async fn record_partition(&self, id: OsPartitionIdentity<'_>, kind: &str) -> Result<()> {
        // Dropping `logical_user` from the guard let a non-member be recorded as
        // a partition's creator, which review caught: the kernel's own path
        // resolves the org by membership first, so it could not happen there —
        // but this is a public API, and "the only caller today does it right" is
        // not a property. A creator who is not in the org makes the provenance
        // column a lie in the one place it is the whole point.
        let member: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM mem_org_members WHERE org_id = ? AND user_id = ?",
        )
        .bind(id.org_id)
        .bind(id.user)
        .fetch_one(&self.pool)
        .await?;
        if member == 0 {
            return Err(MemoryError::Conflict(format!(
                "user {:?} is not a member of org {:?}; a partition cannot record a \
                 creator who does not belong to the org that owns it",
                id.user, id.org_id
            )));
        }
        let now = now_iso8601();
        // The guarded arm updates ZERO rows when the immutable columns disagree,
        // which is how the disagreement is detected: SQLite reports the conflict
        // as "handled" either way, so `rows_affected()` is the only signal.
        //
        // INSERT binds a literal NULL for `last_seen_at` (not `now` — that was
        // the T8.5c-W-mount decision-5 bug: it made a first-time, never-mounted
        // identity read as "just active"). The ON CONFLICT arm's SET target is
        // a self-assignment (`first_seen_at = first_seen_at`): the conflict is
        // detected by the WHERE clause + `rows_affected()`, not by which column
        // the SET targets, and this arm must not touch `last_seen_at` either.
        let res = sqlx::query(
            "INSERT INTO mem_os_partitions
                 (owner_key, key_version, org_id, space_id, logical_user,
                  module_name, first_seen_at, last_seen_at, space_kind)
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL, ?)
             ON CONFLICT(owner_key) DO UPDATE SET first_seen_at = first_seen_at
               WHERE key_version = excluded.key_version
                 AND org_id = excluded.org_id
                 AND space_id = excluded.space_id
                 AND module_name = excluded.module_name
                 AND space_kind = excluded.space_kind",
        )
        .bind(id.owner_key)
        .bind(id.key_version)
        .bind(id.org_id)
        .bind(id.space_id)
        .bind(id.user)
        .bind(id.module)
        .bind(&now)
        .bind(kind)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(crate::MemoryError::Conflict(format!(
                "memory partition {:?} is already recorded with a different identity \
                 than ({}, {}, {}, {}) — refusing to re-attribute it",
                id.owner_key, id.key_version, id.org_id, id.space_id, id.module
            )));
        }
        Ok(())
    }

    /// Advance `owner_key`'s `last_seen_at` to `clock.now_epoch_secs()`. The
    /// **only** method allowed to change this column —
    /// [`record_os_partition`](Self::record_os_partition) deliberately does
    /// not. For a row whose `last_seen_at` was `NULL`, this is the first real
    /// value it ever receives.
    ///
    /// `Err` if no row matched `owner_key` — a caller asking to advance a
    /// row that is not there is not the same fact as "advanced it", and
    /// `Ok(())` on zero rows affected would let that difference disappear
    /// silently (the caller, `OsMemoryCatalog::mark_mounted`, relies on this
    /// to decide whether to warn rather than assume the touch landed).
    pub async fn touch_os_partition_last_seen(
        &self,
        owner_key: &str,
        clock: &dyn Clock,
    ) -> Result<()> {
        let res = sqlx::query("UPDATE mem_os_partitions SET last_seen_at = ? WHERE owner_key = ?")
            .bind(agent24_core::util::iso8601_from_epoch_secs(
                clock.now_epoch_secs(),
            ))
            .bind(owner_key)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(MemoryError::NotFound(format!(
                "memory partition {owner_key:?} has no recorded row to touch — \
                 ensure_recorded must run before mark_mounted for it"
            )));
        }
        Ok(())
    }

    /// The org `user` acts in, creating it on first sight.
    ///
    /// This is the seam the whole F8 design rests on, so it is worth being
    /// precise about what it does and does not decide.
    ///
    /// It RESOLVES BY MEMBERSHIP. The org id is opaque and generated; nothing
    /// derives it from the user's name and nothing parses it back. That is what
    /// keeps `v2` terminal for this dimension: adding members to an org, or
    /// renaming it, changes rows and never touches a key. The rejected
    /// alternative was `org_id = "u:" || user`, which reintroduces the defect F8
    /// exists to fix one level up — an org whose identity is a function of a
    /// user has to be re-issued the day it gains a second member, and its id is
    /// baked into every owner key.
    ///
    /// It FAILS CLOSED on ambiguity. A user in two orgs has no single answer,
    /// and picking one — the first, the newest, the alphabetically smallest —
    /// would silently bind every partition to an arbitrary org. There is no path
    /// that creates a second membership today; when there is, the caller will
    /// have to say WHICH org it is acting in, and this returning an error is
    /// what forces that rather than letting a default settle in.
    pub async fn ensure_org_for_user(&self, user: &str) -> Result<String> {
        if user.trim().is_empty() {
            return Err(MemoryError::Conflict(
                "cannot resolve an org for a blank user".into(),
            ));
        }
        if let Some(found) = self.resolve_org_for_user(user).await? {
            return Ok(found);
        }
        // Creating it is guarded against a concurrent creator, because losing that
        // race is not a retry — it is PERMANENT. Two callers that each minted a
        // fresh ULID would leave the user in two orgs, which is the ambiguity
        // above, which means every later resolve fails and the memory capability
        // is withheld from every module for good. A transient race producing an
        // unrecoverable state is worth a guard even where only one caller exists
        // today.
        //
        // The membership insert is the one that decides. It writes only if this
        // user still has no org, so exactly one of two racing transactions can
        // affect a row; the loser rolls back — taking its orphan `mem_orgs` row
        // with it, which is why the org is inserted inside the same transaction
        // rather than before it — and re-reads the winner's answer.
        let now = now_iso8601();
        let org_id = format!("org_{}", agent24_core::util::ulid());
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO mem_orgs (org_id, display_name, created_at) VALUES (?, ?, ?)")
            .bind(&org_id)
            .bind(user)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        let claimed = sqlx::query(
            "INSERT INTO mem_org_members (org_id, user_id, joined_at)
             SELECT ?, ?, ?
             WHERE NOT EXISTS (SELECT 1 FROM mem_org_members WHERE user_id = ?)",
        )
        .bind(&org_id)
        .bind(user)
        .bind(&now)
        .bind(user)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if claimed == 0 {
            tx.rollback().await?;
            // Read the winner's answer rather than assume it. One re-read, NOT a
            // recursive call: the losing branch is reachable only because a
            // membership row now exists, so there is nothing left to create and a
            // second attempt could only loop.
            return self.resolve_org_for_user(user).await?.ok_or_else(|| {
                MemoryError::Conflict(format!(
                    "another writer claimed the org for {user:?} and then removed it"
                ))
            });
        }
        tx.commit().await?;
        Ok(org_id)
    }

    /// Add `user` to `org`, if `user` has no org yet. Idempotent.
    ///
    /// The only way membership grows — and it has NO production caller. The
    /// daemon creates one org for its one user and never calls this.
    ///
    /// It exists so that the storage model's support for several members is
    /// exercised by something rather than merely asserted, and so that a future
    /// membership workflow has a primitive to build on. Read every "second
    /// member" sentence in this crate as a claim about what the model ADMITS,
    /// not about behaviour a user can reach today; the kernel-side module docs
    /// in `agent24d::os_memory` say so at length.
    ///
    /// # It REFUSES a user who already belongs to a different org, and that
    /// refusal is the honest half of the feature
    ///
    /// The first version did not, which review caught as worse than useless: a
    /// user who has ever started the daemon already has their own org, so adding
    /// them to a second one gave them two memberships,
    /// [`Self::ensure_org_for_user`] then failed on the ambiguity by design, and
    /// `MemoryLease::open` withheld memory from EVERY module on their next
    /// startup. An API added to demonstrate that a second member is cheap would
    /// have broken every realistic second member — the population it was for.
    /// Its test passed only because the Bob in it had never existed before.
    ///
    /// So what is actually delivered is narrower than "orgs can gain members":
    /// **a user with no org of their own can be placed in one.** Moving an
    /// established user into another org additionally requires deciding what
    /// becomes of the partitions their own org already owns — merge, migrate,
    /// abandon — and which org they then act in. Those are policy questions, and
    /// there is no policy layer. This refusing is what keeps that decision from
    /// being made accidentally, by silently disabling someone's memory.
    ///
    /// **It performs no authorisation, because there is nothing to perform.**
    /// There is no policy layer, no roles, and no notion of who may grow an org;
    /// this is a storage operation, and the kernel does not call it. When a
    /// decision point exists, this is one of the call sites that must go through
    /// it — adding a member changes who can reach every space the org owns.
    pub async fn add_org_member(&self, org_id: &str, user: &str) -> Result<()> {
        if user.trim().is_empty() {
            return Err(MemoryError::Conflict(
                "cannot add a blank user to an org".into(),
            ));
        }
        // ONE statement decides, for the reason `ensure_org_for_user` uses the
        // same shape: a check followed by an insert is a race, and review caught
        // that the first version of this refusal had exactly that gap. Two
        // concurrent calls adding an unassigned user to different orgs would both
        // read "no membership" and both insert — producing the two-org state this
        // function exists to refuse, by way of the refusal itself. The race with
        // `ensure_org_for_user` minting an org concurrently is the same shape.
        //
        // `ON CONFLICT(org_id, user_id) DO NOTHING` cannot cover it: the schema
        // deliberately allows one user in several orgs, so that conflict target
        // never fires for the case that matters.
        let inserted = sqlx::query(
            "INSERT INTO mem_org_members (org_id, user_id, joined_at)
             SELECT ?, ?, ?
             WHERE NOT EXISTS (SELECT 1 FROM mem_org_members WHERE user_id = ?)",
        )
        .bind(org_id)
        .bind(user)
        .bind(now_iso8601())
        .bind(user)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if inserted == 1 {
            return Ok(());
        }
        // Zero rows means the user already had a membership. Which one decides
        // whether this call was idempotent or is the refusal — and reading it
        // back is the only way to know, since the statement above cannot say.
        match self.resolve_org_for_user(user).await? {
            Some(existing) if existing == org_id => Ok(()),
            Some(existing) => Err(MemoryError::Conflict(format!(
                "user {user:?} already belongs to org {existing:?}; moving them to \
                 {org_id:?} needs a decision about the partitions {existing:?} owns and \
                 about which org they then act in, and there is no policy layer to make \
                 it. Refusing rather than leaving them in two orgs, which would make \
                 their org unresolvable and withhold memory from every module"
            ))),
            // Nothing inserted and no membership found: only reachable if another
            // writer removed one between the two statements. Reported rather than
            // retried, because a membership disappearing under this call is not a
            // state this function can reason about.
            None => Err(MemoryError::Conflict(format!(
                "membership for {user:?} changed underneath this call"
            ))),
        }
    }

    /// The single org `user` belongs to, or `None` if they belong to none.
    ///
    /// `Err` on more than one — see [`Self::ensure_org_for_user`] for why an
    /// ambiguous membership must not resolve to a choice.
    async fn resolve_org_for_user(&self, user: &str) -> Result<Option<String>> {
        let existing: Vec<String> =
            sqlx::query("SELECT org_id FROM mem_org_members WHERE user_id = ? ORDER BY org_id ASC")
                .bind(user)
                .fetch_all(&self.pool)
                .await?
                .iter()
                .map(|r| r.get::<String, _>("org_id"))
                .collect();
        match existing.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(one.clone())),
            many => Err(MemoryError::Conflict(format!(
                "user {user:?} belongs to {} orgs ({many:?}); the caller must say \
                 which one it is acting in rather than have one chosen for it",
                many.len()
            ))),
        }
    }

    /// Every partition recorded under `key_version`, oldest first.
    ///
    /// What drives a key-version migration: the explicit list the F1 review
    /// insisted on, instead of prefix-matching strings that contain NUL.
    pub async fn os_partitions_with_key_version(
        &self,
        key_version: &str,
    ) -> Result<Vec<OsPartitionRow>> {
        let rows = sqlx::query(
            "SELECT owner_key, key_version, org_id, space_id, logical_user,
                    module_name, first_seen_at, last_seen_at, space_kind
             FROM mem_os_partitions WHERE key_version = ?
             ORDER BY first_seen_at ASC, owner_key ASC",
        )
        .bind(key_version)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(os_partition_row).collect())
    }

    /// Move a partition from `old_key` to `new_key`, atomically with its EVENT
    /// rows and its projection bookmarks — and only those.
    ///
    /// Returns how many events moved.
    ///
    /// # It refuses rather than move the other eight owner-scoped tables
    ///
    /// `scope_owner` also keys `mem_artifacts`, `mem_artifact_versions`,
    /// `mem_assertions` (plus its trigger-maintained FTS shadow),
    /// `mem_consolidations`, `mem_embeddings`, `mem_instructions`,
    /// `mem_trace_refs` and `mem_trace_nodes`. This moves NONE of them. It
    /// instead refuses to run when any of them holds a row under `old_key`.
    ///
    /// The first version of this doc said "atomically with its rows" while
    /// touching two tables of ten, which review called correctly: after such a
    /// commit the catalog would point at `new_key` while artifacts, assertions
    /// and traces stayed behind, orphaned silently rather than loudly.
    ///
    /// Refusing is the right shape rather than a smaller one. No MODULE can put
    /// a row in those tables under a partition key: a domain OS is handed only
    /// an `EventLog`, so `remember` can write nowhere else. A mover for them
    /// would therefore be code with no caller, written against a guess about
    /// what a future writer would need — and the assertion FTS shadow alone
    /// needs its own handling. A refusal is a fact this function can check.
    ///
    /// **That is a claim about modules, not about this crate.** Review was right
    /// to draw the line: [`KvStore`] publicly exposes `artifacts()`,
    /// `assertions()`, `knowledge()`, `trace()` and the rest, all of which take
    /// a caller-supplied owner, so a root-level caller CAN construct the state
    /// this refuses on. If one ever has, the consequence is real and worth
    /// stating: the sweep refuses that partition on every startup, and the module
    /// mounts without memory until a human moves those rows. That is a worse
    /// outcome than a migration and a better one than silent data loss, and it is
    /// not a complete migration strategy — it is a stop, with a log line naming
    /// the table, so that whoever hits it knows exactly what to move.
    ///
    /// # Why this is one transaction and not two statements
    ///
    /// The catalog row and the event rows are the same fact stated twice. If the
    /// catalog moved and the events did not, the kernel would hand a module a
    /// handle onto an EMPTY partition while its memories sat under a key nothing
    /// points at any more — data that is not lost, not reachable, and no longer
    /// discoverable, which is precisely the orphaning the catalog exists to
    /// prevent. If the events moved and the catalog did not, the next startup
    /// would try the migration again and find the source empty.
    ///
    /// # The occupied-key check is a DIAGNOSTIC, not the safety property
    ///
    /// Stated precisely because the first version of this comment claimed
    /// otherwise, and a mutation check caught it: deleting the check below left
    /// every test passing. It had to — `owner_key` is the catalog's PRIMARY KEY,
    /// so the catalog `UPDATE` fails on its own, and because both statements are
    /// in one transaction the event move rolls back with it. What actually keeps
    /// two partitions from merging is the primary key plus the transaction.
    ///
    /// The check earns its place for a smaller reason: it turns a raw
    /// `SQLITE_CONSTRAINT` from a caller-facing API into a typed `Conflict` that
    /// says which two keys collided, and it declines to rewrite a partition's
    /// worth of events before finding out. Do not upgrade that description — and
    /// do not remove the transaction on the grounds that this check makes it
    /// unnecessary, because it is the other way round.
    pub async fn rekey_os_partition(
        &self,
        old_key: &str,
        new_key: &str,
        new_key_version: &str,
    ) -> Result<u64> {
        if old_key == new_key {
            return Err(MemoryError::Conflict(format!(
                "re-key of {old_key:?} to itself"
            )));
        }
        let mut tx = self.pool.begin().await?;
        // Checked inside the transaction so the check and the move see one
        // consistent snapshot. That is ALL it buys, and the previous version of
        // this comment claimed fencing it does not do: nothing stops a writer
        // that was blocked on this transaction from inserting under `old_key`
        // immediately after it commits, and nothing could — none of these tables
        // has a foreign key to `mem_os_partitions.owner_key`, so the database has
        // no way to know a key is retired.
        //
        // What makes that safe today is not this loop. It is WHEN the sweep runs:
        // `MemoryLease::open` calls it during startup, before a single module has
        // been mounted, so there is no module code running to race with. Preserve
        // that ordering; this check cannot substitute for it.
        for table in OTHER_OWNER_SCOPED_TABLES {
            let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE scope_owner = ?"
            )))
            .bind(old_key)
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 {
                return Err(MemoryError::Conflict(format!(
                    "cannot re-key {old_key:?}: {table} holds {n} row(s) under it, and \
                     this function moves only events and checkpoints. Moving a partition \
                     while leaving those behind would orphan them silently — teach this \
                     function to move {table} before allowing it"
                )));
            }
        }
        let taken: Option<String> =
            sqlx::query("SELECT owner_key FROM mem_os_partitions WHERE owner_key = ?")
                .bind(new_key)
                .fetch_optional(&mut *tx)
                .await?
                .map(|r| r.get("owner_key"));
        if taken.is_some() {
            return Err(MemoryError::Conflict(format!(
                "cannot re-key {old_key:?}: {new_key:?} is already a recorded partition, \
                 and merging two partitions is exactly the cross-partition leak this \
                 catalog exists to prevent"
            )));
        }
        let moved = sqlx::query("UPDATE mem_events SET scope_owner = ? WHERE scope_owner = ?")
            .bind(new_key)
            .bind(old_key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        // Projection bookmarks are owner-scoped too (0010), so they move with the
        // partition or they point at an owner that no longer exists.
        //
        // Nothing consumes a module's events today, so this moves zero rows in
        // practice — which is the reason to write it now rather than the reason
        // to skip it. "The table happens to be empty" is a fact about this week,
        // not a property of the re-key, and a consumer added later would leave
        // its bookmark behind silently. Losing one is survivable (0010 says so:
        // a lost checkpoint means re-folding from seq 0, correct but slower);
        // a bookmark stranded under a dead owner while a fresh one starts at 0
        // for the live key is the same cost with an orphan row left over.
        sqlx::query("UPDATE mem_checkpoints SET scope_owner = ? WHERE scope_owner = ?")
            .bind(new_key)
            .bind(old_key)
            .execute(&mut *tx)
            .await?;
        let updated = sqlx::query(
            "UPDATE mem_os_partitions SET owner_key = ?, key_version = ? WHERE owner_key = ?",
        )
        .bind(new_key)
        .bind(new_key_version)
        .bind(old_key)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(MemoryError::Conflict(format!(
                "re-key of {old_key:?} updated {updated} catalog rows, expected exactly 1"
            )));
        }
        tx.commit().await?;
        Ok(moved)
    }

    /// Every partition `user` CREATED, oldest first.
    ///
    /// # This is no longer "everything for this user", and cannot be
    ///
    /// It was, under F1, because a partition belonged to one user by
    /// construction. F8 made a partition belong to an (org, space), and round 2
    /// made `logical_user` the write-once CREATOR so that a second member could
    /// mount it at all — which review then correctly pointed out leaves this
    /// query answering a narrower question than its old doc claimed: if Alice
    /// creates the org's `os:calendar` partition and Bob writes to it, this
    /// returns nothing for Bob.
    ///
    /// That is not a lookup to widen. Once a space has several members, "export
    /// everything belonging to Bob" has no answer at this layer: the memories in
    /// a shared space belong to the ORG, and Bob's having written some of them
    /// does not make the space his to export or erase. Answering with the whole
    /// partition would over-collect (Alice's memories) and answering with
    /// nothing would under-collect — the question is malformed, not unanswered.
    ///
    /// So there are two honest lookups instead of one dishonest one. This one
    /// answers provenance ("what did this user bring into being"). An export or
    /// erase path wants [`Self::os_partitions_for_org`], plus a decision — which
    /// is a POLICY question, and there is no policy layer yet — about what
    /// leaving an org does to memories written into its shared spaces.
    ///
    /// Both include partitions belonging to modules that are disabled,
    /// uninstalled or renamed, which is why they read the table rather than
    /// whatever mounted this run.
    pub async fn os_partitions_for(&self, user: &str) -> Result<Vec<OsPartitionRow>> {
        self.os_partitions_where("logical_user", user).await
    }

    /// Every partition owned by `org`, oldest first.
    ///
    /// The lookup an export or erase path needs, because an (org, space) is what
    /// owns a partition — see [`Self::os_partitions_for`] for why the per-user
    /// question stopped having an answer here.
    pub async fn os_partitions_for_org(&self, org_id: &str) -> Result<Vec<OsPartitionRow>> {
        self.os_partitions_where("org_id", org_id).await
    }

    /// One catalog query with a caller-chosen column.
    ///
    /// `column` is NEVER caller-supplied — the two callers above pass literals.
    /// It is interpolated because SQLite cannot bind an identifier, and it is
    /// private so that stays true.
    async fn os_partitions_where(&self, column: &str, value: &str) -> Result<Vec<OsPartitionRow>> {
        // SQLite cannot bind an identifier. Only the two private callers' columns.
        let column = match column {
            "logical_user" | "org_id" => column,
            _ => {
                return Err(MemoryError::Conflict(
                    "os partition lookup column is fixed".to_owned(),
                ));
            }
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT owner_key, key_version, org_id, space_id, logical_user,
                    module_name, first_seen_at, last_seen_at, space_kind
             FROM mem_os_partitions WHERE {column} = ?
             ORDER BY first_seen_at ASC, owner_key ASC"
        )))
        .bind(value)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(os_partition_row).collect())
    }

    /// Upsert a raw JSON value.
    pub async fn set(&self, namespace: &str, key: &str, value: &Value) -> Result<()> {
        sqlx::query(
            "INSERT INTO kv (namespace, key, value, updated_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(namespace, key) DO UPDATE SET
                 value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(namespace)
        .bind(key)
        .bind(serde_json::to_string(value)?)
        .bind(now_iso8601())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Get a raw JSON value, or `None` if the key is absent.
    pub async fn get(&self, namespace: &str, key: &str) -> Result<Option<Value>> {
        let row = sqlx::query("SELECT value FROM kv WHERE namespace = ? AND key = ?")
            .bind(namespace)
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(serde_json::from_str(&row.get::<String, _>("value"))?)),
            None => Ok(None),
        }
    }

    /// Typed upsert — serializes `value` to JSON.
    pub async fn put<T: Serialize>(&self, namespace: &str, key: &str, value: &T) -> Result<()> {
        self.set(namespace, key, &serde_json::to_value(value)?)
            .await
    }

    /// Typed get — deserializes into `T`, or `None` if absent.
    pub async fn fetch<T: DeserializeOwned>(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<T>> {
        match self.get(namespace, key).await? {
            Some(value) => Ok(Some(serde_json::from_value(value)?)),
            None => Ok(None),
        }
    }

    /// Delete a key; returns whether a row was removed.
    pub async fn delete(&self, namespace: &str, key: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM kv WHERE namespace = ? AND key = ?")
            .bind(namespace)
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// All keys in a namespace, sorted.
    pub async fn keys(&self, namespace: &str) -> Result<Vec<String>> {
        let rows = sqlx::query("SELECT key FROM kv WHERE namespace = ? ORDER BY key ASC")
            .bind(namespace)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(|r| r.get::<String, _>("key")).collect())
    }

    /// All (key, value) pairs in a namespace, sorted by key.
    pub async fn entries(&self, namespace: &str) -> Result<Vec<(String, Value)>> {
        let rows = sqlx::query("SELECT key, value FROM kv WHERE namespace = ? ORDER BY key ASC")
            .bind(namespace)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                let key: String = r.get("key");
                let value: Value = serde_json::from_str(&r.get::<String, _>("value"))?;
                Ok((key, value))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::event::EventStore as _;
    use crate::retriever::Retriever as _;
    use serde::Deserialize;

    #[tokio::test]
    async fn a_user_in_two_orgs_is_an_error_rather_than_a_guess() {
        // No API creates a second membership — this reaches for the pool
        // precisely because the state is not constructible through the surface,
        // and a guard that can never be exercised is a guard nobody can trust.
        //
        // What it pins: `ensure_org_for_user` must NOT pick one. Every partition
        // key contains the org id, so a silent choice here binds a user's whole
        // memory to whichever org happened to sort first, and the wrong choice
        // is only discoverable as missing history.
        let kv = KvStore::open_memory().await.unwrap();
        let first = kv.ensure_org_for_user("alice").await.unwrap();
        let now = now_iso8601();
        sqlx::query("INSERT INTO mem_orgs (org_id, display_name, created_at) VALUES (?, ?, ?)")
            .bind("org_second")
            .bind("Second")
            .bind(&now)
            .execute(&kv.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mem_org_members (org_id, user_id, joined_at) VALUES (?, ?, ?)")
            .bind("org_second")
            .bind("alice")
            .bind(&now)
            .execute(&kv.pool)
            .await
            .unwrap();

        let err = kv
            .ensure_org_for_user("alice")
            .await
            .expect_err("two memberships have no single answer");
        assert!(matches!(err, MemoryError::Conflict(_)), "{err}");
        // And it did not quietly mint a THIRD org while failing.
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mem_orgs")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(count, 2, "{first} plus the one this test inserted");
    }

    /// Open a database migrated only as far as `stop_before`, so a migration can
    /// be tested against the schema it will actually meet.
    ///
    /// `KvStore::open*` runs every migration, which is why the first version of
    /// the 0013 tests proved nothing about 0013: they inserted v1-shaped rows
    /// into an already-upgraded schema and exercised only the Rust sweep. The
    /// upgrade path — the backfill, the org rows, the rebuilt catalog — was the
    /// one part of this change that touches data a user already has, and it was
    /// the one part with no test.
    async fn pool_migrated_up_to(path: &Path, stop_before: i64) -> SqlitePool {
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        // Through the real migrator, with the later migrations removed — NOT by
        // executing the SQL by hand. Hand-executing leaves `_sqlx_migrations`
        // empty, so the next `KvStore::open` starts again at 0001 and fails on
        // "table kv already exists" (which is how the first attempt at this
        // helper was caught).
        let mut migrator = sqlx::migrate!("./migrations");
        migrator.migrations = migrator
            .migrations
            .iter()
            .filter(|m| m.version < stop_before)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        migrator.run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn migration_0013_gives_an_existing_0012_partition_an_org_and_a_space() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        let pool = pool_migrated_up_to(&path, 13).await;

        // Catalog rows exactly as F1 left them: the 0012 schema, six columns, and
        // owner keys in F1's REAL encoding.
        //
        // The first version of this fixture used strings like `v1-key-for-sin90`,
        // which review caught as untestable-by-construction: the kernel sweep
        // recomputes the v1 key from the row's own (user, module) and skips any
        // row that disagrees, so a made-up key would be skipped before the
        // assertions here could mean anything, and a migration that corrupted
        // `owner_key` would still have passed.
        //
        // Duplicated from `agent24d`'s `legacy_partition_key` because this crate
        // cannot see it. That duplication is the point: if the two ever disagree,
        // the end-to-end sweep test in `agent24d` fails.
        let v1_key = |user: &str, module: &str| {
            format!(
                "v1\u{0}{}\u{0}{user}\u{0}os:{}\u{0}{module}",
                user.len(),
                module.len()
            )
        };
        for (module, at) in [
            ("sin90", "2026-08-22T00:00:00Z"),
            ("cos72", "2026-08-22T01:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO mem_os_partitions
                     (owner_key, key_version, logical_user, module_name,
                      first_seen_at, last_seen_at)
                 VALUES (?, 'v1', 'alice', ?, ?, ?)",
            )
            .bind(v1_key("alice", module))
            .bind(module)
            .bind(at)
            .bind(at)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;

        // Now run the rest, which is 0013.
        let kv = KvStore::open(&path).await.unwrap();

        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows.len(), 2, "the rebuild must not lose a row");
        for r in &rows {
            // The space the backfill wrote must be the one the KERNEL derives, or
            // the sweep never recomputes this partition's key and its history
            // disappears. This is the real version of the assertion that used to
            // compare a Rust constant against itself.
            assert_eq!(
                r.space_id,
                format!("os:{}", r.module_name),
                "0013's backfill and SpaceId::module_private must agree"
            );
            assert_eq!(r.key_version, "v1", "the rebuild must not claim a re-key");
            assert_eq!(r.org_id, rows[0].org_id, "one user, one org");
        }
        assert_eq!(
            rows[0].first_seen_at, "2026-08-22T00:00:00Z",
            "first_seen_at is what it always was"
        );
        // The rebuild copied the key VERBATIM. A migration that mangled it would
        // leave the kernel sweep unable to recognise the row and the partition's
        // history stranded — the failure the made-up fixture keys hid.
        assert_eq!(rows[0].owner_key, v1_key("alice", &rows[0].module_name));

        // The org exists as a row, with the user as a member — so the resolver
        // finds it rather than minting a second one for the same person.
        assert_eq!(
            kv.ensure_org_for_user("alice").await.unwrap(),
            rows[0].org_id,
            "a migrated user must resolve to their migrated org"
        );
        let orgs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mem_orgs")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(orgs, 1);
    }

    #[tokio::test]
    async fn migration_0013_is_fine_on_a_database_with_no_partitions() {
        // The common case, and the one where a backfill with a GROUP BY can
        // quietly do something odd (insert one all-NULL org row).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        pool_migrated_up_to(&path, 13).await.close().await;
        let kv = KvStore::open(&path).await.unwrap();
        let orgs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mem_orgs")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(orgs, 0, "no partitions means no orgs to invent");
        let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mem_org_members")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(members, 0);
    }

    #[tokio::test]
    async fn migration_0015_keeps_the_0013_schema_and_only_makes_last_seen_at_nullable() {
        let dir = tempfile::tempdir().unwrap();
        let kv = KvStore {
            pool: pool_migrated_up_to(&dir.path().join("m.db"), 16).await,
            oop_admission: None,
            rejection_queue: Default::default(),
            disk: disk_gate::DiskGate::disabled(),
        };

        let columns = sqlx::query("PRAGMA table_info(mem_os_partitions)")
            .fetch_all(&kv.pool)
            .await
            .unwrap();
        let mut by_name: std::collections::BTreeMap<String, (bool, bool)> = columns
            .iter()
            .map(|r| {
                let name: String = r.get("name");
                let notnull: i64 = r.get("notnull");
                let pk: i64 = r.get("pk");
                (name, (notnull != 0, pk != 0))
            })
            .collect();
        let mut expected_columns = vec![
            "owner_key",
            "key_version",
            "org_id",
            "space_id",
            "logical_user",
            "module_name",
            "first_seen_at",
            "last_seen_at",
        ];
        expected_columns.sort_unstable();
        assert_eq!(
            by_name.keys().cloned().collect::<Vec<_>>(),
            expected_columns,
            "0015 must keep exactly F8's eight columns — not 0012's six"
        );
        assert_eq!(
            by_name.remove("owner_key").unwrap(),
            (false, true),
            "owner_key stays the primary key (SQLite does not separately set the \
             NOT NULL flag on a non-INTEGER TEXT PRIMARY KEY column)"
        );
        for c in [
            "key_version",
            "space_id",
            "logical_user",
            "module_name",
            "org_id",
            "first_seen_at",
        ] {
            assert!(
                by_name.remove(c).unwrap().0,
                "{c} must stay NOT NULL after the rebuild"
            );
        }
        assert_eq!(
            by_name.remove("last_seen_at").unwrap(),
            (false, false),
            "last_seen_at is the one column 0015 makes nullable"
        );
        assert!(by_name.is_empty());

        let fks = sqlx::query("PRAGMA foreign_key_list(mem_os_partitions)")
            .fetch_all(&kv.pool)
            .await
            .unwrap();
        assert_eq!(
            fks.len(),
            1,
            "org_id's FK to mem_orgs must survive the rebuild"
        );
        assert_eq!(fks[0].get::<String, _>("from"), "org_id");
        assert_eq!(fks[0].get::<String, _>("table"), "mem_orgs");
        assert_eq!(fks[0].get::<String, _>("to"), "org_id");

        let indexes = sqlx::query("PRAGMA index_list(mem_os_partitions)")
            .fetch_all(&kv.pool)
            .await
            .unwrap();
        let by_index_name =
            |name: &str| indexes.iter().find(|r| r.get::<String, _>("name") == name);
        // `index_list` alone only proves an index by that NAME exists — it
        // says nothing about which column(s) it actually covers or whether
        // it is unique. `index_info` is what closes that gap: a rebuild
        // that accidentally built `mem_os_partitions_user` on the wrong
        // column, or made it UNIQUE, or built the space index on the wrong
        // column set, would still pass a name-only check.
        async fn columns_of(pool: &SqlitePool, index_name: &str) -> Vec<String> {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "PRAGMA index_info({index_name})"
            )))
            .fetch_all(pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("name"))
            .collect()
        }
        let user_index = by_index_name("mem_os_partitions_user")
            .expect("the provenance lookup index must survive the rebuild");
        assert_eq!(
            user_index.get::<i64, _>("unique"),
            0,
            "mem_os_partitions_user must NOT be unique — many partitions share one user"
        );
        assert_eq!(
            columns_of(&kv.pool, "mem_os_partitions_user").await,
            vec!["logical_user".to_owned()]
        );
        let space_index = by_index_name("mem_os_partitions_space")
            .expect("the (org_id, space_id) index must survive");
        assert_eq!(
            space_index.get::<i64, _>("unique"),
            1,
            "mem_os_partitions_space must stay UNIQUE — a re-key that failed \
             halfway would otherwise look like a space with two partitions"
        );
        assert_eq!(
            columns_of(&kv.pool, "mem_os_partitions_space").await,
            vec!["org_id".to_owned(), "space_id".to_owned()],
            "must cover exactly (org_id, space_id), in that order"
        );

        // CHECK constraints, verified functionally (SQLite's PRAGMAs do not
        // surface CHECK text): an all-whitespace value in each checked column
        // must still be refused after the rebuild.
        let org_id = kv.ensure_org_for_user("alice").await.unwrap();
        for col in ["key_version", "space_id", "logical_user", "module_name"] {
            let mut values = std::collections::BTreeMap::from([
                ("key_version", "v2"),
                ("org_id", org_id.as_str()),
                ("space_id", "os:x"),
                ("logical_user", "alice"),
                ("module_name", "x"),
            ]);
            values.insert(col, "   ");
            let res = sqlx::query(
                "INSERT INTO mem_os_partitions
                     (owner_key, key_version, org_id, space_id, logical_user,
                      module_name, first_seen_at, last_seen_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
            )
            .bind(format!("k-{col}"))
            .bind(values["key_version"])
            .bind(values["org_id"])
            .bind(values["space_id"])
            .bind(values["logical_user"])
            .bind(values["module_name"])
            .bind(now_iso8601())
            .execute(&kv.pool)
            .await;
            assert!(res.is_err(), "{col}'s CHECK must survive the rebuild");
        }
    }

    #[tokio::test]
    async fn migration_0015_preserves_existing_rows_including_a_non_null_last_seen_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        let pool = pool_migrated_up_to(&path, 15).await;

        // Seeded on the 0014 schema (`last_seen_at` is `NOT NULL` there): a
        // real org, membership, and one fully-populated partition row.
        sqlx::query(
            "INSERT INTO mem_orgs (org_id, display_name, created_at) VALUES ('org_x', 'X', ?)",
        )
        .bind(now_iso8601())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO mem_org_members (org_id, user_id, joined_at) VALUES ('org_x', 'alice', ?)",
        )
        .bind(now_iso8601())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO mem_os_partitions
                 (owner_key, key_version, org_id, space_id, logical_user,
                  module_name, first_seen_at, last_seen_at)
             VALUES ('k1', 'v2', 'org_x', 'os:sin90', 'alice', 'sin90',
                     '2026-08-22T00:00:00Z', '2026-08-22T01:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        // Now run 0015.
        let kv = KvStore::open(&path).await.unwrap();
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows.len(), 1, "the rebuild must not lose the row");
        let r = &rows[0];
        assert_eq!(r.owner_key, "k1");
        assert_eq!(r.key_version, "v2");
        assert_eq!(r.org_id, "org_x");
        assert_eq!(r.space_id, "os:sin90");
        assert_eq!(r.logical_user, "alice");
        assert_eq!(r.module_name, "sin90");
        assert_eq!(r.first_seen_at, "2026-08-22T00:00:00Z");
        assert_eq!(
            r.last_seen_at.as_deref(),
            Some("2026-08-22T01:00:00Z"),
            "a historical non-null last_seen_at must not be wiped to NULL by the rebuild — \
             the migration only changes what a NEW insert writes, not existing rows"
        );
    }

    #[tokio::test]
    async fn migration_0017_rebuilds_cjk_fts_for_existing_assertions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        let pool = pool_migrated_up_to(&path, 17).await;
        let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(version, 16);
        for (id, text) in [
            ("cjk", "我对花生过敏"),
            ("vitamin", "维生素B12"),
            ("rust", "我喜欢Rust编程"),
        ] {
            sqlx::query(
                "INSERT INTO mem_assertions
                     (id, scope_owner, scope, subject, predicate, object, valid_from,
                      recorded_from, evidence, confidence, modality, writer_version, qualified)
                 VALUES (?, 'alice', '{\"owner\":\"alice\"}', 'user', 'said',
                         ?, '2026-01-01', '2026-01-01', '[]', 1.0, 'said', 'test', 1)",
            )
            .bind(id)
            .bind(serde_json::to_string(text).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }

        // Before 0017, the legacy trigger indexes each mixed string as one
        // unicode61 token, so complete-string MATCH remains supported.
        for (token, id) in [("维生素B12", "vitamin"), ("我喜欢Rust编程", "rust")] {
            let hits: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM mem_assertions_fts WHERE mem_assertions_fts MATCH ? AND id = ?",
            )
            .bind(format!("\"{token}\""))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(hits, 1, "legacy index should retain {token} as a token");
        }
        pool.close().await;

        for _ in 0..2 {
            let kv = KvStore::open(&path).await.unwrap();
            assert_eq!(
                kv.retriever()
                    .search_any("我对什么过敏？", "alice", 5)
                    .await
                    .unwrap()[0]
                    .assertion
                    .id,
                "cjk"
            );
            let retriever = kv.retriever();
            for (query, id) in [("你用Rust吗", "rust"), ("Should I take B12?", "vitamin")] {
                let hits = retriever.search_any(query, "alice", 5).await.unwrap();
                assert_eq!(hits.len(), 1, "mixed query should uniquely find {id}");
                assert_eq!(hits[0].assertion.id, id, "mixed query: {query}");
            }
            for (query, id) in [("维生素B12", "vitamin"), ("我喜欢Rust编程", "rust")] {
                assert_eq!(
                    retriever.search(query, "alice", 5).await.unwrap()[0]
                        .assertion
                        .id,
                    id,
                    "AND search should retain full-token matching for {query}"
                );
                assert_eq!(
                    retriever.search_any(query, "alice", 5).await.unwrap()[0]
                        .assertion
                        .id,
                    id,
                    "OR search should retain full-token matching for {query}"
                );
                assert!(
                    retriever
                        .search(&format!("{query} missing"), "alice", 5)
                        .await
                        .unwrap()
                        .is_empty(),
                    "search must keep its AND semantics"
                );
            }
            let marker: Option<String> =
                sqlx::query_scalar("SELECT v FROM mem_fts_state WHERE k = 'needs_rebuild'")
                    .fetch_optional(&kv.pool)
                    .await
                    .unwrap();
            assert_ne!(marker.as_deref(), Some("1"));
        }
    }

    #[tokio::test]
    async fn migration_0016_preserves_rows_and_adds_personal_kind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        let pool = pool_migrated_up_to(&path, 16).await;
        let version: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(version, 15);
        sqlx::query(
            "INSERT INTO mem_orgs (org_id, display_name, created_at) VALUES ('o', 'O', 't')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO mem_os_partitions (owner_key,key_version,org_id,space_id,logical_user,module_name,first_seen_at,last_seen_at) VALUES ('a','v2','o','os:a','u','a','first-a',NULL),('b','v2','o','os:b','u','b','first-b','last-b')")
            .execute(&pool).await.unwrap();
        pool.close().await;

        let kv = KvStore::open(&path).await.unwrap();
        let rows = kv.os_partitions_for("u").await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].owner_key, "a");
        assert_eq!(rows[0].key_version, "v2");
        assert_eq!(rows[0].org_id, "o");
        assert_eq!(rows[0].space_id, "os:a");
        assert_eq!(rows[0].logical_user, "u");
        assert_eq!(rows[0].module_name, "a");
        assert_eq!(rows[0].first_seen_at, "first-a");
        assert_eq!(rows[0].last_seen_at, None);
        assert_eq!(rows[1].owner_key, "b");
        assert_eq!(rows[1].key_version, "v2");
        assert_eq!(rows[1].org_id, "o");
        assert_eq!(rows[1].space_id, "os:b");
        assert_eq!(rows[1].logical_user, "u");
        assert_eq!(rows[1].module_name, "b");
        assert_eq!(rows[1].first_seen_at, "first-b");
        assert_eq!(rows[1].last_seen_at.as_deref(), Some("last-b"));
        let kinds: Vec<String> =
            sqlx::query_scalar("SELECT space_kind FROM mem_os_partitions ORDER BY owner_key")
                .fetch_all(&kv.pool)
                .await
                .unwrap();
        assert_eq!(kinds, ["module", "module"]);
        let nullable: i64 = sqlx::query_scalar("SELECT \"notnull\" FROM pragma_table_info('mem_os_partitions') WHERE name='space_kind'")
            .fetch_one(&kv.pool).await.unwrap();
        assert_eq!(nullable, 1);
        let duplicate = sqlx::query("INSERT INTO mem_os_partitions (owner_key,key_version,org_id,space_id,logical_user,module_name,first_seen_at,last_seen_at) VALUES ('c','v2','o','os:a','u','c','t',NULL)")
            .execute(&kv.pool).await;
        assert!(matches!(duplicate.unwrap_err(), sqlx::Error::Database(e)
            if e.code().as_deref() == Some("2067")));
        let fk = sqlx::query("INSERT INTO mem_os_partitions (owner_key,key_version,org_id,space_id,logical_user,module_name,first_seen_at,last_seen_at) VALUES ('c','v2','missing','os:c','u','c','t',NULL)")
            .execute(&kv.pool).await;
        assert!(matches!(fk.unwrap_err(), sqlx::Error::Database(e)
            if e.code().as_deref() == Some("787")));
        for invalid in [Some("other"), Some(""), None] {
            let result = sqlx::query("INSERT INTO mem_os_partitions (owner_key,key_version,org_id,space_id,logical_user,module_name,first_seen_at,last_seen_at,space_kind) VALUES ('c','v2','o','os:c','u','c','t',NULL,?)")
                .bind(invalid).execute(&kv.pool).await;
            assert!(result.is_err(), "invalid space_kind {invalid:?} accepted");
        }
    }

    #[tokio::test]
    async fn migration_0016_records_personal_partition_idempotently() {
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        let key = "usr:alice";
        let id = OsPartitionIdentity {
            owner_key: key,
            key_version: "v2",
            org_id: &org,
            space_id: key,
            user: "alice",
            module: "@agent",
        };
        kv.record_personal_partition(id).await.unwrap();
        kv.record_personal_partition(id).await.unwrap();
        assert!(
            kv.record_os_partition(id).await.is_err(),
            "module upsert must not reinterpret a personal row"
        );
        let wrong_module = OsPartitionIdentity {
            module: "ordinary-module",
            ..id
        };
        assert!(kv.record_personal_partition(wrong_module).await.is_err());
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].module_name, "@agent");
        assert_eq!(rows[0].space_kind, "personal");
    }

    #[tokio::test]
    async fn migration_0016_failure_rolls_back_and_reopens_at_0015() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollback.db");
        let pool = pool_migrated_up_to(&path, 16).await;
        let mut migrator = sqlx::migrate!("./migrations");
        let migrations = migrator.migrations.to_mut();
        migrations.retain(|m| m.version <= 16);
        let failing = migrations.iter_mut().find(|m| m.version == 16).unwrap();
        failing.sql = sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(format!(
            "{}\nSELECT * FROM table_that_does_not_exist;",
            failing.sql.as_str()
        )));
        assert!(migrator.run(&pool).await.is_err());
        pool.close().await;

        let reopened = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let version: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&reopened)
                .await
                .unwrap();
        assert_eq!(version, 15);
        let columns = sqlx::query("PRAGMA table_info(mem_os_partitions)")
            .fetch_all(&reopened)
            .await
            .unwrap();
        assert!(
            !columns
                .iter()
                .any(|r| r.get::<String, _>("name") == "space_kind")
        );
        reopened.close().await;
        let upgraded = KvStore::open(&path).await.unwrap();
        let version: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&upgraded.pool)
                .await
                .unwrap();
        let latest = sqlx::migrate!("./migrations")
            .migrations
            .iter()
            .map(|m| m.version)
            .max()
            .unwrap();
        assert_eq!(version, latest);
    }

    struct FrozenClock(std::sync::atomic::AtomicU64);
    impl Clock for FrozenClock {
        fn now_epoch_secs(&self) -> u64 {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn record_os_partition_leaves_last_seen_at_null_until_touched() {
        let kv = KvStore::open_memory().await.unwrap();
        let org_id = kv.ensure_org_for_user("alice").await.unwrap();
        let id = OsPartitionIdentity {
            owner_key: "k1",
            key_version: "v2",
            org_id: &org_id,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        };
        kv.record_os_partition(id).await.unwrap();
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(
            rows[0].last_seen_at, None,
            "a first-time record must not claim the partition was ever seen active \
             — this is the H1 bug: the old INSERT branch bound `now` here too"
        );

        // A repeat `record_os_partition` (the `ON CONFLICT` branch) must also
        // leave it alone.
        kv.record_os_partition(id).await.unwrap();
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(
            rows[0].last_seen_at, None,
            "record_os_partition must never advance last_seen_at, not even on a repeat call"
        );

        let clock = FrozenClock(std::sync::atomic::AtomicU64::new(1_700_000_000));
        kv.touch_os_partition_last_seen("k1", &clock).await.unwrap();
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(
            rows[0].last_seen_at.as_deref(),
            Some(agent24_core::util::iso8601_from_epoch_secs(1_700_000_000)).as_deref(),
            "touch_os_partition_last_seen must write exactly what the injected \
             clock said, not SystemTime::now() — this is the real NULL -> \
             timestamp transition H1's judgement requires"
        );
    }

    #[tokio::test]
    async fn touching_an_unrecorded_owner_key_is_an_error_not_a_silent_no_op() {
        // Pins the `rows_affected() == 0` guard: without it, `UPDATE ...
        // WHERE owner_key = ?` matching nothing still returns `Ok(())` from
        // `execute()`, and a caller (`OsMemoryCatalog::mark_mounted`) would
        // add a partition to its in-memory inventory believing the durable
        // timestamp was advanced when nothing was.
        let kv = KvStore::open_memory().await.unwrap();
        let clock = FrozenClock(std::sync::atomic::AtomicU64::new(1_700_000_000));
        let err = kv
            .touch_os_partition_last_seen("no-such-key", &clock)
            .await
            .expect_err("there is no row for this owner_key");
        assert!(matches!(err, MemoryError::NotFound(_)), "{err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_adds_cannot_leave_a_user_in_two_orgs() {
        // The refusal is only worth anything if it cannot be raced past, and the
        // first version could be: it read the membership, then inserted, with
        // nothing between. Two callers adding an unassigned user to different
        // orgs would both see "no membership" and both succeed — the refusal
        // producing the very state it refuses.
        //
        // A NET, like the other race test here: an unguarded implementation could
        // serialise by luck. Mutation-checked against the check-then-insert shape.
        let dir = tempfile::tempdir().unwrap();
        let kv = KvStore::open(&dir.path().join("m.db")).await.unwrap();
        let orgs: Vec<String> = {
            let mut v = Vec::new();
            for u in ["alice", "carol", "dave", "erin"] {
                v.push(kv.ensure_org_for_user(u).await.unwrap());
            }
            v
        };

        let racers: Vec<_> = orgs
            .iter()
            .map(|org| {
                let (kv, org) = (kv.clone(), org.clone());
                tokio::spawn(async move { kv.add_org_member(&org, "bob").await })
            })
            .collect();
        let mut ok = 0;
        for r in racers {
            if r.await.unwrap().is_ok() {
                ok += 1;
            }
        }
        assert_eq!(ok, 1, "exactly one add may win");

        // The property that matters: Bob is still resolvable, so his memory works.
        kv.ensure_org_for_user("bob")
            .await
            .expect("a raced add must never leave a user unresolvable");
        let memberships: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM mem_org_members WHERE user_id = 'bob'")
                .fetch_one(&kv.pool)
                .await
                .unwrap();
        assert_eq!(memberships, 1);
    }

    #[tokio::test]
    async fn a_user_who_already_has_an_org_is_refused_rather_than_left_in_two() {
        // The realistic second member, and the case the first version of
        // `add_org_member` broke: Bob has started the daemon before, so he
        // already has his own org. Adding him to Alice's would have given him two
        // memberships, made `ensure_org_for_user` fail on the ambiguity BY
        // DESIGN, and withheld memory from every one of Bob's modules at his next
        // startup — an API added to show a second member is cheap, breaking every
        // second member who had ever run the thing.
        //
        // The previous test passed only because its Bob had never existed.
        let kv = KvStore::open_memory().await.unwrap();
        let alice_org = kv.ensure_org_for_user("alice").await.unwrap();
        let bob_org = kv.ensure_org_for_user("bob").await.unwrap();

        let err = kv
            .add_org_member(&alice_org, "bob")
            .await
            .expect_err("an established user must not be silently put in two orgs");
        assert!(matches!(err, MemoryError::Conflict(_)), "{err}");

        // Bob is still resolvable, which is the property that matters: his memory
        // still works.
        assert_eq!(kv.ensure_org_for_user("bob").await.unwrap(), bob_org);
    }

    #[tokio::test]
    async fn a_second_member_of_an_org_mounts_the_same_partition() {
        // F8's entire justification is that a second member becomes cheap. Review
        // found the catalog forbidding exactly that: the upsert guarded on
        // `logical_user`, so once Alice had created the org's `os:calendar`
        // partition, Bob — same org, same space, therefore the SAME derived key —
        // affected zero rows, got a conflict, and was refused the memory
        // capability permanently. The commit would have claimed to have made a
        // second member possible while the storage layer said no.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        kv.add_org_member(&org, "bob").await.unwrap();
        // Idempotent, and adding him again does not create a second membership.
        kv.add_org_member(&org, "bob").await.unwrap();
        assert_eq!(
            kv.ensure_org_for_user("bob").await.unwrap(),
            org,
            "a member resolves to the org they are IN, not a fresh one"
        );

        let id = |user| OsPartitionIdentity {
            owner_key: "k",
            key_version: "v2",
            org_id: &org,
            space_id: "os:calendar",
            user,
            module: "calendar",
        };
        kv.record_os_partition(id("alice")).await.unwrap();
        kv.record_os_partition(id("bob"))
            .await
            .expect("the second member must reach the org's own partition");

        // And the row still says who created it — write-once, like module_name.
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].logical_user, "alice",
            "logical_user records the CREATOR; Bob mounting must not rewrite it"
        );
    }

    #[tokio::test]
    async fn a_rekey_refuses_when_another_owner_scoped_table_holds_rows() {
        // `scope_owner` keys ten tables; this moves two. The first version of the
        // doc said "atomically with its rows" and review was right that after such
        // a commit the catalog points at the new key while artifacts, assertions
        // and traces stay behind — orphaned silently.
        //
        // Nothing can put a row there through a module handle today, so the fix
        // is a refusal rather than a mover written against a guess.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        kv.record_os_partition(OsPartitionIdentity {
            owner_key: "old",
            key_version: "v1",
            org_id: &org,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        })
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO mem_instructions
                 (scope_owner, id, layer, priority, body, triggers, status, at)
             VALUES (?, 'i1', 'global', 0, 'remember this', '[]', 'active', ?)",
        )
        .bind("old")
        .bind(now_iso8601())
        .execute(&kv.pool)
        .await
        .unwrap();

        let err = kv
            .rekey_os_partition("old", "new", "v2")
            .await
            .expect_err("a partition with rows this cannot move must not move");
        assert!(matches!(err, MemoryError::Conflict(_)), "{err}");
        // And it refused BEFORE touching anything.
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows[0].owner_key, "old");
        assert_eq!(rows[0].key_version, "v1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_resolves_produce_exactly_one_org() {
        // Losing this race is not a retry, it is permanent: two callers that each
        // minted an org would leave the user in two, and every later resolve then
        // fails, withholding memory from every module for good.
        //
        // HONEST ABOUT WHAT THIS IS: a race test, so it is a NET rather than a
        // proof — an unguarded implementation could get lucky and serialise. It
        // is here because the guarded branch is not otherwise reachable from a
        // deterministic test (it needs a row to appear between one caller's read
        // and its write), and a guard with no test at all is how a guard gets
        // deleted. Mutation-checked: with the `WHERE NOT EXISTS` dropped, this
        // fails.
        //
        // A FILE database on purpose — `open_memory` holds a single connection,
        // which would serialise the callers and test nothing.
        let dir = tempfile::tempdir().unwrap();
        let kv = KvStore::open(&dir.path().join("m.db")).await.unwrap();
        let racers: Vec<_> = (0..8)
            .map(|_| {
                let kv = kv.clone();
                tokio::spawn(async move { kv.ensure_org_for_user("alice").await })
            })
            .collect();
        let mut answers = Vec::new();
        for r in racers {
            answers.push(r.await.unwrap().unwrap());
        }
        let first = &answers[0];
        assert!(
            answers.iter().all(|a| a == first),
            "every caller must get the SAME org: {answers:?}"
        );
        let orgs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mem_orgs")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(orgs, 1, "a losing racer must not leave its org row behind");
    }

    #[tokio::test]
    async fn a_rekey_moves_the_events_and_the_catalog_row_together() {
        // The two are the same fact stated twice. Half a move is worse than no
        // move: a catalog row pointing at an empty partition means the module
        // gets a handle onto nothing while its memories sit under a key nothing
        // references any more — not lost, not reachable, not discoverable.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        kv.record_os_partition(OsPartitionIdentity {
            owner_key: "old",
            key_version: "v1",
            org_id: &org,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        })
        .await
        .unwrap();
        let log = kv.events();
        log.append(&event::MemEvent::new(
            "e1",
            event::Scope::owner("old"),
            "note",
            serde_json::json!({}),
            event::Origin {
                source: "test".into(),
                trust: event::Trust::ToolOutput,
            },
        ))
        .await
        .unwrap();

        assert_eq!(kv.rekey_os_partition("old", "new", "v2").await.unwrap(), 1);
        let rows = kv.os_partitions_for("alice").await.unwrap();
        assert_eq!(rows.len(), 1, "a re-key MOVES a row, it does not add one");
        assert_eq!(rows[0].owner_key, "new");
        assert_eq!(rows[0].key_version, "v2");
        // The logical identity is what the key encodes, so it must NOT move.
        assert_eq!(rows[0].org_id, org);
        assert_eq!(rows[0].space_id, "os:sin90");
        assert_eq!(
            log.scan(&event::EventQuery::owner("new"))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            log.scan(&event::EventQuery::owner("old"))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn recording_a_partition_that_claims_another_space_is_a_conflict() {
        // 0012 guarded the immutable columns; F8 adds two more that ARE the
        // identity. A key whose recorded space disagrees with the one the caller
        // is about to use means the encoder and the catalog have diverged, and
        // lending the handle would put one space's writes in another's rows.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        let mut id = OsPartitionIdentity {
            owner_key: "k",
            key_version: "v2",
            org_id: &org,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        };
        kv.record_os_partition(id).await.unwrap();
        id.space_id = "os:cos72";
        let err = kv
            .record_os_partition(id)
            .await
            .expect_err("a drifted space must not be a silent success");
        assert!(matches!(err, MemoryError::Conflict(_)), "{err}");
    }

    #[tokio::test]
    async fn a_partition_cannot_be_created_by_a_non_member() {
        // Round 2 took `logical_user` out of the upsert guard so a second member
        // could mount. Review's follow-up: that also let the public API record a
        // creator who is not in the org at all, making the provenance column a
        // lie in the one place it is the whole point. Membership is now a
        // precondition.
        //
        // TWO guards, and this reaches the first. `org_id` is also a FOREIGN KEY
        // to `mem_orgs`, but a nonexistent org has no members, so the membership
        // check now answers first and the FK has become a schema-level backstop
        // this path can no longer reach. Said plainly because the previous
        // version of this test asserted `MemoryError::Sqlx` and would otherwise
        // look like it had simply changed its mind.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();

        for (org_id, user, why) in [
            ("org_never_created", "alice", "an org that does not exist"),
            (org.as_str(), "mallory", "a user who is not a member"),
        ] {
            let err = kv
                .record_os_partition(OsPartitionIdentity {
                    owner_key: "k",
                    key_version: "v2",
                    org_id,
                    space_id: "os:sin90",
                    user,
                    module: "sin90",
                })
                .await
                .unwrap_err();
            assert!(matches!(err, MemoryError::Conflict(_)), "{why}: {err}");
        }

        // Nothing was recorded by either attempt.
        assert!(kv.os_partitions_for_org(&org).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn set_get_delete_roundtrip() {
        let kv = KvStore::open_memory().await.unwrap();
        assert_eq!(kv.get("ns", "missing").await.unwrap(), None);

        kv.set("ns", "k", &serde_json::json!({"a": 1}))
            .await
            .unwrap();
        assert_eq!(
            kv.get("ns", "k").await.unwrap(),
            Some(serde_json::json!({"a": 1}))
        );

        // upsert overwrites
        kv.set("ns", "k", &serde_json::json!({"a": 2}))
            .await
            .unwrap();
        assert_eq!(
            kv.get("ns", "k").await.unwrap(),
            Some(serde_json::json!({"a": 2}))
        );

        assert!(kv.delete("ns", "k").await.unwrap());
        assert!(!kv.delete("ns", "k").await.unwrap());
        assert_eq!(kv.get("ns", "k").await.unwrap(), None);
    }

    #[tokio::test]
    async fn namespaces_are_isolated() {
        let kv = KvStore::open_memory().await.unwrap();
        kv.set("a", "shared", &serde_json::json!(1)).await.unwrap();
        kv.set("b", "shared", &serde_json::json!(2)).await.unwrap();
        assert_eq!(
            kv.get("a", "shared").await.unwrap(),
            Some(serde_json::json!(1))
        );
        assert_eq!(
            kv.get("b", "shared").await.unwrap(),
            Some(serde_json::json!(2))
        );
        // deleting in one namespace leaves the other
        kv.delete("a", "shared").await.unwrap();
        assert_eq!(kv.get("a", "shared").await.unwrap(), None);
        assert_eq!(
            kv.get("b", "shared").await.unwrap(),
            Some(serde_json::json!(2))
        );
    }

    #[tokio::test]
    async fn typed_put_fetch() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Prefs {
            theme: String,
            count: u32,
        }
        let kv = KvStore::open_memory().await.unwrap();
        let prefs = Prefs {
            theme: "dark".to_owned(),
            count: 3,
        };
        kv.put("cfg", "prefs", &prefs).await.unwrap();
        assert_eq!(
            kv.fetch::<Prefs>("cfg", "prefs").await.unwrap(),
            Some(prefs)
        );
        assert_eq!(kv.fetch::<Prefs>("cfg", "nope").await.unwrap(), None);
    }

    #[tokio::test]
    async fn memory_enabled_defaults_true_and_survives_reopen() {
        let dir = std::env::temp_dir().join(format!("a24mem-settings-{}", std::process::id()));
        let path = dir.join("mem.db");
        let _ = std::fs::remove_dir_all(&dir);
        // Negative control: a fresh owner who never touched the switch is ON.
        {
            let kv = KvStore::open(&path).await.unwrap();
            assert!(kv.memory_enabled("alice").await.unwrap());
            kv.set_memory_enabled("alice", false).await.unwrap();
            assert!(!kv.memory_enabled("alice").await.unwrap());
            // Untouched owners stay unaffected by another owner's switch.
            assert!(kv.memory_enabled("bob").await.unwrap());
        }
        // Still off after a simulated daemon restart (fresh pool, same file).
        let reopened = KvStore::open(&path).await.unwrap();
        assert!(!reopened.memory_enabled("alice").await.unwrap());
        assert!(reopened.memory_enabled("bob").await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn keys_and_entries_are_sorted_and_scoped() {
        let kv = KvStore::open_memory().await.unwrap();
        kv.set("ns", "b", &serde_json::json!("B")).await.unwrap();
        kv.set("ns", "a", &serde_json::json!("A")).await.unwrap();
        kv.set("other", "z", &serde_json::json!("Z")).await.unwrap();
        assert_eq!(kv.keys("ns").await.unwrap(), vec!["a", "b"]);
        let entries = kv.entries("ns").await.unwrap();
        assert_eq!(entries[0], ("a".to_owned(), serde_json::json!("A")));
        assert_eq!(entries[1], ("b".to_owned(), serde_json::json!("B")));
        assert_eq!(kv.keys("other").await.unwrap(), vec!["z"]);
    }

    #[tokio::test]
    async fn persists_across_reopen() {
        let dir = std::env::temp_dir().join(format!("a24mem-{}", std::process::id()));
        let path = dir.join("mem.db");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let kv = KvStore::open(&path).await.unwrap();
            kv.set("ns", "k", &serde_json::json!("v")).await.unwrap();
        }
        let kv = KvStore::open(&path).await.unwrap();
        assert_eq!(
            kv.get("ns", "k").await.unwrap(),
            Some(serde_json::json!("v"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- T8.5b: rekey + mem_owner_usage (migration 0014) ----

    async fn t85b_usage_of(pool: &SqlitePool, owner: &str) -> (i64, i64) {
        sqlx::query("SELECT row_count, byte_count FROM mem_owner_usage WHERE owner = ?")
            .bind(owner)
            .fetch_optional(pool)
            .await
            .unwrap()
            .map(|r| (r.get::<i64, _>("row_count"), r.get::<i64, _>("byte_count")))
            .unwrap_or((0, 0))
    }

    #[tokio::test]
    async fn t85b_rekey_moves_owner_usage_authoritatively_and_new_key_is_quota_enforced() {
        // Judgement 9 (a core one) — and confirms the design doc's decision 6:
        // mem_owner_usage is NOT in OTHER_OWNER_SCOPED_TABLES, so this rekey is
        // not refused (every partition with history already has a usage row —
        // if it WERE in that list, this test's rekey call would fail). Usage is
        // instead MOVED, as a side effect of rekey_os_partition's own
        // `UPDATE mem_events SET scope_owner = ?`, which the
        // mem_events_au_owner_usage trigger (0014) picks up row by row.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        kv.record_os_partition(OsPartitionIdentity {
            owner_key: "old",
            key_version: "v1",
            org_id: &org,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        })
        .await
        .unwrap();
        let log = kv.events();
        for id in ["e1", "e2", "e3"] {
            log.append(&event::MemEvent::new(
                id,
                event::Scope::owner("old"),
                "note",
                serde_json::json!({"k": id}),
                event::Origin {
                    source: "test".into(),
                    trust: event::Trust::ToolOutput,
                },
            ))
            .await
            .unwrap();
        }
        let (old_rows, old_bytes) = t85b_usage_of(&kv.pool, "old").await;
        assert_eq!(old_rows, 3);
        assert!(old_bytes > 0);

        assert_eq!(kv.rekey_os_partition("old", "new", "v2").await.unwrap(), 3);

        let (new_rows, new_bytes) = t85b_usage_of(&kv.pool, "new").await;
        assert_eq!(
            new_rows, 3,
            "usage must equal the events actually moved under new_key"
        );
        assert_eq!(new_bytes, old_bytes, "byte total travels with the rows");
        let actual: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM mem_events WHERE scope_owner = ?")
                .bind("new")
                .fetch_one(&kv.pool)
                .await
                .unwrap();
        assert_eq!(
            new_rows, actual,
            "mem_owner_usage must agree with mem_events' real row count"
        );

        // old_key is zeroed — an accurate "nothing here now", not a stale claim.
        assert_eq!(t85b_usage_of(&kv.pool, "old").await, (0, 0));

        // Quota now follows the MOVED owner: tighten new_key's row limit to
        // exactly its current usage and confirm the very next write is rejected
        // — rekey does not leave the new owner "looking like zero usage" and
        // therefore unenforceable (the second bad outcome the task description
        // named).
        sqlx::query(
            "INSERT INTO mem_owner_quota (owner, max_rows, max_bytes) VALUES (?, ?, 268435456)
             ON CONFLICT(owner) DO UPDATE SET max_rows = excluded.max_rows",
        )
        .bind("new")
        .bind(new_rows)
        .execute(&kv.pool)
        .await
        .unwrap();
        let err = log
            .append(&event::MemEvent::new(
                "e4",
                event::Scope::owner("new"),
                "note",
                serde_json::json!({}),
                event::Origin {
                    source: "test".into(),
                    trust: event::Trust::ToolOutput,
                },
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &err,
                MemoryError::QuotaExceeded { owner, dimension: "rows" } if owner == "new"
            ),
            "{err}"
        );
    }

    #[tokio::test]
    async fn t85b_rekey_refusal_leaves_owner_usage_unchanged() {
        // Judgement 10 — mirrors `a_rekey_refuses_when_another_owner_scoped_table_holds_rows`
        // above: when rekey refuses because another owner-scoped table still
        // holds rows, mem_owner_usage must not have been touched by the refused
        // attempt either.
        let kv = KvStore::open_memory().await.unwrap();
        let org = kv.ensure_org_for_user("alice").await.unwrap();
        kv.record_os_partition(OsPartitionIdentity {
            owner_key: "old",
            key_version: "v1",
            org_id: &org,
            space_id: "os:sin90",
            user: "alice",
            module: "sin90",
        })
        .await
        .unwrap();
        kv.events()
            .append(&event::MemEvent::new(
                "e1",
                event::Scope::owner("old"),
                "note",
                serde_json::json!({}),
                event::Origin {
                    source: "test".into(),
                    trust: event::Trust::ToolOutput,
                },
            ))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO mem_instructions
                 (scope_owner, id, layer, priority, body, triggers, status, at)
             VALUES (?, 'i1', 'global', 0, 'remember this', '[]', 'active', ?)",
        )
        .bind("old")
        .bind(now_iso8601())
        .execute(&kv.pool)
        .await
        .unwrap();

        let before = t85b_usage_of(&kv.pool, "old").await;

        let err = kv
            .rekey_os_partition("old", "new", "v2")
            .await
            .expect_err("a partition with rows this cannot move must not move");
        assert!(matches!(err, MemoryError::Conflict(_)), "{err}");

        assert_eq!(
            t85b_usage_of(&kv.pool, "old").await,
            before,
            "a refused rekey must not have touched the old owner's usage"
        );
        assert_eq!(
            t85b_usage_of(&kv.pool, "new").await,
            (0, 0),
            "a refused rekey must not create a usage row for the never-realized new owner"
        );
    }
}

#[cfg(test)]
mod forget_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::assertion::{Assertion, AssertionStore, Forget};
    use crate::event::{EventQuery, EventStore, Scope};
    use crate::retriever::Retriever;
    use sha2::{Digest, Sha256};

    async fn setup(owner: &str) -> KvStore {
        let kv = KvStore::open_memory().await.unwrap();
        kv.assertions()
            .assert(&Assertion::new(
                "a1",
                Scope::owner(owner),
                "favorite_color",
                "is",
                serde_json::json!("blue"),
                vec![],
            ))
            .await
            .unwrap();
        kv
    }

    async fn events(kv: &KvStore, owner: &str) -> Vec<event::StoredEvent> {
        kv.events().scan(&EventQuery::owner(owner)).await.unwrap()
    }

    fn retract_id(owner: &str, id: &str) -> String {
        let input = serde_json::to_string(&["retract", owner, id]).unwrap();
        let hash = Sha256::digest(input.as_bytes());
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[tokio::test]
    async fn forget_records_timestamp_and_one_correct_retraction_event() {
        let kv = setup("alice").await;
        assert_eq!(
            kv.forget("alice", "a1", "t2").await.unwrap(),
            Forget::Forgotten
        );
        let row = sqlx::query("SELECT recorded_to FROM mem_assertions WHERE id='a1'")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(
            row.get::<Option<String>, _>("recorded_to").as_deref(),
            Some("t2")
        );
        let events = events(&kv, "alice").await;
        assert_eq!(events.len(), 1);
        let e = &events[0].event;
        assert_eq!(e.id, retract_id("alice", "a1"));
        assert_eq!(e.kind, "assertion.retracted");
        assert_eq!(e.scope.owner, "alice");
        assert_eq!(e.body["assertion_id"], "a1");
        assert_eq!(e.at, "t2");
    }

    #[tokio::test]
    async fn forget_repeat_keeps_original_timestamp_and_one_event() {
        let kv = setup("alice").await;
        assert_eq!(
            kv.forget("alice", "a1", "t2").await.unwrap(),
            Forget::Forgotten
        );
        assert_eq!(
            kv.forget("alice", "a1", "t3").await.unwrap(),
            Forget::AlreadyForgotten
        );
        let row = sqlx::query("SELECT recorded_to FROM mem_assertions WHERE id='a1'")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(
            row.get::<Option<String>, _>("recorded_to").as_deref(),
            Some("t2")
        );
        let ev = events(&kv, "alice").await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].event.at, "t2");
    }

    #[tokio::test]
    async fn forget_foreign_owner_and_missing_id_are_not_found_without_side_effects() {
        let kv = setup("alice").await;
        assert_eq!(
            kv.forget("bob", "a1", "t4").await.unwrap(),
            Forget::NotFound
        );
        assert_eq!(
            kv.forget("alice", "missing", "t4").await.unwrap(),
            Forget::NotFound
        );
        let row = sqlx::query("SELECT recorded_to FROM mem_assertions WHERE id='a1'")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(row.get::<Option<String>, _>("recorded_to"), None);
        assert!(events(&kv, "alice").await.is_empty());
        assert!(events(&kv, "bob").await.is_empty());
    }

    #[tokio::test]
    async fn forget_quota_failure_keeps_assertion_live_and_can_retry() {
        let kv = setup("alice").await;
        sqlx::query("UPDATE mem_owner_quota SET max_rows=0 WHERE owner='*'")
            .execute(&kv.pool)
            .await
            .unwrap();
        assert!(matches!(
            kv.forget("alice", "a1", "t2").await,
            Err(MemoryError::QuotaExceeded { .. })
        ));
        let row = sqlx::query("SELECT recorded_to FROM mem_assertions WHERE id='a1'")
            .fetch_one(&kv.pool)
            .await
            .unwrap();
        assert_eq!(row.get::<Option<String>, _>("recorded_to"), None);
        assert!(events(&kv, "alice").await.is_empty());
        sqlx::query("UPDATE mem_owner_quota SET max_rows=100 WHERE owner='*'")
            .execute(&kv.pool)
            .await
            .unwrap();
        assert_eq!(
            kv.forget("alice", "a1", "t3").await.unwrap(),
            Forget::Forgotten
        );
        assert_eq!(events(&kv, "alice").await.len(), 1);
    }

    #[tokio::test]
    async fn forgotten_assertion_stays_out_of_search_after_rebuild() {
        let kv = setup("alice").await;
        kv.assertions()
            .assert(&Assertion::new(
                "a2",
                Scope::owner("alice"),
                "favorite_color",
                "is",
                serde_json::json!("green"),
                vec![],
            ))
            .await
            .unwrap();
        let retriever = kv.retriever();
        assert_eq!(
            retriever.search("blue", "alice", 10).await.unwrap().len(),
            1
        );
        let before = retriever
            .search_any("blue missing", "alice", 10)
            .await
            .unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].assertion.id, "a1");
        assert_eq!(
            kv.forget("alice", "a1", "t2").await.unwrap(),
            Forget::Forgotten
        );
        assert!(
            retriever
                .search("blue", "alice", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            retriever
                .search_any("blue missing", "alice", 10)
                .await
                .unwrap()
                .is_empty()
        );
        sqlx::query("DELETE FROM mem_assertions_fts")
            .execute(&kv.pool)
            .await
            .unwrap();
        assert!(
            retriever
                .search("green", "alice", 10)
                .await
                .unwrap()
                .is_empty()
        );
        retriever.rebuild().await.unwrap();
        assert!(
            retriever
                .search("blue", "alice", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            retriever
                .search_any("blue missing", "alice", 10)
                .await
                .unwrap()
                .is_empty()
        );
        let live = retriever
            .search_any("green missing", "alice", 10)
            .await
            .unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].assertion.id, "a2");
    }

    #[tokio::test]
    async fn forget_retraction_ids_do_not_collide_across_owner_and_assertion_id() {
        let kv = KvStore::open_memory().await.unwrap();
        let store = kv.assertions();
        for (owner, id) in [("alice", "xa1"), ("alicex", "a1")] {
            store
                .assert(&Assertion::new(
                    id,
                    Scope::owner(owner),
                    "favorite_color",
                    "is",
                    serde_json::json!("blue"),
                    vec![],
                ))
                .await
                .unwrap();
        }

        let retriever = kv.retriever();
        for owner in ["alice", "alicex"] {
            assert_eq!(retriever.search("blue", owner, 10).await.unwrap().len(), 1);
        }
        for (owner, id) in [("alice", "xa1"), ("alicex", "a1")] {
            assert_eq!(kv.forget(owner, id, "t2").await.unwrap(), Forget::Forgotten);
            assert_eq!(
                kv.forget(owner, id, "t3").await.unwrap(),
                Forget::AlreadyForgotten
            );
        }
        for owner in ["alice", "alicex"] {
            let events = events(&kv, owner).await;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event.kind, "assertion.retracted");
        }
        assert_ne!(
            events(&kv, "alice").await[0].event.id,
            events(&kv, "alicex").await[0].event.id
        );
        for owner in ["alice", "alicex"] {
            assert!(
                retriever
                    .search("blue", owner, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        retriever.rebuild().await.unwrap();
        for owner in ["alice", "alicex"] {
            assert!(
                retriever
                    .search("blue", owner, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[cfg(test)]
mod session_log_tests {
    use super::*;
    use agent24_models::Msg;
    use event::{EventQuery, EventStore, MemEvent, Origin, Scope, Trust};
    use session::CanonicalSession;
    use session_log::ImportOutcome;

    fn origin(trust: Trust) -> Origin {
        Origin {
            source: "test".into(),
            trust,
        }
    }
    fn assistant(s: &str) -> Msg {
        Msg::assistant(Some(s.into()), vec![])
    }
    async fn events(kv: &KvStore, owner: &str, sid: &str) -> Result<Vec<event::StoredEvent>> {
        kv.events()
            .scan(&EventQuery::owner(owner).session(sid))
            .await
    }
    async fn turn(
        log: &session_log::SessionLog,
        sid: &str,
        turn_no: u64,
        u: &str,
        a: &str,
    ) -> Result<()> {
        append(log, "o", sid, turn_no, u, a).await?;
        Ok(())
    }
    async fn append(
        log: &session_log::SessionLog,
        o: &str,
        s: &str,
        turn_no: u64,
        u: &str,
        a: &str,
    ) -> Result<session_log::TurnIds> {
        log.append_turn(
            o,
            s,
            turn_no,
            &Msg::user(u),
            origin(Trust::UserSaid),
            &assistant(a),
            origin(Trust::Model),
        )
        .await
    }
    async fn quota(kv: &KvStore, owner: &str, rows: i64) -> Result<()> {
        sqlx::query("INSERT INTO mem_owner_quota(owner,max_rows,max_bytes) VALUES(?,?,268435456)")
            .bind(owner)
            .bind(rows)
            .execute(&kv.pool)
            .await?;
        Ok(())
    }
    #[tokio::test]
    async fn purge_session_removes_one_session_whole_and_keeps_others() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();
        append(&log, "o", "gone", 0, "u0", "a0").await?;
        append(&log, "o", "gone", 1, "u1", "a1").await?;
        append(&log, "o", "kept", 0, "k0", "ka0").await?;
        append(&log, "other", "gone", 0, "x0", "xa0").await?;
        kv.put("session", "gone", &CanonicalSession::new("gone"))
            .await?;

        let purge = log
            .purge_session("o", "gone", "9999-01-01T00:00:00Z")
            .await?;
        assert_eq!(purge.events, 4);
        assert_eq!(purge.legacy_blob, 1);
        assert!(events(&kv, "o", "gone").await?.is_empty());
        assert!(CanonicalSession::load(&kv, "gone").await?.is_none());
        // Another session of the same owner, and the same session id under
        // another owner, are untouched.
        assert_eq!(events(&kv, "o", "kept").await?.len(), 2);
        assert_eq!(events(&kv, "other", "gone").await?.len(), 2);
        // Usage counters follow the delete.
        let counted: i64 =
            sqlx::query_scalar("SELECT row_count FROM mem_owner_usage WHERE owner = 'o'")
                .fetch_one(&kv.pool)
                .await?;
        assert_eq!(counted, 2);
        // Repeating it deletes nothing.
        assert!(
            log.purge_session("o", "gone", "9999-01-01T00:00:00Z")
                .await?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn purge_session_keeps_a_session_the_user_wrote_into_later() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();
        append(&log, "o", "s", 0, "inbound-q", "inbound-a").await?;
        // Pretend the first turn happened long ago and a /chat turn is new.
        sqlx::query("UPDATE mem_events SET at = '2026-01-01T00:00:00Z'")
            .execute(&kv.pool)
            .await?;
        append(&log, "o", "s", 1, "chat-q", "chat-a").await?;

        // Events after `not_after` (the chat turn): nothing is deleted.
        let kept = log.purge_session("o", "s", "2026-01-01T00:00:01Z").await?;
        assert!(kept.kept_newer);
        assert_eq!(kept.events, 0);
        assert_eq!(events(&kv, "o", "s").await?.len(), 4);

        // Positive control: with no later event the whole session goes.
        sqlx::query("UPDATE mem_events SET at = '2026-01-01T00:00:00Z'")
            .execute(&kv.pool)
            .await?;
        let purged = log.purge_session("o", "s", "2026-01-01T00:00:01Z").await?;
        assert!(!purged.kept_newer);
        assert_eq!(purged.events, 4);
        // An empty bound keeps everything.
        append(&log, "o", "t", 0, "x", "y").await?;
        assert!(log.purge_session("o", "t", "").await?.kept_newer);
        Ok(())
    }

    #[tokio::test]
    async fn purge_session_keeps_a_chat_turn_written_while_the_run_was_still_running() -> Result<()>
    {
        // The /chat turn is OLDER than `not_after` (the run ended hours
        // later), so only its origin can tell it apart from the run's own.
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();
        append(&log, "o", "s", 0, "inbound-q", "inbound-a").await?;
        log.append_turn(
            "o",
            "s",
            1,
            &Msg::user("chat-q"),
            Origin {
                source: "chat".into(),
                trust: Trust::UserSaid,
            },
            &assistant("chat-a"),
            Origin {
                source: "agent_loop".into(),
                trust: Trust::Model,
            },
        )
        .await?;
        sqlx::query("UPDATE mem_events SET at = '2026-01-01T00:00:00Z'")
            .execute(&kv.pool)
            .await?;
        let kept = log.purge_session("o", "s", "2026-01-02T00:00:00Z").await?;
        assert!(kept.kept_newer);
        assert_eq!(events(&kv, "o", "s").await?.len(), 4);

        // Positive control: the same session without the chat turn goes.
        append(&log, "o", "t", 0, "x", "y").await?;
        sqlx::query("UPDATE mem_events SET at = '2026-01-01T00:00:00Z'")
            .execute(&kv.pool)
            .await?;
        let purged = log.purge_session("o", "t", "2026-01-02T00:00:00Z").await?;
        assert!(!purged.kept_newer);
        assert_eq!(purged.events, 2);
        Ok(())
    }

    #[tokio::test]
    async fn purge_session_with_an_empty_bound_deletes_nothing_at_all() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();
        append(&log, "o", "s", 0, "q", "a").await?;
        kv.put("session", "s", &CanonicalSession::new("s")).await?;
        let report = log.purge_session("o", "s", "").await?;
        assert!(report.kept_newer);
        assert_eq!((report.events, report.gaps, report.legacy_blob), (0, 0, 0));
        assert_eq!(events(&kv, "o", "s").await?.len(), 2);
        assert!(CanonicalSession::load(&kv, "s").await?.is_some());
        Ok(())
    }

    fn turn_id(o: &str, s: &str, n: u64, role: &str) -> Result<String> {
        use sha2::{Digest, Sha256};
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(o, s, n, role))?)
        ))
    }
    fn contents(view: &session_log::SessionView) -> Vec<&str> {
        view.tail
            .iter()
            .map(|(_, m)| m.content.as_deref().unwrap_or("<missing>"))
            .collect()
    }

    #[tokio::test]
    async fn turn_rejects_incomplete_event_pair() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let (o, s) = ("owner", "s");
        let assistant = assistant("answer");
        let occupied = MemEvent::new(
            turn_id(o, s, 1, "assistant")?,
            Scope::owner(o).with_session(s),
            "message",
            serde_json::to_value(&assistant)?,
            origin(Trust::Model),
        );
        kv.events().append(&occupied).await?;

        // This only checks the pre-write conflict check; it does not prove transaction rollback.
        assert!(matches!(
            append(&kv.session_log(), o, s, 1, "question", "answer").await,
            Err(MemoryError::Conflict(_))
        ));
        assert!(
            events(&kv, o, s)
                .await?
                .iter()
                .all(|e| e.event.body["role"] != "user")
        );
        Ok(())
    }

    #[tokio::test]
    async fn turn_is_idempotent_and_conflict_checked() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let (o, s) = ("owner", "s");
        let log = kv.session_log();
        let first = append(&log, o, s, 1, "question", "answer").await?;
        let retry = append(&log, o, s, 1, "question", "answer").await?;
        assert_eq!((first.user, first.assistant), (retry.user, retry.assistant));
        assert_eq!(events(&kv, o, s).await?.len(), 2);
        assert!(matches!(
            append(&log, o, s, 1, "question", "changed").await,
            Err(MemoryError::Conflict(_))
        ));
        let changed_user = log
            .append_turn(
                o,
                s,
                1,
                &Msg::user("changed question"),
                origin(Trust::UserSaid),
                &assistant("answer"),
                origin(Trust::Model),
            )
            .await;
        let changed_assistant = log
            .append_turn(
                o,
                s,
                1,
                &Msg::user("question"),
                origin(Trust::UserSaid),
                &assistant("changed"),
                origin(Trust::Model),
            )
            .await;
        let changed_user_trust = log
            .append_turn(
                o,
                s,
                1,
                &Msg::user("question"),
                origin(Trust::Model),
                &assistant("answer"),
                origin(Trust::Model),
            )
            .await;
        let changed_assistant_trust = log
            .append_turn(
                o,
                s,
                1,
                &Msg::user("question"),
                origin(Trust::UserSaid),
                &assistant("answer"),
                origin(Trust::UserSaid),
            )
            .await;
        for err in [
            changed_user,
            changed_assistant,
            changed_user_trust,
            changed_assistant_trust,
        ] {
            assert!(
                matches!(err, Err(MemoryError::Conflict(_))),
                "expected conflicting turn identity: {err:?}"
            );
        }
        let different_source = log
            .append_turn(
                o,
                s,
                1,
                &Msg::user("question"),
                Origin {
                    source: "another-source".into(),
                    trust: Trust::UserSaid,
                },
                &assistant("answer"),
                origin(Trust::Model),
            )
            .await;
        assert!(
            matches!(different_source, Err(MemoryError::Conflict(_))),
            "same IDs with different provenance must conflict"
        );
        append(
            &log,
            "other-owner",
            s,
            1,
            "separate question",
            "separate answer",
        )
        .await?;
        assert_eq!(events(&kv, "other-owner", s).await?.len(), 2);
        assert_eq!(
            contents(&log.load_view(o, s).await?),
            ["question", "answer"]
        );
        assert_eq!(
            events(&kv, o, s).await?.len(),
            2,
            "conflicts must leave history unchanged"
        );
        append(&log, o, "another-session", 1, "session isolated", "answer").await?;
        assert_eq!(events(&kv, o, "another-session").await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn identical_user_text_in_distinct_turns_is_preserved() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();

        let first = append(&log, "o", "s", 1, "继续", "第一轮回答").await?;
        let second = append(&log, "o", "s", 2, "继续", "第二轮回答").await?;
        assert_eq!(
            append(&log, "o", "s", 1, "继续", "第一轮回答").await?,
            first
        );
        assert_eq!(
            append(&log, "o", "s", 2, "继续", "第二轮回答").await?,
            second
        );
        assert_eq!(events(&kv, "o", "s").await?.len(), 4);
        assert_eq!(
            contents(&log.load_view("o", "s").await?),
            ["继续", "第一轮回答", "继续", "第二轮回答"]
        );

        append(&log, "o", "same-answer", 1, "继续", "相同回答").await?;
        append(&log, "o", "same-answer", 2, "继续", "相同回答").await?;
        assert_eq!(events(&kv, "o", "same-answer").await?.len(), 4);
        assert_eq!(
            contents(&log.load_view("o", "same-answer").await?),
            ["继续", "相同回答", "继续", "相同回答"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn quota_zero_and_one_roll_back_turn() -> Result<()> {
        for rows in [0, 1] {
            let kv = KvStore::open_memory().await?;
            quota(&kv, "q", rows).await?;
            // quota=1 rejects the second event write, so it verifies transaction rollback.
            assert!(matches!(
                append(&kv.session_log(), "q", "s", 1, "u", "a").await,
                Err(MemoryError::QuotaExceeded { owner, dimension: "rows" }) if owner == "q"
            ));
            assert!(
                events(&kv, "q", "s").await?.is_empty(),
                "quota={rows} must leave no partial turn"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn import_is_atomic_marked_idempotent_and_replayable() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let mut old = CanonicalSession::new("legacy");
        old.summary = Some("older context".into());
        old.recent = vec![Msg::user("old question"), assistant("old answer")];
        let log = kv.session_log();
        assert!(matches!(
            log.import_legacy("o", &old).await?,
            ImportOutcome::Imported { events: 4 }
        ));
        assert!(matches!(
            log.import_legacy("o", &old).await?,
            ImportOutcome::AlreadyImported
        ));
        let stored = events(&kv, "o", "legacy").await?;
        assert_eq!(stored.len(), 4);
        assert_eq!(stored[0].event.kind, "session.summary");
        assert_eq!(stored[0].event.body["covered_through_seq"], 0);
        assert_eq!(stored[1].event.origin.source, "migration");
        assert_eq!(stored[3].event.kind, "session.imported");
        assert_eq!(
            stored[3].event.body,
            serde_json::json!({"from":"kv","messages":2,"had_summary":true})
        );
        let replay = replay::replayed_from_events(&stored)?;
        assert_eq!(replay.messages, old.recent);
        assert_eq!(
            replay
                .provenance
                .iter()
                .map(|p| p.trust)
                .collect::<Vec<_>>(),
            [Trust::UserSaid, Trust::Model]
        );
        assert!(matches!(
            log.import_legacy("o", &CanonicalSession::new("empty"))
                .await?,
            ImportOutcome::NothingToImport
        ));
        let failed = KvStore::open_memory().await?;
        quota(&failed, "q", 1).await?;
        assert!(failed.session_log().import_legacy("q", &old).await.is_err());
        assert!(events(&failed, "q", "legacy").await?.is_empty());

        let next = append(&log, "o", "legacy", 1, "new question", "new answer").await?;
        assert_eq!(
            next,
            append(&log, "o", "legacy", 1, "new question", "new answer").await?
        );
        assert_eq!(
            contents(&log.load_view("o", "legacy").await?),
            ["old question", "old answer", "new question", "new answer"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn summaries_follow_session_message_sequences() -> Result<()> {
        let kv = KvStore::open_memory().await?;
        let log = kv.session_log();
        turn(&log, "s", 1, "one", "two").await?;
        turn(&log, "other", 1, "interleave", "x").await?;
        turn(&log, "s", 2, "three", "four").await?;
        let first_summary_seq = log.append_summary("o", "s", "summary one", 2).await?;
        assert!(
            events(&kv, "o", "s").await?.iter().any(
                |event| event.seq == first_summary_seq && event.event.kind == "session.summary"
            )
        );
        assert_eq!(contents(&log.load_view("o", "s").await?), ["three", "four"]);
        turn(&log, "other", 2, "interleave two", "y").await?;
        turn(&log, "s", 3, "five", "six").await?;
        let second_summary_seq = log.append_summary("o", "s", "summary two", 6).await?;
        assert!(
            events(&kv, "o", "s")
                .await?
                .iter()
                .any(|event| event.seq == second_summary_seq
                    && event.event.kind == "session.summary")
        );
        let view = log.load_view("o", "s").await?;
        assert_eq!(view.summary.as_deref(), Some("summary two"));
        assert_eq!(view.covered_through_seq, 6);
        assert_eq!(contents(&view), ["five", "six"]);
        Ok(())
    }
}
