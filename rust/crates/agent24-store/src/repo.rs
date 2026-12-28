//! Repositories over the protocol types.
//!
//! Concurrency-safe status updates: run transitions execute in a single
//! BEGIN IMMEDIATE transaction (read-check-update under the write lock);
//! approval/tool-call finishers use single-statement WHERE guards whose
//! misses classify stably (their source states are absorbing).

use agent24_core::check_run_transition;
use agent24_protocol::{
    Approval, ApprovalStatus, Decision, DisabledBy, ErrorBody, RiskClass, Run, RunOutput,
    RunStatus, Schedule, ScheduleOwner, Session, ToolCall, ToolCallStatus, Usage,
};
use serde_json::Value;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use sqlx::{Sqlite, Transaction};

use crate::{Result, Store, StoreError};

/// Consumed by one dispatch. Only module calls carry an authorization reference.
pub struct DraftBinding(Option<String>);

impl DraftBinding {
    pub fn into_authorization_ref(self) -> Option<String> {
        self.0
    }
}

/// A schedule and its completion evidence, read in the same SQL snapshot.
#[derive(serde::Serialize)]
pub struct ScheduleStatus {
    #[serde(flatten)]
    pub schedule: Schedule,
    pub completed: bool,
}

// Run status describes execution, not trigger acceptance. A persisted run in
// ANY state proves acceptance; last_run_at only proves a pre-advance attempt.
// Runs store created_at at second precision, so truncate at.ts to seconds too.
const SCHEDULE_STATUS_SELECT: &str = "SELECT schedules.*,
    (owner_module IS NULL AND json_extract(spec, '$.type') = 'at'
     AND next_run_at IS NULL AND EXISTS (
        SELECT 1 FROM runs WHERE runs.schedule_id = schedules.id
        AND julianday(runs.created_at) >= julianday(strftime('%Y-%m-%dT%H:%M:%S', json_extract(schedules.spec, '$.ts')))
     )) AS completed FROM schedules";

const SCHEDULE_HAS_ACTIVE_RUN: &str = "EXISTS (
    SELECT 1 FROM runs WHERE runs.schedule_id = schedules.id
    AND status IN ('queued', 'running', 'awaiting_approval'))";

pub(crate) fn status_str(s: RunStatus) -> &'static str {
    match s {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::AwaitingApproval => "awaiting_approval",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

pub(crate) async fn insert_run_tx(tx: &mut Transaction<'_, Sqlite>, run: &Run) -> Result<()> {
    if run.workspace_id != run.input.workspace_id {
        return Err(StoreError::Conflict(
            "run workspace identity mismatch".to_owned(),
        ));
    }
    sqlx::query(
        "INSERT INTO runs (id, session_id, workspace_id, status, input, output, error, usage,
                           schedule_id, created_at, started_at, ended_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&run.id)
    .bind(&run.session_id)
    .bind(run.workspace_id.as_ref().map(|id| id.as_str()))
    .bind(status_str(run.status))
    .bind(serde_json::to_string(&run.input)?)
    .bind(run.output.as_ref().map(serde_json::to_string).transpose()?)
    .bind(run.error.as_ref().map(serde_json::to_string).transpose()?)
    .bind(serde_json::to_string(&run.usage)?)
    .bind(&run.schedule_id)
    .bind(&run.created_at)
    .bind(&run.started_at)
    .bind(&run.ended_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn parse_status(s: &str) -> Result<RunStatus> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).map_err(StoreError::from)
}

fn approval_status_str(s: ApprovalStatus) -> &'static str {
    match s {
        ApprovalStatus::Pending => "pending",
        ApprovalStatus::Approved => "approved",
        ApprovalStatus::Denied => "denied",
        ApprovalStatus::Aborted => "aborted",
        ApprovalStatus::TimedOut => "timed_out",
    }
}

fn tool_status_str(s: ToolCallStatus) -> &'static str {
    match s {
        ToolCallStatus::Running => "running",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Denied => "denied",
    }
}

/// design §8.1 (v3 L-D): the `Schedule` view's two derived fields, computed
/// from the storage columns. Priority: `user_suspended` → `User`, then
/// `system_disabled_reason` → `System`, then `!enabled` → `Module` for a
/// module row / `User` for a user row; otherwise the row is currently
/// eligible to fire (`true`, `None`).
///
/// Migration 0007's CHECK forbids `user_suspended`/`system_disabled_reason`
/// from ever being set on a user row, so this same formula collapses to
/// `effective_enabled == enabled` / `disabled_by == (!enabled).then_some(User)`
/// for one without a special case — `is_module_row` only decides which
/// `DisabledBy` variant a bare `!enabled` maps to.
fn effective(
    enabled: bool,
    user_suspended: bool,
    system_disabled_reason: &Option<String>,
    is_module_row: bool,
) -> (bool, Option<DisabledBy>) {
    if user_suspended {
        return (false, Some(DisabledBy::User));
    }
    if system_disabled_reason.is_some() {
        return (false, Some(DisabledBy::System));
    }
    if !enabled {
        let by = if is_module_row {
            DisabledBy::Module
        } else {
            DisabledBy::User
        };
        return (false, Some(by));
    }
    (true, None)
}

fn row_to_session(r: &SqliteRow) -> Result<Session> {
    Ok(Session {
        id: r.get("id"),
        title: r.get("title"),
        channel: r.get("channel"),
        workspace_id: r
            .get::<Option<String>, _>("workspace_id")
            .map(agent24_protocol::WorkspaceId::parse)
            .transpose()
            .map_err(|_| StoreError::Conflict("invalid session workspace_id".to_owned()))?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        archived_at: r.get("archived_at"),
    })
}

pub(crate) fn row_to_run(row: &SqliteRow) -> Result<Run> {
    let workspace_id = row
        .get::<Option<String>, _>("workspace_id")
        .map(agent24_protocol::WorkspaceId::parse)
        .transpose()
        .map_err(|_| StoreError::Conflict("invalid run workspace_id".to_owned()))?;
    let input: agent24_protocol::RunInput = serde_json::from_str(&row.get::<String, _>("input"))?;
    if input.workspace_id != workspace_id {
        return Err(StoreError::Conflict(
            "run workspace identity mismatch".to_owned(),
        ));
    }
    Ok(Run {
        id: row.get("id"),
        session_id: row.get("session_id"),
        workspace_id,
        status: parse_status(&row.get::<String, _>("status"))?,
        input,
        output: row
            .get::<Option<String>, _>("output")
            .map(|s| serde_json::from_str::<RunOutput>(&s))
            .transpose()?,
        error: row
            .get::<Option<String>, _>("error")
            .map(|s| serde_json::from_str::<ErrorBody>(&s))
            .transpose()?,
        usage: serde_json::from_str(&row.get::<String, _>("usage"))?,
        schedule_id: row.get("schedule_id"),
        created_at: row.get("created_at"),
        started_at: row.get("started_at"),
        ended_at: row.get("ended_at"),
    })
}

/// Fields settable when a run reaches a new state.
#[derive(Debug, Default, Clone)]
pub struct RunPatch {
    pub output: Option<RunOutput>,
    pub error: Option<ErrorBody>,
    pub usage: Option<Usage>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

pub(crate) async fn transition_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    from: RunStatus,
    to: RunStatus,
    patch: &RunPatch,
) -> Result<bool> {
    check_run_transition(from, to)
        .map_err(|_| StoreError::Conflict(format!("run {id} transition conflict")))?;
    let result = sqlx::query(
        "UPDATE runs SET status = ?,
             output = COALESCE(?, output), error = COALESCE(?, error),
             usage = COALESCE(?, usage), started_at = COALESCE(?, started_at),
             ended_at = COALESCE(?, ended_at)
         WHERE id = ? COLLATE BINARY AND status = ? COLLATE BINARY",
    )
    .bind(status_str(to))
    .bind(
        patch
            .output
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?,
    )
    .bind(
        patch
            .error
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?,
    )
    .bind(
        patch
            .usage
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?,
    )
    .bind(&patch.started_at)
    .bind(&patch.ended_at)
    .bind(id)
    .bind(status_str(from))
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub struct ChatTurn<'a> {
    pub run_id: String,
    pub prompt: &'a str,
    pub reply: &'a str,
    pub started_at: &'a str,
    pub ended_at: &'a str,
}

impl Store {
    // ── sessions ─────────────────────────────────────────────────────────────

