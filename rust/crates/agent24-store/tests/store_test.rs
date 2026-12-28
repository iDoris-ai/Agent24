//! Integration tests over an in-memory database (C1 acceptance).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use agent24_protocol::{
    Approval, ApprovalStatus, Decision, ErrorBody, Run, RunInput, RunOutput, RunStatus, Schedule,
    ScheduleAction, ScheduleSpec, Session, ToolCall, ToolCallStatus, Usage,
};
use agent24_store::{RunPatch, Store, StoreError};

const TS: &str = "2026-07-24T00:00:00Z";

fn usage() -> Usage {
    Usage {
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
    }
}

fn run(id: &str) -> Run {
    Run {
        id: id.to_owned(),
        session_id: None,
        workspace_id: None,
        status: RunStatus::Queued,
        input: RunInput {
            prompt: "hello".to_owned(),
            workspace_id: None,
            model_override: None,
            mode: agent24_protocol::RunMode::Normal,
            knowledge_binding_id: None,
        },
        output: None,
        error: None,
        usage: usage(),
        schedule_id: None,
        created_at: TS.to_owned(),
        started_at: None,
        ended_at: None,
    }
}

fn approval(id: &str, run_id: &str) -> Approval {
    Approval {
        tool_fingerprint: None,
        definition_changed: false,
        id: id.to_owned(),
        run_id: run_id.to_owned(),
        tool_call_id: "tc_1".to_owned(),
        kind: "exec".to_owned(),
        summary: "run a command".to_owned(),
        payload: serde_json::Map::new(),
        available_decisions: vec!["approve".to_owned(), "deny".to_owned(), "abort".to_owned()],
        standing_target: None,
        status: ApprovalStatus::Pending,
        decision: None,
        expires_at: "2026-07-24T00:05:00Z".to_owned(),
        created_at: TS.to_owned(),
        decided_at: None,
    }
}

#[tokio::test]
async fn session_roundtrip() {
    let store = Store::open_memory().await.unwrap();
    let s = Session {
        id: "sess_1".to_owned(),
        title: "t".to_owned(),
        channel: "cli".to_owned(),
        workspace_id: None,
        created_at: TS.to_owned(),
        updated_at: TS.to_owned(),
        archived_at: None,
    };
    store.insert_session(&s).await.unwrap();
    assert_eq!(store.get_session("sess_1").await.unwrap().unwrap(), s);
    assert_eq!(store.list_sessions().await.unwrap().len(), 1);
}

#[tokio::test]
async fn session_order_tracks_messages_only() {
    let store = Store::open_memory().await.unwrap();
    let later = "2026-07-25T00:00:00Z";
    let now = "2026-07-26T00:00:00Z";
    for (id, at) in [("old", TS), ("new", later)] {
        let session = Session {
            id: id.into(),
            title: id.into(),
            channel: "desktop".into(),
            workspace_id: None,
            created_at: at.into(),
            updated_at: at.into(),
            archived_at: None,
        };
        assert!(store.import_chat_session(&session, &[]).await.unwrap());
    }
    assert_eq!(store.list_sessions().await.unwrap()[0].id, "new");
    for archived in [None, Some(true), Some(false)] {
        let row = store
            .patch_session("old", Some("renamed"), archived, now)
            .await
            .unwrap();
        assert_eq!(row.updated_at, TS);
        assert_eq!(store.list_sessions().await.unwrap()[0].id, "new");
    }
    store
        .append_desktop_message("old", None, "user", "hello", now)
        .await
        .unwrap();
    assert_eq!(store.list_sessions().await.unwrap()[0].id, "old");
}

