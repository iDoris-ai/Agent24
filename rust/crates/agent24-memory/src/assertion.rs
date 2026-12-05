//! MD-3a: the semantic authority — an immutable BI-TEMPORAL assertion ledger
//! (SPEC-MD-ME §1/§2, ADR-028; graphiti's two intervals + invalidate-never-delete).
//!
//! An [`Assertion`] is a `(subject, predicate, object)` belief carrying TWO
//! independent time intervals: **valid-time** (`valid_from`/`valid_to`, when the
//! fact holds in the world) and **recorded-time** (`recorded_from`/`recorded_to`,
//! when the system believed it). [`AssertionStore::beliefs_as_of`] answers "what
//! did we believe at recorded time R about what was true at valid time V" — the
//! four-quadrant bi-temporal query.
//!
//! Contradictions are handled by SUPERSEDING, never deleting: asserting a new
//! version with `supersedes = old_id` closes the old row's `recorded_to`, so the
//! old belief is still visible when you roll `recorded_at` back. Evidence (event
//! ids) is never dropped.
//!
//! `qualified = false` is an unconfirmed candidate: it is excluded from
//! [`beliefs_as_of`] unless [`BeliefQuery::include_unqualified`] is set — the
//! "candidates do not enter default recall" governance rule (MD-4 keys on it).

use agent24_core::util::now_iso8601;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqlitePool};

use crate::Result;
use crate::event::{EventId, EventLog, MemEvent, Origin, Scope, Trust};

pub type AssertionId = String;

/// Outcome of an owner-scoped withdrawal; the assertion row is always retained.
#[derive(Debug, PartialEq, Eq)]
pub enum Forget {
    Forgotten,
    AlreadyForgotten,
    /// Missing or owned by somebody else, without disclosing which.
    NotFound,
}

/// Mirror of migration 0019's cap on an exempt `assertion.retracted` payload
/// (`LENGTH(CAST(payload AS BLOB)) <= 256`) — a limit on the SERIALIZED payload,
/// so JSON-escaped characters in an id count double. Keep the two in step.
pub const RETRACT_EXEMPT_MAX_PAYLOAD_BYTES: usize = 256;

/// Close a belief and append its retraction event atomically. Repeated calls
/// preserve the first withdrawal time and do not append another event.
pub async fn forget(pool: &SqlitePool, owner: &str, id: &str, at: &str) -> Result<Forget> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let updated = sqlx::query(
        "UPDATE mem_assertions SET recorded_to = ?
         WHERE id = ? AND scope_owner = ? AND recorded_to IS NULL",
    )
    .bind(at)
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM mem_assertions WHERE id = ? AND scope_owner = ?")
                .bind(id)
                .bind(owner)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok(if exists.is_some() {
            Forget::AlreadyForgotten
        } else {
            Forget::NotFound
        });
    }

    // Preserve field boundaries so distinct owner/id pairs cannot alias.
    let base_key = serde_json::to_string(&["retract", owner, id])?;
    let base_id = crate::artifact::checksum(&base_key);
    let existing_ids: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT id FROM mem_events WHERE id = ? OR id LIKE ?")
            .bind(&base_id)
            .bind(format!("{base_id}-%"))
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();

    let event_id = if !existing_ids.contains(&base_id) {
        base_id
    } else {
        let mut suffix = 1;
        loop {
            let candidate = format!("{base_id}-{suffix}");
            if !existing_ids.contains(&candidate) {
                break candidate;
            }
            suffix += 1;
        }
    };

    let mut event = MemEvent::new(
        event_id,
        Scope::owner(owner),
        "assertion.retracted",
        serde_json::json!({ "assertion_id": id }),
        Origin {
            source: "memory.forget".to_owned(),
            trust: Trust::UserSaid,
        },
    );
    event.at = at.to_owned();
    if let Err(err) = EventLog::append_tx(&mut tx, &event).await {
        // The quota exemption (migration 0019) only covers a retraction payload
        // of at most `RETRACT_EXEMPT_MAX_PAYLOAD_BYTES`. An id long enough to
        // push past it is charged as ordinary content, so on a full partition
        // the refusal is not "you are out of quota" but "this id cannot be
        // retracted here" — say so, typed. The transaction is dropped
        // (rolled back) on this early return, assertion row included.
        if matches!(err, crate::MemoryError::QuotaExceeded { .. })
            && serde_json::to_string(&event.body)?.len() > RETRACT_EXEMPT_MAX_PAYLOAD_BYTES
        {
            return Err(crate::MemoryError::RetractIdTooLong);
        }
        return Err(err);
    }
    tx.commit().await?;
    Ok(Forget::Forgotten)
}

