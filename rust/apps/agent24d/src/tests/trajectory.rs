#![allow(clippy::unwrap_used)]

use super::*;
use crate::capabilities::{Operation, bridge, first_party::test_peer, unix_now};
use crate::enroll_api::EnrollAuthority;
use tower::ServiceExt;

async fn seed_runs(state: &AppState) {
    let pool = agent24_store::test_hooks::pool(&state.store);
    sqlx::raw_sql(
        r#"INSERT INTO runs (id, status, input, usage, created_at)
           SELECT id, 'running', '{"prompt":"hello","mode":"normal"}',
           '{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0,"cost_usd":0}',
           '2026-12-01T00:00:00Z' FROM (SELECT 'run_a' id UNION ALL SELECT 'run_b');
           INSERT INTO run_messages (run_id, seq, role, content, tool_calls, created_at)
           SELECT id, 0, 'user', 'hello', '[]', created_at FROM runs WHERE id = 'run_a';
           INSERT INTO tool_calls (id, run_id, tool, input, status, started_at)
           SELECT 'tc_a', id, 'exec', '{"cmd":"echo hi"}', 'running', created_at
           FROM runs WHERE id = 'run_a';
           INSERT INTO approvals (id, run_id, tool_call_id, kind, summary, payload,
                                  available_decisions, status, expires_at, created_at)
           SELECT 'apr_' || id, id, 'tc_' || substr(id, 5), 'exec', 'echo', '{}',
                  '["approve"]', 'pending', '2026-12-02T00:00:00Z', created_at FROM runs;
           INSERT INTO skill_revision (revision_id, skill_id, origin, semver, kind, content_digest, content, created_at)
           VALUES ('rev_a', 'demo', 'user', '1.0.0', 'body', 'digest', X'6869', '2026-12-01T00:00:00Z');
           INSERT INTO run_skill_pin (run_id, skill_id, body_revision_id, content_digest, providers_json)
           VALUES ('run_a', 'demo', 'rev_a', 'digest', '{}');"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

fn request(token: &str) -> Request<Body> {
    Request::builder()
        .uri("/api/v1/runs/run_a/trajectory")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

async fn assert_forbidden(router: &Router, audience: &str, token: &str) {
    let response = router.clone().oneshot(request(token)).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "{audience}");
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "forbidden");
    assert!(body.get("skill_pin").is_none());
    assert!(body.get("approvals").is_none());
}

async fn export(router: &Router, token: &str) -> serde_json::Value {
    let response = router.clone().oneshot(request(token)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn trajectory_checks_operation_and_redacts_sections_independently() {
    use Operation::{ApprovalStatusRead, RunRead, RunTrajectoryRead, SkillsRead};
    let (state, _, creative) = tests::capability_state().await;
    seed_runs(&state).await;
    let store = state.capabilities.as_ref().unwrap();
    let now = unix_now();
    let shell = state
        .first_party
        .as_ref()
        .unwrap()
        .issue(&test_peer("daemon-test"))
        .unwrap();
    let shell_auth = store.authenticate_bearer(&shell.secret, now).unwrap();
    let (bridge, _, _) = bridge::issue_wechat_bridge(store, &shell_auth, now, |_| async { Ok(()) })
        .await
        .unwrap()
        .into_bearer_parts();
    let router = build_router(state.clone());
    assert!(!Operation::creative_allowlist().contains(&RunTrajectoryRead));
    assert_forbidden(&router, "Creative", &creative).await;
    assert_forbidden(&router, "wechat-bridge", &bridge).await;

    // Narrow an enrolled shell in the test store, keeping its audience and scope.
    let limited = |id: &str, ops: &[Operation]| {
        let mut claims = shell_auth.claims.clone();
        claims.capability_id = id.to_owned();
        claims.allowed_operations = ops.iter().copied().collect();
        store.insert(claims).unwrap().into_bearer_parts().0
    };
    assert_forbidden(&router, "run.read only", &limited("read", &[RunRead])).await;
    let body = export(&router, &limited("export", &[RunTrajectoryRead])).await;
    assert_eq!(
        body["omitted"],
        serde_json::json!(["skill_pin", "approvals"])
    );
    assert_eq!(body.get("skill_pin"), Some(&serde_json::Value::Null));
    assert_eq!(body["approvals"], serde_json::json!([]));
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["tool_calls"][0]["input"]["cmd"], "echo hi");

    let body = export(&router, &limited("skill", &[RunTrajectoryRead, SkillsRead])).await;
    assert_eq!(body["omitted"], serde_json::json!(["approvals"]));
    assert_eq!(body["skill_pin"]["content"], serde_json::json!([104, 105]));
    assert_eq!(body["approvals"], serde_json::json!([]));

    let body = export(
        &router,
        &limited("approval", &[RunTrajectoryRead, ApprovalStatusRead]),
    )
    .await;
    assert_eq!(body["omitted"], serde_json::json!(["skill_pin"]));
    assert_eq!(body.get("skill_pin"), Some(&serde_json::Value::Null));
    assert_eq!(body["approvals"][0]["run_id"], "run_a");
}

#[tokio::test]
async fn trajectory_legacy_shared_token_reads_full_content() {
    let state = tests::state().await;
    seed_runs(&state).await;
    assert_complete(export(&build_router(state), "testtoken").await);
}

#[tokio::test]
async fn trajectory_enrolled_shell_and_host_read_only_this_runs_data() {
    let (state, host, _) = tests::capability_state().await;
    seed_runs(&state).await;
    sqlx::query("UPDATE approvals SET payload = 'invalid' WHERE run_id = 'run_b'")
        .execute(agent24_store::test_hooks::pool(&state.store))
        .await
        .unwrap();
    let shell = state
        .first_party
        .as_ref()
        .unwrap()
        .issue(&test_peer("daemon-test"))
        .unwrap();
    let router = build_router(state);
    assert_complete(export(&router, &shell.secret).await);
    assert_complete(export(&router, &host).await);
}

fn assert_complete(body: serde_json::Value) {
    assert_eq!(body["omitted"], serde_json::json!([]));
    assert_eq!(body["format"], "agent24.trajectory");
    assert_eq!(body["version"], 1);
    assert_eq!(body["run"]["id"], "run_a");
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["tool_calls"][0]["input"]["cmd"], "echo hi");
    assert_eq!(body["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(body["approvals"][0]["run_id"], "run_a");
    assert_eq!(body["skill_pin"]["body_revision_id"], "rev_a");
    assert_eq!(body["skill_pin"]["content"], serde_json::json!([104, 105]));
}