#[tokio::test]
async fn assistant_session_mapping_is_scoped_to_module_and_unique() {
    let store = Store::open_memory().await.unwrap();
    for id in ["sess_a", "sess_b"] {
        store
            .insert_session(&Session {
                id: id.to_owned(),
                title: "t".to_owned(),
                channel: "assistant".to_owned(),
                workspace_id: None,
                created_at: TS.to_owned(),
                updated_at: TS.to_owned(),
                archived_at: None,
            })
            .await
            .unwrap();
    }
    assert_eq!(
        store.assistant_session("agentear", "c1").await.unwrap(),
        None
    );
    store
        .link_assistant_session("agentear", "c1", "sess_a")
        .await
        .unwrap();
    store
        .link_assistant_session("other", "c1", "sess_b")
        .await
        .unwrap();
    assert_eq!(
        store
            .assistant_session("agentear", "c1")
            .await
            .unwrap()
            .as_deref(),
        Some("sess_a")
    );
    assert_eq!(
        store
            .assistant_session("other", "c1")
            .await
            .unwrap()
            .as_deref(),
        Some("sess_b")
    );
    // One conversation maps to one session: a second link is refused.
    assert!(
        store
            .link_assistant_session("agentear", "c1", "sess_b")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn run_lifecycle_happy_path() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();

    let started = store
        .transition_run(
            "run_1",
            RunStatus::Running,
            RunPatch {
                started_at: Some(TS.to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(started.status, RunStatus::Running);
    assert_eq!(started.started_at.as_deref(), Some(TS));

    let done = store
        .transition_run(
            "run_1",
            RunStatus::Completed,
            RunPatch {
                output: Some(RunOutput {
                    text: "done".to_owned(),
                }),
                ended_at: Some(TS.to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(done.status, RunStatus::Completed);
    assert_eq!(done.output.unwrap().text, "done");
}

#[tokio::test]
async fn illegal_run_transition_is_rejected_with_row_intact() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();

    // queued → completed is illegal
    let err = store
        .transition_run("run_1", RunStatus::Completed, RunPatch::default())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Transition(_)), "{err:?}");
    assert_eq!(
        store.get_run("run_1").await.unwrap().unwrap().status,
        RunStatus::Queued
    );

    // terminal states absorb: completed → running is illegal
    store
        .transition_run("run_1", RunStatus::Running, RunPatch::default())
        .await
        .unwrap();
    store
        .transition_run("run_1", RunStatus::Cancelled, RunPatch::default())
        .await
        .unwrap();
    let err = store
        .transition_run("run_1", RunStatus::Running, RunPatch::default())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Transition(_)));
}

#[tokio::test]
async fn missing_run_is_not_found() {
    let store = Store::open_memory().await.unwrap();
    let err = store
        .transition_run("nope", RunStatus::Running, RunPatch::default())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)));
}

#[tokio::test]
async fn run_failure_records_error_body() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();
    store
        .transition_run("run_1", RunStatus::Running, RunPatch::default())
        .await
        .unwrap();
    let failed = store
        .transition_run(
            "run_1",
            RunStatus::Failed,
            RunPatch {
                error: Some(ErrorBody {
                    code: "provider_unavailable".to_owned(),
                    message: "no provider".to_owned(),
                    hint: None,
                    details: None,
                }),
                ended_at: Some(TS.to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(failed.error.unwrap().code, "provider_unavailable");
    // status filter
    assert_eq!(
        store
            .list_runs(Some(RunStatus::Failed))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_runs(Some(RunStatus::Queued))
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn tool_call_finishes_exactly_once() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();
    store
        .insert_tool_call(&ToolCall {
            id: "tc_1".to_owned(),
            run_id: "run_1".to_owned(),
            tool: "http_fetch".to_owned(),
            input: serde_json::Map::new(),
            status: ToolCallStatus::Running,
            output_summary: None,
            started_at: TS.to_owned(),
            ended_at: None,
        })
        .await
        .unwrap();

    store
        .finish_tool_call(
            "tc_1",
            ToolCallStatus::Completed,
            Some("200 OK".to_owned()),
            TS.to_owned(),
        )
        .await
        .unwrap();
    // double finish → Conflict
    let err = store
        .finish_tool_call("tc_1", ToolCallStatus::Failed, None, TS.to_owned())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)));
    // truly missing id → NotFound (not Conflict) — API taxonomy mirror of approvals
    let err = store
        .finish_tool_call(
            "tc_never_existed",
            ToolCallStatus::Completed,
            None,
            TS.to_owned(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)), "{err:?}");
    let calls = store.list_tool_calls("run_1").await.unwrap();
    assert_eq!(calls[0].status, ToolCallStatus::Completed);
    assert_eq!(calls[0].output_summary.as_deref(), Some("200 OK"));
}