/// How a belief was acquired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    /// Stated by a speaker (`user said`).
    Said,
    /// Directly observed (a tool result, a sensor).
    Observed,
    /// Inferred/derived by the model from other facts.
    Derived,
}

impl Modality {
    fn as_str(self) -> &'static str {
        match self {
            Modality::Said => "said",
            Modality::Observed => "observed",
            Modality::Derived => "derived",
        }
    }
    /// Unrecognized values map to the LEAST-authoritative `Derived` (an unknown
    /// provenance is not trusted as a direct observation).
    fn parse(s: &str) -> Modality {
        match s {
            "said" => Modality::Said,
            "observed" => Modality::Observed,
            _ => Modality::Derived,
        }
    }
}

/// One bi-temporal belief. Build with [`Assertion::new`] then adjust fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assertion {
    pub id: AssertionId,
    pub scope: Scope,
    pub subject: String,
    pub predicate: String,
    pub object: Value,
    /// Valid-time interval: when the fact holds in the world. `valid_to = None`
    /// means still valid.
    pub valid_from: String,
    pub valid_to: Option<String>,
    /// Recorded-time interval: when the system believed it. `recorded_to = None`
    /// means still believed (the current record).
    pub recorded_from: String,
    pub recorded_to: Option<String>,
    pub evidence: Vec<EventId>,
    /// Trusted host source reference, stored in the same row/transaction as
    /// the assertion content. Missing legacy metadata is not ordinary data.
    #[serde(default)]
    pub source_ref: Option<Value>,
    pub confidence: f32,
    pub modality: Modality,
    pub speaker: Option<String>,
    pub writer_version: String,
    /// The assertion id this one replaces, if it is a correction.
    pub supersedes: Option<AssertionId>,
    /// `false` = unconfirmed candidate; excluded from default recall.
    pub qualified: bool,
}

impl Assertion {
    /// A new qualified `Said` belief, valid and recorded from now, both intervals
    /// open, confidence 1.0. Adjust fields directly for other cases.
    pub fn new(
        id: impl Into<String>,
        scope: Scope,
        subject: impl Into<String>,
        predicate: impl Into<String>,
        object: Value,
        evidence: Vec<EventId>,
    ) -> Self {
        let now = now_iso8601();
        Self {
            id: id.into(),
            scope,
            subject: subject.into(),
            predicate: predicate.into(),
            object,
            valid_from: now.clone(),
            valid_to: None,
            recorded_from: now,
            recorded_to: None,
            evidence,
            source_ref: None,
            confidence: 1.0,
            modality: Modality::Said,
            speaker: None,
            writer_version: "md3a".to_owned(),
            supersedes: None,
            qualified: true,
        }
    }
}

/// The bi-temporal query. `valid_at`/`recorded_at` default to "now" (the current
/// belief about the currently-valid fact) when `None`.
#[derive(Debug, Clone)]
pub struct BeliefQuery {
    pub owner: String,
    pub subject: Option<String>,
    pub valid_at: Option<String>,
    pub recorded_at: Option<String>,
    /// Include `qualified = false` candidates. Default false — candidates do not
    /// enter default recall.
    pub include_unqualified: bool,
}

impl BeliefQuery {
    /// Current beliefs for `owner`: both times = now, qualified only.
    pub fn owner(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            subject: None,
            valid_at: None,
            recorded_at: None,
            include_unqualified: false,
        }
    }
    pub fn subject(mut self, s: impl Into<String>) -> Self {
        self.subject = Some(s.into());
        self
    }
    pub fn valid_at(mut self, t: impl Into<String>) -> Self {
        self.valid_at = Some(t.into());
        self
    }
    pub fn recorded_at(mut self, t: impl Into<String>) -> Self {
        self.recorded_at = Some(t.into());
        self
    }
    pub fn with_unqualified(mut self) -> Self {
        self.include_unqualified = true;
        self
    }
}

