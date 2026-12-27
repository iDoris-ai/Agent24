use agent24_store::Store;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::server::{AppState, error_response};

pub async fn get_run_trajectory(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match trajectory(&state.store, &id).await {
        Ok(Some(value)) => Json(value).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "not_found", &format!("run {id}")),
        Err(err) => {
            tracing::error!("store error: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "storage error",
            )
        }
    }
}

async fn trajectory(store: &Store, id: &str) -> agent24_store::Result<Option<Value>> {
    let Some(run) = store.get_run(id).await? else {
        return Ok(None);
    };
    let messages: Vec<_> = store
        .list_run_messages(id)
        .await?
        .into_iter()
        .map(|m| {
            json!({
                "run_id": m.run_id, "seq": m.seq, "role": m.role, "content": m.content,
                "tool_calls": m.tool_calls, "tool_call_id": m.tool_call_id, "created_at": m.created_at,
            })
        })
        .collect();
    let tool_calls = store.list_tool_calls(id).await?;
    let mut approvals = store.list_approvals(None).await?;
    approvals.retain(|a| a.run_id == id);
    let skill_pin = store.get_run_skill_pin(id).await?.map(|skill| {
        let pin = skill.pin;
        json!({
            "run_id": pin.run_id, "skill_id": pin.skill_id, "body_revision_id": pin.body_revision_id,
            "content_digest": pin.content_digest, "origin": pin.origin.as_str(),
            "providers_json": pin.providers_json, "content": skill.content,
        })
    });
    Ok(Some(json!({
        "format": "agent24.trajectory", "version": 1, "run": run,
        "messages": messages, "tool_calls": tool_calls, "approvals": approvals, "skill_pin": skill_pin,
    })))
}