#[tokio::test]
async fn approval_resolves_exactly_once_and_double_resolve_conflicts() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();
    store
        .insert_approval(&approval("apr_1", "run_1"))
        .await
        .unwrap();

    let decision = Decision {
        kind: "approve".to_owned(),
        reason: None,
        extra: serde_json::Map::new(),
    };
    let resolved = store
        .resolve_approval(
            "apr_1",
            ApprovalStatus::Approved,
            Some(&decision),
            TS.to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Approved);
    assert_eq!(resolved.decision.unwrap().kind, "approve");

    // 409-semantics: second resolution conflicts
    let err = store
        .resolve_approval("apr_1", ApprovalStatus::Denied, None, TS.to_owned())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)));
}

#[tokio::test]
async fn lingering_approvals_abort_on_startup_sweep() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();
    store
        .insert_approval(&approval("apr_1", "run_1"))
        .await
        .unwrap();
    store
        .insert_approval(&approval("apr_2", "run_1"))
        .await
        .unwrap();

    let swept = store.abort_lingering_approvals(TS).await.unwrap();
    assert_eq!(swept, 2);
    for id in ["apr_1", "apr_2"] {
        assert_eq!(
            store.get_approval(id).await.unwrap().unwrap().status,
            ApprovalStatus::Aborted,
            "fail-closed sweep must abort {id}"
        );
    }
}

#[tokio::test]
async fn schedule_upsert_roundtrip_and_delete() {
    let store = Store::open_memory().await.unwrap();
    let mut schedule = Schedule {
        id: "sch_1".to_owned(),
        name: "morning digest".to_owned(),
        enabled: true,
        spec: ScheduleSpec::Cron {
            expr: "0 8 * * *".to_owned(),
            tz: Some("Asia/Shanghai".to_owned()),
        },
        action: Some(ScheduleAction::AgentRun {
            prompt: "digest".to_owned(),
            session_id: None,
            model_override: None,
            skill_id: None,
        }),
        delivery: vec![],
        last_run_at: None,
        next_run_at: Some(TS.to_owned()),
        consecutive_failures: 0,
        owner: None,
        user_suspended: false,
        system_disabled_reason: None,
        effective_enabled: true,
        disabled_by: None,
    };
    store.upsert_schedule(&schedule).await.unwrap();
    assert_eq!(
        store.get_schedule("sch_1").await.unwrap().unwrap(),
        schedule
    );

    schedule.enabled = false;
    schedule.consecutive_failures = 5;
    store.upsert_schedule(&schedule).await.unwrap();
    let loaded = store.get_schedule("sch_1").await.unwrap().unwrap();
    assert!(!loaded.enabled);
    assert_eq!(loaded.consecutive_failures, 5);

    assert!(store.delete_schedule("sch_1").await.unwrap());
    assert!(!store.delete_schedule("sch_1").await.unwrap());
}

