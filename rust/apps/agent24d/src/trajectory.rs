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
            let Ok(text) = redact_text(&String::from_utf8_lossy(&snapshot.content)) else {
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

/// How many times a string inside JSON may itself be decoded as JSON. Each
/// decode starts a fresh serde_json parse with its own 128-level limit, so
/// without this cap the recursion below is bounded only by input size.
const MAX_STRING_DECODES: usize = 2;

#[derive(Debug, PartialEq)]
enum ExportError {
    Redact(agent24_redact::RedactError),
    /// JSON is still nested in strings past [`MAX_STRING_DECODES`]. The
    /// sensitive-key walk cannot reach it, so nothing is exported.
    TooNested,
}

impl From<agent24_redact::RedactError> for ExportError {
    fn from(err: agent24_redact::RedactError) -> Self {
        Self::Redact(err)
    }
}

// Scan decoded text, including copies in run input/output, approvals and outcome notes.
fn redact_json(value: &mut Value) -> Result<(), ExportError> {
    redact_value(value, false, 0)
}

fn redact_text(text: &str) -> Result<String, ExportError> {
    redact_text_at(text, 0)
}

/// `decodes` counts the string-in-JSON layers already opened above `text`.
fn redact_text_at(text: &str, decodes: usize) -> Result<String, ExportError> {
    // Check the original UTF-16 length before decoding can split it into smaller leaves.
    if text.len() > agent24_redact::MAX_REDACT_INPUT {
        agent24_redact::scan(text)?;
    }
    // Tool arguments, results and their copies can carry JSON inside a string.
    // A document deeper than serde_json's own limit fails to parse here and
    // gets the plain-text rules, so one parse never recurses past that limit.
    let Ok(mut decoded) = serde_json::from_str::<Value>(text) else {
        return Ok(agent24_redact::redact(text)?.0);
    };
    // Past the cap only a scalar is still handled: it cannot hold more JSON.
    if decodes >= MAX_STRING_DECODES
        && matches!(
            decoded,
            Value::Array(_) | Value::Object(_) | Value::String(_)
        )
    {
        return Err(ExportError::TooNested);
    }
    redact_value(&mut decoded, false, decodes + 1)?;
    Ok(decoded.to_string())
}

fn redact_value(value: &mut Value, sensitive: bool, decodes: usize) -> Result<(), ExportError> {
    use agent24_redact::redact;
    match value {
        Value::String(_) | Value::Number(_) | Value::Null if sensitive => {
            // Keep rejecting oversized text even when the whole leaf is masked.
            if let Value::String(text) = value {
                agent24_redact::scan(text)?;
            }
            *value = Value::String("〔已脱敏·凭据〕".into());
        }
        Value::String(text) => *text = redact_text_at(text, decodes)?,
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
                redact_value(item, sensitive, decodes)?;
            }
        }
        Value::Object(fields) => {
            for (key, mut item) in std::mem::take(fields) {
                redact_value(&mut item, sensitive || sensitive_key(&key)?, decodes)?;
                fields.insert(redact(&key)?.0, item);
            }
        }
        _ => {}
    }
    Ok(())
}

fn sensitive_key(key: &str) -> Result<bool, agent24_redact::RedactError> {
    // Probe R-07's assignment rules independently of the JSON value's type.
    let pair = format!(r#"{key}="x""#);
    Ok(agent24_redact::scan(&pair)?
        .iter()
        .any(|h| h.start == key.len() + 1 && h.end == pair.len()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const MASK: &str = "〔已脱敏·凭据〕";

    #[test]
    fn sensitive_key_masks_array_elements() {
        let mut value = json!({"wrap": {"token": ["hunter4hunter4", 7, true]}});
        assert_eq!(redact_json(&mut value), Ok(()));
        assert_eq!(value, json!({"wrap": {"token": [MASK, MASK, true]}}));
    }

    #[test]
    fn sensitive_key_masks_number() {
        let mut value = json!({"password": 987654321, "count": 987654321});
        assert_eq!(redact_json(&mut value), Ok(()));
        assert_eq!(value, json!({"password": MASK, "count": 987654321}));
    }

    #[test]
    fn sensitive_key_masks_nested_object_leaves() {
        let mut value = json!({"num_secret": {"pin": 987654321, "inner": {"name": "hunter4"}}});
        assert_eq!(redact_json(&mut value), Ok(()));
        assert_eq!(
            value,
            json!({"num_secret": {"pin": MASK, "inner": {"name": MASK}}})
        );
    }

    /// `"["×126 + json string + "]"×126`, `layers` times around a secret.
    fn nested(layers: usize, secret: &str) -> Value {
        let mut value = json!({ "password": secret });
        for _ in 0..layers {
            let mut wrapped = Value::String(value.to_string());
            for _ in 0..126 {
                wrapped = Value::Array(vec![wrapped]);
            }
            value = wrapped;
        }
        value
    }

    /// B2: each string-in-JSON layer used to restart serde_json's depth
    /// limit, so six layers overflowed a 2 MiB stack and aborted the daemon.
    /// Mutation: drop the `MAX_STRING_DECODES` check and the 6- and 8-layer
    /// cases overflow the stack (the test process aborts).
    #[test]
    fn json_nested_in_strings_is_bounded_on_a_small_stack() {
        const SECRET: &str = "hunter4hunter4";
        for layers in [1, 2, 3, 6, 8] {
            let outcome = std::thread::Builder::new()
                .stack_size(2 << 20)
                .spawn(move || {
                    let mut value = nested(layers, SECRET);
                    let result = redact_json(&mut value);
                    (result, value.to_string())
                })
                .unwrap()
                .join()
                .unwrap();
            match outcome {
                (Ok(()), text) => {
                    assert!(layers <= MAX_STRING_DECODES, "{layers}");
                    assert!(!text.contains(SECRET), "{layers}");
                    assert!(text.contains("已脱敏"), "{layers}");
                }
                (Err(err), _) => {
                    assert!(layers > MAX_STRING_DECODES, "{layers}");
                    assert_eq!(err, ExportError::TooNested, "{layers}");
                }
            }
        }
    }

    #[test]
    fn a_scalar_string_past_the_decode_cap_is_still_handled() {
        let mut inner = json!(["42", "true", "plain words"]);
        for _ in 0..MAX_STRING_DECODES {
            inner = Value::String(inner.to_string());
        }
        assert_eq!(redact_json(&mut inner), Ok(()));
    }

    /// One document deeper than serde_json parses is not decoded at all: no
    /// recursion, and the plain-text rules still mask the credential.
    #[test]
    fn json_too_deep_for_one_parse_gets_the_plain_text_rules() {
        let text = format!(
            "{}{}{}",
            "[".repeat(200),
            r#"{"password":"hunter4hunter4"}"#,
            "]".repeat(200)
        );
        assert!(serde_json::from_str::<Value>(&text).is_err());
        let mut value = Value::String(text);
        assert_eq!(redact_json(&mut value), Ok(()));
        assert!(!value.to_string().contains("hunter4hunter4"));
    }
}
