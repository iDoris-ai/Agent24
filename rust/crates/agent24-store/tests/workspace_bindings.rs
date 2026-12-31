#![allow(clippy::unwrap_used, clippy::expect_used)]

use agent24_protocol::{Run, RunInput, RunMode, RunStatus, Session, Usage, WorkspaceId};
use agent24_store::{
    RunAdmission, StandingGrant, Store, WorkspaceInstant, WorkspaceLeaseId, test_hooks,
};
use sha2::{Digest, Sha256};
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{path::Path, str::FromStr};

const WS: &str = "ws_01J5M4Q2Y7N8P9R0S1T2V3W4X5";
const TS: &str = "2026-09-19T00:00:00.000Z";

async fn insert_workspace(store: &Store) {
    sqlx::query("INSERT INTO workspaces (id,kind,state,provenance_source,writeback_policy,lifecycle_owner_kind,lifecycle_owner_ref,concurrency_policy,created_at,expires_at,revision,canonical_root,root_generation,root_identity_kind,unix_device,unix_inode) VALUES (?,'orchestrator_scratch','active','test','external','orchestrator','owner','serial',?, '2026-09-20T00:00:00.000Z',1,'/tmp/ws','g1','unix',?,?)")
        .bind(WS)
        .bind(TS)
        .bind([0u8; 8].as_slice())
        .bind([1u8; 8].as_slice())
        .execute(test_hooks::pool(store))
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_allocations (allocation_id,workspace_id,root_generation,relative_name,parent_identity_kind,parent_unix_device,parent_unix_inode,root_identity_kind,root_unix_device,root_unix_inode,phase,created_at) VALUES ('wa_01J5M4Q2Y7N8P9R0S1T2V3W4X5',?,'g1','root','unix',?,?, 'unix',?,?, 'committed',?)")
        .bind(WS)
        .bind([2u8; 8].as_slice())
        .bind([3u8; 8].as_slice())
        .bind([0u8; 8].as_slice())
        .bind([1u8; 8].as_slice())
        .bind(TS)
        .execute(test_hooks::pool(store))
        .await
        .unwrap();
}

fn audit_hash(prev: &str, ts: &str, actor: &str, action: &str, detail: &str) -> String {
    let mut h = Sha256::new();
    for (i, part) in [prev, ts, actor, action, detail].iter().enumerate() {
        if i > 0 {
            h.update(b"|");
        }
        h.update(part.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn upgrade_keeps_legacy_rows_and_adds_nullable_workspace_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
        .unwrap()
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let mut migrator = Migrator::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
        .await
        .unwrap();
    migrator.migrations.to_mut().retain(|m| m.version <= 10);
    migrator.run(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions VALUES ('s','t','cli',?,?)")
        .bind(TS)
        .bind(TS)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO runs (id,session_id,status,input,usage,created_at)
         VALUES (
             'r','s','queued',
             '{"prompt":"legacy","model_override":null,"mode":"normal"}',
             '{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}',
             ?
         )"#,
    )
    .bind(TS)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO approvals (id,run_id,tool_call_id,kind,summary,payload,available_decisions,status,expires_at,created_at) VALUES ('a','r','tc','exec','x','{}','[]','pending',?,?)").bind(TS).bind(TS).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO tool_calls (id,run_id,tool,input,status,started_at) VALUES ('tc','r','x','{}','running',?)").bind(TS).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO standing_grants VALUES ('g','session','s','x','target',?)")
        .bind(TS)
        .execute(&pool)
        .await
        .unwrap();
    let detail = "{}";
    let hash = audit_hash("genesis", TS, "daemon", "legacy", detail);
    sqlx::query(
        "INSERT INTO audit_log (ts,actor,action,detail,prev_hash,hash) VALUES (?,?,?,?,?,?)",
    )
    .bind(TS)
    .bind("daemon")
    .bind("legacy")
    .bind(detail)
    .bind("genesis")
    .bind(hash)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let store = Store::open(&path).await.unwrap();
    let legacy_run = store.get_run("r").await.unwrap().unwrap();
    assert_eq!(legacy_run.workspace_id, None);
    assert_eq!(legacy_run.input.workspace_id, None);
    assert_eq!(legacy_run.input.prompt, "legacy");
    let pool = test_hooks::pool(&store);
    sqlx::query("INSERT INTO workspaces (id,kind,state,provenance_source,writeback_policy,lifecycle_owner_kind,lifecycle_owner_ref,concurrency_policy,created_at,expires_at,revision,canonical_root,root_generation,root_identity_kind,unix_device,unix_inode) VALUES (?,'orchestrator_scratch','active','test','external','orchestrator','owner','serial',?, '2026-09-20T00:00:00.000Z',1,'/tmp/ws','g1','unix',?,?)")
        .bind(WS).bind(TS).bind([0u8; 8].as_slice()).bind([1u8; 8].as_slice()).execute(pool).await.unwrap();
    for table in [
        "sessions",
        "runs",
        "approvals",
        "tool_calls",
        "standing_grants",
    ] {
        let nulls: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE workspace_id IS NULL"
        )))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(nulls, 1, "{table}");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET workspace_id = ?"
        )))
        .bind(WS)
        .execute(pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET workspace_id = 'missing'"
            )))
            .execute(pool)
            .await
            .is_err(),
            "{table}"
        );
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET workspace_id = NULL"
        )))
        .execute(pool)
        .await
        .unwrap();
    }
    for table in [
        "sessions",
        "runs",
        "approvals",
        "tool_calls",
        "standing_grants",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET workspace_id = ?"
        )))
        .bind(WS)
        .execute(pool)
        .await
        .unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE id='s'")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM standing_grants WHERE id='g'")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    store
        .insert_standing_grant(&StandingGrant {
            id: "g2".into(),
            scope_kind: "session".into(),
            scope_id: "s".into(),
            tool: "x".into(),
            target: "another-target".into(),
            created_at: TS.into(),
            tool_fingerprint: None,
        })
        .await
        .unwrap();
    store.verify_audit_chain().await.unwrap();
}