/// The immutable bi-temporal semantic authority.
#[async_trait]
pub trait AssertionStore: Send + Sync {
    /// Record a belief. If `a.supersedes` is set, the superseded assertion's
    /// recorded_to is CLOSED at `a.recorded_from` in the same transaction — the
    /// old row is kept (a correction, not a delete). Returns the id.
    async fn assert(&self, a: &Assertion) -> Result<AssertionId>;
    /// Stop believing an assertion as of `at`: closes its `recorded_to` (a no-op
    /// if already closed). The row is retained. Scoped by `owner` — a caller
    /// cannot retract another owner's belief even holding its id (which is
    /// caller-minted and often derivable, so not a secret — review #119).
    async fn retract(&self, id: &AssertionId, owner: &str, at: &str) -> Result<()>;
    /// The beliefs matching `q`'s bi-temporal point (and optional subject),
    /// qualified-only unless asked otherwise.
    async fn beliefs_as_of(&self, q: &BeliefQuery) -> Result<Vec<Assertion>>;
}

/// SQLite-backed [`AssertionStore`] over the shared memory DB.
#[derive(Clone)]
pub struct AssertionLedger {
    pool: SqlitePool,
    gate: crate::disk_gate::DiskGate,
}

impl AssertionLedger {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            gate: crate::disk_gate::DiskGate::disabled(),
        }
    }

    /// Attach the pre-write disk check (P1-02c c4).
    pub(crate) fn with_gate(mut self, gate: crate::disk_gate::DiskGate) -> Self {
        self.gate = gate;
        self
    }

    /// Insert one assertion row on a caller-owned connection — no transaction of
    /// its own, no supersede handling (the caller owns both). `pub(crate)` so
    /// MD-4's write-gate can commit an assertion AND its audit event in ONE
    /// transaction (review #121 B1: otherwise a belief can land with no audit).
    pub(crate) async fn insert_tx(
        conn: &mut sqlx::sqlite::SqliteConnection,
        a: &Assertion,
    ) -> Result<()> {
        let scope_json = serde_json::to_string(&a.scope)?;
        let object = serde_json::to_string(&a.object)?;
        let evidence = serde_json::to_string(&a.evidence)?;
        sqlx::query(
            "INSERT INTO mem_assertions
                 (id, scope_owner, scope, subject, predicate, object,
                  valid_from, valid_to, recorded_from, recorded_to,
                  evidence, source_ref, confidence, modality, speaker, writer_version,
                  supersedes, qualified)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&a.id)
        .bind(&a.scope.owner)
        .bind(&scope_json)
        .bind(&a.subject)
        .bind(&a.predicate)
        .bind(&object)
        .bind(&a.valid_from)
        .bind(&a.valid_to)
        .bind(&a.recorded_from)
        .bind(&a.recorded_to)
        .bind(&evidence)
        .bind(
            a.source_ref
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(a.confidence as f64)
        .bind(a.modality.as_str())
        .bind(&a.speaker)
        .bind(&a.writer_version)
        .bind(&a.supersedes)
        .bind(i64::from(a.qualified))
        .execute(&mut *conn)
        .await?;
        crate::retriever::FtsRetriever::index_tx(
            conn,
            &a.id,
            &a.scope.owner,
            &a.subject,
            &a.predicate,
            &object,
        )
        .await?;
        Ok(())
    }

    /// Build an [`Assertion`] from a row selecting all its columns. `pub(crate)`
    /// so the MD-3b retriever can reuse it when joining the FTS projection back to
    /// the ledger.
    pub(crate) fn row_to_assertion(row: &sqlx::sqlite::SqliteRow) -> Result<Assertion> {
        Ok(Assertion {
            id: row.get("id"),
            scope: serde_json::from_str(&row.get::<String, _>("scope"))?,
            subject: row.get("subject"),
            predicate: row.get("predicate"),
            object: serde_json::from_str(&row.get::<String, _>("object"))?,
            valid_from: row.get("valid_from"),
            valid_to: row.get("valid_to"),
            recorded_from: row.get("recorded_from"),
            recorded_to: row.get("recorded_to"),
            evidence: serde_json::from_str(&row.get::<String, _>("evidence"))?,
            source_ref: row
                .get::<Option<String>, _>("source_ref")
                .map(|source| serde_json::from_str(&source))
                .transpose()?,
            confidence: row.get::<f64, _>("confidence") as f32,
            modality: Modality::parse(&row.get::<String, _>("modality")),
            speaker: row.get("speaker"),
            writer_version: row.get("writer_version"),
            supersedes: row.get("supersedes"),
            qualified: row.get::<i64, _>("qualified") != 0,
        })
    }
}