#[tokio::test]
async fn update_schedule_runtime_preserves_user_fields_and_needs_the_row() {
    // The scheduler's fire path must touch only runtime columns: a concurrent
    // PATCH to name/spec/action/delivery must survive, and a deleted row must
    // not be resurrected (review C5).
    let store = Store::open_memory().await.unwrap();
    let schedule = Schedule {
        id: "sch_rt".to_owned(),
        name: "original".to_owned(),
        enabled: true,
        spec: ScheduleSpec::Every { secs: 3600 },
        action: Some(ScheduleAction::AgentRun {
            prompt: "original prompt".to_owned(),
            session_id: None,
            model_override: None,
            skill_id: None,
        }),
        delivery: vec![],
        last_run_at: None,
        next_run_at: Some(TS.to_owned()),
        consecutive_failures: 0,
        owner: None,
        user_suspended: false,
        system_disabled_reason: None,
        effective_enabled: true,
        disabled_by: None,
    };
    store.upsert_schedule(&schedule).await.unwrap();

    // Simulate a concurrent PATCH renaming + re-specing the row
    let mut patched = schedule.clone();
    patched.name = "renamed by patch".to_owned();
    patched.spec = ScheduleSpec::Every { secs: 120 };
    store.upsert_schedule(&patched).await.unwrap();

    // The scheduler fires with its STALE copy, writing runtime fields only
    let mut stale = schedule.clone();
    stale.last_run_at = Some(TS.to_owned());
    stale.next_run_at = Some(TS.to_owned());
    stale.consecutive_failures = 3;
    assert!(store.update_schedule_runtime(&stale).await.unwrap());

    let loaded = store.get_schedule("sch_rt").await.unwrap().unwrap();
    // user fields survive the runtime write
    assert_eq!(loaded.name, "renamed by patch");
    assert_eq!(loaded.spec, ScheduleSpec::Every { secs: 120 });
    // runtime fields applied
    assert_eq!(loaded.consecutive_failures, 3);
    assert_eq!(loaded.last_run_at.as_deref(), Some(TS));

    // deleted row: runtime update reports it's gone, never resurrects
    assert!(store.delete_schedule("sch_rt").await.unwrap());
    assert!(!store.update_schedule_runtime(&stale).await.unwrap());
    assert!(store.get_schedule("sch_rt").await.unwrap().is_none());
}

#[tokio::test]
async fn audit_chain_appends_and_detects_tampering() {
    let store = Store::open_memory().await.unwrap();
    for i in 0..3 {
        store
            .append_audit(TS, "daemon", "test.action", &serde_json::json!({ "i": i }))
            .await
            .unwrap();
    }
    let entries = store.list_audit().await.unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].prev_hash, "genesis");
    assert_eq!(entries[1].prev_hash, entries[0].hash);
    store.verify_audit_chain().await.unwrap();

    // Tamper with an early entry — verification must fail
    sqlx::query("UPDATE audit_log SET detail = '{\"i\":999}' WHERE seq = 1")
        .execute(store_pool(&store))
        .await
        .unwrap();
    assert!(store.verify_audit_chain().await.is_err());
}

// test-only access to the pool for the tamper test
fn store_pool(store: &Store) -> &sqlx::SqlitePool {
    // Store is Clone and pool is private — expose via a tiny helper using the
    // public API instead: we re-open is not possible for :memory:. Use the
    // crate's test hook.
    agent24_store::test_hooks::pool(store)
}

#[tokio::test]
async fn concurrent_audit_appends_never_fork_the_chain() {
    // File-backed store with the production pool (5 connections, WAL):
    // exercises the BEGIN IMMEDIATE serialization under real concurrency.
    let dir = std::env::temp_dir().join(format!("a24-store-test-{}", std::process::id()));
    let path = dir.join("audit-concurrency.db");
    let _ = std::fs::remove_file(&path);
    let store = Store::open(&path).await.unwrap();

    let mut handles = Vec::new();
    for i in 0..10 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .append_audit(
                    TS,
                    "test",
                    "concurrent.append",
                    &serde_json::json!({ "i": i }),
                )
                .await
                .unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let entries = store.list_audit().await.unwrap();
    assert_eq!(entries.len(), 10);
    store.verify_audit_chain().await.unwrap();
    let _ = std::fs::remove_file(&path);
}

