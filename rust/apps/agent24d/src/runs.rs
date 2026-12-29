//! v1 runs + sessions endpoints (C2).

use agent24_agent::{AgentError, SkillAdmissionError};
use agent24_core::util::{now_iso8601, ulid};
use agent24_protocol::{Run, RunCreate, RunStatus, Session, SessionCreate, SessionPatch};
use agent24_store::{
    RunAdmissionDenial, RunOutcome, RunVerdict, SourceKind, StoreError, VerdictSource,
    WorkspaceStoreError,
};
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State, rejection::QueryRejection};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::routes::read_body_or_response;

use crate::capabilities::Authorization;
use crate::knowledge_tools::{RunKnowledge, run_knowledge_with};
use crate::server::{AppState, error_response};

fn map_agent_error(err: AgentError) -> Response {
    match err {
        AgentError::SessionNotFound(id) => {
            error_response(StatusCode::NOT_FOUND, "not_found", &format!("session {id}"))
        }
        AgentError::Store(err) => map_store_error(err),
        AgentError::Skill(err) => map_skill_error(&err),
        AgentError::Workspace(err) => map_workspace_error(err),
        AgentError::WorkspaceAdmission(denial) => map_workspace_admission_denial(denial),
        AgentError::WorkspaceService(_) | AgentError::WorkspaceServiceUnavailable => {
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "workspace_unavailable",
                "workspace authority unavailable",
            )
        }
    }
}

fn map_skill_error(err: &SkillAdmissionError) -> Response {
    let (status, message) = skill_error_details(err);
    error_response(status, err.code(), &message)
}

pub(crate) fn skill_error_details(err: &SkillAdmissionError) -> (StatusCode, String) {
    match err {
        SkillAdmissionError::NotAdmitted { reason } => {
            (StatusCode::BAD_REQUEST, (*reason).to_owned())
        }
        SkillAdmissionError::NotActive => (
            StatusCode::CONFLICT,
            "技能没有激活，不能用于运行".to_owned(),
        ),
        SkillAdmissionError::CapabilityMissing {
            capability,
            name_zh,
            registered_provider,
        } => {
            let name = name_zh.unwrap_or(capability.as_str());
            let provider = registered_provider
                .as_deref()
                .map(|p| format!("，提供者是 {p}"))
                .unwrap_or_default();
            (
                StatusCode::CONFLICT,
                format!("技能需要的能力 {capability}（{name}）当前没有可用的提供者{provider}"),
            )
        }
        SkillAdmissionError::ProviderAmbiguous {
            capability,
            components,
        } => (
            StatusCode::CONFLICT,
            format!(
                "能力 {capability} 有多个提供者（{}），v1 不自动挑选",
                components.join("、")
            ),
        ),
        SkillAdmissionError::Corrupt { detail } => {
            tracing::error!("skill admission: {detail}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "skill state is unreadable".to_owned(),
            )
        }
    }
}

fn map_workspace_admission_denial(denial: RunAdmissionDenial) -> Response {
    match denial {
        RunAdmissionDenial::SessionNotFound | RunAdmissionDenial::WorkspaceNotFound => {
            error_response(
                StatusCode::NOT_FOUND,
                "not_found",
                "workspace admission target not found",
            )
        }
        RunAdmissionDenial::WorkspaceUnavailable => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace_unavailable",
            "workspace unavailable",
        ),
        RunAdmissionDenial::BindingConflict
        | RunAdmissionDenial::WorkspaceExpired
        | RunAdmissionDenial::WorkspaceReleased
        | RunAdmissionDenial::WorkspaceBusy => error_response(
            StatusCode::CONFLICT,
            "conflict",
            "workspace run admission denied",
        ),
    }
}

fn map_workspace_error(err: WorkspaceStoreError) -> Response {
    match err {
        WorkspaceStoreError::NotFound => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "workspace state not found",
        ),
        WorkspaceStoreError::InvalidValue { .. } => error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invalid workspace value",
        ),
        WorkspaceStoreError::Conflict(_) => {
            error_response(StatusCode::CONFLICT, "conflict", "workspace conflict")
        }
        WorkspaceStoreError::CorruptRow { .. } | WorkspaceStoreError::Database => {
            tracing::error!("workspace store error: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "workspace storage error",
            )
        }
    }
}

pub(crate) fn map_store_error(err: StoreError) -> Response {
    match err {
        StoreError::NotFound(what) => error_response(StatusCode::NOT_FOUND, "not_found", &what),
        StoreError::Conflict(what) => error_response(StatusCode::CONFLICT, "conflict", &what),
        StoreError::Transition(err) => {
            error_response(StatusCode::CONFLICT, "conflict", &err.to_string())
        }
        StoreError::SkillPointerConflict => error_response(
            StatusCode::CONFLICT,
            "skill_pointer_conflict",
            "技能指针刚被改动，请重试",
        ),
        other => {
            tracing::error!("store error: {other}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "storage error",
            )
        }
    }
}

// ── sessions ─────────────────────────────────────────────────────────────────

pub async fn create_session(State(state): State<AppState>, req: Request<Body>) -> Response {
    let body = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    // Manual parse: axum's Json rejection is a 422 plain-text response, which
    // would violate the v1 error envelope. Empty body = defaults.
    let create: SessionCreate = if body.is_empty() {
        SessionCreate {
            title: String::new(),
            channel: "desktop".to_owned(),
            workspace_id: None,
        }
    } else {
        match serde_json::from_slice(&body) {
            Ok(c) => c,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    &format!("invalid session body: {err}"),
                );
            }
        }
    };
    match new_session(&state.store, create).await {
        Ok(session) => (StatusCode::CREATED, Json(session)).into_response(),
        Err(err) => map_store_error(err),
    }
}

pub(crate) async fn new_session(
    store: &agent24_store::Store,
    create: SessionCreate,
) -> Result<Session, StoreError> {
    let now = now_iso8601();
    let session = Session {
        id: format!("sess_{}", ulid()),
        title: create.title,
        channel: create.channel,
        workspace_id: create.workspace_id,
        created_at: now.clone(),
        updated_at: now,
        archived_at: None,
    };
    store.insert_session(&session).await?;
    Ok(session)
}

pub async fn list_sessions(State(state): State<AppState>) -> Response {
    match state.store.list_sessions().await {
        Ok(sessions) => Json(serde_json::json!({ "sessions": sessions })).into_response(),
        Err(err) => map_store_error(err),
    }
}

pub async fn get_session(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_session(&id).await {
        Ok(Some(session)) => Json(session).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "not_found", &format!("session {id}")),
        Err(err) => map_store_error(err),
    }
}

pub async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    authorization: Option<Extension<Authorization>>,
) -> Response {
    use crate::capabilities::{Audience, Operation};
    // Conflicts disclose session ownership, active runs and schedule bindings.
    if let Some(Extension(auth)) = &authorization
        && auth.claims.audience != Audience::ProductHost
        && ![
            Operation::SessionRead,
            Operation::RunRead,
            Operation::ScheduleRead,
        ]
        .iter()
        .all(|op| auth.claims.allowed_operations.contains(op))
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "session deletion denied",
        );
    }
    let actor = authorization.map_or_else(
        || "legacy_single_token".to_owned(),
        |auth| auth.audit_actor(),
    );
    let response = match state
        .store
        .delete_session(&id, &actor, &now_iso8601())
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        // A previous attempt may have committed the store deletion before memory failed.
        Err(err @ StoreError::NotFound(_)) => map_store_error(err),
        Err(err) => return map_store_error(err),
    };
    match state
        .runs
        .purge_session_memory(&id, agent24_memory::session_log::SessionPurgeMode::Delete)
        .await
    {
        Some(Ok(_)) => return response,
        Some(Err(err)) => tracing::error!(error = %err, "session memory purge failed"),
        None => tracing::error!("session memory unavailable for deletion"),
    }
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "session_memory_purge_failed",
        "session row absent but memory purge failed; retry DELETE",
    )
}

pub async fn patch_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let body = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let patch: SessionPatch = match serde_json::from_slice(&body) {
        Ok(patch) => patch,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("invalid session body: {err}"),
            );
        }
    };
    if patch.title.is_none() && patch.archived.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "title or archived is required",
        );
    }
    if let Some(at) = &patch.archived_at
        && (patch.archived != Some(true) || chrono::DateTime::parse_from_rfc3339(at).is_err())
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "archived_at requires archived true and an RFC 3339 timestamp",
        );
    }
    let at = patch.archived_at.unwrap_or_else(now_iso8601);
    match state
        .store
        .patch_session(&id, patch.title.as_deref(), patch.archived, &at)
        .await
    {
        Ok(session) => Json(session).into_response(),
        Err(err) => map_store_error(err),
    }
}

