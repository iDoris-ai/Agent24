//! SW-4b: a generic, OpenAI-compatible embeddings forward to the model gateway.
//!
//! `POST /api/v1/models/embeddings` sends the input to the gateway provider's
//! `/v1/embeddings` with the embed role's alias. The caller's `model` is
//! ignored: a caller cannot pick another model or reach another gateway route.
//!
//! `POST /api/v1/models/embeddings/tokens` gives the desktop host a bearer that
//! holds only [`Operation::ModelsEmbed`](crate::capabilities::Operation), for a
//! local program that speaks OpenAI embeddings. The kernel's own tokens and the
//! gateway's launch secret never leave the daemon.

use std::sync::Arc;

use agent24_models::{EMBED_DIMS, EMBEDDING_UNBOUND, EmbeddingClient, ModelError};
use agent24_protocol::state_file::AuthMode;
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::capabilities::{Audience, Authorization, unix_now};
use crate::model_routes::{Recommendation, failed};
use crate::server::{AppState, error_response};

/// Most texts one request may carry.
pub(crate) const MAX_EMBED_INPUTS: usize = 256;
/// The model name a client is told to send. The forward ignores it.
pub(crate) const EMBED_MODEL: &str = "embed";

#[derive(Deserialize)]
struct EmbeddingsRequest {
    input: Input,
    #[serde(default)]
    encoding_format: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    One(String),
    Many(Vec<String>),
}

pub async fn embeddings(State(state): State<AppState>, req: Request<Body>) -> Response {
    let body = match agent24_domain::http::read_body_or_response(req).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(request) = serde_json::from_slice::<EmbeddingsRequest>(&body) else {
        return invalid("body must be {\"input\": string | string[]}");
    };
    if request
        .encoding_format
        .as_deref()
        .is_some_and(|format| format != "float")
    {
        return invalid("only encoding_format \"float\" is supported");
    }
    let input = match request.input {
        Input::One(text) => vec![text],
        Input::Many(texts) => texts,
    };
    if input.is_empty() || input.len() > MAX_EMBED_INPUTS {
        return invalid(&format!("input must hold 1 to {MAX_EMBED_INPUTS} texts"));
    }
    if input.iter().any(String::is_empty) {
        return invalid("input texts must not be empty");
    }
    let client = match EmbeddingClient::from_router(Arc::clone(&state.router)) {
        Ok(client) => client,
        Err(error) => return gateway_failure(&error),
    };
    let texts: Vec<&str> = input.iter().map(String::as_str).collect();
    let vectors = match client.embed(&texts).await {
        Ok(vectors) => vectors,
        Err(error) => return gateway_failure(&error),
    };
    let data: Vec<serde_json::Value> = vectors
        .into_iter()
        .enumerate()
        .map(|(index, embedding)| {
            serde_json::json!({"object": "embedding", "index": index, "embedding": embedding})
        })
        .collect();
    Json(serde_json::json!({
        "object": "list",
        "data": data,
        "model": EMBED_MODEL,
        "usage": {"prompt_tokens": 0, "total_tokens": 0},
    }))
    .into_response()
}

/// Desktop host only: ProductHost, or the desktop's own shell in service mode.
/// Refused while embeddings cannot be served, with the forward's own codes.
pub async fn mint_token(
    State(state): State<AppState>,
    authorization: Option<Extension<Authorization>>,
) -> Response {
    let (AuthMode::Capabilities, Some(store)) = (state.auth_mode, state.capabilities.as_ref())
    else {
        return error_response(
            StatusCode::CONFLICT,
            "capability_mode_required",
            "Embedding client tokens require capability auth mode",
        );
    };
    let host = authorization.as_ref().is_some_and(|Extension(auth)| {
        auth.claims.audience == Audience::ProductHost
            || (auth.claims.audience == Audience::FirstPartyShell
                && crate::knowledge_routes::is_desktop_shell(&auth.claims))
    });
    if !host {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Desktop host authority required",
        );
    }
    let available = match EmbeddingClient::from_router(Arc::clone(&state.router)) {
        Ok(client) => client.check_available().await,
        Err(error) => Err(error),
    };
    if let Err(error) = available {
        return gateway_failure(&error);
    }
    let minted = match store.mint_embedding_client(unix_now()) {
        Ok(minted) => minted,
        Err(_) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "host_authority_unavailable",
                "Capability authority unavailable",
            );
        }
    };
    let (token, capability_id, _) = minted.into_bearer_parts();
    tracing::info!(%capability_id, "embedding client token issued");
    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "capability_id": capability_id,
            "token": token,
            "model": EMBED_MODEL,
            "dimension": EMBED_DIMS,
        })),
    )
        .into_response()
}

fn invalid(message: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, "invalid_request", message)
}

/// 503 `starting` (ask again), `embedding_unbound` (the gateway's embed role
/// has no model) or `unavailable` with the gateway's reason code.
fn gateway_failure(error: &ModelError) -> Response {
    let (code, reason, retryable) = match failed(error, false) {
        Recommendation::Starting => ("starting", None, true),
        Recommendation::Unavailable(reason) if reason == EMBEDDING_UNBOUND => {
            ("embedding_unbound", None, false)
        }
        Recommendation::Unavailable(reason) => ("unavailable", Some(reason), false),
        Recommendation::Ready { .. } => ("unavailable", None, false),
    };
    let message = match code {
        "starting" => "The model gateway is starting",
        "embedding_unbound" => "The model gateway has no embedding model bound",
        _ => "Embeddings are unavailable",
    };
    let mut details = serde_json::json!({"retryable": retryable});
    if let Some(reason) = reason {
        details["reason"] = serde_json::Value::String(reason);
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error": {
            "code": code, "message": message, "details": details,
        }})),
    )
        .into_response()
}
