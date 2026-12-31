//! `GET /api/v1/models/recommendation` and `GET /api/v1/models/local`: read from
//! the model gateway, found by capability (SW-4). Agent24 keeps no model table,
//! runs no CLI for these and never names a model of its own when the gateway is
//! not serving. `source` is the providing component's id, or null.

use crate::server::AppState;
use agent24_components::ComponentState;
use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};

#[derive(serde::Deserialize)]
pub struct RecommendationQuery {
    role: String,
}

/// The three answers of `GET /api/v1/models/recommendation`.
#[derive(Debug, PartialEq)]
pub(crate) enum Recommendation {
    /// The gateway answered; its document is passed through untouched.
    Ready {
        source: Option<String>,
        recommendation: serde_json::Value,
    },
    /// The gateway is installing, starting or restarting: ask again.
    Starting,
    /// Not serving and not on its way there. The reason says why
    /// (`not_installed`, `stopped`, `failed`, `request_failed`, …).
    Unavailable(String),
}

impl Recommendation {
    pub(crate) fn body(self) -> serde_json::Value {
        match self {
            Self::Ready {
                source,
                recommendation,
            } => serde_json::json!({
                "status": "ready", "source": source, "recommendation": recommendation,
            }),
            Self::Starting => serde_json::json!({
                "status": "starting", "source": null, "recommendation": null,
            }),
            Self::Unavailable(reason) => serde_json::json!({
                "status": "unavailable", "source": null, "recommendation": null, "reason": reason,
            }),
        }
    }
}

/// The providing component's id and whether it is degraded, when a lock provides
/// the gateway.
fn provider(state: &AppState) -> (Option<String>, bool) {
    match crate::gateway_source::provider(&state.resident_components) {
        Some(component) => (
            Some(component.lock().id.clone()),
            component.status().state == ComponentState::Degraded,
        ),
        None => (None, false),
    }
}

/// Why a read did not answer: what the gateway's state says, else `request_failed`.
pub(crate) fn failed(error: &agent24_models::ModelError, degraded: bool) -> Recommendation {
    if agent24_models::is_starting(error) || degraded {
        return Recommendation::Starting;
    }
    match error {
        agent24_models::ModelError::Unavailable(message) => message
            .strip_prefix(agent24_models::UNAVAILABLE)
            .and_then(|rest| rest.strip_prefix(": "))
            .filter(|reason| {
                !reason.is_empty()
                    && reason
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
            .map_or_else(
                || Recommendation::Unavailable("request_failed".into()),
                |reason| Recommendation::Unavailable(reason.to_owned()),
            ),
        _ => Recommendation::Unavailable("request_failed".into()),
    }
}

/// The chat recommendation from the gateway, or why there is none.
pub(crate) async fn chat_recommendation(state: &AppState) -> Recommendation {
    let (source, degraded) = provider(state);
    let gateway = match state.router.model_gateway() {
        Ok(gateway) => gateway,
        Err(_) => return Recommendation::Unavailable("no_provider".into()),
    };
    let cancel = state.shutdown.child_token();
    match gateway.chat_recommendation(&cancel).await {
        Ok(recommendation) => Recommendation::Ready {
            source,
            recommendation,
        },
        Err(error) => failed(&error, degraded),
    }
}

pub async fn model_recommendation(
    State(state): State<AppState>,
    Query(query): Query<RecommendationQuery>,
) -> Response {
    if query.role != "chat" {
        return crate::server::error_response(
            axum::http::StatusCode::BAD_REQUEST,
            "unsupported_role",
            "only chat is supported",
        );
    }
    Json(chat_recommendation(&state).await.body()).into_response()
}

/// The gateway's local model list; `{source: null, models: null}` when it cannot be read.
pub async fn local_models(State(state): State<AppState>) -> Response {
    let (source, _) = provider(&state);
    if let Ok(gateway) = state.router.model_gateway() {
        let cancel = state.shutdown.child_token();
        if let Ok(value) = gateway.local_models(&cancel).await {
            return Json(serde_json::json!({"source": source, "models": value["models"]}))
                .into_response();
        }
    }
    Json(serde_json::json!({"source": null, "models": null})).into_response()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use agent24_models::ModelError;

    #[test]
    fn a_failed_read_is_reported_by_the_gateway_state() {
        assert_eq!(
            failed(&agent24_models::starting("restarting"), false),
            Recommendation::Starting
        );
        assert_eq!(
            failed(&agent24_models::unavailable("stopped"), false),
            Recommendation::Unavailable("stopped".into())
        );
        assert_eq!(
            failed(&agent24_models::unavailable("not_installed"), false),
            Recommendation::Unavailable("not_installed".into())
        );
        // Degraded: the gateway is up but cannot serve this yet.
        assert_eq!(
            failed(&ModelError::Provider("bad".into()), true),
            Recommendation::Starting
        );
        assert_eq!(
            failed(&ModelError::Provider("bad".into()), false),
            Recommendation::Unavailable("request_failed".into())
        );
    }

    #[test]
    fn bodies_carry_the_provider_id_only_when_ready() {
        let body = Recommendation::Ready {
            source: Some("gw".into()),
            recommendation: serde_json::json!({"model_id": "m"}),
        }
        .body();
        assert_eq!(body["status"], "ready");
        assert_eq!(body["source"], "gw");
        assert_eq!(body["recommendation"]["model_id"], "m");
        let body = Recommendation::Starting.body();
        assert!(body["source"].is_null() && body["recommendation"].is_null());
        let body = Recommendation::Unavailable("stopped".into()).body();
        assert_eq!(body["reason"], "stopped");
    }
}