// ── Run message thread (H3/G1 foundation) ────────────────────────────────────

#[tokio::test]
async fn run_message_thread_roundtrips_in_append_order() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();

    // A representative thread: user prompt → assistant turn with a tool_call →
    // the tool result answering it → closing assistant answer.
    let tool_calls = serde_json::json!([
        { "id": "call_a", "name": "http_fetch", "arguments": "{\"url\":\"https://x\"}" }
    ]);
    store
        .append_run_message(
            "run_1",
            "user",
            Some("go"),
            &serde_json::json!([]),
            None,
            TS,
        )
        .await
        .unwrap();
    store
        .append_run_message("run_1", "assistant", None, &tool_calls, None, TS)
        .await
        .unwrap();
    store
        .append_run_message(
            "run_1",
            "tool",
            Some("200 OK"),
            &serde_json::json!([]),
            Some("call_a"),
            TS,
        )
        .await
        .unwrap();
    store
        .append_run_message(
            "run_1",
            "assistant",
            Some("done"),
            &serde_json::json!([]),
            None,
            TS,
        )
        .await
        .unwrap();

    let thread = store.list_run_messages("run_1").await.unwrap();
    assert_eq!(thread.len(), 4);
    // seq is store-assigned, 0-based and dense.
    assert_eq!(
        thread.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        thread.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
        vec!["user", "assistant", "tool", "assistant"]
    );
    // The assistant tool-only turn preserves null content and its tool_calls.
    assert_eq!(thread[1].content, None);
    assert_eq!(thread[1].tool_calls, tool_calls);
    // The tool result records which call it answers.
    assert_eq!(thread[2].tool_call_id.as_deref(), Some("call_a"));
    assert_eq!(thread[2].tool_calls, serde_json::json!([]));
}

#[tokio::test]
async fn run_message_seq_is_independent_across_runs() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_1")).await.unwrap();
    store.insert_run(&run("run_2")).await.unwrap();

    // Interleave appends: each run's seq must start at 0 and advance on its own.
    for (r, text) in [
        ("run_1", "a"),
        ("run_2", "x"),
        ("run_1", "b"),
        ("run_2", "y"),
    ] {
        store
            .append_run_message(r, "user", Some(text), &serde_json::json!([]), None, TS)
            .await
            .unwrap();
    }

    let one = store.list_run_messages("run_1").await.unwrap();
    let two = store.list_run_messages("run_2").await.unwrap();
    assert_eq!(one.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![0, 1]);
    assert_eq!(two.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![0, 1]);
    assert_eq!(
        one.iter()
            .map(|m| m.content.clone().unwrap())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert_eq!(
        two.iter()
            .map(|m| m.content.clone().unwrap())
            .collect::<Vec<_>>(),
        vec!["x", "y"]
    );
}

#[tokio::test]
async fn listing_an_unknown_run_thread_is_empty() {
    let store = Store::open_memory().await.unwrap();
    assert!(
        store
            .list_run_messages("run_nope")
            .await
            .unwrap()
            .is_empty()
    );
}

// ── H3: orphan sweep spares durable parked runs ──────────────────────────────

