use agent24_core::util::ulid;
use agent24_protocol::Session;
use agent24_store::ChatTurn;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use crate::capabilities::{Audience, Authorization, Operation};
use crate::server::{AppState, error_response};

#[derive(Deserialize)]
struct History {
    format: String,
    version: u32,
    id: String,
    title: String,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    messages: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
enum Message {
    User {
        content: String,
        at: String,
    },
    Assistant {
        content: String,
        at: String,
        run_id: Option<String>,
    },
}

pub async fn import_session(
    State(state): State<AppState>,
    auth: Option<Extension<Authorization>>,
    req: Request<Body>,
) -> Response {
    // SessionCreate is checked by the router. The result also reveals session
    // existence and linking a run requires access to existing runs.
    if let Some(Extension(auth)) = auth
        && auth.claims.audience != Audience::ProductHost
        && ![
            Operation::SessionRead,
            Operation::RunCreate,
            Operation::RunRead,
        ]
        .iter()
        .all(|op| auth.claims.allowed_operations.contains(op))
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "session or run access denied",
        );
    }
    let Ok(bytes) = to_bytes(req.into_body(), 8 * 1024 * 1024).await else {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "chat history exceeds 8 MiB",
        );
    };
    let invalid = || {
        error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "expected desktop chat history v3",
        )
    };
    let Ok(history) = serde_json::from_slice::<History>(&bytes) else {
        return invalid();
    };
    if history.format != "agent24.desktop.chat-history"
        || history.version != 3
        || !history.id.strip_prefix("chat_").is_some_and(|id| {
            (1..=80).contains(&id.len())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
    {
        return invalid();
    }
    let session = Session {
        id: history.id,
        title: history.title,
        channel: "desktop".into(),
        workspace_id: None,
        created_at: history.created_at,
        updated_at: history.updated_at,
        archived_at: history.archived_at,
    };
    let turns: Vec<_> = history
        .messages
        .windows(2)
        .filter_map(|pair| match pair {
            [
                Message::User {
                    content: prompt,
                    at: started_at,
                },
                Message::Assistant {
                    content: reply,
                    at: ended_at,
                    run_id,
                },
            ] => Some(ChatTurn {
                run_id: run_id.clone().unwrap_or_else(|| format!("run_{}", ulid())),
                prompt,
                reply,
                started_at,
                ended_at,
            }),
            _ => None,
        })
        .collect();
    let status = match state.store.import_chat_session(&session, &turns).await {
        Ok(true) => "imported",
        Ok(false) => "already_exists",
        Err(err) => return crate::runs::map_store_error(err),
    };
    Json(serde_json::json!({"id":session.id,"status":status})).into_response()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::capabilities::{Operation, first_party::test_peer, unix_now};
    use crate::enroll_api::EnrollAuthority;
    use crate::server::{
        AppState, build_router,
        tests::{capability_state, state},
    };

    fn record() -> Value {
        json!({
            "format":"agent24.desktop.chat-history", "version":3, "id":"chat_old", "title":"旧对话",
            "created_at":"2026-11-01T00:00:00Z", "updated_at":"2026-11-01T00:00:05Z",
            "archived_at":"2026-11-01T00:00:05Z", "title_source":"prompt", "group_id":null,
            "runs":[], "pending":[], "initiator":"user", "unseen":[],
            "messages":[
                {"role":"user","content":"未送达","delivered":false,"at":"2026-11-01T00:00:00Z"},
                {"role":"user","content":"一","delivered":true,"at":"2026-11-01T00:00:01Z"},
                {"role":"assistant","content":"甲","run_id":null,"latency":null,"at":"2026-11-01T00:00:02Z"},
                {"role":"user","content":"二","delivered":true,"at":"2026-11-01T00:00:03Z"},
                {"role":"assistant","content":"乙","run_id":"run_old","latency":null,"at":"2026-11-01T00:00:04Z"}
            ]
        })
    }

    async fn post(state: &AppState, token: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::post("/api/v1/sessions/import")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = build_router(state.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn importing_twice_is_idempotent() {
        let state = state().await;
        assert_eq!(
            post(&state, "testtoken", record()).await,
            (StatusCode::OK, json!({"id":"chat_old","status":"imported"}))
        );
        let mut changed = record();
        changed["title"] = json!("覆盖");
        assert_eq!(
            post(&state, "testtoken", changed).await,
            (
                StatusCode::OK,
                json!({"id":"chat_old","status":"already_exists"})
            )
        );
        let session = state.store.get_session("chat_old").await.unwrap().unwrap();
        assert_eq!(session.title, "旧对话");
        assert_eq!(session.archived_at.as_deref(), Some("2026-11-01T00:00:05Z"));
        let runs = state.store.list_runs(None).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].status, agent24_protocol::RunStatus::Completed);
        assert_eq!(runs[0].ended_at.as_deref(), Some("2026-11-01T00:00:04Z"));
    }

    #[tokio::test]
    async fn an_imported_conversation_reads_back_through_session_messages() {
        let state = state().await;
        assert_eq!(post(&state, "testtoken", record()).await.0, StatusCode::OK);
        let req = Request::get("/api/v1/sessions/chat_old/messages")
            .header("authorization", "Bearer testtoken")
            .body(Body::empty())
            .unwrap();
        let res = build_router(state).oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        for (message, original) in messages
            .iter()
            .zip(&record()["messages"].as_array().unwrap()[1..])
        {
            assert_eq!(message["content"], original["content"]);
            assert_eq!(message["role"], original["role"]);
            assert_eq!(message["created_at"], original["at"]);
        }
        assert_eq!(messages[3]["run_id"], "run_old");
    }

    #[tokio::test]
    async fn import_links_an_existing_run_without_replacing_it() {
        let state = state().await;
        sqlx::query("INSERT INTO runs (id,status,input,usage,created_at) VALUES ('run_old','completed','{\"prompt\":\"original\"}','{\"prompt_tokens\":0,\"completion_tokens\":0,\"total_tokens\":0}','2026-11-01T00:00:03Z')")
            .execute(agent24_store::test_hooks::pool(&state.store)).await.unwrap();
        assert_eq!(post(&state, "testtoken", record()).await.0, StatusCode::OK);
        let runs = state.store.list_runs(None).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].session_id.as_deref(), Some("chat_old"));
        assert_eq!(runs[0].input.prompt, "original");
    }

    #[tokio::test]
    async fn import_cannot_attach_a_workspace_run() {
        let state = state().await;
        sqlx::raw_sql(r#"
            INSERT INTO workspaces
                (id, kind, state, provenance_source, writeback_policy, lifecycle_owner_kind,
                 lifecycle_owner_ref, concurrency_policy, created_at, expires_at, revision,
                 canonical_root, root_generation, root_identity_kind, unix_device, unix_inode)
            VALUES
                ('ws_01J5M4Q2Y7N8P9R0S1T2V3W4X5', 'orchestrator_scratch', 'active', 'test',
                 'external', 'orchestrator', 'owner', 'serial', '2026-09-19T00:00:00.000Z',
                 '2026-09-19T00:01:00.000Z', 1, '/scratch', 'g1', 'unix',
                 X'0101010101010101', X'0202020202020202');
            INSERT INTO runs (id,workspace_id,status,input,usage,created_at)
            SELECT 'run_old',id,'completed',json_object('workspace_id',id,'prompt','original'),
                '{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}',created_at FROM workspaces;
        "#).execute(agent24_store::test_hooks::pool(&state.store)).await.unwrap();
        assert_eq!(
            post(&state, "testtoken", record()).await.0,
            StatusCode::CONFLICT
        );
        assert!(state.store.get_session("chat_old").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn import_cannot_move_a_run_between_sessions() {
        let state = state().await;
        assert_eq!(post(&state, "testtoken", record()).await.0, StatusCode::OK);
        let mut other = record();
        other["id"] = json!("chat_other");
        assert_eq!(
            post(&state, "testtoken", other).await.0,
            StatusCode::CONFLICT
        );
        assert!(
            state
                .store
                .get_session("chat_other")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(state.store.list_runs(None).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn import_accepts_only_desktop_v3_chat_ids() {
        let state = state().await;
        let mut accepted = Vec::new();
        for (key, value) in [
            ("version", json!(1)),
            ("version", json!(2)),
            ("format", json!("other")),
            ("id", json!("sess_a")),
            ("id", json!(format!("chat_{}", "a".repeat(81)))),
        ] {
            let mut body = record();
            body[key] = value;
            if post(&state, "testtoken", body).await.0 != StatusCode::BAD_REQUEST {
                accepted.push(key);
            }
        }
        assert_eq!(accepted, Vec::<&str>::new());
        assert!(state.store.list_sessions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn import_limits_body_to_desktop_file_size() {
        let state = state().await;
        let mut body = record();
        body["messages"][1]["content"] = json!("a".repeat(8 * 1024 * 1024));
        assert_eq!(
            post(&state, "testtoken", body.clone()).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        body["messages"][1]["content"] = json!("a".repeat(1024 * 1024));
        assert_eq!(post(&state, "testtoken", body).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn import_requires_session_and_run_read_and_create() {
        use Operation::{RunCreate, RunRead, SessionCreate, SessionRead};
        let (state, _, _) = capability_state().await;
        let store = state.capabilities.as_ref().unwrap();
        let shell = state
            .first_party
            .as_ref()
            .unwrap()
            .issue(&test_peer("daemon-test"))
            .unwrap();
        let auth = store
            .authenticate_bearer(&shell.secret, unix_now())
            .unwrap();
        let mut allowed = Vec::new();
        for op in [SessionCreate, SessionRead, RunCreate, RunRead] {
            let mut claims = auth.claims.clone();
            claims.capability_id = format!("missing-{op:?}");
            claims.allowed_operations.remove(&op);
            let token = store.insert(claims).unwrap().into_bearer_parts().0;
            if post(&state, &token, record()).await.0 != StatusCode::FORBIDDEN {
                allowed.push(op);
            }
        }
        assert_eq!(allowed, Vec::<Operation>::new());
        assert_eq!(
            post(&state, &shell.secret, record()).await.0,
            StatusCode::OK
        );
    }
}