#[async_trait]
impl AssertionStore for AssertionLedger {
    async fn assert(&self, a: &Assertion) -> Result<AssertionId> {
        self.gate.check(crate::disk_gate::WriteClass::Content)?;
        // Serialize the whole correction so a superseded row cannot be left open
        // by a crash between the two writes.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        if let Some(old) = &a.supersedes {
            // Close the old record at the moment the new one is recorded — only if
            // still open, so a re-run does not move an already-closed boundary.
            sqlx::query(
                "UPDATE mem_assertions SET recorded_to = ?
                 WHERE id = ? AND scope_owner = ? AND recorded_to IS NULL",
            )
            .bind(&a.recorded_from)
            .bind(old)
            .bind(&a.scope.owner)
            .execute(&mut *tx)
            .await?;
        }

        Self::insert_tx(&mut tx, a).await?;
        tx.commit().await?;
        Ok(a.id.clone())
    }

    async fn retract(&self, id: &AssertionId, owner: &str, at: &str) -> Result<()> {
        // Owner-scoped like the assert/supersede path: a foreign id cannot close
        // this owner's belief, and this owner's id cannot reach across tenants.
        self.gate.check(crate::disk_gate::WriteClass::Retract)?;
        sqlx::query(
            "UPDATE mem_assertions SET recorded_to = ?
             WHERE id = ? AND scope_owner = ? AND recorded_to IS NULL",
        )
        .bind(at)
        .bind(id)
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn beliefs_as_of(&self, q: &BeliefQuery) -> Result<Vec<Assertion>> {
        // "now" defaults: the current belief about the currently-valid fact.
        let now = now_iso8601();
        let valid_at = q.valid_at.as_deref().unwrap_or(&now);
        let recorded_at = q.recorded_at.as_deref().unwrap_or(&now);

        // Interval containment for a half-open [from, to) at each axis: from <= t
        // AND (to IS NULL OR t < to). A NULL upper bound is an open interval.
        let mut sql = String::from(
            "SELECT id, scope, subject, predicate, object, valid_from, valid_to,
                    recorded_from, recorded_to, evidence, source_ref, confidence, modality,
                    speaker, writer_version, supersedes, qualified
             FROM mem_assertions
             WHERE scope_owner = ?
               AND valid_from <= ? AND (valid_to IS NULL OR ? < valid_to)
               AND recorded_from <= ? AND (recorded_to IS NULL OR ? < recorded_to)",
        );
        if !q.include_unqualified {
            sql.push_str(" AND qualified = 1");
        }
        if q.subject.is_some() {
            sql.push_str(" AND subject = ?");
        }
        sql.push_str(" ORDER BY subject ASC, recorded_from ASC, id ASC");

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&q.owner)
            .bind(valid_at)
            .bind(valid_at)
            .bind(recorded_at)
            .bind(recorded_at);
        if let Some(s) = &q.subject {
            query = query.bind(s);
        }
        let rows = query.fetch_all(&self.pool).await?;
        rows.iter().map(Self::row_to_assertion).collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::{KvStore, MemoryError};

    async fn ledger() -> AssertionLedger {
        KvStore::open_memory().await.unwrap().assertions()
    }

    fn assertion(id: &str, owner: &str, subject: &str, object: Value) -> Assertion {
        Assertion::new(
            id,
            Scope::owner(owner),
            subject,
            "is",
            object,
            vec!["e1".into()],
        )
    }

    #[tokio::test]
    async fn assert_then_read_current_belief() {
        let l = ledger().await;
        l.assert(&assertion("a1", "u1", "sky", serde_json::json!("blue")))
            .await
            .unwrap();
        let beliefs = l.beliefs_as_of(&BeliefQuery::owner("u1")).await.unwrap();
        assert_eq!(beliefs.len(), 1);
        assert_eq!(beliefs[0].object, serde_json::json!("blue"));
        assert_eq!(beliefs[0].evidence, vec!["e1".to_owned()]);
    }

    #[tokio::test]
    async fn assertion_schema_persists_source_reference_with_content() {
        let ledger = ledger().await;
        let columns: Vec<String> = sqlx::query("PRAGMA table_info(mem_assertions)")
            .fetch_all(&ledger.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get("name"))
            .collect();
        assert!(columns.iter().any(|column| column == "source_ref"));
    }

    #[tokio::test]
    async fn contradiction_is_a_new_version_not_a_delete() {
        let l = ledger().await;
        // Recorded at r1: we believe the sky is blue.
        let mut v1 = assertion("v1", "u1", "sky", serde_json::json!("blue"));
        v1.recorded_from = "2020-01-01T00:00:00Z".into();
        v1.valid_from = "2020-01-01T00:00:00Z".into();
        l.assert(&v1).await.unwrap();

        // Recorded at r2: correction — the sky is grey. Supersedes v1.
        let mut v2 = assertion("v2", "u1", "sky", serde_json::json!("grey"));
        v2.recorded_from = "2020-06-01T00:00:00Z".into();
        v2.valid_from = "2020-06-01T00:00:00Z".into();
        v2.supersedes = Some("v1".into());
        l.assert(&v2).await.unwrap();

        // CURRENT belief = grey.
        let now = l.beliefs_as_of(&BeliefQuery::owner("u1")).await.unwrap();
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].object, serde_json::json!("grey"));

        // ROLL RECORDED-TIME BACK to r1: we believed blue then. v1 is NOT deleted.
        let then = l
            .beliefs_as_of(
                &BeliefQuery::owner("u1")
                    .valid_at("2020-03-01T00:00:00Z")
                    .recorded_at("2020-03-01T00:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(then.len(), 1);
        assert_eq!(
            then[0].object,
            serde_json::json!("blue"),
            "old belief preserved"
        );
    }

    #[tokio::test]
    async fn four_quadrant_valid_x_recorded() {
        // v1 valid [t1,t2) recorded [r1, r2); v2 valid [t2,∞) recorded [r2,∞).
        let l = ledger().await;
        let (t1, t2) = ("2020-01-01T00:00:00Z", "2021-01-01T00:00:00Z");
        let (r1, r2) = ("2020-02-01T00:00:00Z", "2021-02-01T00:00:00Z");
        let mut v1 = assertion("v1", "u1", "role", serde_json::json!("ic"));
        v1.valid_from = t1.into();
        v1.valid_to = Some(t2.into());
        v1.recorded_from = r1.into();
        l.assert(&v1).await.unwrap();
        let mut v2 = assertion("v2", "u1", "role", serde_json::json!("manager"));
        v2.valid_from = t2.into();
        v2.recorded_from = r2.into();
        v2.supersedes = Some("v1".into());
        l.assert(&v2).await.unwrap();

        let ask = |v: &str, r: &str| {
            let q = BeliefQuery::owner("u1").valid_at(v).recorded_at(r);
            let l = &l;
            async move {
                l.beliefs_as_of(&q)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|a| a.object)
                    .collect::<Vec<_>>()
            }
        };
        // valid in v1's window, recorded before r2 → ic.
        assert_eq!(ask(t1, r1).await, vec![serde_json::json!("ic")]);
        // valid in v2's window, recorded after r2 → manager.
        assert_eq!(ask(t2, r2).await, vec![serde_json::json!("manager")]);
        // valid in v2's window but recorded BEFORE r2 → we didn't know yet → none.
        assert_eq!(ask(t2, r1).await, Vec::<Value>::new());
        // valid in v1's window, recorded after r2 → v1's recorded interval closed
        // at r2, and v2 isn't valid back then → none.
        assert_eq!(ask(t1, r2).await, Vec::<Value>::new());
    }

    #[tokio::test]
    async fn unqualified_candidate_is_excluded_from_default_recall() {
        let l = ledger().await;
        let mut cand = assertion("c1", "u1", "plan", serde_json::json!("maybe"));
        cand.qualified = false;
        l.assert(&cand).await.unwrap();
        // Default recall: excluded.
        assert!(
            l.beliefs_as_of(&BeliefQuery::owner("u1"))
                .await
                .unwrap()
                .is_empty()
        );
        // Explicitly asked for: included.
        let with = l
            .beliefs_as_of(&BeliefQuery::owner("u1").with_unqualified())
            .await
            .unwrap();
        assert_eq!(with.len(), 1);
    }

    #[tokio::test]
    async fn retract_closes_the_record_but_keeps_the_row() {
        let l = ledger().await;
        let mut a = assertion("a1", "u1", "sky", serde_json::json!("blue"));
        a.recorded_from = "2020-01-01T00:00:00Z".into();
        a.valid_from = "2020-01-01T00:00:00Z".into();
        l.assert(&a).await.unwrap();
        l.retract(&"a1".to_owned(), "u1", "2020-06-01T00:00:00Z")
            .await
            .unwrap();
        // Currently not believed.
        assert!(
            l.beliefs_as_of(&BeliefQuery::owner("u1"))
                .await
                .unwrap()
                .is_empty()
        );
        // But still visible as of an earlier recorded time — not deleted.
        let earlier = l
            .beliefs_as_of(
                &BeliefQuery::owner("u1")
                    .valid_at("2020-03-01T00:00:00Z")
                    .recorded_at("2020-03-01T00:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(earlier.len(), 1);
    }

    #[tokio::test]
    async fn scope_isolation_zero_cross_owner_leak() {
        let l = ledger().await;
        l.assert(&assertion("a", "alice", "s", serde_json::json!("A")))
            .await
            .unwrap();
        l.assert(&assertion("b", "bob", "s", serde_json::json!("B")))
            .await
            .unwrap();
        let alice = l.beliefs_as_of(&BeliefQuery::owner("alice")).await.unwrap();
        assert_eq!(alice.len(), 1);
        assert_eq!(alice[0].object, serde_json::json!("A"));
        assert!(!alice.iter().any(|x| x.object == serde_json::json!("B")));
    }

    #[tokio::test]
    async fn retract_cannot_cross_owners_even_with_the_id() {
        // Review #119: a caller-minted id is not a secret, so retract must be
        // owner-scoped. bob holding alice's id must not close alice's belief.
        let l = ledger().await;
        let mut a = assertion("alice-1", "alice", "sky", serde_json::json!("blue"));
        a.recorded_from = "2020-01-01T00:00:00Z".into();
        a.valid_from = "2020-01-01T00:00:00Z".into();
        l.assert(&a).await.unwrap();

        // bob tries to retract alice's assertion by id — no effect.
        l.retract(&"alice-1".to_owned(), "bob", "2020-06-01T00:00:00Z")
            .await
            .unwrap();
        let alice = l
            .beliefs_as_of(
                &BeliefQuery::owner("alice")
                    .valid_at("2020-09-01T00:00:00Z")
                    .recorded_at("2020-09-01T00:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(alice.len(), 1, "alice's belief survives bob's retract");

        // alice's own retract does close it.
        l.retract(&"alice-1".to_owned(), "alice", "2020-06-01T00:00:00Z")
            .await
            .unwrap();
        let after = l
            .beliefs_as_of(
                &BeliefQuery::owner("alice")
                    .valid_at("2020-09-01T00:00:00Z")
                    .recorded_at("2020-09-01T00:00:00Z"),
            )
            .await
            .unwrap();
        assert!(after.is_empty(), "owner's own retract works");
    }

    #[tokio::test]
    async fn subject_filter_narrows() {
        let l = ledger().await;
        l.assert(&assertion("a", "u1", "sky", serde_json::json!("blue")))
            .await
            .unwrap();
        l.assert(&assertion("b", "u1", "grass", serde_json::json!("green")))
            .await
            .unwrap();
        let sky = l
            .beliefs_as_of(&BeliefQuery::owner("u1").subject("sky"))
            .await
            .unwrap();
        assert_eq!(sky.len(), 1);
        assert_eq!(sky[0].subject, "sky");
    }

    #[tokio::test]
    async fn empty_owner_is_rejected() {
        let l = ledger().await;
        let err = l
            .assert(&assertion("a", "", "s", serde_json::json!(1)))
            .await
            .unwrap_err();
        assert!(matches!(err, MemoryError::Sqlx(_)), "{err}");
    }

    #[test]
    fn modality_roundtrips_and_unknown_is_derived() {
        for m in [Modality::Said, Modality::Observed, Modality::Derived] {
            assert_eq!(Modality::parse(m.as_str()), m);
        }
        assert_eq!(Modality::parse("bogus"), Modality::Derived);
    }
}