#[tokio::test]
async fn orphan_sweep_spares_a_parked_run_but_cancels_the_rest() {
    let store = Store::open_memory().await.unwrap();

    // Parked: awaiting_approval WITH a pending approval → the restore sweep kept
    // it on purpose, so the orphan sweep must spare it.
    let mut parked = run("run_parked");
    parked.status = RunStatus::AwaitingApproval;
    store.insert_run(&parked).await.unwrap();
    store
        .insert_approval(&approval("apr_1", "run_parked"))
        .await
        .unwrap(); // pending

    // awaiting_approval WITHOUT a pending approval (its approval was aborted by
    // the restore sweep) → cancelled.
    let mut stranded = run("run_stranded");
    stranded.status = RunStatus::AwaitingApproval;
    store.insert_run(&stranded).await.unwrap();

    // A plain running orphan → cancelled.
    let mut running = run("run_running");
    running.status = RunStatus::Running;
    store.insert_run(&running).await.unwrap();

    let swept = store.sweep_orphan_runs(TS).await.unwrap();
    assert_eq!(swept, 2, "stranded + running cancelled, parked spared");
    assert_eq!(
        store.get_run("run_parked").await.unwrap().unwrap().status,
        RunStatus::AwaitingApproval
    );
    assert_eq!(
        store.get_run("run_stranded").await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
    assert_eq!(
        store.get_run("run_running").await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
}

/// Rows created in the SAME SECOND must come back in a defined order.
///
/// `created_at` is second-resolution, so before the `id` tie-break these lists
/// had no defined order at all — SQLite could return them differently between
/// runs, and a caller that indexed or paginated would have seen it. The same
/// hazard, in the memory crate, produced a test that failed roughly one run in
/// fifteen (#130); this pins the store side of it.
///
/// The ids here are written explicitly rather than minted, so the test does not
/// depend on how fast it runs.
#[tokio::test]
async fn same_second_rows_come_back_in_a_defined_order() {
    let store = Store::open_memory().await.unwrap();
    let at = "2026-01-01T00:00:00Z";

    // Deliberately inserted OUT of id order, so a query that ignored `id` would
    // have insertion order (or whatever SQLite chose) to fall back on.
    for id in ["sess_B", "sess_A", "sess_C"] {
        store
            .insert_session(&Session {
                id: id.to_owned(),
                title: "t".to_owned(),
                channel: "cli".to_owned(),
                workspace_id: None,
                created_at: at.to_owned(),
                updated_at: at.to_owned(),
                archived_at: None,
            })
            .await
            .unwrap();
    }

    let ids: Vec<String> = store
        .list_sessions()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "sess_C".to_owned(),
            "sess_B".to_owned(),
            "sess_A".to_owned()
        ],
        "newest first, and within one second by id DESC — not by luck"
    );

    // And it is STABLE: the same query twice must agree. A single call cannot
    // distinguish "ordered" from "happened to come back that way".
    for _ in 0..5 {
        let again: Vec<String> = store
            .list_sessions()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(again, ids);
    }
}

fn grant(fingerprint: Option<&str>) -> agent24_store::StandingGrant {
    agent24_store::StandingGrant {
        id: format!("sg_{}", fingerprint.unwrap_or("none")),
        scope_kind: "session".to_owned(),
        scope_id: "ses_1".to_owned(),
        tool: "mcp_slack_post".to_owned(),
        target: "#ops".to_owned(),
        created_at: TS.to_owned(),
        tool_fingerprint: fingerprint.map(str::to_owned),
    }
}

async fn grant_hits(store: &Store, fingerprint: Option<&str>) -> bool {
    store
        .standing_grant_exists("session", "ses_1", "mcp_slack_post", "#ops", fingerprint)
        .await
        .unwrap()
}

/// D③-S1: a standing grant is matched on the tool definition it was given
/// for. Granting again after a change renews the same row.
#[tokio::test]
async fn a_standing_grant_matches_only_the_definition_it_was_given_for() {
    let store = Store::open_memory().await.unwrap();
    store
        .insert_standing_grant(&grant(Some("sha256:one")))
        .await
        .unwrap();
    assert!(grant_hits(&store, Some("sha256:one")).await);
    assert!(!grant_hits(&store, Some("sha256:two")).await);
    assert!(
        !grant_hits(&store, None).await,
        "a tool without a fingerprint does not take a fingerprinted grant"
    );
    assert!(
        store
            .standing_grant_recorded("session", "ses_1", "mcp_slack_post", "#ops")
            .await
            .unwrap()
    );

    store
        .insert_standing_grant(&grant(Some("sha256:two")))
        .await
        .unwrap();
    assert!(grant_hits(&store, Some("sha256:two")).await);
    assert!(!grant_hits(&store, Some("sha256:one")).await);
    let rows = store.list_standing_grants().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].id, "sg_sha256:one",
        "the row is renewed, not duplicated"
    );
    assert_eq!(rows[0].tool_fingerprint.as_deref(), Some("sha256:two"));
}