    pub async fn insert_session(&self, session: &Session) -> Result<()> {
        sqlx::query(
            "INSERT INTO sessions (id, title, channel, workspace_id, created_at, updated_at, archived_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&session.id)
        .bind(&session.title)
        .bind(&session.channel)
        .bind(session.workspace_id.as_ref().map(|id| id.as_str()))
        .bind(&session.created_at)
        .bind(&session.updated_at)
        .bind(&session.archived_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Persistent assistant conversation identity; callers serialize per module.
    pub async fn assistant_session(
        &self,
        module: &str,
        conversation: &str,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT session_id FROM assistant_sessions WHERE module_name = ? AND conversation_id = ?")
            .bind(module).bind(conversation).fetch_optional(self.pool()).await?)
    }

    pub async fn link_assistant_session(
        &self,
        module: &str,
        conversation: &str,
        session: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO assistant_sessions (module_name, conversation_id, session_id) VALUES (?, ?, ?)")
            .bind(module).bind(conversation).bind(session).execute(self.pool()).await?;
        Ok(())
    }

    pub async fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let row = sqlx::query("SELECT * FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(row_to_session).transpose()
    }

    pub async fn delete_session(&self, id: &str, actor: &str, now: &str) -> Result<()> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let conflict: Option<String> = sqlx::query_scalar(
            "SELECT CASE
                WHEN workspace_id IS NOT NULL THEN 'workspace-bound session'
                WHEN channel NOT IN ('desktop', 'cli', 'tui')
                  OR EXISTS (SELECT 1 FROM assistant_sessions WHERE session_id = sessions.id)
                  OR EXISTS (SELECT 1 FROM runs JOIN inbound_runs ON run_id = runs.id
                             WHERE runs.session_id = sessions.id)
                  THEN 'not a main chat session'
                WHEN EXISTS (SELECT 1 FROM schedules
                             WHERE COALESCE(json_extract(action, '$.session_id'), default_session_id) = sessions.id)
                  THEN 'session is pinned by a schedule'
                WHEN EXISTS (SELECT 1 FROM runs WHERE session_id = sessions.id
                             AND status IN ('queued', 'running', 'awaiting_approval'))
                  THEN 'session has an active run'
             END FROM sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        if let Some(reason) = conflict {
            return Err(StoreError::Conflict(reason));
        }

        // A removed or retargeted schedule still owns its execution history.
        sqlx::query(
            "UPDATE runs SET session_id = NULL WHERE session_id = ? AND schedule_id IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        // Holds reference approvals. Message origins and reminders cascade.
        for table in [
            "legacy_recovery_holds",
            "approvals",
            "tool_calls",
            "run_skill_pin",
            "run_outcomes",
            "run_source_tags",
            "run_messages",
            "runs_before_tool_result_tagging",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE run_id IN (SELECT id FROM runs WHERE session_id = ?)"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM runs WHERE session_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let detail = serde_json::json!({"session_id": id});
        Self::append_verified_audit_tx(&mut tx, now, actor, "session.delete", &detail).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Set the title and/or archive flag. `archived` `true` records `now` the
    /// first time; a later archive leaves the original timestamp. `false` clears it.
    pub async fn patch_session(
        &self,
        id: &str,
        title: Option<&str>,
        archived: Option<bool>,
        now: &str,
    ) -> Result<Session> {
        let Some(mut session) = self.get_session(id).await? else {
            return Err(StoreError::NotFound(format!("session {id}")));
        };
        if let Some(title) = title {
            session.title = title.to_owned();
        }
        match archived {
            Some(true) if session.archived_at.is_none() => {
                session.archived_at = Some(now.to_owned());
            }
            Some(false) => session.archived_at = None,
            _ => {}
        }
        // updated_at tracks message activity, including across desktop migration.
        let updated = sqlx::query("UPDATE sessions SET title = ?, archived_at = ? WHERE id = ?")
            .bind(&session.title)
            .bind(&session.archived_at)
            .bind(id)
            .execute(self.pool())
            .await?;
        if updated.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(session)
    }

    /// # Ordering
    ///
    /// Every list in this file breaks its timestamp tie with `id`, and that is not
    /// cosmetic: `created_at` is SECOND-resolution
    /// ([`agent24_core::util::now_iso8601`]), so rows created in the same second
    /// had NO defined order — SQLite was free to return them differently between
    /// runs, and a caller that indexed or paginated the result would have seen it.
    ///
    /// `id` is the right tie-break rather than an arbitrary one: these ids are
    /// `<prefix>_<ULID>` with a constant per-table prefix, so their lexical order
    /// IS the ULID's millisecond order. The tie-break therefore refines the
    /// ordering to milliseconds instead of merely making it deterministic.
    ///
    /// `agent24-sin90-store` already did this (with `rowid`) and has a same-second
    /// regression test; this file did not. Recorded in `improvement/` as the second
    /// half of the same hazard that produced a flaky memory test (#130).
    pub async fn list_sessions(&self) -> Result<Vec<Session>> {
        let rows =
            sqlx::query("SELECT * FROM sessions ORDER BY julianday(updated_at) DESC, id DESC")
                .fetch_all(self.pool())
                .await?;
        rows.iter().map(row_to_session).collect()
    }

    // ── runs ─────────────────────────────────────────────────────────────────

    /// The part of a run belonging to this turn, excluding model context.
    pub async fn session_thread(
        &self,
        run: &Run,
    ) -> Result<(Vec<RunMessage>, Vec<crate::StoredSourceTag>)> {
        self.session_thread_on(&mut *self.pool().acquire().await?, run)
            .await
    }

    async fn session_thread_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        run: &Run,
    ) -> Result<(Vec<RunMessage>, Vec<crate::StoredSourceTag>)> {
        use crate::{MessageOrigin, MessageOriginLookup, SourceKind};

        let thread = self.list_run_messages_on(conn, &run.id).await?;
        let tags = self.list_run_source_tags_on(conn, &run.id).await?;
        // Runs predating message origins may still have a tagged prompt.
        let prompt_seq = tags
            .iter()
            .find(|tag| tag.source.kind == SourceKind::UserInput)
            .map(|tag| tag.seq)
            .or_else(|| {
                thread
                    .iter()
                    .rfind(|m| {
                        m.role == "user" && m.content.as_deref() == Some(run.input.prompt.as_str())
                    })
                    .map(|m| m.seq)
            });
        let mut started = false;
        let mut messages = Vec::new();
        for m in thread {
            if m.role == "system" {
                continue;
            }
            if !started {
                started = match self
                    .read_run_message_origin_on(conn, &run.id, m.seq)
                    .await?
                {
                    MessageOriginLookup::Present(row) => row.origin == MessageOrigin::UserPrompt,
                    _ => prompt_seq == Some(m.seq),
                };
            }
            if started
                && matches!(m.role.as_str(), "user" | "assistant" | "tool")
                && !(run.status == RunStatus::Failed
                    && m.role == "assistant"
                    && m.content.as_deref() == Some(""))
            {
                messages.push(m);
            }
        }
        Ok((messages, tags))
    }

    pub async fn append_desktop_message(
        &self,
        id: &str,
        position: Option<u32>,
        role: &str,
        content: &str,
        at: &str,
    ) -> Result<()> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let saved = sqlx::query(
            "UPDATE sessions SET updated_at = max(updated_at, ?) WHERE id = ?
             AND workspace_id IS NULL AND channel IN ('desktop','cli')",
        )
        .bind(at)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if saved.rows_affected() == 0 {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?)")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            if !exists {
                return Err(StoreError::NotFound(format!("session {id}")));
            }
            return Err(StoreError::Conflict("not an unbound chat".into()));
        }
        // Count exactly the messages exposed by GET, under the same write lock
        // as the insert. A second appender will see this one's committed row.
        let mut count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM desktop_messages WHERE session_id = ?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        let runs = sqlx::query("SELECT * FROM runs WHERE session_id = ?")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        for row in &runs {
            let (thread, _) = self.session_thread_on(&mut tx, &row_to_run(row)?).await?;
            count += thread
                .iter()
                .filter(|m| m.role != "tool" && m.content.is_some())
                .count() as i64;
        }
        let position = position.map_or(count, |n| i64::from(n).min(count));
        sqlx::query(
            "INSERT INTO desktop_messages(session_id, position, role, content, created_at)
                     VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(position)
        .bind(role)
        .bind(content)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn desktop_messages(
        &self,
        id: &str,
    ) -> Result<Vec<(i64, i64, String, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT id,position,role,content,created_at FROM desktop_messages
                            WHERE session_id = ? ORDER BY id",
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?)
    }

    pub async fn session_chat_runs(&self, id: &str) -> Result<std::collections::HashSet<String>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM runs WHERE session_id = ? AND session_chat = 1")
                .bind(id)
                .fetch_all(self.pool())
                .await?
                .into_iter()
                .collect(),
        )
    }

