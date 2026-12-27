//! One result label per run. See `migrations/0040_run_outcomes.sql`.
//!
//! A stored human label is left as it is when the new write is only an
//! implicit signal. A later human write still replaces the row.

use serde_json::Value;

use super::{Result, Store, StoreError};

/// `adopted` / `modified` / `returned`. Absent until someone labels the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunVerdict {
    Adopted,
    Modified,
    Returned,
}

/// How the current label was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerdictSource {
    /// Explicit API input. This does not attest to human presence.
    Human,
    Implicit,
}

/// The stored label for one run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    pub run_id: String,
    pub verdict: Option<RunVerdict>,
    pub verdict_source: VerdictSource,
    /// JSON delivery receipt. `None` when the run has none.
    pub delivery: Option<Value>,
    pub redo_of_run_id: Option<String>,
    pub note: Option<String>,
    pub updated_at: String,
}

impl RunVerdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Adopted => "adopted",
            Self::Modified => "modified",
            Self::Returned => "returned",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "adopted" => Ok(Self::Adopted),
            "modified" => Ok(Self::Modified),
            "returned" => Ok(Self::Returned),
            other => Err(StoreError::Conflict(format!("run verdict {other}"))),
        }
    }
}

impl VerdictSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Implicit => "implicit",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "human" => Ok(Self::Human),
            "implicit" => Ok(Self::Implicit),
            other => Err(StoreError::Conflict(format!("run verdict source {other}"))),
        }
    }
}

