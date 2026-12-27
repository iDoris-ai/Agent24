#![allow(clippy::unwrap_used)]

use super::*;
use tower::ServiceExt;

#[tokio::test]
async fn trajectory_has_messages_tool_calls_approvals_and_skill_pin() {
    let state = tests::state().await;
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
    let request = Request::builder()
        .uri("/api/v1/runs/run_a/trajectory")
        .header(header::AUTHORIZATION, "Bearer testtoken")
        .body(Body::empty())
        .unwrap();
    let response = build_router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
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