    pub async fn record_chat_turn(
        &self,
        (session_id, channel): (&str, &str),
        run_id: &str,
        prompt: &str,
        model: Option<String>,
        started_at: &str,
        outcome: std::result::Result<(&str, &Usage), &ErrorBody>,
    ) -> Result<()> {
        let ended_at = agent24_core::util::now_iso8601();
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let saved = sqlx::query(
            "INSERT INTO sessions (id, title, channel, created_at, updated_at)
             VALUES (?, '', ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at
             WHERE sessions.workspace_id IS NULL",
        )
        .bind(session_id)
        .bind(channel)
        .bind(started_at)
        .bind(&ended_at)
        .execute(&mut *tx)
        .await?;
        if saved.rows_affected() == 0 {
            return Err(StoreError::Conflict(
                "workspace-bound sessions require atomic admission".to_owned(),
            ));
        }
        let turn = ChatTurn {
            run_id: run_id.to_owned(),
            prompt,
            reply: outcome.map(|(text, _)| text).unwrap_or_default(),
            started_at,
            ended_at: &ended_at,
        };
        Self::insert_chat_turn_tx(
            &mut tx,
            session_id,
            &turn,
            model,
            outcome.map(|(_, usage)| usage),
        )
        .await?;
        sqlx::query("UPDATE runs SET session_chat = 1 WHERE id = ?")
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn import_chat_session(
        &self,
        session: &Session,
        turns: &[ChatTurn<'_>],
    ) -> Result<bool> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let saved = sqlx::query(
            "INSERT INTO sessions (id, title, channel, created_at, updated_at, archived_at)
             VALUES (?, ?, 'desktop', ?, ?, ?) ON CONFLICT(id) DO NOTHING",
        )
        .bind(&session.id)
        .bind(&session.title)
        .bind(&session.created_at)
        .bind(&session.updated_at)
        .bind(&session.archived_at)
        .execute(&mut *tx)
        .await?;
        if saved.rows_affected() == 0 {
            return Ok(false);
        }
        let usage = Usage::default();
        for turn in turns {
            let existing = sqlx::query("SELECT session_id, workspace_id FROM runs WHERE id = ?")
                .bind(&turn.run_id)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(row) = existing {
                if row.get::<Option<String>, _>("session_id").is_some()
                    || row.get::<Option<String>, _>("workspace_id").is_some()
                {
                    return Err(StoreError::Conflict("run already bound".to_owned()));
                }
                sqlx::query("UPDATE runs SET session_id = ? WHERE id = ?")
                    .bind(&session.id)
                    .bind(&turn.run_id)
                    .execute(&mut *tx)
                    .await?;
            } else {
                Self::insert_chat_turn_tx(&mut tx, &session.id, turn, None, Ok(&usage)).await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn insert_chat_turn_tx(
        tx: &mut Transaction<'_, Sqlite>,
        session_id: &str,
        turn: &ChatTurn<'_>,
        model: Option<String>,
        outcome: std::result::Result<&Usage, &ErrorBody>,
    ) -> Result<()> {
        let run = Run {
            id: turn.run_id.clone(),
            session_id: Some(session_id.to_owned()),
            workspace_id: None,
            status: if outcome.is_ok() {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            },
            input: agent24_protocol::RunInput {
                prompt: turn.prompt.to_owned(),
                model_override: model,
                mode: Default::default(),
                workspace_id: None,
                knowledge_binding_id: None,
            },
            output: outcome.ok().map(|_| RunOutput {
                text: turn.reply.to_owned(),
            }),
            error: outcome.err().cloned(),
            usage: outcome.cloned().unwrap_or_default(),
            schedule_id: None,
            created_at: turn.started_at.to_owned(),
            started_at: Some(turn.started_at.to_owned()),
            ended_at: Some(turn.ended_at.to_owned()),
        };
        insert_run_tx(tx, &run).await?;
        sqlx::query(
            "INSERT INTO run_messages (run_id, seq, role, content, created_at)
             VALUES (?, 0, 'user', ?, ?), (?, 1, 'assistant', ?, ?)",
        )
        .bind(&turn.run_id)
        .bind(turn.prompt)
        .bind(turn.started_at)
        .bind(&turn.run_id)
        .bind(turn.reply)
        .bind(turn.ended_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn insert_run(&self, run: &Run) -> Result<()> {
        if run.workspace_id != run.input.workspace_id {
            return Err(StoreError::Conflict(
                "run workspace identity mismatch".to_owned(),
            ));
        }
        if run.workspace_id.is_some() {
            return Err(StoreError::Conflict(
                "explicit workspace runs require atomic admission".to_owned(),
            ));
        }
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let expected_session_workspace = if let Some(session_id) = run.session_id.as_deref() {
            let row = sqlx::query("SELECT workspace_id FROM sessions WHERE id = ? COLLATE BINARY")
                .bind(session_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| StoreError::NotFound(format!("session {session_id}")))?;
            let workspace_id = row.get::<Option<String>, _>("workspace_id");
            if workspace_id.is_some() {
                return Err(StoreError::Conflict(
                    "workspace-bound sessions require atomic admission".to_owned(),
                ));
            }
            Some(workspace_id)
        } else {
            None
        };
        insert_run_tx(&mut tx, run).await?;
        if let Some(session_id) = run.session_id.as_deref() {
            let actual_session_workspace =
                sqlx::query("SELECT workspace_id FROM sessions WHERE id = ? COLLATE BINARY")
                    .bind(session_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| StoreError::Conflict("run session changed".to_owned()))?
                    .get::<Option<String>, _>("workspace_id");
            if Some(actual_session_workspace) != expected_session_workspace {
                return Err(StoreError::Conflict("run session changed".to_owned()));
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_run(&self, id: &str) -> Result<Option<Run>> {
        let row = sqlx::query("SELECT * FROM runs WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(row_to_run).transpose()
    }

    pub async fn list_runs(&self, status: Option<RunStatus>) -> Result<Vec<Run>> {
        let rows = match status {
            Some(s) => {
                sqlx::query("SELECT * FROM runs WHERE status = ? ORDER BY created_at DESC, id DESC")
                    .bind(status_str(s))
                    .fetch_all(self.pool())
                    .await?
            }
            None => {
                sqlx::query("SELECT * FROM runs ORDER BY created_at DESC, id DESC")
                    .fetch_all(self.pool())
                    .await?
            }
        };
        rows.iter().map(row_to_run).collect()
    }

    /// Transition a run's status, applying `patch` atomically inside one
    /// BEGIN IMMEDIATE transaction: current status is read under the write
    /// lock, checked against the core matrix (precise Transition errors, no
    /// TOCTOU), then updated — the returned Run is exactly this write's row.
    pub async fn transition_run(&self, id: &str, to: RunStatus, patch: RunPatch) -> Result<Run> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;

        let current = sqlx::query("SELECT status, workspace_id FROM runs WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(current) = current else {
            return Err(StoreError::NotFound(format!("run {id}")));
        };
        let workspace_id = current.get::<Option<String>, _>("workspace_id");
        if workspace_id.is_some()
            && matches!(
                to,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
            )
        {
            return Err(StoreError::Conflict(
                "workspace-bound runs require workspace-aware transitions".to_owned(),
            ));
        }
        let current_status = current.get::<String, _>("status");
        check_run_transition(parse_status(&current_status)?, to)?;

        let row = sqlx::query(
            "UPDATE runs SET status = ?,
                 output    = COALESCE(?, output),
                 error     = COALESCE(?, error),
                 usage     = COALESCE(?, usage),
                 started_at = COALESCE(?, started_at),
                 ended_at   = COALESCE(?, ended_at)
             WHERE id = ?
             RETURNING *",
        )
        .bind(status_str(to))
        .bind(
            patch
                .output
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(
            patch
                .error
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(
            patch
                .usage
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(&patch.started_at)
        .bind(&patch.ended_at)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let run = row_to_run(&row)?;
        tx.commit().await?;
        Ok(run)
    }

    /// Fail-closed startup sweep: any run left non-terminal by a previous
    /// daemon process (queued/running/awaiting_approval with no executor
    /// alive) is cancelled. Must run BEFORE accepting requests.
    /// Cancel runs left non-terminal by a previous process. An `awaiting_approval`
    /// run that STILL has a pending approval is deliberately spared (H3): the
    /// restore sweep kept that approval pending on purpose, so the run is a
    /// durable parked run to be resumed when answered — not an orphan. Runs whose
    /// approval the restore sweep aborted have no pending row left and are swept
    /// here. Ordering therefore matters: run the restore sweep FIRST.
    pub async fn sweep_orphan_runs(&self, ended_at: &str) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE runs SET status = 'cancelled', ended_at = ?
             WHERE workspace_id IS NULL
               AND (status IN ('queued', 'running')
                    OR (status = 'awaiting_approval'
                        AND id NOT IN (SELECT run_id FROM approvals WHERE status = 'pending')))",
        )
        .bind(ended_at)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected())
    }

    // ── tool calls ───────────────────────────────────────────────────────────

    pub async fn insert_tool_call(&self, call: &ToolCall) -> Result<()> {
        sqlx::query(
            "INSERT INTO tool_calls (id, run_id, tool, input, status, output_summary,
                                     started_at, ended_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&call.id)
        .bind(&call.run_id)
        .bind(&call.tool)
        .bind(serde_json::to_string(&call.input)?)
        .bind(tool_status_str(call.status))
        .bind(&call.output_summary)
        .bind(&call.started_at)
        .bind(&call.ended_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Finish a tool call (running → completed|failed|denied enforced in SQL).
    pub async fn finish_tool_call(
        &self,
        id: &str,
        to: ToolCallStatus,
        output_summary: Option<String>,
        ended_at: String,
    ) -> Result<()> {
        agent24_core::check_tool_call_transition(ToolCallStatus::Running, to)?;
        let result = sqlx::query(
            "UPDATE tool_calls SET status = ?, output_summary = ?, ended_at = ?
             WHERE id = ? AND status = 'running'",
        )
        .bind(tool_status_str(to))
        .bind(&output_summary)
        .bind(&ended_at)
        .bind(id)
        .execute(self.pool())
        .await?;
        if result.rows_affected() == 0 {
            // Mirror resolve_approval's taxonomy: distinguish a missing row
            // (404) from an already-finished one (409). Terminal states absorb,
            // so this follow-up classification is stable.
            let exists = sqlx::query("SELECT 1 FROM tool_calls WHERE id = ?")
                .bind(id)
                .fetch_optional(self.pool())
                .await?
                .is_some();
            return Err(if exists {
                StoreError::Conflict(format!("tool call {id} already finished"))
            } else {
                StoreError::NotFound(format!("tool call {id}"))
            });
        }
        Ok(())
    }

    pub async fn list_tool_calls(&self, run_id: &str) -> Result<Vec<ToolCall>> {
        let rows = sqlx::query(
            "SELECT * FROM tool_calls WHERE run_id = ? ORDER BY started_at ASC, id ASC",
        )
        .bind(run_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok(ToolCall {
                    id: r.get("id"),
                    run_id: r.get("run_id"),
                    tool: r.get("tool"),
                    input: serde_json::from_str(&r.get::<String, _>("input"))?,
                    status: serde_json::from_value(serde_json::Value::String(
                        r.get::<String, _>("status"),
                    ))?,
                    output_summary: r.get("output_summary"),
                    started_at: r.get("started_at"),
                    ended_at: r.get("ended_at"),
                })
            })
            .collect()
    }

    // ── approvals ────────────────────────────────────────────────────────────

    pub async fn insert_approval(&self, approval: &Approval) -> Result<()> {
        self.insert_approval_with_binding(approval, None).await
    }

    pub async fn insert_approval_with_binding(
        &self,
        approval: &Approval,
        binding: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT INTO approvals (id, run_id, tool_call_id, kind, summary, payload,
                                    available_decisions, standing_target, status, decision, expires_at,
                                    created_at, decided_at, reminders_sent, tool_fingerprint,
                                    definition_changed)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&approval.id)
        .bind(&approval.run_id)
        .bind(&approval.tool_call_id)
        .bind(&approval.kind)
        .bind(&approval.summary)
        .bind(serde_json::to_string(&approval.payload)?)
        .bind(serde_json::to_string(&approval.available_decisions)?)
        .bind(&approval.standing_target)
        .bind(approval_status_str(approval.status))
        .bind(
            approval
                .decision
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(&approval.expires_at)
        .bind(&approval.created_at)
        .bind(&approval.decided_at)
        .bind(approval.kind == Approval::SCHEDULED_DRAFT)
        .bind(&approval.tool_fingerprint)
        .bind(approval.definition_changed)
        .execute(&mut *tx)
        .await?;
        if approval.kind == Approval::SCHEDULED_DRAFT {
            sqlx::query("INSERT INTO draft_bindings VALUES (?, ?)")
                .bind(&approval.id)
                .bind(binding)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn take_draft_binding(&self, id: &str) -> Result<Option<DraftBinding>> {
        Ok(sqlx::query_scalar(
            "DELETE FROM draft_bindings WHERE approval_id = ? RETURNING authorization_ref",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?
        .map(DraftBinding))
    }

    pub async fn remind_due_drafts(&self, now: &str) -> Result<Vec<Approval>> {
        const REMINDER_INTERVAL_SECS: i64 = 30 * 60;
        sqlx::query(
            "UPDATE approvals SET reminders_sent = 2, dormant_at = ?1
             WHERE status = 'pending' AND reminders_sent = 1
               AND unixepoch(?1) - unixepoch(created_at) >= ?2 RETURNING *",
        )
        .bind(now)
        .bind(REMINDER_INTERVAL_SECS)
        .fetch_all(self.pool())
        .await?
        .iter()
        .map(Self::row_to_approval)
        .collect()
    }

    fn row_to_approval(r: &SqliteRow) -> Result<Approval> {
        Ok(Approval {
            tool_fingerprint: r.get("tool_fingerprint"),
            definition_changed: r.get("definition_changed"),
            id: r.get("id"),
            run_id: r.get("run_id"),
            tool_call_id: r.get("tool_call_id"),
            kind: r.get("kind"),
            summary: r.get("summary"),
            payload: serde_json::from_str(&r.get::<String, _>("payload"))?,
            available_decisions: serde_json::from_str(&r.get::<String, _>("available_decisions"))?,
            standing_target: r.get("standing_target"),
            status: serde_json::from_value(serde_json::Value::String(
                r.get::<String, _>("status"),
            ))?,
            decision: r
                .get::<Option<String>, _>("decision")
                .map(|s| serde_json::from_str::<Decision>(&s))
                .transpose()?,
            expires_at: r.get("expires_at"),
            created_at: r.get("created_at"),
            decided_at: r.get("decided_at"),
        })
    }

    pub async fn get_approval(&self, id: &str) -> Result<Option<Approval>> {
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(Self::row_to_approval).transpose()
    }

    pub async fn list_dormant_drafts(&self) -> Result<Vec<Approval>> {
        sqlx::query(
            "SELECT * FROM approvals WHERE kind = ? AND status = 'pending' AND dormant_at IS NOT NULL
             ORDER BY created_at ASC, id ASC",
        )
        .bind(Approval::SCHEDULED_DRAFT)
        .fetch_all(self.pool())
        .await?
        .iter()
        .map(Self::row_to_approval)
        .collect()
    }

    pub async fn list_approvals(&self, status: Option<ApprovalStatus>) -> Result<Vec<Approval>> {
        let rows = match status {
            Some(s) => {
                sqlx::query(
                    "SELECT * FROM approvals WHERE status = ? ORDER BY created_at ASC, id ASC",
                )
                .bind(approval_status_str(s))
                .fetch_all(self.pool())
                .await?
            }
            None => {
                sqlx::query("SELECT * FROM approvals ORDER BY created_at ASC, id ASC")
                    .fetch_all(self.pool())
                    .await?
            }
        };
        rows.iter().map(Self::row_to_approval).collect()
    }

    pub async fn list_approvals_for_run(&self, run_id: &str) -> Result<Vec<Approval>> {
        let rows =
            sqlx::query("SELECT * FROM approvals WHERE run_id = ? ORDER BY created_at ASC, id ASC")
                .bind(run_id)
                .fetch_all(self.pool())
                .await?;
        rows.iter().map(Self::row_to_approval).collect()
    }

    /// Resolve a pending approval inside the caller's transaction.
    pub(crate) async fn resolve_approval_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        to: ApprovalStatus,
        decision: Option<&Decision>,
        decided_at: &str,
    ) -> Result<Approval> {
        agent24_core::check_approval_transition(ApprovalStatus::Pending, to)?;
        let result = sqlx::query(
            "UPDATE approvals SET status = ?, decision = ?, decided_at = ?
             WHERE id = ? AND status = 'pending'",
        )
        .bind(approval_status_str(to))
        .bind(decision.map(serde_json::to_string).transpose()?)
        .bind(decided_at)
        .bind(id)
        .execute(&mut **tx)
        .await?;
        if result.rows_affected() == 0 {
            let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(|| StoreError::NotFound(format!("approval {id}")))?;
            Self::row_to_approval(&row)?;
            return Err(StoreError::Conflict(format!(
                "approval {id} already resolved"
            )));
        }
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
        row.as_ref()
            .map(Self::row_to_approval)
            .transpose()?
            .ok_or_else(|| StoreError::NotFound(format!("approval {id}")))
    }

    /// Resolve a pending approval exactly once (pending-only WHERE clause —
    /// the second resolver gets Conflict, giving the REST layer its 409).
    pub async fn resolve_approval(
        &self,
        id: &str,
        to: ApprovalStatus,
        decision: Option<&Decision>,
        decided_at: String,
    ) -> Result<Approval> {
        agent24_core::check_approval_transition(ApprovalStatus::Pending, to)?;
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let approval = Self::resolve_approval_tx(&mut tx, id, to, decision, &decided_at).await?;
        tx.commit().await?;
        Ok(approval)
    }

    /// Resolve a human/client decision only while the approval is still pending
    /// and not past its persisted expiry. The equality boundary belongs to the
    /// client decision path; startup/timeout recovery owns strictly later times.
    pub async fn resolve_approval_client_decision(
        &self,
        id: &str,
        to: ApprovalStatus,
        decision: &Decision,
        now: &str,
    ) -> Result<Approval> {
        agent24_core::check_approval_transition(ApprovalStatus::Pending, to)?;
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query(
            "UPDATE approvals SET status = ?, decision = ?, decided_at = ?
             WHERE id = ? AND status = 'pending' AND (reminders_sent > 0 OR expires_at >= ?)",
        )
        .bind(approval_status_str(to))
        .bind(serde_json::to_string(decision)?)
        .bind(now)
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| StoreError::NotFound(format!("approval {id}")))?;
            Self::row_to_approval(&row)?;
            return Err(StoreError::Conflict(format!(
                "approval {id} already resolved or expired"
            )));
        }
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let approval = Self::row_to_approval(&row)?;
        tx.commit().await?;
        Ok(approval)
    }

    /// Atomically time out every still-pending approval whose persisted
    /// deadline is strictly before `now`.  The strict boundary complements
    /// [`Self::resolve_approval_client_decision`], whose client-decision CAS
    /// accepts `expires_at == now`.
    pub async fn timeout_expired_approvals(&self, now: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "UPDATE approvals SET status = 'timed_out', decided_at = ?
             WHERE status = 'pending' AND reminders_sent = 0 AND expires_at < ?
             RETURNING id, run_id",
        )
        .bind(now)
        .bind(now)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("run_id")?)))
            .collect()
    }

    /// Runs still parked after an approval timed out and with no newer pending
    /// approval need token-less recovery.  Keeping this query durable makes a
    /// failed recovery cancellation naturally retry on the next scan (and after
    /// a daemon restart) without keeping an in-memory retry queue.
    pub async fn timed_out_approval_recovery_run_ids(&self) -> Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT DISTINCT a.run_id
             FROM approvals a
             JOIN runs r ON r.id = a.run_id
             WHERE a.status = 'timed_out'
               AND r.status = 'awaiting_approval'
               AND a.rowid = (
                   SELECT max(latest.rowid) FROM approvals latest
                   WHERE latest.run_id = a.run_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM approvals p
                   WHERE p.run_id = a.run_id AND p.status = 'pending'
               )
             ORDER BY a.run_id ASC",
        )
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|row| row.try_get("run_id").map_err(StoreError::from))
            .collect()
    }

    /// Fail-closed startup sweep: abort every approval left pending by a
    /// previous daemon process (TASKS C4 acceptance: kill + restart ⇒ aborted).
    pub async fn abort_lingering_approvals(&self, decided_at: &str) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE approvals SET status = 'aborted', decided_at = ?
             WHERE status = 'pending'",
        )
        .bind(decided_at)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected())
    }

    // ── schedules ────────────────────────────────────────────────────────────

    /// # Design
    ///
    /// docs/design/ME4-S1-scheduler-callback.md §2.2: a structural guard —
    /// `WHERE schedules.owner_module IS NULL` — so this REST/self-wake path
    /// cannot touch a module-owned row even if a caller forgot the check
    /// (`rest_upsert_cannot_touch_a_module_row`); and `revision = revision +
    /// 1` on every update, so a module-row read that raced a REST PATCH can
    /// tell (the module path never calls this — `upsert_module_schedule`
    /// does its own revision handling, §2.2's table).
    ///
    /// Review, L-2: returns whether the row was written (`false` for a
    /// module row the guard refused) — callers that need to distinguish
    /// "wrote" from "silently guarded off" (only `C1.8`'s test does today)
    /// no longer have to re-query.
    pub async fn upsert_schedule(&self, schedule: &Schedule) -> Result<bool> {
        let result = sqlx::query(
            "INSERT INTO schedules (id, name, enabled, spec, action, delivery,
                                    last_run_at, next_run_at, consecutive_failures)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name, enabled = excluded.enabled,
                 spec = excluded.spec, action = excluded.action,
                 delivery = excluded.delivery, last_run_at = excluded.last_run_at,
                 next_run_at = excluded.next_run_at,
                 consecutive_failures = excluded.consecutive_failures,
                 revision = schedules.revision + 1
             WHERE schedules.owner_module IS NULL",
        )
        .bind(&schedule.id)
        .bind(&schedule.name)
        .bind(schedule.enabled)
        .bind(serde_json::to_string(&schedule.spec)?)
        .bind(serde_json::to_string(&schedule.action)?)
        .bind(serde_json::to_string(&schedule.delivery)?)
        .bind(&schedule.last_run_at)
        .bind(&schedule.next_run_at)
        .bind(schedule.consecutive_failures)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Persist ONLY the scheduler-owned runtime columns of an existing USER
    /// row (enabled / last_run_at / next_run_at / consecutive_failures).
    /// Returns false when the row is gone (or, review L-6, is module-owned —
    /// `AND owner_module IS NULL` is a defence-in-depth guard: nothing in
    /// this task wires a caller that would pass a module row's id here, but
    /// the guard costs nothing and matches `upsert_schedule`'s). Two
    /// guarantees for the fire path (review C5): a schedule deleted mid-tick
    /// is not resurrected (never inserts), and a concurrent PATCH to the
    /// user-facing fields (name / spec / action / delivery) is not clobbered
    /// — those columns are left untouched.
    ///
    /// Superseded by [`crate::Store::update_schedule_runtime_cas`]
    /// (ME4-1.2.1c) for new call sites: this version has no revision CAS, so
    /// a tick's pre-advance racing a REST PATCH can still clobber it (the
    /// pre-existing hazard `update_schedule_runtime_cas`'s doc comment
    /// explains). ME4-1.2.2b should migrate `agent24-scheduler`'s callers to
    /// the CAS'd version and remove this one.
    pub async fn update_schedule_runtime(&self, schedule: &Schedule) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE schedules SET
                 enabled = ?, last_run_at = ?, next_run_at = ?, consecutive_failures = ?
             WHERE id = ? AND owner_module IS NULL",
        )
        .bind(schedule.enabled)
        .bind(&schedule.last_run_at)
        .bind(&schedule.next_run_at)
        .bind(schedule.consecutive_failures)
        .bind(&schedule.id)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// List schedules, skipping (and logging) any row whose JSON columns no
    /// longer deserialize — one corrupt row must never wedge the whole tick
    /// (review C5). Use [`list_schedules`] where a hard error is preferable.
    pub async fn list_schedules_lenient(&self) -> Result<Vec<Schedule>> {
        let rows = sqlx::query("SELECT * FROM schedules ORDER BY name ASC")
            .fetch_all(self.pool())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            match Self::row_to_schedule(row) {
                Ok(schedule) => out.push(schedule),
                Err(err) => {
                    let id: String = row.get("id");
                    tracing::error!("skipping unreadable schedule {id}: {err}");
                }
            }
        }
        Ok(out)
    }

    /// `pub(crate)` (not private) so `module_schedules.rs`'s tick read-model
    /// ([`crate::module_schedules::ScheduleRecord`]) can build on the exact
    /// same row → `Schedule` mapping as the strict `list_schedules`/
    /// `get_schedule` below, rather than a second, same-shaped parser that
    /// could drift from this one.
    ///
    /// design §8.1/§13: reads the ME4-1.2.1 columns (`owner_module`,
    /// `module_key`, `user_suspended`, `system_disabled_reason`) and derives
    /// the view fields. Before this task, a module row's sentinel `action`
    /// column (`{"type":"module_delivery"}`, not a real `ScheduleAction`)
    /// made THIS function return `Err` for every module row — silently
    /// dropped by `list_schedules_lenient`'s caller and a 500 from the
    /// strict `list_schedules`/`get_schedule` REST paths (§14 R7). `action`
    /// is `Option<ScheduleAction>` now specifically so a module row decodes
    /// successfully, with `action: None` rather than attempting (and
    /// failing) to parse the sentinel.
    pub(crate) fn row_to_schedule(r: &SqliteRow) -> Result<Schedule> {
        let owner_module: Option<String> = r.get("owner_module");
        let module_key: Option<String> = r.get("module_key");
        let is_module_row = owner_module.is_some();
        let action = if is_module_row {
            None
        } else {
            Some(serde_json::from_str(&r.get::<String, _>("action"))?)
        };
        let enabled: bool = r.get("enabled");
        let user_suspended: bool = r.get("user_suspended");
        let system_disabled_reason: Option<String> = r.get("system_disabled_reason");
        let (effective_enabled, disabled_by) = effective(
            enabled,
            user_suspended,
            &system_disabled_reason,
            is_module_row,
        );
        let owner = owner_module.map(|module| ScheduleOwner {
            module,
            // Migration 0007's CHECK ((owner_module IS NULL) = (module_key IS
            // NULL)) guarantees `module_key` is Some whenever `owner_module`
            // is — this default only fires if that DB-level invariant is
            // ever violated out from under us, and an empty key is a safer
            // failure than panicking on a read path.
            key: module_key.unwrap_or_default(),
        });
        Ok(Schedule {
            id: r.get("id"),
            name: r.get("name"),
            enabled,
            spec: serde_json::from_str(&r.get::<String, _>("spec"))?,
            action,
            delivery: serde_json::from_str(&r.get::<String, _>("delivery"))?,
            last_run_at: r.get("last_run_at"),
            next_run_at: r.get("next_run_at"),
            consecutive_failures: r.get("consecutive_failures"),
            owner,
            user_suspended,
            system_disabled_reason,
            effective_enabled,
            disabled_by,
        })
    }

    /// Create and bind the default conversation together on the first fire.
    /// A schedule removed after dispatch no longer has a binding to create.
    pub async fn default_schedule_session(&self, id: &str, now: &str) -> Result<Option<String>> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let schedule: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT name, default_session_id FROM schedules WHERE id = ? AND owner_module IS NULL",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let session_id = match schedule {
            None => None,
            Some((_, Some(existing))) => Some(existing),
            Some((name, None)) => {
                let session_id = format!("sess_{}", agent24_core::util::ulid());
                sqlx::query(
                    "INSERT INTO sessions (id, title, channel, created_at, updated_at)
                     VALUES (?, ?, 'desktop', ?, ?)",
                )
                .bind(&session_id)
                .bind(name)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                sqlx::query("UPDATE schedules SET default_session_id = ? WHERE id = ?")
                    .bind(&session_id)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                Some(session_id)
            }
        };
        tx.commit().await?;
        Ok(session_id)
    }

    pub async fn get_schedule(&self, id: &str) -> Result<Option<Schedule>> {
        let row = sqlx::query("SELECT * FROM schedules WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(Self::row_to_schedule).transpose()
    }

    pub async fn list_schedules(&self) -> Result<Vec<Schedule>> {
        let rows = sqlx::query("SELECT * FROM schedules ORDER BY name ASC")
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(Self::row_to_schedule).collect()
    }

    pub async fn get_schedule_status(&self, id: &str) -> Result<Option<ScheduleStatus>> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SCHEDULE_STATUS_SELECT} WHERE schedules.id = ?"
        )))
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        row.as_ref().map(Self::row_to_schedule_status).transpose()
    }

    /// Completion evidence for the entire list is fetched in ONE statement.
    pub async fn list_schedule_statuses(&self) -> Result<Vec<ScheduleStatus>> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SCHEDULE_STATUS_SELECT} ORDER BY name ASC"
        )))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(Self::row_to_schedule_status).collect()
    }

    fn row_to_schedule_status(row: &SqliteRow) -> Result<ScheduleStatus> {
        Ok(ScheduleStatus {
            schedule: Self::row_to_schedule(row)?,
            completed: row.get("completed"),
        })
    }

    /// Delete a schedule AND every standing grant it owns, in one transaction.
    ///
    /// The cascade is the point, not housekeeping: a grant means "this
    /// automation may send to this address without asking". If the automation
    /// is gone and the grant outlives it, a later schedule that happens to be
    /// issued the same id would inherit an authorisation nobody granted it.
    pub async fn delete_schedule(&self, id: &str) -> Result<bool> {
        self.delete_schedule_conditionally(id, false).await
    }

    /// Reclaim at most 200 expired schedules, retaining run history.
    /// Keep failed executions and runs without a valid terminal timestamp.
    /// Selection and conditional deletion share the write lock so a new run,
    /// spec change or terminal timestamp cannot race the retention check.
    pub async fn reclaim_completed_schedules(&self, before: &str) -> Result<u64> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM ({SCHEDULE_STATUS_SELECT}) AS schedules
             WHERE completed AND consecutive_failures = 0
             AND NOT {SCHEDULE_HAS_ACTIVE_RUN}
             AND NOT EXISTS (
                 SELECT 1 FROM runs WHERE runs.schedule_id = schedules.id
                 AND (status = 'failed' OR ended_at IS NULL OR julianday(ended_at) IS NULL))
             AND (SELECT MAX(julianday(ended_at)) FROM runs
                  WHERE runs.schedule_id = schedules.id) < julianday(?)
             ORDER BY id LIMIT 200"
        )))
        .bind(before)
        .fetch_all(&mut *tx)
        .await?;
        let mut deleted = 0;
        for id in ids {
            deleted += u64::from(Self::delete_schedule_tx(&mut tx, &id, true).await?);
        }
        tx.commit().await?;
        Ok(deleted)
    }

    /// The write lock covers rechecking completion and deleting grants/row.
    pub async fn delete_schedule_conditionally(
        &self,
        id: &str,
        only_if_completed: bool,
    ) -> Result<bool> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let deleted = Self::delete_schedule_tx(&mut tx, id, only_if_completed).await?;
        tx.commit().await?;
        Ok(deleted)
    }

    async fn delete_schedule_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        only_if_completed: bool,
    ) -> Result<bool> {
        if only_if_completed {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "{SCHEDULE_STATUS_SELECT} WHERE schedules.id = ?"
            )))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
            match row {
                None => return Ok(false),
                Some(row) if !row.get::<bool, _>("completed") => {
                    return Err(StoreError::Conflict("schedule is not completed".into()));
                }
                Some(_) => {}
            }
            // Completion proves trigger acceptance, not that execution ended.
            // Keep grants for queued/running/approval-waiting runs as well.
            let has_active_run: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT {SCHEDULE_HAS_ACTIVE_RUN} FROM schedules WHERE id = ?"
            )))
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
            if has_active_run {
                return Err(StoreError::Conflict("schedule has active runs".into()));
            }
        }
        let result = sqlx::query("DELETE FROM schedules WHERE id = ?")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        let deleted = result.rows_affected() > 0;
        if deleted {
            sqlx::query(
                "DELETE FROM standing_grants WHERE scope_kind = 'schedule' AND scope_id = ?",
            )
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(deleted)
    }

    // ── Standing grants (H4) ─────────────────────────────────────────────────

    /// Record a target-scoped pre-authorisation. Idempotent on the natural key.
    /// Granting again after the tool's definition changed (D③-S1) keeps the
    /// row and its id and records the fingerprint the user has now confirmed.
    pub async fn insert_standing_grant(&self, grant: &StandingGrant) -> Result<()> {
        sqlx::query(
            "INSERT INTO standing_grants \
               (id, scope_kind, scope_id, tool, target, created_at, tool_fingerprint) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(scope_kind, scope_id, tool, target) DO UPDATE SET \
               tool_fingerprint = excluded.tool_fingerprint, \
               created_at = excluded.created_at \
             WHERE standing_grants.tool_fingerprint IS NOT excluded.tool_fingerprint",
        )
        .bind(&grant.id)
        .bind(&grant.scope_kind)
        .bind(&grant.scope_id)
        .bind(&grant.tool)
        .bind(&grant.target)
        .bind(&grant.created_at)
        .bind(&grant.tool_fingerprint)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Whether this exact (scope, tool, target) is already pre-authorised.
    ///
    /// Exact match on all four columns — a standing grant never widens by
    /// prefix, glob, or case. "#ops-alerts" does not authorise "#ops-alerts-2".
    ///
    /// `tool_fingerprint` is the calling tool's current definition fingerprint
    /// (D③-S1). The row must carry the same one: a tool that has a
    /// fingerprint matches only a grant given for that definition, and a
    /// tool that has none matches only a grant recorded without one.
    pub async fn standing_grant_exists(
        &self,
        scope_kind: &str,
        scope_id: &str,
        tool: &str,
        target: &str,
        tool_fingerprint: Option<&str>,
    ) -> Result<bool> {
        let row = sqlx::query(
            "SELECT 1 AS hit FROM standing_grants \
             WHERE scope_kind = ? AND scope_id = ? AND tool = ? AND target = ? \
               AND tool_fingerprint IS ?",
        )
        .bind(scope_kind)
        .bind(scope_id)
        .bind(tool)
        .bind(target)
        .bind(tool_fingerprint)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.is_some())
    }

    /// Whether a grant is recorded for this (scope, tool, target) at all,
    /// whatever definition it was given for. After [`Self::standing_grant_exists`]
    /// said no for a tool that has a fingerprint, `true` here means the grant
    /// is there and the tool's definition has changed since.
    pub async fn standing_grant_recorded(
        &self,
        scope_kind: &str,
        scope_id: &str,
        tool: &str,
        target: &str,
    ) -> Result<bool> {
        let row = sqlx::query(
            "SELECT 1 AS hit FROM standing_grants \
             WHERE scope_kind = ? AND scope_id = ? AND tool = ? AND target = ?",
        )
        .bind(scope_kind)
        .bind(scope_id)
        .bind(tool)
        .bind(target)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.is_some())
    }

    pub async fn list_standing_grants(&self) -> Result<Vec<StandingGrant>> {
        let rows = sqlx::query("SELECT * FROM standing_grants ORDER BY created_at DESC, id DESC")
            .fetch_all(self.pool())
            .await?;
        Ok(rows.iter().map(Self::row_to_grant).collect())
    }

    pub async fn delete_standing_grant(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM standing_grants WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(result.rows_affected() > 0)
    }

    fn row_to_grant(r: &SqliteRow) -> StandingGrant {
        StandingGrant {
            id: r.get("id"),
            scope_kind: r.get("scope_kind"),
            scope_id: r.get("scope_id"),
            tool: r.get("tool"),
            target: r.get("target"),
            created_at: r.get("created_at"),
            tool_fingerprint: r.get("tool_fingerprint"),
        }
    }

    // ── Run message thread (H3/G1 foundation) ────────────────────────────────

    /// Append one message to a run's durable thread.
    ///
    /// `seq` is assigned by the store as `MAX(seq)+1` for this run inside the
    /// insert, so callers never track ordering and a resumed run appends after
    /// the persisted tail without recomputation. Single-writer by construction:
    /// a run executes in exactly one task, so no two appends for the same run
    /// race for the next seq.
    pub async fn append_run_message(
        &self,
        run_id: &str,
        role: &str,
        content: Option<&str>,
        tool_calls: &Value,
        tool_call_id: Option<&str>,
        now: &str,
    ) -> Result<()> {
        let tool_calls_json = serde_json::to_string(tool_calls)?;
        sqlx::query(
            "INSERT INTO run_messages (run_id, seq, role, content, tool_calls, tool_call_id, created_at) \
             VALUES (?, (SELECT COALESCE(MAX(seq), -1) + 1 FROM run_messages WHERE run_id = ?), ?, ?, ?, ?, ?)",
        )
        .bind(run_id)
        .bind(run_id)
        .bind(role)
        .bind(content)
        .bind(&tool_calls_json)
        .bind(tool_call_id)
        .bind(now)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Append several messages to a run's durable thread in ONE transaction
    /// (M1-T07.1 M3): all rows land or none do — the caller's fail-closed
    /// contract (abort the run rather than resume from a partially persisted
    /// snapshot) needs this to be a single atomic unit, not N independent
    /// single-row appends that could succeed-then-fail partway through.
    /// `seq` is still assigned per row as `MAX(seq)+1`, computed against the
    /// SAME transaction, so sequential rows see each prior row's seq.
    /// A no-op (not even an empty transaction) for an empty slice.
    pub async fn append_run_messages_tx(
        &self,
        run_id: &str,
        messages: &[PendingRunMessage],
        now: &str,
    ) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        for msg in messages {
            let tool_calls_json = serde_json::to_string(&msg.tool_calls)?;
            sqlx::query(
                "INSERT INTO run_messages (run_id, seq, role, content, tool_calls, tool_call_id, created_at) \
                 VALUES (?, (SELECT COALESCE(MAX(seq), -1) + 1 FROM run_messages WHERE run_id = ?), ?, ?, ?, ?, ?)",
            )
            .bind(run_id)
            .bind(run_id)
            .bind(&msg.role)
            .bind(msg.content.as_deref())
            .bind(&tool_calls_json)
            .bind(msg.tool_call_id.as_deref())
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Delete a contiguous `seq` range from a run's thread (M1-T07.1 M3: the
    /// growth-control half — once a run is confirmed terminal, the copy of
    /// the session's PRIOR context inside its own `run_messages` is pure
    /// duplication of what `SessionLog` already holds durably, so it is
    /// reclaimed to keep this table from growing O(session length) on every
    /// single turn of a long session. Best-effort by design: callers log and
    /// continue on error rather than fail an already-terminal run over
    /// housekeeping.
    pub async fn delete_run_message_range(
        &self,
        run_id: &str,
        start_seq: i64,
        end_seq: i64,
    ) -> Result<()> {
        sqlx::query("DELETE FROM run_messages WHERE run_id = ? AND seq BETWEEN ? AND ?")
            .bind(run_id)
            .bind(start_seq)
            .bind(end_seq)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// The full per-run thread in append order. Empty for a run that never
    /// reached its first persisted message (or one from before this table).
    pub async fn list_run_messages(&self, run_id: &str) -> Result<Vec<RunMessage>> {
        self.list_run_messages_on(&mut *self.pool().acquire().await?, run_id)
            .await
    }

    pub(crate) async fn list_run_messages_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        run_id: &str,
    ) -> Result<Vec<RunMessage>> {
        let rows = sqlx::query(
            "SELECT run_id, seq, role, content, tool_calls, tool_call_id, created_at \
             FROM run_messages WHERE run_id = ? ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(conn)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let raw: String = r.get("tool_calls");
            out.push(RunMessage {
                run_id: r.get("run_id"),
                seq: r.get("seq"),
                role: r.get("role"),
                content: r.get("content"),
                tool_calls: serde_json::from_str(&raw)?,
                tool_call_id: r.get("tool_call_id"),
                created_at: r.get("created_at"),
            });
        }
        Ok(out)
    }

    // ── Risk overrides (H2) ──────────────────────────────────────────────────
    //
    // Only an explicit user action reaches these three methods. Nothing on a
    // module/persona/MCP install path may call `set_risk_override` — see the
    // migration's note and `agent24_tools::RiskOverrides`.

    /// Upsert one user rule. Returns the row as stored.
    pub async fn set_risk_override(
        &self,
        pattern: &str,
        risk_class: RiskClass,
        source: &str,
        now: &str,
    ) -> Result<RiskOverrideRow> {
        let class = serde_json::to_value(risk_class)?
            .as_str()
            .unwrap_or("external")
            .to_owned();
        sqlx::query(
            "INSERT INTO risk_overrides (pattern, risk_class, source, created_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(pattern) DO UPDATE SET \
               risk_class = excluded.risk_class, \
               source = excluded.source, \
               created_at = excluded.created_at",
        )
        .bind(pattern)
        .bind(&class)
        .bind(source)
        .bind(now)
        .execute(self.pool())
        .await?;
        Ok(RiskOverrideRow {
            pattern: pattern.to_owned(),
            risk_class,
            source: source.to_owned(),
            created_at: now.to_owned(),
        })
    }

    pub async fn delete_risk_override(&self, pattern: &str) -> Result<bool> {
        let mut tx = self.pool().begin().await?;
        let result = sqlx::query("DELETE FROM risk_overrides WHERE pattern = ?")
            .bind(pattern)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM risk_override_bindings WHERE pattern = ?")
            .bind(pattern)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    /// Record which tools, at which definition fingerprints, the rule
    /// `pattern` is confirmed for (D③-S1), replacing what was recorded
    /// before. `bindings` are `(tool, fingerprint)`. Same rule as
    /// [`Self::set_risk_override`]: only an explicit user action calls this.
    pub async fn replace_risk_override_bindings(
        &self,
        pattern: &str,
        bindings: &[(String, String)],
    ) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("DELETE FROM risk_override_bindings WHERE pattern = ?")
            .bind(pattern)
            .execute(&mut *tx)
            .await?;
        for (tool, fingerprint) in bindings {
            sqlx::query(
                "INSERT INTO risk_override_bindings (pattern, tool, fingerprint) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT(pattern, tool) DO UPDATE SET fingerprint = excluded.fingerprint",
            )
            .bind(pattern)
            .bind(tool)
            .bind(fingerprint)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Upsert one user rule and replace what it is confirmed for, in one
    /// transaction (D③-S1). A rule's class and its bindings must change
    /// together: a new relaxing class committed over an old binding set would
    /// apply at definitions the user confirmed for a different rule. Same
    /// rule as [`Self::set_risk_override`]: only an explicit user action
    /// calls this.
    pub async fn set_risk_override_with_bindings(
        &self,
        pattern: &str,
        risk_class: RiskClass,
        source: &str,
        now: &str,
        bindings: &[(String, String)],
    ) -> Result<RiskOverrideRow> {
        let class = serde_json::to_value(risk_class)?
            .as_str()
            .unwrap_or("external")
            .to_owned();
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT INTO risk_overrides (pattern, risk_class, source, created_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(pattern) DO UPDATE SET \
               risk_class = excluded.risk_class, \
               source = excluded.source, \
               created_at = excluded.created_at",
        )
        .bind(pattern)
        .bind(&class)
        .bind(source)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM risk_override_bindings WHERE pattern = ?")
            .bind(pattern)
            .execute(&mut *tx)
            .await?;
        for (tool, fingerprint) in bindings {
            sqlx::query(
                "INSERT INTO risk_override_bindings (pattern, tool, fingerprint) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT(pattern, tool) DO UPDATE SET fingerprint = excluded.fingerprint",
            )
            .bind(pattern)
            .bind(tool)
            .bind(fingerprint)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(RiskOverrideRow {
            pattern: pattern.to_owned(),
            risk_class,
            source: source.to_owned(),
            created_at: now.to_owned(),
        })
    }

    pub async fn list_risk_override_bindings(&self) -> Result<Vec<RiskOverrideBinding>> {
        let rows =
            sqlx::query("SELECT * FROM risk_override_bindings ORDER BY pattern ASC, tool ASC")
                .fetch_all(self.pool())
                .await?;
        Ok(rows
            .iter()
            .map(|r| RiskOverrideBinding {
                pattern: r.get("pattern"),
                tool: r.get("tool"),
                fingerprint: r.get("fingerprint"),
            })
            .collect())
    }

    /// All rules, most specific first (see `agent24_policy::overrides`).
    ///
    /// A row with an unreadable class is SKIPPED rather than failing the load:
    /// one corrupt rule must not take the whole override set down, because
    /// losing the set silently re-tightens every tool the user had relaxed —
    /// noisy, but never unsafe.
    pub async fn list_risk_overrides(&self) -> Result<Vec<RiskOverrideRow>> {
        let rows = sqlx::query("SELECT * FROM risk_overrides ORDER BY pattern ASC")
            .fetch_all(self.pool())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let pattern: String = row.get("pattern");
            let raw: String = row.get("risk_class");
            match serde_json::from_value::<RiskClass>(Value::String(raw.clone())) {
                Ok(risk_class) => out.push(RiskOverrideRow {
                    pattern,
                    risk_class,
                    source: row.get("source"),
                    created_at: row.get("created_at"),
                }),
                Err(_) => {
                    tracing::error!("skipping risk override {pattern}: unknown class {raw:?}");
                }
            }
        }
        Ok(out)
    }
}

/// A persisted target-scoped pre-authorisation (H4).
#[derive(Debug, Clone, PartialEq)]
pub struct StandingGrant {
    pub id: String,
    /// `session` | `schedule`
    pub scope_kind: String,
    pub scope_id: String,
    pub tool: String,
    /// The exact value of the tool's declared target argument.
    pub target: String,
    pub created_at: String,
    /// The tool's definition fingerprint when the grant was given (D③-S1).
    /// `None` for a tool that has none, and for every row older than the
    /// column.
    pub tool_fingerprint: Option<String>,
}

/// One MCP tool a risk override was confirmed for (D③-S1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RiskOverrideBinding {
    pub pattern: String,
    pub tool: String,
    pub fingerprint: String,
}

/// One message of a run's durable conversation thread (H3/G1 foundation).
///
/// A faithful persisted image of the agent loop's in-memory `Msg`: `content`
/// is null for an assistant tool-only turn, `tool_calls` is the JSON array of
/// requests (`[]` on every non-assistant row), and `tool_call_id` is set only
/// on `role = "tool"` rows to say which call they answer.
#[derive(Debug, Clone, PartialEq)]
pub struct RunMessage {
    pub run_id: String,
    /// Per-run monotonic order, 0-based.
    pub seq: i64,
    pub role: String,
    pub content: Option<String>,
    /// JSON array of `ToolCallRequest` on the wire; `[]` when the turn made none.
    pub tool_calls: Value,
    pub tool_call_id: Option<String>,
    pub created_at: String,
}

/// One row of a batch write to [`Store::append_run_messages_tx`]. The same
/// shape as [`RunMessage`] minus `run_id`/`seq`/`created_at`, which the store
/// assigns.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRunMessage {
    pub role: String,
    pub content: Option<String>,
    pub tool_calls: Value,
    pub tool_call_id: Option<String>,
}

/// One stored user rule.
#[derive(Debug, Clone, PartialEq)]
pub struct RiskOverrideRow {
    pub pattern: String,
    pub risk_class: RiskClass,
    /// Which surface the user acted from. Audit metadata, NOT authorization.
    pub source: String,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    async fn approval_store(payload: &str) -> Store {
        let store = Store::open_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO runs (id, status, input, usage, created_at)
             VALUES ('run_1', 'queued', '{}', '{}', '2026-07-24T00:00:00Z')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO approvals
                (id, run_id, tool_call_id, kind, summary, payload,
                 available_decisions, status, expires_at, created_at)
             VALUES ('apr_1', 'run_1', 'tc_1', 'exec', 'summary', ?,
                     '[]', 'pending', '2026-07-24T00:05:00Z',
                     '2026-07-24T00:00:00Z')",
        )
        .bind(payload)
        .execute(store.pool())
        .await
        .unwrap();
        store
    }

    #[test]
    fn status_strings_roundtrip_through_serde() {
        // Guards the hand-maintained *_str tables against drifting from the
        // serde snake_case wire names (review C1 minor).
        for s in [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::AwaitingApproval,
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ] {
            assert_eq!(parse_status(status_str(s)).unwrap(), s);
        }
        for s in [
            ApprovalStatus::Pending,
            ApprovalStatus::Approved,
            ApprovalStatus::Denied,
            ApprovalStatus::Aborted,
            ApprovalStatus::TimedOut,
        ] {
            let parsed: ApprovalStatus = serde_json::from_value(serde_json::Value::String(
                approval_status_str(s).to_owned(),
            ))
            .unwrap();
            assert_eq!(parsed, s);
        }
        for s in [
            ToolCallStatus::Running,
            ToolCallStatus::Completed,
            ToolCallStatus::Failed,
            ToolCallStatus::Denied,
        ] {
            let parsed: ToolCallStatus =
                serde_json::from_value(serde_json::Value::String(tool_status_str(s).to_owned()))
                    .unwrap();
            assert_eq!(parsed, s);
        }
    }

    #[tokio::test]
    async fn resolve_approval_tx_is_visible_then_rolls_back() {
        let store = approval_store("{}").await;
        let lock = store.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let err = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            store.resolve_approval("apr_1", ApprovalStatus::Pending, None, "ts".to_owned()),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(matches!(err, StoreError::Transition(_)));
        drop(lock);
        let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let resolved = Store::resolve_approval_tx(
            &mut tx,
            "apr_1",
            ApprovalStatus::Approved,
            None,
            "2026-07-24T00:01:00Z",
        )
        .await
        .unwrap();
        assert_eq!(resolved.status, ApprovalStatus::Approved);
        let row = sqlx::query("SELECT status, decision, decided_at FROM approvals WHERE id = ?")
            .bind("apr_1")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("status"), "approved");
        assert!(row.get::<Option<String>, _>("decision").is_none());
        assert_eq!(
            row.get::<Option<String>, _>("decided_at").as_deref(),
            Some("2026-07-24T00:01:00Z")
        );
        drop(tx);
        let pending = store.get_approval("apr_1").await.unwrap().unwrap();
        assert_eq!(pending.status, ApprovalStatus::Pending);
        assert!(pending.decision.is_none());
        assert!(pending.decided_at.is_none());

        let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        Store::resolve_approval_tx(
            &mut tx,
            "apr_1",
            ApprovalStatus::Approved,
            None,
            "2026-07-24T00:01:00Z",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.get_approval("apr_1").await.unwrap().unwrap().status,
            ApprovalStatus::Approved
        );
    }

    #[tokio::test]
    async fn resolve_approval_rolls_back_decode_failure_and_can_retry() {
        let store = approval_store("not-json").await;
        let err = store
            .resolve_approval(
                "apr_1",
                ApprovalStatus::Approved,
                None,
                "2026-07-24T00:01:00Z".to_owned(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Serde(_)));
        let row = sqlx::query("SELECT status, decision, decided_at FROM approvals WHERE id = ?")
            .bind("apr_1")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("status"), "pending");
        assert!(row.get::<Option<String>, _>("decision").is_none());
        assert!(row.get::<Option<String>, _>("decided_at").is_none());

        sqlx::query("UPDATE approvals SET payload = '{}' WHERE id = 'apr_1'")
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(
            store
                .resolve_approval(
                    "apr_1",
                    ApprovalStatus::Approved,
                    None,
                    "2026-07-24T00:01:00Z".to_owned()
                )
                .await
                .unwrap()
                .status,
            ApprovalStatus::Approved
        );

        sqlx::query("UPDATE approvals SET payload = 'not-json' WHERE id = 'apr_1'")
            .execute(store.pool())
            .await
            .unwrap();
        let err = store
            .resolve_approval("apr_1", ApprovalStatus::Denied, None, "ts".to_owned())
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Serde(_)));
    }

    #[tokio::test]
    async fn client_decision_expiry_boundary_is_store_atomic() {
        let store = approval_store("{}").await;
        let decision = Decision {
            kind: "approve".to_owned(),
            reason: None,
            extra: serde_json::Map::new(),
        };
        assert_eq!(
            store
                .resolve_approval_client_decision(
                    "apr_1",
                    ApprovalStatus::Approved,
                    &decision,
                    "2026-07-24T00:05:00Z",
                )
                .await
                .unwrap()
                .status,
            ApprovalStatus::Approved
        );

        let store = approval_store("{}").await;
        assert!(matches!(
            store
                .resolve_approval_client_decision(
                    "apr_1",
                    ApprovalStatus::Approved,
                    &decision,
                    "2026-07-24T00:05:01Z",
                )
                .await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(
            store.get_approval("apr_1").await.unwrap().unwrap().status,
            ApprovalStatus::Pending
        );
    }

    #[tokio::test]
    async fn expired_approval_timeout_is_strict_atomic_and_idempotent() {
        let store = approval_store("{}").await;
        assert!(
            store
                .timeout_expired_approvals("2026-07-24T00:05:00Z")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.get_approval("apr_1").await.unwrap().unwrap().status,
            ApprovalStatus::Pending
        );

        assert_eq!(
            store
                .timeout_expired_approvals("2026-07-24T00:05:01Z")
                .await
                .unwrap(),
            vec![("apr_1".to_owned(), "run_1".to_owned())]
        );
        let timed_out = store.get_approval("apr_1").await.unwrap().unwrap();
        assert_eq!(timed_out.status, ApprovalStatus::TimedOut);
        assert_eq!(
            timed_out.decided_at.as_deref(),
            Some("2026-07-24T00:05:01Z")
        );
        assert!(
            store
                .timeout_expired_approvals("2026-07-24T00:05:02Z")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn timed_out_recovery_candidates_require_parked_run_without_new_pending() {
        let store = approval_store("{}").await;
        sqlx::query("UPDATE runs SET status = 'awaiting_approval' WHERE id = 'run_1'")
            .execute(store.pool())
            .await
            .unwrap();
        store
            .timeout_expired_approvals("2026-07-24T00:05:01Z")
            .await
            .unwrap();
        assert_eq!(
            store.timed_out_approval_recovery_run_ids().await.unwrap(),
            vec!["run_1".to_owned()]
        );

        sqlx::query(
            "INSERT INTO approvals
                (id, run_id, tool_call_id, kind, summary, payload,
                 available_decisions, status, expires_at, created_at)
             VALUES ('apr_2', 'run_1', 'tc_2', 'exec', 'new', '{}',
                     '[]', 'pending', '2026-07-24T00:10:00Z',
                     '2026-07-24T00:06:00Z')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        assert!(
            store
                .timed_out_approval_recovery_run_ids()
                .await
                .unwrap()
                .is_empty()
        );

        sqlx::query("UPDATE approvals SET status = 'approved' WHERE id = 'apr_2'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(
            store
                .timed_out_approval_recovery_run_ids()
                .await
                .unwrap()
                .is_empty()
        );

        sqlx::query("DELETE FROM approvals WHERE id = 'apr_2'")
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(
            store.timed_out_approval_recovery_run_ids().await.unwrap(),
            vec!["run_1".to_owned()]
        );
    }

    async fn minimal_run(store: &Store, run_id: &str) {
        sqlx::query(
            "INSERT INTO runs (id, status, input, usage, created_at)
             VALUES (?, 'queued', '{}', '{}', '2026-07-24T00:00:00Z')",
        )
        .bind(run_id)
        .execute(store.pool())
        .await
        .unwrap();
    }

    fn pending(role: &str, content: &str) -> PendingRunMessage {
        PendingRunMessage {
            role: role.to_owned(),
            content: Some(content.to_owned()),
            tool_calls: Value::Array(vec![]),
            tool_call_id: None,
        }
    }

    #[tokio::test]
    async fn append_run_messages_tx_assigns_sequential_seq_in_order() {
        // M1-T07.1 M3 (review #674): the whole point of the batch write is
        // ordering + atomicity, not just "several single appends in a
        // loop" — seq must come out 0, 1, 2 in the SAME order passed in.
        let store = Store::open_memory().await.unwrap();
        minimal_run(&store, "run_x").await;
        store
            .append_run_messages_tx(
                "run_x",
                &[
                    pending("user", "a"),
                    pending("assistant", "b"),
                    pending("user", "c"),
                ],
                "2026-07-24T00:00:00Z",
            )
            .await
            .unwrap();
        let thread = store.list_run_messages("run_x").await.unwrap();
        assert_eq!(
            thread
                .iter()
                .map(|m| (m.seq, m.role.as_str(), m.content.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (0, "user", Some("a")),
                (1, "assistant", Some("b")),
                (2, "user", Some("c")),
            ]
        );
    }

    #[tokio::test]
    async fn append_run_messages_tx_is_all_or_nothing() {
        // A failure partway through the batch must leave NOTHING behind —
        // the fail-closed contract the caller relies on (a partial snapshot
        // would be worse than none: it would resume-reconstruct as if that
        // partial prefix were the complete first-call input).
        let store = Store::open_memory().await.unwrap();
        minimal_run(&store, "run_y").await;
        sqlx::query(
            "CREATE TRIGGER reject_b BEFORE INSERT ON run_messages \
             WHEN NEW.content = 'b' \
             BEGIN SELECT RAISE(FAIL, 'injected failure'); END",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let err = store
            .append_run_messages_tx(
                "run_y",
                &[pending("user", "a"), pending("assistant", "b")],
                "2026-07-24T00:00:00Z",
            )
            .await;
        assert!(err.is_err());
        assert!(store.list_run_messages("run_y").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn append_run_messages_tx_on_an_empty_slice_is_a_true_no_op() {
        let store = Store::open_memory().await.unwrap();
        minimal_run(&store, "run_z").await;
        store
            .append_run_messages_tx("run_z", &[], "2026-07-24T00:00:00Z")
            .await
            .unwrap();
        assert!(store.list_run_messages("run_z").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_run_message_range_removes_only_that_range() {
        let store = Store::open_memory().await.unwrap();
        minimal_run(&store, "run_w").await;
        store
            .append_run_messages_tx(
                "run_w",
                &[
                    pending("user", "a"),
                    pending("assistant", "b"),
                    pending("user", "c"),
                ],
                "2026-07-24T00:00:00Z",
            )
            .await
            .unwrap();
        store.delete_run_message_range("run_w", 1, 1).await.unwrap();
        let thread = store.list_run_messages("run_w").await.unwrap();
        assert_eq!(
            thread
                .iter()
                .map(|m| m.content.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("a"), Some("c")]
        );
    }
}