/// A grant recorded without a fingerprint (every grant older than the
/// column, and every grant of a builtin tool) still matches a tool that has
/// none, and does not match one that has.
#[tokio::test]
async fn a_grant_without_a_fingerprint_matches_only_a_tool_without_one() {
    let store = Store::open_memory().await.unwrap();
    store.insert_standing_grant(&grant(None)).await.unwrap();
    assert!(grant_hits(&store, None).await);
    assert!(!grant_hits(&store, Some("sha256:one")).await);
    assert_eq!(store.list_standing_grants().await.unwrap().len(), 1, "kept");
    // Recording it again changes nothing, as before the column existed.
    let mut again = grant(None);
    again.id = "sg_other".to_owned();
    again.created_at = "2027-01-01T00:00:00Z".to_owned();
    store.insert_standing_grant(&again).await.unwrap();
    let rows = store.list_standing_grants().await.unwrap();
    assert_eq!((rows.len(), rows[0].created_at.as_str()), (1, TS));
}

#[tokio::test]
async fn risk_override_bindings_are_replaced_per_pattern_and_leave_with_the_rule() {
    let store = Store::open_memory().await.unwrap();
    let read = agent24_protocol::RiskClass::Read;
    let pair = |tool: &str, fp: &str| (tool.to_owned(), fp.to_owned());
    store
        .set_risk_override_with_bindings(
            "mcp_fs_*",
            read,
            "cli",
            TS,
            &[
                pair("mcp_fs_read", "sha256:a"),
                pair("mcp_fs_list", "sha256:b"),
            ],
        )
        .await
        .unwrap();
    store
        .set_risk_override_with_bindings(
            "mcp_git_*",
            read,
            "cli",
            TS,
            &[pair("mcp_git_log", "sha256:c")],
        )
        .await
        .unwrap();
    store
        .set_risk_override_with_bindings(
            "mcp_fs_*",
            read,
            "cli",
            TS,
            &[pair("mcp_fs_read", "sha256:a2")],
        )
        .await
        .unwrap();
    let listed: Vec<(String, String, String)> = store
        .list_risk_override_bindings()
        .await
        .unwrap()
        .into_iter()
        .map(|b| (b.pattern, b.tool, b.fingerprint))
        .collect();
    assert_eq!(
        listed,
        vec![
            (
                "mcp_fs_*".to_owned(),
                "mcp_fs_read".to_owned(),
                "sha256:a2".to_owned()
            ),
            (
                "mcp_git_*".to_owned(),
                "mcp_git_log".to_owned(),
                "sha256:c".to_owned()
            ),
        ]
    );
    assert!(store.delete_risk_override("mcp_fs_*").await.unwrap());
    let left = store.list_risk_override_bindings().await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].pattern, "mcp_git_*");
}

