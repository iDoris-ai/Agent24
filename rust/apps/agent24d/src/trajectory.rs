use agent24_protocol::state_file::AuthMode;
use agent24_store::Store;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::{Value, json};

use crate::capabilities::{Audience, Authorization, Operation};
use crate::server::{AppState, error_response};

#[derive(serde::Deserialize)]
pub struct TrajectoryQuery {
    #[serde(default)]
    redacted: bool,
}

pub async fn get_run_trajectory(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TrajectoryQuery>,
    authorization: Option<Extension<Authorization>>,
) -> Response {
    let allows = |op| match &authorization {
        Some(Extension(auth)) => {
            auth.claims.audience == Audience::ProductHost
                || auth.claims.allowed_operations.contains(&op)
        }
        None => state.auth_mode == AuthMode::LegacySingleToken,
    };
    match trajectory(&state.store, &id, allows, query.redacted).await {
        Ok(response) => response,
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
    redacted: bool,
) -> agent24_store::Result<Response> {
    let Some(run) = store.get_run(id).await? else {
        return Ok(error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("run {id}"),
        ));
    };
    let mut skill = if redacted || allows(Operation::SkillsRead) {
        store.get_run_skill_pin(id).await?
    } else {
        None
    };
    if redacted {
        let Some(snapshot) = &mut skill else {
            return Ok(error_response(
                StatusCode::FORBIDDEN,
                "skill_required",
                "无技能运行不提供脱敏导出",
            ));
        };
        if crate::skill_routes::trajectory_consent_at(store, &snapshot.pin.skill_id)
            .await?
            .is_none()
        {
            return Ok(error_response(
                StatusCode::FORBIDDEN,
                "trajectory_consent_required",
                "此技能尚未同意轨迹脱敏导出",
            ));
        }
        // The pin serializes as bytes, outside the JSON string walk below.
        if allows(Operation::SkillsRead) {
            let Ok((text, _)) = agent24_redact::redact(&String::from_utf8_lossy(&snapshot.content))
            else {
                return Ok(redaction_failed());
            };
            snapshot.content = text.into_bytes();
        }
    }
    let mut messages = store.list_run_messages(id).await?;
    let mut omitted = Vec::new();
    if !allows(Operation::SkillsRead) {
        skill = None;
        omitted.push("skill_pin");
        // Snapshot messages and their origins commit together. Match by seq,
        // since other system messages (e.g. pause notices) stay readable.
        let skill_seqs = store.skill_text_message_seqs(id).await?;
        let mut omitted_text = false;
        for message in &mut messages {
            if skill_seqs.contains(&message.seq) {
                message.content = Some("[skill_text omitted]".into());
                omitted_text = true;
            }
        }
        if omitted_text {
            omitted.push("skill_text");
        }
    }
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
    let mut result = json!({
        "outcome": outcome,
        "format": "agent24.trajectory", "version": 1, "run": run, "omitted": omitted,
        "messages": messages, "tool_calls": tool_calls, "approvals": approvals, "skill_pin": skill_pin,
    });
    if redacted {
        if redact_json(&mut result).is_err() {
            return Ok(redaction_failed());
        }
        result["redacted"] = true.into();
    }
    Ok(Json(result).into_response())
}

fn redaction_failed() -> Response {
    error_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        "redaction_failed",
        "无法完成脱敏，已拒绝导出",
    )
}

// Scan decoded text, including copies in run input/output, approvals and outcome notes.
fn redact_json(value: &mut Value) -> Result<(), agent24_redact::RedactError> {
    use agent24_redact::redact;
    match value {
        Value::String(text) => *text = redact(text)?.0,
        // Tool arguments can encode a phone or card as a number. Skip small
        // integers, including the already scanned skill snapshot's bytes.
        Value::Number(n) if n.as_u64().is_none_or(|v| v > 255) => {
            let (clean, hits) = redact(&n.to_string())?;
            if !hits.is_empty() {
                *value = Value::String(clean);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json(item)?;
            }
        }
        Value::Object(fields) => {
            for (key, mut item) in std::mem::take(fields) {
                // Keep the key for R-07's assignment rules, e.g. password="...".
                if item.is_string() {
                    let pair = format!("{key}={item}");
                    let (clean, hits) = redact(&pair)?;
                    if hits
                        .iter()
                        .any(|h| h.start == key.len() + 1 && h.end == pair.len())
                    {
                        let mark = clean.rsplit_once('=').map_or(&*clean, |(_, v)| v);
                        item = Value::String(mark.to_owned());
                    }
                }
                redact_json(&mut item)?;
                fields.insert(redact(&key)?.0, item);
            }
        }
        _ => {}
    }
    Ok(())
}
