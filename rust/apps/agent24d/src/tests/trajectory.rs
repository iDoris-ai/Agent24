#![allow(clippy::unwrap_used)]

use super::*;
use crate::capabilities::{Authorization, Operation, bridge, first_party::test_peer, unix_now};
use crate::enroll_api::{BridgeRole, EnrollAuthority, IssuedToken};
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

fn enrolled_shell(state: &AppState) -> Authorization {
    let store = state.capabilities.as_ref().unwrap();
    let shell = state
        .first_party
        .as_ref()
        .unwrap()
        .issue(&test_peer("daemon-test"))
        .unwrap();
    store
        .authenticate_bearer(&shell.secret, unix_now())
        .unwrap()
}

fn issue_bridge(state: &AppState, role: BridgeRole) -> IssuedToken {
    let mut peer = test_peer("daemon-test");
    peer.bridge = Some(role);
    state.first_party.as_ref().unwrap().issue(&peer).unwrap()
}

async fn check_bridge_trajectory(role: BridgeRole) {
    use Operation::*;
    let (state, _, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let token = issue_bridge(&state, role);
    let store = state.capabilities.as_ref().unwrap();
    let claims = store.claims_by_id(&token.token_id).unwrap();
    let expected: std::collections::BTreeSet<_> = match role {
        BridgeRole::Acp => [SessionCreate, RunCreate, EventsRead, RunRead, RunCancel].into(),
        BridgeRole::Mcp => [ConfigRead, RunCreate, RunRead, RunCancel].into(),
    };
    assert_eq!(claims.allowed_operations, expected);
    assert_forbidden(&build_router(state), "bridge", &token.secret).await;
}

#[tokio::test]
async fn an_acp_bridge_cannot_read_a_trajectory() {
    check_bridge_trajectory(BridgeRole::Acp).await;
}

#[tokio::test]
async fn an_mcp_bridge_cannot_read_a_trajectory() {
    check_bridge_trajectory(BridgeRole::Mcp).await;
}

async fn append_message(router: &Router, token: &str) -> StatusCode {
    let req = Request::post("/api/v1/sessions/chat_x/messages")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"role":"user","content":"hello"}"#))
        .unwrap();
    router.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn desktop_messages_require_append_and_read() {
    use Operation::{SessionAppend, SessionRead};
    let (state, _, _) = tests::capability_state().await;
    let limited = limited_tokens(&state, enrolled_shell(&state));
    let router = build_router(state.clone());
    let mut admitted = Vec::new();
    for op in [SessionAppend, SessionRead] {
        let token = limited(&format!("only-{op:?}"), &[op]);
        if append_message(&router, &token).await != StatusCode::FORBIDDEN {
            admitted.push(op);
        }
    }
    assert_eq!(admitted, Vec::<Operation>::new());
    let token = limited("complete", &[SessionAppend, SessionRead]);
    assert_eq!(append_message(&router, &token).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn desktop_messages_exclude_bridges() {
    let (state, _, _) = tests::capability_state().await;
    let router = build_router(state.clone());
    for role in [BridgeRole::Acp, BridgeRole::Mcp] {
        let token = issue_bridge(&state, role);
        let claims = state
            .capabilities
            .as_ref()
            .unwrap()
            .claims_by_id(&token.token_id)
            .unwrap();
        assert!(
            !claims
                .allowed_operations
                .contains(&Operation::SessionAppend)
        );
        assert_eq!(
            append_message(&router, &token.secret).await,
            StatusCode::FORBIDDEN
        );
    }
}

async fn delete_session(router: &Router, token: &str) -> StatusCode {
    let request = Request::delete("/api/v1/sessions/chat_x")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn session_delete_requires_delete_and_each_read() {
    use Operation::{RunRead, ScheduleRead, SessionDelete, SessionRead};
    let mut state = tests::state_with_session_memory().await;
    state.enable_capability_auth(crate::capabilities::CapabilityStore::new("daemon-test"));
    let limited = limited_tokens(&state, enrolled_shell(&state));
    let router = build_router(state.clone());
    let required = [SessionDelete, SessionRead, RunRead, ScheduleRead];
    for missing in required {
        let ops: Vec<_> = required.into_iter().filter(|op| *op != missing).collect();
        let token = limited(&format!("without-{missing:?}"), &ops);
        assert_eq!(
            delete_session(&router, &token).await,
            StatusCode::FORBIDDEN,
            "{missing:?}"
        );
    }
    let token = limited("complete", &required);
    assert_eq!(delete_session(&router, &token).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn session_delete_excludes_both_bridges() {
    let (state, _, _) = tests::capability_state().await;
    let router = build_router(state.clone());
    for role in [BridgeRole::Acp, BridgeRole::Mcp] {
        let token = issue_bridge(&state, role);
        let claims = state
            .capabilities
            .as_ref()
            .unwrap()
            .claims_by_id(&token.token_id)
            .unwrap();
        assert!(
            !claims
                .allowed_operations
                .contains(&Operation::SessionDelete),
            "{role:?}"
        );
        assert_eq!(
            delete_session(&router, &token.secret).await,
            StatusCode::FORBIDDEN
        );
    }
}

async fn session_exists(router: &Router, token: &str, id: &str) -> StatusCode {
    let request = Request::get(format!("/api/v1/sessions/{id}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(request).await.unwrap().status()
}

/// 架构 v2.0 §10-1：删除会话不提权（桌面令牌直接成功），但对外接口
/// （ACP/MCP 桥）、模块（组件运行时）令牌一律 403，会话仍在。
#[tokio::test]
async fn session_delete_is_everyday_for_host_and_denied_to_bridges_and_modules() {
    let mut state = tests::state_with_session_memory().await;
    state.enable_capability_auth(crate::capabilities::CapabilityStore::new("daemon-test"));
    state.dev_wechat_events = true;
    let store = state.capabilities.as_ref().unwrap();
    let shell_auth = enrolled_shell(&state);
    let (component, _, _) =
        bridge::issue_wechat_bridge(store, &shell_auth, unix_now(), |_| async { Ok(()) })
            .await
            .unwrap()
            .into_bearer_parts();
    let router = build_router(state.clone());
    let shell = state
        .first_party
        .as_ref()
        .unwrap()
        .issue(&test_peer("daemon-test"))
        .unwrap();
    let create = |token: &str| {
        Request::post("/api/v1/sessions")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    let created = router.clone().oneshot(create(&shell.secret)).await.unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(created.into_body(), 65536)
        .await
        .unwrap();
    let id = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/api/v1/sessions/{id}");
    let delete = |token: &str| {
        Request::delete(&path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let denied = vec![
        (
            "acp",
            issue_bridge(&state, BridgeRole::Acp).secret.to_string(),
        ),
        (
            "mcp",
            issue_bridge(&state, BridgeRole::Mcp).secret.to_string(),
        ),
        ("component", component.to_string()),
    ];
    for (who, token) in &denied {
        let status = router
            .clone()
            .oneshot(delete(token))
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}");
        assert_eq!(
            session_exists(&router, &shell.secret, &id).await,
            StatusCode::OK,
            "{who}"
        );
    }
    // 对照：同一个组件令牌对它被允许的请求不是 403，说明上面的 403 不是笼统拒绝。
    let ingest = Request::post("/api/v1/inbound/events")
        .header(header::AUTHORIZATION, format!("Bearer {component}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"id": "wechat:1", "actor": "nobody", "at": "2026-12-28T00:00:00Z", "text": "hi"})
                .to_string(),
        ))
        .unwrap();
    let ingest_status = router.clone().oneshot(ingest).await.unwrap().status();
    assert!(
        ingest_status.is_success(),
        "component ingest: {ingest_status}"
    );
    let status = router
        .clone()
        .oneshot(delete(&shell.secret))
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT, "shell");
    assert_eq!(
        session_exists(&router, &shell.secret, &id).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_bridge_cannot_read_raw_runs_only_the_peer_view() {
    let (state, _, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    for role in [BridgeRole::Acp, BridgeRole::Mcp] {
        let token = issue_bridge(&state, role);
        for (method, path, allowed) in [
            ("GET", "/api/v1/runs/run_a", false),
            ("GET", "/api/v1/runs", false),
            ("GET", "/api/v1/peer/runs/run_a", true),
            ("GET", "/api/v1/peer/runs", role == BridgeRole::Mcp),
            ("GET", "/api/v1/tools", role == BridgeRole::Mcp),
            ("GET", "/api/v1/module-consents", false),
            ("PATCH", "/api/v1/sessions/s", false),
        ] {
            let bearer = format!("Bearer {}", token.secret.as_str());
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, bearer)
                .body(Body::empty())
                .unwrap();
            let status = router.clone().oneshot(req).await.unwrap().status();
            let expected = if path == "/api/v1/peer/runs/run_a" {
                // Seeded by the host, so neither bridge may discover it.
                StatusCode::NOT_FOUND
            } else if allowed {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(status, expected, "{role:?} {method} {path}");
        }
    }
}

// Narrow an enrolled shell in the test store, keeping its audience and scope.
fn limited_tokens(
    state: &AppState,
    auth: Authorization,
) -> impl Fn(&str, &[Operation]) -> String + '_ {
    let store = state.capabilities.as_ref().unwrap();
    move |id, ops| {
        let mut claims = auth.claims.clone();
        claims.capability_id = id.to_owned();
        claims.allowed_operations = ops.iter().copied().collect();
        store.insert(claims).unwrap().into_bearer_parts().0
    }
}

#[tokio::test]
async fn trajectory_checks_operation_and_redacts_sections_independently() {
    use Operation::{ApprovalStatusRead, RunRead, RunTrajectoryRead, SkillsRead};
    let (state, _, creative) = tests::capability_state().await;
    seed_runs(&state).await;
    let store = state.capabilities.as_ref().unwrap();
    let shell_auth = enrolled_shell(&state);
    let (bridge, _, _) =
        bridge::issue_wechat_bridge(store, &shell_auth, unix_now(), |_| async { Ok(()) })
            .await
            .unwrap()
            .into_bearer_parts();
    let router = build_router(state.clone());
    assert!(!Operation::creative_allowlist().contains(&RunTrajectoryRead));
    assert_forbidden(&router, "Creative", &creative).await;
    assert_forbidden(&router, "wechat-bridge", &bridge).await;

    let limited = limited_tokens(&state, shell_auth);
    assert_forbidden(&router, "run.read only", &limited("read", &[RunRead])).await;
    let body = export(&router, &limited("export", &[RunTrajectoryRead])).await;
    assert_eq!(
        body["omitted"],
        serde_json::json!(["skill_pin", "approvals", "outcome"])
    );
    assert_eq!(body.get("skill_pin"), Some(&serde_json::Value::Null));
    assert_eq!(body["approvals"], serde_json::json!([]));
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["tool_calls"][0]["input"]["cmd"], "echo hi");

    let body = export(&router, &limited("skill", &[RunTrajectoryRead, SkillsRead])).await;
    assert_eq!(body["omitted"], serde_json::json!(["approvals", "outcome"]));
    assert_eq!(body["skill_pin"]["content"], serde_json::json!([104, 105]));
    assert_eq!(body["approvals"], serde_json::json!([]));

    let body = export(
        &router,
        &limited("approval", &[RunTrajectoryRead, ApprovalStatusRead]),
    )
    .await;
    assert_eq!(body["omitted"], serde_json::json!(["skill_pin", "outcome"]));
    assert_eq!(body.get("skill_pin"), Some(&serde_json::Value::Null));
    assert_eq!(body["approvals"][0]["run_id"], "run_a");
}

#[tokio::test]
async fn trajectory_requires_skills_read_for_pinned_snapshot_text() {
    use Operation::{RunTrajectoryRead, SkillsRead};
    use agent24_store::{
        MessageOrigin, OriginatedRunMessage, PendingRunMessage, SnapshotRunMessage, SourceRef,
    };

    let (state, _, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let pinned = state
        .store
        .get_run_skill_pin("run_a")
        .await
        .unwrap()
        .unwrap();
    let pin = pinned.pin;
    let body = std::str::from_utf8(&pinned.content).unwrap();
    let segment = agent24_skill::render_skill_segment(
        body,
        agent24_skill::SkillOrigin::User,
        &pin.content_digest,
    );
    let system = |content: &str| PendingRunMessage {
        role: "system".into(),
        content: Some(content.into()),
        tool_calls: serde_json::json!([]),
        tool_call_id: None,
    };
    let snapshot = [
        SnapshotRunMessage::PauseNotice(system("pause notice")),
        SnapshotRunMessage::Originated(OriginatedRunMessage {
            message: system(&segment),
            origin: MessageOrigin::SkillText,
        }),
    ];
    let now = "2026-12-01T00:00:00Z";
    let tag = SourceRef::skill_text(&pin.skill_id, pin.origin, &pin.content_digest, now);
    state
        .store
        .append_snapshot_run_messages_tagged("run_a", &snapshot, &[(2, &tag)], now)
        .await
        .unwrap();

    let limited = limited_tokens(&state, enrolled_shell(&state));
    let router = build_router(state.clone());
    let restricted = export(&router, &limited("export", &[RunTrajectoryRead])).await;
    let messages = &restricted["messages"];
    assert!(!messages.to_string().contains(body));
    assert_eq!(messages[1]["content"], "pause notice");
    assert_eq!(messages[2]["seq"], 2);
    assert_eq!(messages[2]["content"], "[skill_text omitted]");
    assert_eq!(
        restricted["omitted"],
        serde_json::json!(["skill_pin", "skill_text", "approvals", "outcome"])
    );

    let allowed = export(&router, &limited("skill", &[RunTrajectoryRead, SkillsRead])).await;
    assert_eq!(allowed["messages"][2]["content"], segment);
    assert_eq!(
        allowed["omitted"],
        serde_json::json!(["approvals", "outcome"])
    );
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

async fn outcome(
    router: &Router,
    token: &str,
    method: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method(method)
        .uri("/api/v1/runs/run_a/outcome")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

const ADOPTED: &str = r#"{"verdict":"adopted","note":"keep"}"#;

#[tokio::test]
async fn outcome_put_then_get() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    let (status, empty) = outcome(&router, "testtoken", "GET", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty.get("verdict"), Some(&serde_json::Value::Null));
    assert_eq!(empty.get("delivery"), Some(&serde_json::Value::Null));
    let (status, written) = outcome(&router, "testtoken", "PUT", ADOPTED).await;
    assert_eq!(status, StatusCode::OK);
    let (status, label) = outcome(&router, "testtoken", "GET", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(label, written);
    assert_eq!(label["run_id"], "run_a");
    assert_eq!(label["verdict"], "adopted");
    assert_eq!(label["verdict_source"], "human");
    assert_eq!(label["note"], "keep");
    assert_eq!(label.get("delivery"), Some(&serde_json::Value::Null));
}

#[tokio::test]
async fn outcome_get_put_and_export_preserve_the_delivery_receipt() {
    let (state, host, _) = tests::capability_state().await;
    seed_runs(&state).await;
    state
        .store
        .record_delivery(
            "run_a",
            &agent24_protocol::OutcomeDelivery {
                tool_call_id: "tc_a".to_owned(),
                completed_at: "2026-12-27T01:00:00Z".to_owned(),
            },
        )
        .await
        .unwrap();
    let writer =
        limited_tokens(&state, enrolled_shell(&state))("writer", &[Operation::RunOutcomeWrite]);
    let router = build_router(state);
    let (status, label) = outcome(&router, &host, "GET", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        label["delivery"],
        serde_json::json!({"tool_call_id": "tc_a", "completed_at": "2026-12-27T01:00:00Z"})
    );
    let (status, limited) = outcome(&router, &writer, "PUT", ADOPTED).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(limited.get("delivery"), Some(&serde_json::Value::Null));
    let (status, written) = outcome(&router, &host, "PUT", ADOPTED).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(written["delivery"], label["delivery"]);
    assert_eq!(export(&router, &host).await["outcome"], written);
}

#[tokio::test]
async fn outcome_change_is_audited() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    for body in [ADOPTED, r#"{"verdict":"returned"}"#] {
        assert_eq!(
            outcome(&router, "testtoken", "PUT", body).await.0,
            StatusCode::OK
        );
    }
    let rows = state.store.list_audit().await.unwrap();
    let changes: Vec<_> = rows
        .iter()
        .filter(|r| r.action == "run.outcome.write")
        .collect();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].detail["verdict"], "adopted");
    assert_eq!(changes[1].detail["verdict"], "returned");
    assert_eq!(changes[1].detail["run_id"], "run_a");
    assert_eq!(changes[0].actor, "legacy_single_token");
    assert_eq!(changes[1].actor, "legacy_single_token");
}

#[tokio::test]
async fn outcome_audit_identifies_the_writing_capability() {
    let (state, host, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let host_auth = state
        .capabilities
        .as_ref()
        .unwrap()
        .authenticate_bearer(&host, unix_now())
        .unwrap();
    let shell =
        limited_tokens(&state, enrolled_shell(&state))("writer", &[Operation::RunOutcomeWrite]);
    let router = build_router(state.clone());
    for token in [&host, &shell] {
        assert_eq!(
            outcome(&router, token, "PUT", ADOPTED).await.0,
            StatusCode::OK
        );
    }
    let actors: Vec<_> = state
        .store
        .list_audit()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "run.outcome.write")
        .map(|r| r.actor)
        .collect();
    assert_eq!(
        actors,
        [
            format!("product_host:{}", host_auth.claims.capability_id),
            "first_party_shell:writer".to_owned()
        ]
    );
}

#[tokio::test]
async fn outcome_audit_records_previous_verdict() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    for body in [ADOPTED, r#"{"verdict":"returned"}"#] {
        assert_eq!(
            outcome(&router, "testtoken", "PUT", body).await.0,
            StatusCode::OK
        );
    }
    let rows = state.store.list_audit().await.unwrap();
    let changes: Vec<_> = rows
        .iter()
        .filter(|r| r.action == "run.outcome.write")
        .collect();
    assert_eq!(changes[1].detail["previous_verdict"], "adopted");
    assert_eq!(
        changes[0].detail.get("previous_verdict"),
        Some(&serde_json::Value::Null)
    );
}

#[tokio::test]
async fn outcome_rolls_back_when_audit_fails() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    let (status, before) = outcome(&router, "testtoken", "PUT", ADOPTED).await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "CREATE TRIGGER reject_outcome_audit BEFORE INSERT ON audit_log
                 WHEN NEW.action = 'run.outcome.write'
                 BEGIN SELECT RAISE(ABORT, 'audit failed'); END",
    )
    .execute(agent24_store::test_hooks::pool(&state.store))
    .await
    .unwrap();
    let (status, _) = outcome(&router, "testtoken", "PUT", r#"{"verdict":"returned"}"#).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(outcome(&router, "testtoken", "GET", "").await.1, before);
    let rows = state.store.list_audit().await.unwrap();
    assert_eq!(
        rows.iter()
            .filter(|r| r.action == "run.outcome.write")
            .count(),
        1
    );
}

#[tokio::test]
async fn outcome_limits_note_by_unicode_characters() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    let body = |n| serde_json::json!({"verdict": "adopted", "note": "好".repeat(n)}).to_string();
    let (status, before) = outcome(&router, "testtoken", "PUT", &body(1024)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = outcome(&router, "testtoken", "PUT", &body(1025)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(outcome(&router, "testtoken", "GET", "").await.1, before);
}

#[tokio::test]
async fn outcome_rejects_forged_source() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    let forged = r#"{"verdict":"modified","verdict_source":"implicit"}"#;
    assert_eq!(
        outcome(&router, "testtoken", "PUT", forged).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state.store.get_run_outcome("run_a").await.unwrap(), None);
}

#[tokio::test]
async fn outcome_rejects_invalid_verdict() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    let bad = r#"{"verdict":"invalid"}"#;
    let (status, _) = outcome(&router, "testtoken", "PUT", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn outcome_limits_request_body() {
    let state = tests::state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    let large = format!(
        "{ADOPTED}{}",
        " ".repeat(agent24_domain::http::MAX_BODY_BYTES)
    );
    let (status, _) = outcome(&router, "testtoken", "PUT", &large).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn outcome_requires_existing_run() {
    let router = build_router(tests::state().await);
    for (method, body) in [("GET", ""), ("PUT", ADOPTED)] {
        let (status, _) = outcome(&router, "testtoken", method, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn outcome_requires_run_read() {
    let (state, _, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let limited = limited_tokens(&state, enrolled_shell(&state));
    let token = limited("export", &[Operation::RunTrajectoryRead]);
    let router = build_router(state.clone());
    assert_eq!(
        outcome(&router, &token, "GET", "").await.0,
        StatusCode::FORBIDDEN
    );
    let reader = limited("reader", &[Operation::RunRead]);
    assert_eq!(outcome(&router, &reader, "GET", "").await.0, StatusCode::OK);
}

#[tokio::test]
async fn outcome_requires_dedicated_write() {
    let (state, _, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let limited = limited_tokens(&state, enrolled_shell(&state));
    let token = limited("reader", &[Operation::RunRead, Operation::RunCancel]);
    let router = build_router(state.clone());
    assert_eq!(
        outcome(&router, &token, "PUT", ADOPTED).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(state.store.get_run_outcome("run_a").await.unwrap(), None);
}

#[tokio::test]
async fn trajectory_carries_outcome() {
    let (state, host, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let router = build_router(state.clone());
    let (status, label) = outcome(&router, &host, "PUT", ADOPTED).await;
    assert_eq!(status, StatusCode::OK);
    let limited = limited_tokens(&state, enrolled_shell(&state));
    let reader = limited(
        "reader",
        &[Operation::RunTrajectoryRead, Operation::RunRead],
    );
    assert_eq!(export(&router, &reader).await["outcome"], label);
    let hidden = export(&router, &limited("export", &[Operation::RunTrajectoryRead])).await;
    assert_eq!(hidden.get("outcome"), Some(&serde_json::Value::Null));
    assert!(
        hidden["omitted"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("outcome"))
    );
}

const CONSENT: &str = "/api/v1/skills/demo/trajectory-consent";
const REDACTED: &str = "/api/v1/runs/run_a/trajectory?redacted=true";

async fn call(
    router: &Router,
    token: &str,
    method: &str,
    path: &str,
    expected: StatusCode,
) -> serde_json::Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), expected, "{method} {path}");
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn redacted_export_is_refused_without_consent() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    assert_eq!(
        export(&router, &token).await["messages"][0]["content"],
        "hello"
    );
    for path in [REDACTED, "/api/v1/runs/run_b/trajectory?redacted=true"] {
        call(&router, &token, "GET", path, StatusCode::FORBIDDEN).await;
    }
}

#[tokio::test]
async fn consent_only_covers_the_pinned_skill() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    sqlx::query(
        "INSERT INTO skill_revision (revision_id, skill_id, origin, semver, kind, content_digest, content, created_at) \
         SELECT 'rev_b', 'other', origin, semver, kind, content_digest, content, created_at FROM skill_revision",
    )
    .execute(agent24_store::test_hooks::pool(&state.store))
    .await
    .unwrap();
    let router = build_router(state);
    let other = "/api/v1/skills/other/trajectory-consent";
    call(&router, &token, "PUT", other, StatusCode::OK).await;
    call(&router, &token, "GET", REDACTED, StatusCode::FORBIDDEN).await;
}

#[tokio::test]
async fn redacted_export_contains_no_corpus_secret() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    // Synthetic credential from agent24-redact/tests/shared_corpus.json.
    let probe = "sk-aaaaaaaaaaaaaaaa";
    sqlx::raw_sql(
        r#"UPDATE runs SET input = '{"prompt":"sk-aaaaaaaaaaaaaaaa","mode":"normal"}';
           UPDATE run_messages SET content = 'use sk-aaaaaaaaaaaaaaaa now',
             tool_calls = '[{"function":{"arguments":"sk-aaaaaaaaaaaaaaaa"}}]';
           UPDATE tool_calls SET input = '{"nested":["sk-aaaaaaaaaaaaaaaa",13800138000],"password":"hunter2"}',
             output_summary = 'sk-aaaaaaaaaaaaaaaa';
           UPDATE approvals SET summary = 'sk-aaaaaaaaaaaaaaaa';
           UPDATE skill_revision SET content = CAST('sk-aaaaaaaaaaaaaaaa' AS BLOB);"#,
    )
    .execute(agent24_store::test_hooks::pool(&state.store))
    .await
    .unwrap();
    let router = build_router(state);
    call(&router, &token, "PUT", CONSENT, StatusCode::OK).await;
    let body = call(&router, &token, "GET", REDACTED, StatusCode::OK).await;
    assert_eq!(body["redacted"], true);
    assert_eq!(body["messages"][0]["content"], "use 〔已脱敏·凭据〕 now");
    let pin: Vec<u8> = serde_json::from_value(body["skill_pin"]["content"].clone()).unwrap();
    assert_eq!(pin, "〔已脱敏·凭据〕".as_bytes());
    assert!(!body.to_string().contains(probe));
    assert!(!body.to_string().contains("hunter2"));
    assert!(!body.to_string().contains("13800138000"));
    assert!(export(&router, &token).await.to_string().contains(probe));
}

#[tokio::test]
async fn redacted_export_masks_json_arguments() {
    use serde_json::json;
    const MASK: &str = "〔已脱敏·凭据〕";
    let cases = [
        (
            r#"{"token": ["a1", "hunter4hunter4"]}"#,
            json!({"token": [MASK, MASK]}),
        ),
        (
            r#"{"num_secret": {"pin": 987654321}}"#,
            json!({"num_secret": {"pin": MASK}}),
        ),
        (
            r#"{"secret": {"value": "hunter4hunter4"}}"#,
            json!({"secret": {"value": MASK}}),
        ),
        (
            r#"{"token":["a1","hunter4hunter4"]}"#,
            json!({"token": [MASK, MASK]}),
        ),
        (
            r#"{"password": "hunter4hunter4"}"#,
            json!({"password": MASK}),
        ),
    ];
    let calls: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(i, (args, _))| json!({"id": format!("tc_{i}"), "name": "demo", "arguments": args}))
        .collect();
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    sqlx::query("UPDATE run_messages SET role = 'assistant', tool_calls = ?")
        .bind(json!(calls).to_string())
        .execute(agent24_store::test_hooks::pool(&state.store))
        .await
        .unwrap();
    let router = build_router(state);
    call(&router, &token, "PUT", CONSENT, StatusCode::OK).await;
    let body = call(&router, &token, "GET", REDACTED, StatusCode::OK).await;
    assert!(!body.to_string().contains("hunter4hunter4"));
    assert!(!body.to_string().contains("987654321"));
    for (i, (_, expected)) in cases.into_iter().enumerate() {
        let args = body["messages"][0]["tool_calls"][i]["arguments"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(args).unwrap(),
            expected
        );
    }
    assert_eq!(
        export(&router, &token).await["messages"][0]["tool_calls"],
        json!(calls)
    );
}

#[tokio::test]
async fn redacted_export_masks_json_in_tool_results_and_copies() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    sqlx::raw_sql(
        r#"UPDATE run_messages SET role = 'tool', tool_call_id = 'tc_a',
             content = '{"token": ["a1", "hunter4hunter4"], "count": 42}';
           UPDATE tool_calls SET output_summary = (SELECT content FROM run_messages);
           UPDATE runs SET input = json_object('prompt', (SELECT content FROM run_messages)),
             output = json_object('text', (SELECT content FROM run_messages));
           UPDATE skill_revision SET content = CAST((SELECT content FROM run_messages) AS BLOB);"#,
    )
    .execute(agent24_store::test_hooks::pool(&state.store))
    .await
    .unwrap();
    let router = build_router(state);
    call(&router, &token, "PUT", CONSENT, StatusCode::OK).await;
    let body = call(&router, &token, "GET", REDACTED, StatusCode::OK).await;
    let pin: Vec<u8> = serde_json::from_value(body["skill_pin"]["content"].clone()).unwrap();
    for text in [
        &body["messages"][0]["content"],
        &body["tool_calls"][0]["output_summary"],
        &body["run"]["input"]["prompt"],
        &body["run"]["output"]["text"],
        &serde_json::Value::String(String::from_utf8(pin).unwrap()),
    ] {
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(text.as_str().unwrap()).unwrap(),
            serde_json::json!({"token": ["〔已脱敏·凭据〕", "〔已脱敏·凭据〕"], "count": 42})
        );
    }
}

#[tokio::test]
async fn redaction_failure_never_returns_the_local_view() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    sqlx::query("UPDATE run_messages SET content = ?")
        .bind("x".repeat(agent24_redact::MAX_REDACT_INPUT + 1))
        .execute(agent24_store::test_hooks::pool(&state.store))
        .await
        .unwrap();
    let router = build_router(state);
    call(&router, &token, "PUT", CONSENT, StatusCode::OK).await;
    let body = call(
        &router,
        &token,
        "GET",
        REDACTED,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(body["error"]["code"], "redaction_failed");
    assert!(body.get("messages").is_none());
}

// The shell's own grant (elevation and audit) is covered in first_party_http.
#[tokio::test]
async fn consent_can_be_revoked() {
    let (state, token, _) = tests::capability_state().await;
    seed_runs(&state).await;
    let router = build_router(state);
    let token = &token;
    let info = call(&router, token, "GET", CONSENT, StatusCode::OK).await;
    assert_eq!(info["granted"], false);
    let grant = call(&router, token, "PUT", CONSENT, StatusCode::OK).await;
    assert!(grant["granted_at"].is_string());
    for key in ["purpose", "risk"] {
        assert!(info[key].is_string());
        assert_eq!(info[key], grant[key]);
    }
    call(&router, token, "GET", REDACTED, StatusCode::OK).await;
    call(&router, token, "DELETE", CONSENT, StatusCode::OK).await;
    assert_eq!(
        call(&router, token, "GET", CONSENT, StatusCode::OK).await["granted"],
        false
    );
    call(&router, token, "GET", REDACTED, StatusCode::FORBIDDEN).await;
}