#[cfg(test)]
mod session_tests {
    #![allow(clippy::unwrap_used)]

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::server::build_router_with_modules;

    async fn call(
        state: &crate::server::AppState,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", "Bearer testtoken");
        let request = if let Some(body) = body {
            request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        } else {
            request.body(Body::empty()).unwrap()
        };
        let response = build_router_with_modules(state.clone(), axum::Router::new())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        if status == StatusCode::NO_CONTENT {
            assert!(bytes.is_empty());
            return (status, Value::Null);
        }
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    const PATH: &str = "/api/v1/sessions/chat_x";

    async fn seeded() -> crate::server::AppState {
        let state = crate::server::tests::state_with_session_memory().await;
        for (session, run) in [("chat_x", "a"), ("chat_x", "b"), ("chat_y", "c")] {
            state
                .store
                .record_chat_turn(
                    (session, "desktop"),
                    run,
                    "hi",
                    None,
                    &super::now_iso8601(),
                    Ok(("ok", &Default::default())),
                )
                .await
                .unwrap();
        }
        state
    }

    #[tokio::test]
    async fn desktop_messages_concurrent_appends_follow_commit_order() {
        let state = seeded().await;
        let uri = format!("{PATH}/messages");
        let append = |content| {
            let body = json!({"role":"assistant","content":content});
            call(&state, "POST", &uri, Some(body))
        };
        let (a, b) = tokio::join!(append("first"), append("second"));
        assert_eq!((a.0, b.0), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
        let rows = state.store.desktop_messages("chat_x").await.unwrap();
        assert_eq!((rows[0].1, rows[1].1), (4, 5));
        let (_, data) = call(&state, "GET", &uri, None).await;
        assert_eq!(data["messages"][4]["content"], rows[0].3);
        assert_eq!(data["messages"][5]["content"], rows[1].3);
    }

    #[tokio::test]
    async fn desktop_messages_interleave_without_model_runs_and_cascade() {
        let state = seeded().await;
        let uri = format!("{PATH}/messages");
        for (position, role, content) in [(2, "user", "天气"), (3, "assistant", "晴")] {
            let body = json!({"position":position,"role":role,"content":content});
            assert_eq!(
                call(&state, "POST", &uri, Some(body)).await.0,
                StatusCode::NO_CONTENT
            );
            let (_, data) = call(&state, "GET", &uri, None).await;
            assert_eq!(data["messages"][0]["session_chat"], true);
            assert_eq!(data["messages"][position]["content"], content);
            assert!(data["messages"][position]["run_id"].is_null());
            assert_eq!(data["messages"][position + 1]["run_id"], "b");
        }
        assert_eq!(state.store.list_runs(None).await.unwrap().len(), 3);
        assert_eq!(
            call(&state, "DELETE", PATH, None).await.0,
            StatusCode::NO_CONTENT
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM desktop_messages")
            .fetch_one(agent24_store::test_hooks::pool(&state.store))
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn desktop_messages_reject_system_role() {
        let state = seeded().await;
        let body = json!({"role":"system","content":"x"});
        assert_eq!(
            call(&state, "POST", &format!("{PATH}/messages"), Some(body))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn session_delete_removes_only_its_turns_and_audits_once() {
        let state = seeded().await;
        let store = &state.store;
        store
            .write_run_verdict(
                "a",
                super::RunVerdict::Adopted,
                None,
                "user",
                &super::now_iso8601(),
            )
            .await
            .unwrap();
        let before = store.list_audit().await.unwrap();
        assert_eq!(
            call(&state, "DELETE", PATH, None).await.0,
            StatusCode::NO_CONTENT
        );
        let (status, list) = call(&state, "GET", "/api/v1/sessions", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(list["sessions"][0]["id"], "chat_y");
        assert_eq!(
            call(&state, "GET", "/api/v1/sessions/chat_y/messages", None)
                .await
                .1["messages"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        for path in [
            "/api/v1/sessions/chat_x/messages",
            "/api/v1/runs/a",
            "/api/v1/runs/b",
        ] {
            assert_eq!(
                call(&state, "GET", path, None).await.0,
                StatusCode::NOT_FOUND
            );
        }
        assert!(store.list_run_messages("a").await.unwrap().is_empty());
        for path in [PATH, "/api/v1/sessions/missing"] {
            assert_eq!(
                call(&state, "DELETE", path, None).await.0,
                StatusCode::NOT_FOUND
            );
        }
        let audit = store.list_audit().await.unwrap();
        assert_eq!(audit.len(), before.len() + 1);
        assert_eq!(audit[0].hash, before[0].hash);
        let entry = audit.last().unwrap();
        assert_eq!(entry.action, "session.delete");
        assert_eq!(entry.detail["session_id"], "chat_x");
    }

    async fn rejected(setup: &'static str, reason: &str) {
        let state = seeded().await;
        sqlx::raw_sql(setup)
            .execute(agent24_store::test_hooks::pool(&state.store))
            .await
            .unwrap();
        let (status, body) = call(&state, "DELETE", PATH, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            body["error"]["message"].as_str().unwrap().contains(reason),
            "{body}"
        );
        assert!(state.store.get_session("chat_x").await.unwrap().is_some());
        assert_eq!(state.store.list_run_messages("a").await.unwrap().len(), 2);
        assert!(
            state
                .store
                .list_audit()
                .await
                .unwrap()
                .iter()
                .all(|e| e.action != "session.delete")
        );
    }

    const WORKSPACE: &str = "INSERT INTO workspaces (id,kind,state,provenance_source,writeback_policy,lifecycle_owner_kind,lifecycle_owner_ref,concurrency_policy,created_at,expires_at,revision,canonical_root,root_generation,root_identity_kind,unix_device,unix_inode)
            VALUES ('ws_01J5M4Q2Y7N8P9R0S1T2V3W4X5','orchestrator_scratch','active','test','external','orchestrator','owner','serial','2026-09-19T00:00:00.000Z','2026-09-19T00:01:00.000Z',1,'/scratch','g1','unix',X'0101010101010101',X'0202020202020202');
            UPDATE sessions SET workspace_id='ws_01J5M4Q2Y7N8P9R0S1T2V3W4X5' WHERE id='chat_x'";

    async fn reject_desktop_message(setup: &'static str) {
        let state = seeded().await;
        sqlx::raw_sql(setup)
            .execute(agent24_store::test_hooks::pool(&state.store))
            .await
            .unwrap();
        let body = json!({"role":"user","content":"x"});
        assert_eq!(
            call(&state, "POST", &format!("{PATH}/messages"), Some(body))
                .await
                .0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn desktop_messages_reject_workspace() {
        reject_desktop_message(WORKSPACE).await;
    }

    #[tokio::test]
    async fn desktop_messages_reject_other_channel() {
        reject_desktop_message("UPDATE sessions SET channel='wechat' WHERE id='chat_x'").await;
    }

    #[tokio::test]
    async fn session_delete_workspace() {
        rejected(WORKSPACE, "workspace").await;
    }

    #[tokio::test]
    async fn session_delete_fixed_schedule() {
        rejected(r#"INSERT INTO schedules (id,name,enabled,spec,action,delivery)
            VALUES ('s','test',0,'{"type":"every","secs":60}','{"type":"agent_run","prompt":"hi","session_id":"chat_x"}','[]')"#, "schedule").await;
    }

    #[tokio::test]
    async fn session_delete_other_channel() {
        rejected(
            "UPDATE sessions SET channel='wechat' WHERE id='chat_x'",
            "main chat",
        )
        .await;
    }

    #[tokio::test]
    async fn session_delete_module_assistant() {
        rejected(
            "INSERT INTO assistant_sessions VALUES ('module','conversation','chat_x')",
            "main chat",
        )
        .await;
    }

    #[tokio::test]
    async fn session_delete_inbound_run() {
        rejected("INSERT INTO inbound_events (id,source,category,human,addressed,at,received_at,disposition)
            VALUES ('e','wechat','chat',1,'direct','now','now','internal');
            INSERT INTO inbound_runs VALUES ('a','e')", "main chat").await;
    }

    #[tokio::test]
    async fn session_delete_keeps_past_schedule_runs() {
        let state = seeded().await;
        sqlx::query("UPDATE runs SET schedule_id='old' WHERE id='a'")
            .execute(agent24_store::test_hooks::pool(&state.store))
            .await
            .unwrap();
        assert_eq!(
            call(&state, "DELETE", PATH, None).await.0,
            StatusCode::NO_CONTENT
        );
        let run = state.store.get_run("a").await.unwrap().unwrap();
        assert_eq!(run.session_id, None);
        assert_eq!(run.schedule_id.as_deref(), Some("old"));
        assert_eq!(state.store.list_run_messages("a").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn session_delete_queued() {
        rejected("UPDATE runs SET status='queued' WHERE id='b'", "active run").await;
    }

    #[tokio::test]
    async fn session_delete_running() {
        rejected(
            "UPDATE runs SET status='running' WHERE id='b'",
            "active run",
        )
        .await;
    }

    #[tokio::test]
    async fn session_delete_awaiting_approval() {
        rejected(
            "UPDATE runs SET status='awaiting_approval' WHERE id='b'",
            "active run",
        )
        .await;
    }

    #[tokio::test]
    async fn session_delete_rolls_back_if_audit_fails() {
        let state = seeded().await;
        sqlx::raw_sql("CREATE TRIGGER reject_delete BEFORE INSERT ON audit_log WHEN NEW.action='session.delete'
            BEGIN SELECT RAISE(ABORT, 'fail'); END;").execute(agent24_store::test_hooks::pool(&state.store)).await.unwrap();
        assert_eq!(
            call(&state, "DELETE", PATH, None).await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(state.store.get_session("chat_x").await.unwrap().is_some());
        assert_eq!(state.store.list_run_messages("b").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn session_title_and_archive_can_be_patched() {
        let state = crate::server::tests::state().await;
        let (status, created) = call(
            &state,
            "POST",
            "/api/v1/sessions",
            Some(json!({"title": "before"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert!(created["archived_at"].is_null(), "{created}");
        let id = created["id"].as_str().unwrap();

        let (status, renamed) = call(
            &state,
            "PATCH",
            &format!("/api/v1/sessions/{id}"),
            Some(json!({"title": "after"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{renamed}");
        assert_eq!(renamed["title"], "after");
        assert!(renamed["archived_at"].is_null(), "{renamed}");

        let original = "2026-07-24T00:01:02.345Z";
        let (status, archived) = call(
            &state,
            "PATCH",
            &format!("/api/v1/sessions/{id}"),
            Some(json!({"archived": true, "archived_at": original})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{archived}");
        assert_eq!(archived["title"], "after");
        let archived_at = archived["archived_at"].as_str().unwrap();
        assert_eq!(archived_at, original);
        assert_eq!(archived["updated_at"], created["updated_at"]);

        let (status, again) = call(
            &state,
            "PATCH",
            &format!("/api/v1/sessions/{id}"),
            Some(json!({"archived": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["archived_at"], archived_at);

        let (status, list) = call(&state, "GET", "/api/v1/sessions", None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let row = list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["archived_at"], archived_at);
        assert_eq!(row["title"], "after");

        let (status, restored) = call(
            &state,
            "PATCH",
            &format!("/api/v1/sessions/{id}"),
            Some(json!({"archived": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{restored}");
        assert!(restored["archived_at"].is_null(), "{restored}");
        assert_eq!(restored["title"], "after");

        let (status, missing) = call(
            &state,
            "PATCH",
            "/api/v1/sessions/sess_missing",
            Some(json!({"title": "nope"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(missing["error"]["code"], "not_found");

        let (status, empty) = call(
            &state,
            "PATCH",
            &format!("/api/v1/sessions/{id}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{empty}");
        assert_eq!(empty["error"]["code"], "invalid_request");
    }
}

#[derive(serde::Deserialize)]
pub struct MessageQuery {
    before: Option<String>,
    limit: Option<std::num::NonZeroUsize>,
}

#[derive(serde::Deserialize)]
pub struct DesktopMessage {
    role: String,
    content: String,
    at: Option<String>,
    position: Option<u32>,
}

pub async fn append_session_message(
    State(state): State<AppState>,
    Path(id): Path<String>,
    auth: Option<Extension<Authorization>>,
    Json(message): Json<DesktopMessage>,
) -> Response {
    use crate::capabilities::{Audience, Operation};
    if let Some(Extension(auth)) = auth
        && auth.claims.audience != Audience::ProductHost
        && !auth
            .claims
            .allowed_operations
            .contains(&Operation::SessionRead)
    {
        return error_response(StatusCode::FORBIDDEN, "forbidden", "session read denied");
    }
    if !matches!(message.role.as_str(), "user" | "assistant") {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "expected user or assistant",
        );
    }
    let at = message.at.unwrap_or_else(now_iso8601);
    match state
        .store
        .append_desktop_message(&id, message.position, &message.role, &message.content, &at)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => map_store_error(err),
    }
}

fn visible(m: &serde_json::Value) -> bool {
    m["role"] != "tool" && !m["content"].is_null()
}

pub async fn get_session_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    query: Result<Query<MessageQuery>, QueryRejection>,
) -> Response {
    let invalid = |reason| error_response(StatusCode::BAD_REQUEST, "invalid_request", reason);
    let Ok(Query(query)) = query else {
        return invalid("invalid message query");
    };
    let messages = match session_messages(&state.store, &id).await {
        Ok(messages) => messages,
        Err(err) => return map_store_error(err),
    };
    let end = if let Some(cursor) = query.before {
        let Some(index) = messages.iter().position(|m| m["id"] == cursor) else {
            return invalid("unknown message cursor");
        };
        index
    } else {
        messages.len()
    };
    let start = query.limit.map_or(0, |n| end.saturating_sub(n.get()));
    Json(serde_json::json!({ "messages": &messages[start..end] })).into_response()
}

async fn session_messages(
    store: &agent24_store::Store,
    id: &str,
) -> Result<Vec<serde_json::Value>, StoreError> {
    if store.get_session(id).await?.is_none() {
        return Err(StoreError::NotFound(format!("session {id}")));
    }
    let mut messages = Vec::new();
    let chat_runs = store.session_chat_runs(id).await?;
    // list_runs is newest first; list_run_messages is already in sequence order.
    let runs = store.list_runs(None).await?;
    for run in runs
        .iter()
        .rev()
        .filter(|r| r.session_id.as_deref() == Some(id))
    {
        let (thread, tags) = store.session_thread(run).await?;
        let mut names = std::collections::HashMap::new();
        let mut statuses = std::collections::HashMap::new();
        if thread.iter().any(|m| m.role == "tool") {
            for call in store.list_tool_calls(&run.id).await? {
                statuses.insert(call.id, call.status);
            }
        }
        for m in &thread {
            let (content, tool_name, status) = match m.role.as_str() {
                "assistant" | "user" => {
                    for call in m.tool_calls.as_array().into_iter().flatten() {
                        if let (Some(key), Some(name)) =
                            (call["id"].as_str(), call["name"].as_str())
                        {
                            names.insert(key, name);
                        }
                    }
                    (m.content.as_deref(), None, None)
                }
                "tool" => {
                    let name = m
                        .tool_call_id
                        .as_deref()
                        .and_then(|key| names.get(key).copied());
                    // Only the result tag carries the stored call ID, after the origin.
                    let status = tags
                        .iter()
                        .find(|tag| tag.seq == m.seq && tag.source.kind == SourceKind::ToolResult)
                        .and_then(|tag| tag.source.source_id.rsplit_once(':'))
                        .and_then(|(_, id)| statuses.get(id));
                    (None, name, status)
                }
                _ => continue,
            };
            let mut message = serde_json::json!({
                "id": format!("{}:{}", run.id, m.seq), "run_id": run.id,
                "created_at": m.created_at, "role": m.role, "content": content,
                "tool_name": tool_name, "status": status,
            });
            if chat_runs.contains(&run.id) {
                message["session_chat"] = true.into();
            }
            messages.push(message);
        }
    }
    // Replay inserts in commit order. A migration may fill a gap before a later run.
    for (key, position, role, content, at) in store.desktop_messages(id).await? {
        let index = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| visible(m))
            .nth(position as usize)
            .map_or(messages.len(), |(i, _)| i);
        messages.insert(
            index,
            serde_json::json!({
                "id": format!("desktop:{key}"), "run_id": null, "created_at": at,
                "role":role,"content":content,"tool_name":null,"status":null,
            }),
        );
    }
    Ok(messages)
}

// ── runs ─────────────────────────────────────────────────────────────────────

pub async fn create_run(
    State(state): State<AppState>,
    authorization: Option<Extension<Authorization>>,
    req: Request<Body>,
) -> Response {
    let body = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let create: RunCreate = match serde_json::from_slice(&body) {
        Ok(c) => c,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("body must be {{prompt, session_id?, model_override?}}: {err}"),
            );
        }
    };
    if create.prompt.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "prompt is required",
        );
    }
    if create.skill_id.as_deref().is_some_and(str::is_empty) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "skill_id must not be empty",
        );
    }
    let bridge_runs = authorization.as_ref().and_then(|auth| {
        state
            .capabilities
            .as_ref()?
            .bridge_runs(&auth.claims.capability_id)
    });
    // Checked before the run exists, pinned once it is stored and before it
    // executes, so its first Knowledge tool call already finds the pin.
    let binding = match create.knowledge_binding_id.as_deref() {
        None => None,
        Some(id) => match crate::knowledge_routes::bind_run(
            &state,
            authorization,
            id,
            create.session_id.as_deref(),
        )
        .await
        {
            Ok(binding) => Some(binding),
            Err(refused) => return refused.into_response(),
        },
    };
    let providers = crate::component_routes::ComponentProviders::new(&state);
    match start_bound_run(
        &state.runs,
        &state.knowledge_host,
        Some(&providers),
        create,
        binding,
        None,
        bridge_runs,
    )
    .await
    {
        Ok(run) => (StatusCode::ACCEPTED, Json(run)).into_response(),
        Err(err) => map_agent_error(err),
    }
}

pub(crate) async fn start_bound_run(
    runs: &std::sync::Arc<agent24_agent::RunManager>,
    pins: &agent24_knowledge::host::KnowledgeHostRegistry,
    providers: Option<&dyn agent24_agent::SkillProviderSource>,
    create: RunCreate,
    binding: Option<agent24_knowledge::host::RunBinding>,
    system: Option<String>,
    bridge_runs: Option<crate::events::BridgeRuns>,
) -> Result<Run, AgentError> {
    runs.start_run_then_with_system(
        create,
        |run| {
            if let Some(owned) = bridge_runs {
                owned.insert(&run.id);
            }
            if let Some(binding) = binding {
                pins.pin_run(&run.id, binding);
            }
        },
        providers,
        system,
    )
    .await
}

pub async fn list_runs(State(state): State<AppState>, req: Request<Body>) -> Response {
    // Manual query parse: an invalid ?status= must be a v1 400 envelope, not
    // axum's plain-text Query rejection
    let mut status: Option<RunStatus> = None;
    if let Some(raw) = req.uri().query() {
        for pair in raw.split('&') {
            let mut it = pair.splitn(2, '=');
            if it.next() == Some("status") {
                let value = it.next().unwrap_or("");
                match serde_json::from_value::<RunStatus>(serde_json::Value::String(
                    value.to_owned(),
                )) {
                    Ok(s) => status = Some(s),
                    Err(_) => {
                        return error_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_request",
                            &format!("invalid status filter: {value}"),
                        );
                    }
                }
            }
        }
    }
    match state.store.list_runs(status).await {
        Ok(runs) => Json(serde_json::json!({ "runs": runs })).into_response(),
        Err(err) => map_store_error(err),
    }
}

/// A run as `GET /api/v1/runs/{id}` shows it. Only this read says what the
/// run's Knowledge tools did: in a list it would cost every run's calls.
#[derive(Serialize)]
struct RunDetail {
    #[serde(flatten)]
    run: Run,
    /// Null when the run has no Knowledge binding.
    knowledge: Option<RunKnowledge>,
    /// M1 (General/PM 11-21): what the run's document writes came to, told
    /// from its stored tool calls and results, never from the answer's text.
    /// Absent when the run asked for no document write.
    #[serde(skip_serializing_if = "Option::is_none")]
    documents: Option<RunDocuments>,
}

/// A run's document writes (compose, fill, patch, and any later documents
/// operation that is not a read): whether one was asked for, and the import
/// jobs of those that went through. A refusal, a denial, an error, a patch
/// whose anchor did not match: asked for, no job.
#[derive(Serialize, Debug, PartialEq)]
struct RunDocuments {
    attempted: bool,
    jobs: Vec<String>,
    /// General 0.6.94: the documents a write was asked for and none went
    /// through (each as the call named it: a document id, a file name, or a
    /// new document's title), so a run that made A and failed on B says both.
    /// A document a later write did make is not here.
    failed: Vec<String>,
    /// L6-F5: the writes saved as a document's next version (no import
    /// job): which document, its title and the new version.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    revisions: Vec<SavedRevision>,
}

#[derive(Serialize, Debug, PartialEq)]
struct SavedRevision {
    document_id: String,
    title: String,
    revision: i64,
}

/// L6-F5: a patch or fill the module saved as the document's next version.
fn saved_revision(payload: Option<&serde_json::Value>) -> Option<SavedRevision> {
    let p = payload?;
    // `committed: false` is content equal to the head: the module wrote
    // nothing (and told the model so), so it is no saved version.
    if p.get("saved_as").and_then(|v| v.as_str()) != Some("new_revision")
        || p.get("committed").and_then(|v| v.as_bool()) != Some(true)
    {
        return None;
    }
    Some(SavedRevision {
        document_id: p.get("document_id")?.as_str()?.to_owned(),
        title: p
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
        revision: p.get("revision")?.as_i64()?,
    })
}

/// Whether the module tool `tool` (`module.operation`) writes: the loaded
/// module's manifest declares it anything but `risk: read` (COMPONENT-SPEC
/// 乙.8: told by the declaration, not by the tool's name). A tool no loaded
/// module declares is not taken for a write.
/// `card_of(module, operation)` is the loaded module's card for that tool.
fn declared_write(
    card_of: impl Fn(&str, &str) -> Option<crate::consent_routes::ToolCardSource>,
    tool: &str,
) -> bool {
    tool.split_once('.')
        .and_then(|(module, operation)| card_of(module, operation))
        .is_some_and(|card| card.declares_write())
}

fn run_documents(
    messages: &[agent24_store::RunMessage],
    is_document_write: &dyn Fn(&str) -> bool,
) -> Option<RunDocuments> {
    // PR-Daemon #1986 Low 1: a model may reuse a tool_call id across turns, so
    // each result is paired with the call of that id seen most recently before
    // it, in thread order, never with a later one.
    let mut names = std::collections::HashMap::new();
    let mut attempted = false;
    let mut jobs = Vec::new();
    let mut made: Vec<String> = Vec::new();
    let mut tried: Vec<String> = Vec::new();
    let mut deleted_any = false;
    let mut revisions: Vec<SavedRevision> = Vec::new();
    // PR-Daemon #1994 B1: a document named by its file name in one call and
    // by its id in another is one document. What the module answered (the
    // `document_id` of a read, the `source_document_id` of a write) says
    // which document a name stood for; both sides are compared by that.
    let mut alias: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for m in messages {
        if m.role == "assistant" {
            for call in m.tool_calls.as_array().into_iter().flatten() {
                if let (Some(id), Some(name)) = (
                    call.get("id").and_then(|v| v.as_str()),
                    call.get("name").and_then(|v| v.as_str()),
                ) {
                    names.insert(id.to_owned(), (name.to_owned(), write_target(call)));
                }
            }
            continue;
        }
        if m.role != "tool" {
            continue;
        }
        let Some((name, target)) = m.tool_call_id.as_ref().and_then(|id| names.get(id)) else {
            continue;
        };
        if !name.starts_with("documents.") {
            continue;
        }
        let payload = m
            .content
            .as_deref()
            .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
            .filter(|v| v.get("kind").and_then(|k| k.as_str()) == Some("completed"))
            .and_then(|v| v.get("payload").cloned());
        let write = is_document_write(name);
        let resolved = payload.as_ref().and_then(|p| {
            p.get(if write {
                "source_document_id"
            } else {
                "document_id"
            })
            .and_then(|d| d.as_str())
        });
        if let Some(resolved) = resolved
            && !target.is_empty()
        {
            alias.insert(target.clone(), resolved.to_owned());
        }
        if !write {
            continue;
        }
        // L6-F2: a delete that went through makes no document and changed
        // what it was asked to; it is not a write that came to nothing, and
        // it settles earlier tries at that document (refused by the user,
        // then approved). PR-Daemon #2026 ①.
        if payload
            .as_ref()
            .is_some_and(|p| p.get("deleted") == Some(&serde_json::Value::Bool(true)))
        {
            if let Some(id) = payload
                .as_ref()
                .and_then(|p| p.get("document_id"))
                .and_then(|d| d.as_str())
                && !target.is_empty()
            {
                alias.insert(target.clone(), id.to_owned());
            }
            made.push(target.clone());
            deleted_any = true;
            continue;
        }
        // L6-F5: saved as the document's next version: a write that went
        // through, with no import job.
        if let Some(saved) = saved_revision(payload.as_ref()) {
            attempted = true;
            made.push(target.clone());
            if !revisions.contains(&saved) {
                revisions.push(saved);
            }
            continue;
        }
        // A delete the kernel refused before any card (a file name for its
        // id, `off_pattern`) asked nothing of the user: the model is told
        // to call again with the id, so it is not a try that failed.
        // Only the two pre-card refusals (`missing_required`, `off_pattern`);
        // an approved call refused later (`unknown tool`) still counts.
        if name == "documents.delete"
            && m.content.as_deref().is_some_and(|c| {
                c.starts_with("tool error: invalid: ")
                    && (c.contains(" needs the argument ")
                        || c.contains(" is not in the form it needs "))
            })
        {
            continue;
        }
        attempted = true;
        let job = payload
            .as_ref()
            .and_then(|p| p.get("job_id"))
            .and_then(|j| j.as_str())
            .map(str::to_owned);
        match job {
            Some(job) => {
                jobs.push(job);
                made.push(target.clone());
            }
            None => tried.push(target.clone()),
        }
    }
    let key = |t: &String| alias.get(t).cloned().unwrap_or_else(|| t.clone());
    let made: std::collections::HashSet<String> = made.iter().map(key).collect();
    let mut failed: Vec<String> = Vec::new();
    for t in tried.iter().filter(|t| !t.is_empty()).map(key) {
        if !made.contains(&t) && !failed.contains(&t) {
            failed.push(t);
        }
    }
    // PR-Daemon #2026 round 2: every try was a delete that a later delete of
    // the same document settled (refused, then approved): nothing reads as
    // unchanged. A try with no target (never settled) keeps it as before.
    let unsettled = tried
        .iter()
        .any(|t| t.is_empty() || !made.contains(&key(t)));
    if deleted_any && jobs.is_empty() && !unsettled {
        return None;
    }
    attempted.then_some(RunDocuments {
        attempted,
        jobs,
        failed,
        revisions,
    })
}

/// The document a write call was aimed at, as the call named it: its
/// `document_id` (an id or a file name), else the new document's `title`.
fn write_target(call: &serde_json::Value) -> String {
    let arguments = call.get("arguments");
    let parsed = match arguments {
        Some(serde_json::Value::String(s)) => serde_json::from_str(s).unwrap_or_default(),
        Some(v) => v.clone(),
        None => serde_json::Value::Null,
    };
    ["document_id", "title"]
        .iter()
        .find_map(|k| parsed.get(k).and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_owned()
}

pub async fn get_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_run(&id).await {
        Ok(Some(run)) => {
            let documents = match state.store.list_run_messages(&run.id).await {
                Ok(messages) => run_documents(&messages, &|tool| {
                    declared_write(
                        |module, operation| {
                            state.module_tool_cards.as_ref()?.card_of(module, operation)
                        },
                        tool,
                    )
                }),
                Err(err) => return map_store_error(err),
            };
            let knowledge = match run.input.knowledge_binding_id {
                None => None,
                Some(_) => match state.store.list_tool_calls(&run.id).await {
                    Ok(calls) => {
                        // K3: what the run's tools answered, for its searches' hits.
                        let answers: Vec<String> =
                            match state.store.list_run_messages(&run.id).await {
                                Ok(messages) => messages
                                    .into_iter()
                                    .filter(|m| m.role == "tool")
                                    .filter_map(|m| m.content)
                                    .collect(),
                                Err(err) => return map_store_error(err),
                            };
                        Some(run_knowledge_with(&calls, &answers))
                    }
                    Err(err) => return map_store_error(err),
                },
            };
            Json(RunDetail {
                run,
                knowledge,
                documents,
            })
            .into_response()
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, "not_found", &format!("run {id}")),
        Err(err) => map_store_error(err),
    }
}

pub(crate) fn outcome_label(id: &str, row: Option<&RunOutcome>) -> serde_json::Value {
    let verdict = row.and_then(|r| r.verdict).map(|v| match v {
        RunVerdict::Adopted => "adopted",
        RunVerdict::Modified => "modified",
        RunVerdict::Returned => "returned",
    });
    let source = row.map(|r| match r.verdict_source {
        VerdictSource::Human => "human",
        VerdictSource::Implicit => "implicit",
    });
    serde_json::json!({
        "run_id": id, "verdict": verdict, "verdict_source": source,
        "delivery": row.and_then(|r| r.delivery.as_ref()),
        "note": row.and_then(|r| r.note.as_deref()), "updated_at": row.map(|r| &r.updated_at),
    })
}

async fn load_outcome(state: &AppState, id: &str) -> Result<Option<RunOutcome>, StoreError> {
    let row = state.store.get_run_outcome(id).await?;
    if row.is_none() && state.store.get_run(id).await?.is_none() {
        return Err(StoreError::NotFound(format!("run {id}")));
    }
    Ok(row)
}

pub async fn get_run_outcome(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match load_outcome(&state, &id).await {
        Ok(row) => Json(outcome_label(&id, row.as_ref())).into_response(),
        Err(err) => map_store_error(err),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OutcomeInput {
    verdict: String,
    note: Option<String>,
}

const MAX_OUTCOME_NOTE_CHARS: usize = 1024;

pub async fn put_run_outcome(
    State(state): State<AppState>,
    Path(id): Path<String>,
    authorization: Option<Extension<Authorization>>,
    req: Request<Body>,
) -> Response {
    let body = match read_body_or_response(req).await {
        Ok(body) => body,
        Err(resp) => return resp,
    };
    let Ok(input) = serde_json::from_slice::<OutcomeInput>(&body) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "expected verdict and optional note",
        );
    };
    let verdict = match input.verdict.as_str() {
        "adopted" => RunVerdict::Adopted,
        "modified" => RunVerdict::Modified,
        "returned" => RunVerdict::Returned,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "invalid verdict",
            );
        }
    };
    if input
        .note
        .as_deref()
        .is_some_and(|note| note.chars().count() > MAX_OUTCOME_NOTE_CHARS)
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            &format!("note must be at most {MAX_OUTCOME_NOTE_CHARS} characters"),
        );
    }
    let actor = authorization.as_ref().map_or_else(
        || "legacy_single_token".to_owned(),
        |auth| auth.audit_actor(),
    );
    match state
        .store
        .write_run_verdict(&id, verdict, input.note.as_deref(), &actor, &now_iso8601())
        .await
    {
        Ok(mut row) => {
            use crate::capabilities::{Audience, Operation};
            // A write-only caller can see its own label, but not a prior tool call.
            if let Some(Extension(auth)) = authorization
                && auth.claims.audience != Audience::ProductHost
                && !auth.claims.allowed_operations.contains(&Operation::RunRead)
            {
                row.delivery = None;
            }
            Json(outcome_label(&id, Some(&row))).into_response()
        }
        Err(err) => map_store_error(err),
    }
}

/// A bridge (`agent24 mcp` / `agent24 acp`) may cancel only a run it started;
/// any other id is 404, the same answer `GET /peer/runs/{id}` gives it. A
/// request with no authorization (legacy single token, in-process callers)
/// carries no bridge identity and is not narrowed.
pub async fn cancel_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    auth: Option<Extension<Authorization>>,
) -> Response {
    // A bridge sees a run only through the peer view, which withholds content
    // by source (ADR-K1-02 §2.4). Its cancel answer therefore carries the id
    // and status and nothing else, also for a run that had already finished.
    let bridge = auth
        .is_some()
        .then(|| crate::peer_runs::bridge_scope(&state, auth))
        .flatten();
    if bridge.as_ref().is_some_and(|owned| !owned.contains(&id)) {
        return error_response(StatusCode::NOT_FOUND, "not_found", &format!("run {id}"));
    }
    match state.runs.cancel_run(&id).await {
        Ok(run) if bridge.is_some() => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "id": run.id, "status": run.status })),
        )
            .into_response(),
        Ok(run) => (StatusCode::ACCEPTED, Json(run)).into_response(),
        Err(err) => map_agent_error(err),
    }
}

#[cfg(test)]
mod session_message_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use agent24_protocol::ToolCallStatus;
    use agent24_store::{SourceClassification, SourceRef};
    use axum::Router;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn fixture() -> (AppState, String) {
        fixture_with_context(&[]).await
    }

    async fn fixture_with_context(context: &[(&str, &str)]) -> (AppState, String) {
        let state = crate::server::tests::state().await;
        let store = &state.store;
        let session = new_session(store, serde_json::from_value(json!({})).unwrap())
            .await
            .unwrap();
        for (id, day) in [("a", 2), ("z", 1), ("other", 3)] {
            let now = format!("2026-12-0{day}T00:00:00Z");
            let run = serde_json::from_value(json!({
                "id": id, "session_id": (id != "other").then_some(&session.id),
                "status": "completed", "input": {"prompt": id},
                "usage": agent24_protocol::Usage::default(), "created_at": now
            }))
            .unwrap();
            store.insert_run(&run).await.unwrap();
            if id == "a" {
                for &(role, text) in context {
                    store
                        .append_run_message(id, role, Some(text), &json!([]), None, &now)
                        .await
                        .unwrap();
                }
            }
            for role in ["user", "assistant"] {
                store
                    .append_run_message(id, role, Some(id), &json!([]), None, &now)
                    .await
                    .unwrap();
            }
        }
        (state, format!("/api/v1/sessions/{}/messages", session.id))
    }

    async fn get(state: &AppState, uri: &str) -> Value {
        let req = Request::get(uri)
            .header("authorization", "Bearer testtoken")
            .body(Body::empty())
            .unwrap();
        let res = crate::server::build_router_with_modules(state.clone(), Router::new())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn session_messages_are_ordered_across_runs() {
        let (state, path) = fixture().await;
        let all = get(&state, &path).await;
        let rows = all["messages"].as_array().unwrap();
        let order: Vec<_> = rows.iter().map(|m| (&m["run_id"], &m["role"])).collect();
        assert_eq!(
            json!(order),
            json!([
                ["z", "user"],
                ["z", "assistant"],
                ["a", "user"],
                ["a", "assistant"]
            ])
        );
        let page = get(&state, &format!("{path}?limit=1")).await;
        assert_eq!(page["messages"], json!(&rows[3..]));
        let before = page["messages"][0]["id"].as_str().unwrap();
        let prev = get(&state, &format!("{path}?before={before}&limit=2")).await;
        assert_eq!(prev["messages"], json!(&rows[1..3]));
    }

    #[tokio::test]
    async fn legacy_user_input_tag_excludes_recall_and_history() {
        let (state, path) = fixture_with_context(&[
            ("user", "private recall"),
            ("user", "z"),
            ("assistant", "z"),
        ])
        .await;
        let now = now_iso8601();
        state
            .store
            .tag_run_source("a", 3, &SourceRef::user_input("a", &now), &now)
            .await
            .unwrap();
        let body = get(&state, &path).await;
        let rows = body["messages"].as_array().unwrap();
        let contents: Vec<_> = rows.iter().map(|m| &m["content"]).collect();
        assert_eq!(json!(contents), json!(["z", "z", "a", "a"]));
    }

    async fn record_call(
        state: &AppState,
        id: &str,
        tool: &str,
        status: ToolCallStatus,
        result_seq: Option<i64>,
    ) {
        let now = now_iso8601();
        state
            .store
            .insert_tool_call(&agent24_protocol::ToolCall {
                id: id.into(),
                run_id: "a".into(),
                tool: tool.into(),
                input: Default::default(),
                status,
                output_summary: None,
                started_at: now.clone(),
                ended_at: Some(now.clone()),
            })
            .await
            .unwrap();
        if let Some(seq) = result_seq {
            let tag = SourceRef::tool_result(
                &format!("tool:{tool}"),
                id,
                SourceClassification::Ordinary,
                &now,
            );
            state
                .store
                .tag_tool_result("a", seq, &tag, None, &now)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn tool_status_uses_result_tag_after_empty_knowledge_search() {
        let (state, path) = fixture().await;
        let tool = "knowledge_search";
        record_call(&state, "tc_1", tool, ToolCallStatus::Completed, None).await;
        record_call(&state, "tc_2", tool, ToolCallStatus::Failed, Some(3)).await;
        let calls = json!([{"id":"c","name":tool}, {"id":"d","name":tool}]);
        for (role, text, calls, id) in [
            ("assistant", "checking", calls, None),
            ("tool", "tool error: unavailable", json!([]), Some("c")),
            ("tool", "unknown result", json!([]), Some("d")),
        ] {
            state
                .store
                .append_run_message("a", role, Some(text), &calls, id, &now_iso8601())
                .await
                .unwrap();
        }
        let body = get(&state, &path).await;
        let rows = body["messages"].as_array().unwrap();
        assert_eq!(rows[5]["status"], "failed");
        assert_eq!(rows[6]["status"], Value::Null);
    }

    #[tokio::test]
    async fn system_messages_are_not_returned() {
        let (state, path) = fixture().await;
        record_call(&state, "tc_1", "lookup", ToolCallStatus::Completed, Some(4)).await;
        let calls = json!([{"id":"c","name":"lookup","arguments":"hidden input"}]);
        for (role, text, calls, id) in [
            ("system", "hidden system", json!([]), None),
            ("assistant", "checking", calls, None),
            ("tool", "hidden output", json!([]), Some("c")),
        ] {
            state
                .store
                .append_run_message("a", role, Some(text), &calls, id, &now_iso8601())
                .await
                .unwrap();
        }
        let body = get(&state, &path).await;
        let rows = body["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert!(!body.to_string().contains("hidden"));
        assert_eq!(rows[4]["content"], "checking");
        assert_eq!(rows[5]["tool_name"], "lookup");
        assert_eq!(rows[5]["status"], "completed");
        assert!(rows[5]["content"].is_null());
    }
}

#[cfg(test)]
mod skill_run_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::server::build_router_with_modules;

    async fn post_run(state: &crate::server::AppState, body: Value) -> (StatusCode, Value) {
        post(state, "/api/v1/runs", body).await
    }

    async fn post(state: &crate::server::AppState, uri: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", "Bearer testtoken")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = build_router_with_modules(state.clone(), Router::new())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn activate(state: &crate::server::AppState, requires: &str) {
        let markdown = format!(
            "---\nname: demo\nversion: 1.0.0\ndescription: d\nrequires: [{requires}]\nevals: evals/c.jsonl\n---\nhello\n"
        );
        let digest = agent24_skill::parse_skill_markdown(&markdown)
            .unwrap()
            .content_digest();
        let pool = agent24_store::test_hooks::pool(&state.store);
        for (id, kind, digest, content) in [
            ("rb", "body", digest.as_str(), markdown.as_str()),
            ("re", "evals", "evals-digest", "{}\n"),
        ] {
            sqlx::query(
                "INSERT INTO skill_revision (revision_id, skill_id, origin, semver, kind, content_digest, content, created_at) \
                 VALUES (?, 'demo', 'user', '1.0.0', ?, ?, ?, '2026-11-12T00:00:00Z')",
            )
            .bind(id)
            .bind(kind)
            .bind(digest)
            .bind(content.as_bytes())
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO skill_pointer (skill_id, body_revision_id, evals_revision_id, generation) VALUES ('demo', 'rb', 're', 1)",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_run_with_a_skill_id_maps_each_refusal_to_its_code() {
        let state = crate::server::tests::state().await;
        let (status, value) = post_run(&state, json!({"prompt": "hi", "skill_id": "demo"})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(value["error"]["code"], "skill_not_active");

        let (status, value) = post_run(
            &state,
            json!({"prompt": "hi", "skill_id": "demo", "workspace_id": "ws_00000000000000000000000000"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["error"]["code"], "skill_not_admitted");

        // An empty id is a malformed request, not a missing skill.
        let (status, value) = post_run(&state, json!({"prompt": "hi", "skill_id": ""})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["error"]["code"], "invalid_request");

        // A required capability nobody provides: the test daemon mounts none.
        activate(&state, "nostr-dm").await;
        let (status, value) = post_run(&state, json!({"prompt": "hi", "skill_id": "demo"})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(value["error"]["code"], "skill_capability_missing");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("hyphae"),
            "{value}"
        );
        assert!(state.store.list_runs(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn scheduled_skill_resolves_live_providers_and_counts_failed_ticks() {
        use crate::domain::{MountOutcome, MountReport, ResourceStatus};
        use chrono::{Duration, Utc};

        let mut state = crate::server::tests::state().await;
        state.os_reports = std::sync::Arc::new(vec![MountReport {
            name: "documents".into(),
            namespace: "/api/v1/documents".into(),
            version: "1.2.3".into(),
            enabled_at_start: Some(true),
            outcome: MountOutcome::Mounted,
            granted: Vec::new(),
            resources: ResourceStatus::NotChecked,
            d9: None,
        }]);
        let state = state.bind_schedule_components();
        let body = json!({
            "name": "daily",
            "spec": {"type": "every", "secs": 60},
            "action": {"type": "agent_run", "prompt": "hi", "skill_id": "demo"}
        });
        let (status, created) = post(&state, "/api/v1/schedules", body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["action"]["skill_id"], "demo");
        let id = created["id"].as_str().unwrap();
        let run_now = format!("/api/v1/schedules/{id}/run_now");
        let (status, inactive) = post(&state, &run_now, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{inactive}");
        assert!(
            inactive["error"]["message"]
                .as_str()
                .unwrap()
                .contains("skill_not_active")
        );

        activate(&state, "documents").await;
        let (status, started) = post(&state, &run_now, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let run_id = started["run_id"].as_str().unwrap();
        let pin = state
            .store
            .get_run_skill_pin(run_id)
            .await
            .unwrap()
            .unwrap()
            .pin;
        assert_eq!(pin.skill_id, "demo");
        assert_eq!(pin.body_revision_id, "rb");
        assert_eq!(pin.providers_json, r#"{"documents":"documents@1.2.3"}"#);

        state.set_os_outcome("documents", MountOutcome::Disabled);
        let now = Utc::now();
        let err = state.scheduler.run_now(id, now).await.unwrap_err();
        assert!(
            err.to_string().contains("skill_capability_missing"),
            "{err}"
        );
        assert!(err.to_string().contains("documents"), "{err}");
        for minute in 1..=5 {
            state
                .scheduler
                .tick(now + Duration::minutes(minute))
                .await
                .unwrap();
            let schedule = state.scheduler.get(id).await.unwrap();
            assert_eq!(i64::from(schedule.consecutive_failures), minute);
            assert_eq!(schedule.enabled, minute < 5);
        }
        assert_eq!(state.store.list_runs(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_skill_with_no_requirements_starts_and_is_pinned() {
        let state = crate::server::tests::state().await;
        activate(&state, "").await;
        let (status, value) = post_run(&state, json!({"prompt": "hi", "skill_id": "demo"})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        let run_id = value["id"].as_str().unwrap();
        let pinned = state
            .store
            .get_run_skill_pin(run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pinned.pin.skill_id, "demo");
        // Old clients omit the field and still deserialize.
        let (status, value) = post_run(&state, json!({"prompt": "hi"})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    }
}

#[cfg(test)]
mod documents_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use serde_json::json;

    /// The bundled Documents module's cards, made from its real manifest the
    /// way the daemon makes them at startup.
    fn documents_cards() -> Vec<crate::consent_routes::ToolCardSource> {
        let manifest = agent24_domain::DomainOsManifest::from_yaml(include_str!(
            "../../agent24-documents/domain-os.yml"
        ))
        .unwrap();
        manifest
            .tools()
            .iter()
            .map(|declaration| crate::consent_routes::ToolCardSource {
                summary: agent24_policy::tool_summary::module_tool_summary(
                    manifest.name(),
                    manifest.version(),
                    declaration,
                ),
                resource_kinds: declaration.resource_kinds().to_vec(),
                takes_grants: false,
                host_read: false,
            })
            .collect()
    }

    /// The daemon's judgement, over the Documents module's declarations.
    fn is_document_write(tool: &str) -> bool {
        let cards = documents_cards();
        declared_write(
            |module, operation| {
                cards
                    .iter()
                    .find(|c| c.summary.module == module && c.summary.op == operation)
                    .cloned()
            },
            tool,
        )
    }

    fn run_documents(messages: &[agent24_store::RunMessage]) -> Option<RunDocuments> {
        super::run_documents(messages, &is_document_write)
    }

    /// DK-3: the name list `runs.rs` used before the declared `risk` replaced
    /// it, kept here only to show the two agree tool by tool.
    const OLD_DOCUMENT_READS: &[&str] = &[
        "list",
        "get",
        "paragraphs",
        "compare",
        "preflight",
        "fields",
        "read_range",
        "find",
        "extract",
        "job_get",
    ];

    fn old_is_document_write(tool: &str) -> bool {
        tool.strip_prefix("documents.")
            .is_some_and(|op| !OLD_DOCUMENT_READS.contains(&op))
    }

    /// DK-3: for every tool the Documents manifest declares, and every name
    /// the old list held, the declared `risk` tells read from write exactly
    /// as the old name list did.
    #[test]
    fn declared_risk_agrees_with_the_old_name_list_tool_by_tool() {
        let cards = documents_cards();
        assert_eq!(cards.len(), 10);
        let mut writes = Vec::new();
        for card in &cards {
            let tool = format!("{}.{}", card.summary.module, card.summary.op);
            assert_eq!(
                is_document_write(&tool),
                old_is_document_write(&tool),
                "{tool}"
            );
            if is_document_write(&tool) {
                writes.push(card.summary.op.clone());
            }
        }
        assert_eq!(writes, ["compose", "patch", "fill", "delete"]);
        for op in OLD_DOCUMENT_READS {
            let tool = format!("documents.{op}");
            assert_eq!(
                is_document_write(&tool),
                old_is_document_write(&tool),
                "{tool}"
            );
        }
    }

    fn msg(
        role: &str,
        content: Option<&str>,
        calls: serde_json::Value,
        id: Option<&str>,
    ) -> agent24_store::RunMessage {
        agent24_store::RunMessage {
            run_id: "r".into(),
            seq: 0,
            role: role.into(),
            content: content.map(str::to_owned),
            tool_calls: calls,
            tool_call_id: id.map(str::to_owned),
            created_at: String::new(),
        }
    }

    /// M1 (General/PM 11-21): told from the tool results, never the answer.
    #[test]
    fn a_runs_document_writes_are_told_from_their_results() {
        let ask = |id: &str, name: &str| {
            msg(
                "assistant",
                None,
                json!([{ "id": id, "name": name, "arguments": "{}" }]),
                None,
            )
        };
        let job = r#"{"kind":"completed","payload":{"job_id":"job_1","kind":"import","status":"queued"}}"#;
        let refused =
            r#"{"kind":"completed","payload":{"written":false,"reason":"anchor_mismatch"}}"#;
        // Only reads: nothing to say.
        let reads = [
            ask("a", "documents.paragraphs"),
            msg("tool", Some("{}"), json!([]), Some("a")),
        ];
        assert_eq!(run_documents(&reads), None);
        // A patch the card sent back, then the answer 「已保存」: asked, no job.
        let denied = [
            ask("b", "documents.patch"),
            msg(
                "tool",
                Some("denied by policy: denied by user: 【未完成】…"),
                json!([]),
                Some("b"),
            ),
            msg("assistant", Some("已保存为新文档《x》"), json!([]), None),
        ];
        assert_eq!(
            run_documents(&denied),
            Some(RunDocuments {
                attempted: true,
                jobs: vec![],
                failed: vec![],
                revisions: vec![]
            })
        );
        // The module's own refusal and an error: asked, no job.
        let refusals = [
            ask("c", "documents.patch"),
            msg("tool", Some(refused), json!([]), Some("c")),
            ask("d", "documents.compose"),
            msg("tool", Some("tool error: failed: {}"), json!([]), Some("d")),
        ];
        assert_eq!(
            run_documents(&refusals),
            Some(RunDocuments {
                attempted: true,
                jobs: vec![],
                failed: vec![],
                revisions: vec![]
            })
        );
        // Sent back, then retried right: the job.
        let retried = [
            ask("e", "documents.patch"),
            msg("tool", Some(refused), json!([]), Some("e")),
            ask("f", "documents.patch"),
            msg("tool", Some(job), json!([]), Some("f")),
        ];
        assert_eq!(
            run_documents(&retried),
            Some(RunDocuments {
                attempted: true,
                jobs: vec!["job_1".into()],
                failed: vec![],
                revisions: vec![]
            })
        );
        // PR-Daemon #1986 Low 1: the same call id reused, a read then a write:
        // each result goes with the call just before it.
        let reused = [
            ask("x", "documents.patch"),
            msg("tool", Some(job), json!([]), Some("x")),
            ask("x", "documents.paragraphs"),
            msg("tool", Some("{}"), json!([]), Some("x")),
        ];
        assert_eq!(
            run_documents(&reused),
            Some(RunDocuments {
                attempted: true,
                jobs: vec!["job_1".into()],
                failed: vec![],
                revisions: vec![]
            })
        );
        let reused_back = [
            ask("y", "documents.paragraphs"),
            msg("tool", Some("{}"), json!([]), Some("y")),
            ask("y", "documents.patch"),
            msg("tool", Some(refused), json!([]), Some("y")),
        ];
        assert_eq!(
            run_documents(&reused_back),
            Some(RunDocuments {
                attempted: true,
                jobs: vec![],
                failed: vec![],
                revisions: vec![]
            })
        );
        // General 0.6.94: two documents in one run, A made, B refused by the
        // module (a pending revision): both told. A's earlier refusal is not
        // a failure once A was made.
        let to = |id: &str, doc: &str| {
            msg(
                "assistant",
                None,
                json!([{ "id": id, "name": "documents.patch",
                         "arguments": format!("{{\"document_id\": \"{doc}\", \"edits\": []}}") }]),
                None,
            )
        };
        let two = [
            to("g", "doc_A"),
            msg("tool", Some(refused), json!([]), Some("g")),
            to("h", "doc_A"),
            msg("tool", Some(job), json!([]), Some("h")),
            to("i", "doc_B"),
            msg(
                "tool",
                Some(
                    r#"{"kind":"completed","payload":{"written":false,"reason":"invalid_request"}}"#,
                ),
                json!([]),
                Some("i"),
            ),
            to("j", "doc_B"),
            msg("tool", Some("tool error: failed: {}"), json!([]), Some("j")),
        ];
        assert_eq!(
            run_documents(&two),
            Some(RunDocuments {
                attempted: true,
                jobs: vec!["job_1".into()],
                failed: vec!["doc_B".into()],
                revisions: vec![]
            })
        );
        // PR-Daemon #1994 B1: refused under its file name, made under its id:
        // one document, made. The module's answers say which id a name is.
        let named = [
            msg(
                "assistant",
                None,
                json!([{ "id": "p", "name": "documents.paragraphs", "arguments": { "document_id": "合同.docx" } }]),
                None,
            ),
            msg(
                "tool",
                Some(r#"{"kind":"completed","payload":{"document_id":"doc_X","paragraphs":[]}}"#),
                json!([]),
                Some("p"),
            ),
            to("q", "合同.docx"),
            msg(
                "tool",
                Some("denied by policy: denied by user: 【未完成】…"),
                json!([]),
                Some("q"),
            ),
            to("r", "doc_X"),
            msg(
                "tool",
                Some(
                    r#"{"kind":"completed","payload":{"job_id":"job_9","source_document_id":"doc_X"}}"#,
                ),
                json!([]),
                Some("r"),
            ),
        ];
        assert_eq!(
            run_documents(&named),
            Some(RunDocuments {
                attempted: true,
                jobs: vec!["job_9".into()],
                failed: vec![],
                revisions: vec![]
            })
        );
        // The same the other way: the write's own answer names the document.
        let named_write = [
            to("s", "合同.docx"),
            msg(
                "tool",
                Some(
                    r#"{"kind":"completed","payload":{"written":false,"source_document_id":"doc_X"}}"#,
                ),
                json!([]),
                Some("s"),
            ),
            to("t", "doc_X"),
            msg(
                "tool",
                Some(r#"{"kind":"completed","payload":{"job_id":"job_9"}}"#),
                json!([]),
                Some("t"),
            ),
        ];
        assert_eq!(run_documents(&named_write).map(|d| d.failed), Some(vec![]));
        // A compose names its new document by title.
        let compose = [
            msg(
                "assistant",
                None,
                json!([{ "id": "k", "name": "documents.compose", "arguments": { "title": "周报" } }]),
                None,
            ),
            msg("tool", Some("tool error: failed: {}"), json!([]), Some("k")),
        ];
        assert_eq!(
            run_documents(&compose).map(|d| d.failed),
            Some(vec!["周报".to_owned()])
        );
        // fill and a later write operation are writes too.
        assert!(is_document_write("documents.fill") && is_document_write("documents.delete"));
        // L6-F2: a delete that went through is not 「没有改动」; a denied one is.
        let delete = |id: &str, result: &str| {
            vec![
                msg(
                    "assistant",
                    None,
                    json!([{ "id": id, "name": "documents.delete", "arguments": { "document_id": "doc_A" } }]),
                    None,
                ),
                msg("tool", Some(result), json!([]), Some(id)),
            ]
        };
        let done = delete(
            "d1",
            r#"{"kind":"completed","payload":{"deleted":true,"document_id":"doc_A"}}"#,
        );
        assert_eq!(run_documents(&done), None);
        let denied = delete("d2", "denied by user: 不删");
        assert_eq!(
            run_documents(&denied).map(|d| d.failed),
            Some(vec!["doc_A".to_owned()])
        );
        // PR-Daemon #2026 ①: a file name refused before any card, then the id
        // (with or without a get between), or a refusal then an approval of
        // the same id: the delete went through, nothing reads as unchanged.
        let refused = delete(
            "d3",
            "tool error: invalid: documents.delete: the argument \"document_id\" is not in the form it needs (its id); call it again with such a value",
        );
        let mut by_name = refused.clone();
        by_name[0].tool_calls = json!([{ "id": "d3", "name": "documents.delete", "arguments": { "document_id": "合同.pdf" } }]);
        let get = vec![
            msg(
                "assistant",
                None,
                json!([{ "id": "g", "name": "documents.get", "arguments": { "document_id": "合同.pdf" } }]),
                None,
            ),
            msg(
                "tool",
                Some(r#"{"kind":"completed","payload":{"document_id":"doc_A"}}"#),
                json!([]),
                Some("g"),
            ),
        ];
        for between in [vec![], get] {
            let thread: Vec<_> = by_name
                .iter()
                .chain(between.iter())
                .chain(done.iter())
                .cloned()
                .collect();
            assert_eq!(run_documents(&thread), None);
        }
        let again: Vec<_> = denied.iter().chain(done.iter()).cloned().collect();
        assert_eq!(run_documents(&again), None);
        // An approved delete the kernel could not run afterwards still counts.
        let lost = delete("d4", "tool error: invalid: unknown tool: documents.delete");
        assert_eq!(
            run_documents(&lost).map(|d| d.failed),
            Some(vec!["doc_A".to_owned()])
        );
    }

    /// L6-F5: a rewrite saved as the original's next version is a write
    /// that went through (no import job): it is listed with its version,
    /// and an earlier denied try at the same document is settled by it.
    #[test]
    fn a_write_saved_as_a_new_version_is_made_not_unchanged() {
        let to = |id: &str, doc: &str| {
            msg(
                "assistant",
                None,
                json!([{ "id": id, "name": "documents.patch", "arguments": { "document_id": doc } }]),
                None,
            )
        };
        let saved = r#"{"kind":"completed","payload":{"document_id":"doc_X","title":"合同.docx","revision":2,"previous_revision":1,"committed":true,"saved_as":"new_revision","source_document_id":"doc_X"}}"#;
        let run = [
            to("a", "合同.docx"),
            msg(
                "tool",
                Some("denied by policy: denied by user: 不对"),
                json!([]),
                Some("a"),
            ),
            to("b", "合同.docx"),
            msg("tool", Some(saved), json!([]), Some("b")),
        ];
        assert_eq!(
            run_documents(&run),
            Some(RunDocuments {
                attempted: true,
                jobs: vec![],
                failed: vec![],
                revisions: vec![SavedRevision {
                    document_id: "doc_X".into(),
                    title: "合同.docx".into(),
                    revision: 2,
                }],
            })
        );
        let shown = serde_json::to_value(run_documents(&run)).ok();
        assert_eq!(
            shown.as_ref().map(|v| &v["revisions"][0]["revision"]),
            Some(&json!(2))
        );
        // Without one, the field is left out, as an older daemon's answer.
        let none = serde_json::to_value(run_documents(&[to("c", "doc_Y")])).ok();
        assert!(none.is_some_and(|v| v.get("revisions").is_none()));
    }

    /// PR-Daemon #2034 Medium: a save whose content equals the head wrote
    /// nothing (`committed: false`); it is no saved version, and the run
    /// still reads as unchanged.
    #[test]
    fn a_save_that_wrote_nothing_is_not_a_saved_version() {
        let same = r#"{"kind":"completed","payload":{"document_id":"doc_X","title":"合同.docx","revision":1,"previous_revision":1,"committed":false,"saved_as":"new_revision","source_document_id":"doc_X"}}"#;
        let run = [
            msg(
                "assistant",
                None,
                json!([{ "id": "a", "name": "documents.fill", "arguments": { "document_id": "doc_X" } }]),
                None,
            ),
            msg("tool", Some(same), json!([]), Some("a")),
        ];
        let got = run_documents(&run);
        assert!(
            got.as_ref()
                .is_some_and(|d| d.revisions.is_empty() && d.jobs.is_empty())
        );
    }

    /// PR-Daemon #1979 Low: every documents operation the module declares is
    /// classed by its own risk: a read the module declares `read` is in
    /// `DOCUMENT_READS`, every other one is a write. A new read-only operation
    /// left out of the list turns this red instead of a red line under answers.
    #[test]
    fn every_declared_documents_operation_is_classed_by_its_risk() {
        let manifest = include_str!("../../agent24-documents/domain-os.yml");
        let mut op = None;
        let mut seen = 0;
        for line in manifest.lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix("- operation:") {
                op = Some(name.trim().to_owned());
            } else if let Some(risk) = line.strip_prefix("risk:")
                && let Some(name) = op.take()
            {
                let read = risk.trim() == "read";
                assert_eq!(
                    !is_document_write(&format!("documents.{name}")),
                    read,
                    "documents.{name} is declared {risk}"
                );
                seen += 1;
            }
        }
        assert!(seen >= 7, "{seen}");
        assert!(!is_document_write("documents.get") && !is_document_write("knowledge_search"));
    }
}