#[tokio::test]
async fn public_session_and_run_repositories_roundtrip_workspace_identity_and_legacy_nulls() {
    let store = Store::open_memory().await.unwrap();
    insert_workspace(&store).await;
    let workspace_id = WorkspaceId::parse(WS).unwrap();

    let bound_session = Session {
        id: "sess_bound".into(),
        title: "bound".into(),
        channel: "desktop".into(),
        workspace_id: Some(workspace_id.clone()),
        created_at: TS.into(),
        updated_at: TS.into(),
        archived_at: None,
    };
    let legacy_session = Session {
        id: "sess_legacy".into(),
        title: "legacy".into(),
        channel: "cli".into(),
        workspace_id: None,
        created_at: TS.into(),
        updated_at: TS.into(),
        archived_at: None,
    };
    store.insert_session(&bound_session).await.unwrap();
    store.insert_session(&legacy_session).await.unwrap();
    assert_eq!(
        store.get_session("sess_bound").await.unwrap(),
        Some(bound_session.clone())
    );
    assert!(
        store
            .list_sessions()
            .await
            .unwrap()
            .iter()
            .any(|session| session == &bound_session)
    );
    assert_eq!(
        store
            .get_session("sess_legacy")
            .await
            .unwrap()
            .unwrap()
            .workspace_id,
        None
    );

    let bound_run = Run {
        id: "run_bound".into(),
        session_id: Some(bound_session.id.clone()),
        workspace_id: Some(workspace_id.clone()),
        status: RunStatus::Queued,
        input: RunInput {
            prompt: "hello".into(),
            workspace_id: Some(workspace_id.clone()),
            model_override: None,
            mode: RunMode::Normal,
            knowledge_binding_id: None,
        },
        output: None,
        error: None,
        usage: Usage::default(),
        schedule_id: None,
        created_at: TS.into(),
        started_at: None,
        ended_at: None,
    };
    assert!(store.insert_run(&bound_run).await.is_err());
    assert!(matches!(
        store
            .insert_run_with_workspace_admission(
                &bound_run,
                Some(WorkspaceLeaseId::parse("wl_01J5M4Q2Y7N8P9R0S1T2V3W4X6").unwrap()),
                &WorkspaceInstant::parse(TS).unwrap(),
            )
            .await
            .unwrap(),
        RunAdmission::Admitted { lease_id: Some(_) }
    ));
    assert_eq!(
        store.get_run("run_bound").await.unwrap(),
        Some(bound_run.clone())
    );
    assert!(
        store
            .list_runs(None)
            .await
            .unwrap()
            .iter()
            .any(|run| run == &bound_run)
    );

    let mut mismatched = bound_run.clone();
    mismatched.id = "run_mismatch".into();
    mismatched.input.workspace_id = None;
    assert!(matches!(
        store.insert_run(&mismatched).await,
        Err(agent24_store::StoreError::Conflict(_))
    ));

    let tampered_input = serde_json::to_string(&RunInput {
        prompt: "tampered".into(),
        workspace_id: None,
        model_override: None,
        mode: RunMode::Normal,
        knowledge_binding_id: None,
    })
    .unwrap();
    sqlx::query("UPDATE runs SET input = ? WHERE id = 'run_bound'")
        .bind(tampered_input)
        .execute(test_hooks::pool(&store))
        .await
        .unwrap();
    assert!(matches!(
        store.get_run("run_bound").await,
        Err(agent24_store::StoreError::Conflict(_))
    ));

    let missing = WorkspaceId::parse("ws_01J5M4Q2Y7N8P9R0S1T2V3W4X6").unwrap();
    let missing_session = Session {
        id: "sess_missing".into(),
        title: "missing".into(),
        channel: "desktop".into(),
        workspace_id: Some(missing),
        created_at: TS.into(),
        updated_at: TS.into(),
        archived_at: None,
    };
    assert!(store.insert_session(&missing_session).await.is_err());
}