/// M1: rules and bindings are read from one snapshot. A write that lands
/// between the two reads is invisible to both, so the reader never pairs the
/// old class with the new bindings.
#[tokio::test]
async fn the_override_snapshot_never_pairs_one_writes_class_with_anothers_bindings() {
    use agent24_protocol::RiskClass;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("snapshot.db")).await.unwrap();
    let pair = |tool: &str, fp: &str| (tool.to_owned(), fp.to_owned());
    store
        .set_risk_override_with_bindings(
            "send",
            RiskClass::WriteLocal,
            "cli",
            TS,
            &[pair("send", "sha256:a")],
        )
        .await
        .unwrap();
    let summary = |(rows, bound): (
        Vec<agent24_store::RiskOverrideRow>,
        Vec<agent24_store::RiskOverrideBinding>,
    )| {
        (
            rows.into_iter()
                .map(|r| (r.pattern, r.risk_class))
                .collect::<Vec<_>>(),
            bound
                .into_iter()
                .map(|b| (b.tool, b.fingerprint))
                .collect::<Vec<_>>(),
        )
    };
    let during = agent24_store::test_hooks::risk_override_snapshot_paused(&store, async {
        store
            .set_risk_override_with_bindings(
                "send",
                RiskClass::Read,
                "api",
                "2027-01-01T00:00:00Z",
                &[pair("send", "sha256:b")],
            )
            .await
            .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(
        summary(during),
        (
            vec![("send".to_owned(), RiskClass::WriteLocal)],
            vec![pair("send", "sha256:a")]
        )
    );
    // Positive control: the write did land, and the next snapshot sees all of it.
    assert_eq!(
        summary(store.risk_override_snapshot().await.unwrap()),
        (
            vec![("send".to_owned(), RiskClass::Read)],
            vec![pair("send", "sha256:b")]
        )
    );
}

/// B1: a rule's class and its bindings commit together. When writing the
/// bindings fails, the rule keeps its old class and old bindings, so an old
/// tightening rule rewritten as a relaxation can never end up relaxing at the
/// definition it was confirmed for as a restriction.
#[tokio::test]
async fn a_failed_binding_write_leaves_the_rule_class_unchanged() {
    use agent24_protocol::RiskClass;
    let store = Store::open_memory().await.unwrap();
    let pair = |tool: &str, fp: &str| (tool.to_owned(), fp.to_owned());
    store
        .set_risk_override_with_bindings(
            "send",
            RiskClass::WriteLocal,
            "cli",
            TS,
            &[pair("send", "sha256:a")],
        )
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_bindings BEFORE INSERT ON risk_override_bindings \
         BEGIN SELECT RAISE(ABORT, 'injected binding failure'); END",
    )
    .execute(store_pool(&store))
    .await
    .unwrap();
    let err = store
        .set_risk_override_with_bindings(
            "send",
            RiskClass::Read,
            "api",
            "2027-01-01T00:00:00Z",
            &[pair("send", "sha256:a")],
        )
        .await;
    assert!(err.is_err(), "the injected failure must surface");
    let rows = store.list_risk_overrides().await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.pattern.as_str(), r.risk_class, r.source.as_str()))
            .collect::<Vec<_>>(),
        vec![("send", RiskClass::WriteLocal, "cli")]
    );
    let bound: Vec<(String, String)> = store
        .list_risk_override_bindings()
        .await
        .unwrap()
        .into_iter()
        .map(|b| (b.tool, b.fingerprint))
        .collect();
    assert_eq!(bound, vec![pair("send", "sha256:a")]);
}

#[tokio::test]
async fn an_approval_keeps_the_fingerprint_and_the_changed_mark_it_was_asked_with() {
    let store = Store::open_memory().await.unwrap();
    store.insert_run(&run("run_fp")).await.unwrap();
    let mut asked = approval("apr_fp", "run_fp");
    asked.tool_fingerprint = Some("sha256:one".to_owned());
    asked.definition_changed = true;
    store.insert_approval(&asked).await.unwrap();
    store
        .insert_approval(&approval("apr_plain", "run_fp"))
        .await
        .unwrap();
    let read = store.get_approval("apr_fp").await.unwrap().unwrap();
    assert_eq!(read.tool_fingerprint.as_deref(), Some("sha256:one"));
    assert!(read.definition_changed);
    let plain = store.get_approval("apr_plain").await.unwrap().unwrap();
    assert_eq!(plain.tool_fingerprint, None);
    assert!(!plain.definition_changed);
    // Absent from the wire unless set, so older clients see no new keys.
    let wire = serde_json::to_value(&plain).unwrap();
    assert!(wire.get("tool_fingerprint").is_none() && wire.get("definition_changed").is_none());
}