type OutcomeColumns = (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

fn outcome_from_row(row: OutcomeColumns) -> Result<RunOutcome> {
    let (run_id, verdict, verdict_source, delivery, redo_of_run_id, note, updated_at) = row;
    let delivery = delivery.map(|raw| serde_json::from_str(&raw)).transpose()?;
    Ok(RunOutcome {
        run_id,
        verdict: verdict.as_deref().map(RunVerdict::parse).transpose()?,
        verdict_source: VerdictSource::parse(&verdict_source)?,
        delivery,
        redo_of_run_id,
        note,
        updated_at,
    })
}

impl Store {
    /// Only the persisted approval decision distinguishes a human denial
    /// from a tool blocked by policy or a timeout.
    pub async fn record_implicit_run_outcome(
        &self,
        run_id: &str,
        delivery_tool: Option<&str>,
        now: &str,
    ) -> Result<()> {
        let denied: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM approvals
             WHERE run_id = ? AND status = 'denied' AND json_extract(decision, '$.type') = 'deny')",
        )
        .bind(run_id)
        .fetch_one(self.pool())
        .await?;
        let receipt: Option<(String, String)> = sqlx::query_as(
            "SELECT id, ended_at FROM tool_calls
             WHERE run_id = ? AND tool = ? AND status = 'completed'
             ORDER BY ended_at DESC, id DESC LIMIT 1",
        )
        .bind(run_id)
        .bind(delivery_tool)
        .fetch_optional(self.pool())
        .await?;
        if !denied && receipt.is_none() {
            return Ok(());
        }
        self.upsert_run_outcome(&RunOutcome {
            run_id: run_id.to_owned(),
            verdict: denied.then_some(RunVerdict::Returned),
            verdict_source: VerdictSource::Implicit,
            delivery: receipt.map(|(id, completed_at)| {
                serde_json::json!({ "tool_call_id": id, "completed_at": completed_at })
            }),
            redo_of_run_id: None,
            note: None,
            updated_at: now.to_owned(),
        })
        .await
    }

    pub async fn record_delivery(&self, run_id: &str, delivery: &Value) -> Result<()> {
        sqlx::query(
            "INSERT INTO run_outcomes (run_id, verdict_source, delivery, updated_at)
             VALUES (?, 'implicit', ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET delivery = excluded.delivery, updated_at = excluded.updated_at",
        )
        .bind(run_id)
        .bind(serde_json::to_string(delivery)?)
        .bind(agent24_core::util::now_iso8601())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Update only the explicit label fields. Capture the previous verdict
    /// under the same write lock as the change and its audit entry.
    pub async fn write_run_verdict(
        &self,
        run_id: &str,
        verdict: RunVerdict,
        note: Option<&str>,
        actor: &str,
        now: &str,
    ) -> Result<RunOutcome> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT o.verdict FROM runs r LEFT JOIN run_outcomes o ON o.run_id = r.id
             WHERE r.id = ?",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("run {run_id}")))?;
        let row: OutcomeColumns = sqlx::query_as(
            "INSERT INTO run_outcomes (run_id, verdict, verdict_source, note, updated_at)
             VALUES (?, ?, 'human', ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET
                verdict = excluded.verdict, verdict_source = excluded.verdict_source,
                note = excluded.note, updated_at = excluded.updated_at
             RETURNING run_id, verdict, verdict_source, delivery, redo_of_run_id, note, updated_at",
        )
        .bind(run_id)
        .bind(verdict.as_str())
        .bind(note)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        let outcome = outcome_from_row(row)?;
        let detail = serde_json::json!({
            "run_id": run_id, "verdict": verdict.as_str(), "previous_verdict": previous,
        });
        Self::append_verified_audit_tx(&mut tx, now, actor, "run.outcome.write", &detail).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// Insert the label, or replace the row for the same run.
    ///
    /// When the stored `verdict_source` is `human` and this write is
    /// `implicit`, the stored row stays unchanged.
    pub async fn upsert_run_outcome(&self, outcome: &RunOutcome) -> Result<()> {
        let delivery = outcome
            .delivery
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        sqlx::query(
            "INSERT INTO run_outcomes
                (run_id, verdict, verdict_source, delivery, redo_of_run_id, note, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET
                verdict = excluded.verdict,
                verdict_source = excluded.verdict_source,
                delivery = excluded.delivery,
                redo_of_run_id = excluded.redo_of_run_id,
                note = excluded.note,
                updated_at = excluded.updated_at
             WHERE run_outcomes.verdict_source <> 'human'
                OR excluded.verdict_source <> 'implicit'",
        )
        .bind(&outcome.run_id)
        .bind(outcome.verdict.map(RunVerdict::as_str))
        .bind(outcome.verdict_source.as_str())
        .bind(delivery)
        .bind(&outcome.redo_of_run_id)
        .bind(&outcome.note)
        .bind(&outcome.updated_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn get_run_outcome(&self, run_id: &str) -> Result<Option<RunOutcome>> {
        let row: Option<OutcomeColumns> = sqlx::query_as(
            "SELECT run_id, verdict, verdict_source, delivery, redo_of_run_id, note, updated_at
             FROM run_outcomes WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_optional(self.pool())
        .await?;
        row.map(outcome_from_row).transpose()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    async fn store_with_run(id: &str) -> Store {
        let store = Store::open_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO runs (id, status, input, usage, created_at) \
             VALUES (?, 'completed', '{}', '{}', '2026-12-27T00:00:00Z')",
        )
        .bind(id)
        .execute(store.pool())
        .await
        .unwrap();
        store
    }

    fn outcome(run_id: &str, verdict: Option<RunVerdict>, source: VerdictSource) -> RunOutcome {
        RunOutcome {
            run_id: run_id.to_owned(),
            verdict,
            verdict_source: source,
            delivery: Some(serde_json::json!({"kind": "file", "path": "/out"})),
            redo_of_run_id: Some("earlier".to_owned()),
            note: Some("kept".to_owned()),
            updated_at: "2026-12-27T01:00:00Z".to_owned(),
        }
    }

    #[tokio::test]
    async fn run_outcome_round_trips() {
        let store = store_with_run("run_1").await;
        assert!(store.get_run_outcome("run_1").await.unwrap().is_none());

        let implicit = outcome("run_1", None, VerdictSource::Implicit);
        store.upsert_run_outcome(&implicit).await.unwrap();
        assert_eq!(
            store.get_run_outcome("run_1").await.unwrap(),
            Some(implicit)
        );

        let mut human = outcome("run_1", Some(RunVerdict::Adopted), VerdictSource::Human);
        human.note = Some("ship it".to_owned());
        human.delivery = None;
        human.redo_of_run_id = None;
        human.updated_at = "2026-12-27T02:00:00Z".to_owned();
        store.upsert_run_outcome(&human).await.unwrap();
        assert_eq!(
            store.get_run_outcome("run_1").await.unwrap(),
            Some(human.clone())
        );

        human.verdict = Some(RunVerdict::Modified);
        human.note = Some("trimmed".to_owned());
        human.updated_at = "2026-12-27T03:00:00Z".to_owned();
        store.upsert_run_outcome(&human).await.unwrap();
        assert_eq!(store.get_run_outcome("run_1").await.unwrap(), Some(human));
    }

    #[tokio::test]
    async fn implicit_signals_are_scoped_to_the_run_and_declared_delivery() {
        let store = store_with_run("first").await;
        sqlx::query(
            "INSERT INTO runs (id, status, input, usage, created_at)
             VALUES ('second', 'completed', '{}', '{}', '2026-12-27T00:00:00Z')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO approvals (id, run_id, tool_call_id, kind, summary, payload,
                available_decisions, status, decision, expires_at, created_at)
             VALUES ('a', 'first', 'tc1', 'module', 'send', '{}', '[\"deny\"]',
                     'denied', '{\"type\":\"deny\"}', 'later', 'now')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tool_calls (id, run_id, tool, input, status, started_at, ended_at)
             VALUES ('tc2', 'first', 'send', '{}', 'completed', 'start', 'end')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        store
            .record_implicit_run_outcome("second", Some("send"), "now")
            .await
            .unwrap();
        assert!(store.get_run_outcome("second").await.unwrap().is_none());
        store
            .record_implicit_run_outcome("first", None, "now")
            .await
            .unwrap();
        let returned = store.get_run_outcome("first").await.unwrap().unwrap();
        assert_eq!(returned.verdict, Some(RunVerdict::Returned));
        assert!(returned.delivery.is_none());
        store
            .record_implicit_run_outcome("first", Some("send"), "now")
            .await
            .unwrap();
        let both = store.get_run_outcome("first").await.unwrap().unwrap();
        assert_eq!(both.verdict, Some(RunVerdict::Returned));
        assert_eq!(both.delivery.unwrap()["tool_call_id"], "tc2");
    }

    #[tokio::test]
    async fn implicit_signal_does_not_overwrite_a_human_verdict() {
        let store = store_with_run("run_1").await;
        let human = outcome("run_1", Some(RunVerdict::Adopted), VerdictSource::Human);
        store.upsert_run_outcome(&human).await.unwrap();

        let mut implicit = outcome("run_1", Some(RunVerdict::Returned), VerdictSource::Implicit);
        implicit.note = Some("user opened the file".to_owned());
        implicit.delivery = Some(serde_json::json!({"kind": "opened"}));
        implicit.redo_of_run_id = Some("other".to_owned());
        implicit.updated_at = "2026-12-27T09:00:00Z".to_owned();
        store.upsert_run_outcome(&implicit).await.unwrap();

        assert_eq!(store.get_run_outcome("run_1").await.unwrap(), Some(human));
    }
}
