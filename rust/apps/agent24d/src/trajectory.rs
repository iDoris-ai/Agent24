use agent24_protocol::state_file::AuthMode;
use agent24_store::Store;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::{Value, json};

use crate::capabilities::{Audience, Authorization, Operation};
use crate::server::{AppState, error_response};

pub async fn get_run_trajectory(
    State(state): State<AppState>,
    Path(id): Path<String>,
    authorization: Option<Extension<Authorization>>,
) -> Response {
    let allows = |op| match &authorization {
        Some(Extension(auth)) => {
            auth.claims.audience == Audience::ProductHost
                || auth.claims.allowed_operations.contains(&op)
        }
        None => state.auth_mode == AuthMode::LegacySingleToken,
    };
    match trajectory(&state.store, &id, allows).await {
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

async fn trajectory(
    store: &Store,
    id: &str,
    allows: impl Fn(Operation) -> bool,
) -> agent24_store::Result<Option<Value>> {
    let Some(run) = store.get_run(id).await? else {
        return Ok(None);
    };
    let mut messages = store.list_run_messages(id).await?;
    let mut omitted = Vec::new();
    let skill = if allows(Operation::SkillsRead) {
        store.get_run_skill_pin(id).await?
    } else {
        omitted.push("skill_pin");
        // Snapshot messages and their origins commit together. Match by seq,
        // since other system messages (e.g. pause notices) stay readable.
        let skill_seqs = store.skill_text_message_seqs(id).await?;
        let mut redacted = false;
        for message in &mut messages {
            if skill_seqs.contains(&message.seq) {
                message.content = Some("[skill_text omitted]".into());
                redacted = true;
            }
        }
        if redacted {
            omitted.push("skill_text");
        }
        None
    };
    let messages: Vec<_> = messages
        .into_iter()
        .map(|m| {
            json!({
                "run_id": m.run_id, "seq": m.seq, "role": m.role, "content": m.content,
                "tool_calls": m.tool_calls, "tool_call_id": m.tool_call_id, "created_at": m.created_at,
            })
        })
        .collect();
    let tool_calls = store.list_tool_calls(id).await?;
    let skill_pin = skill.map(|skill| {
        let pin = skill.pin;
        json!({
            "run_id": pin.run_id, "skill_id": pin.skill_id, "body_revision_id": pin.body_revision_id,
            "content_digest": pin.content_digest, "origin": pin.origin.as_str(),
            "providers_json": pin.providers_json, "content": skill.content,
        })
    });
    let approvals = if allows(Operation::ApprovalStatusRead) {
        store.list_approvals_for_run(id).await?
    } else {
        omitted.push("approvals");
        Vec::new()
    };
    let outcome = if allows(Operation::RunRead) {
        Some(crate::runs::outcome_label(
            id,
            store.get_run_outcome(id).await?.as_ref(),
        ))
    } else {
        omitted.push("outcome");
        None
    };
    Ok(Some(json!({
        "outcome": outcome,
        "format": "agent24.trajectory", "version": 1, "run": run, "omitted": omitted,
        "messages": messages, "tool_calls": tool_calls, "approvals": approvals, "skill_pin": skill_pin,
    })))
}
