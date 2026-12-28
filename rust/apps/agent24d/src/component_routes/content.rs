//! Downloadable content of a resident component, for any component whose lock
//! declares it. The daemon owns each download; clients poll the collection for
//! progress. None of these calls starts or stops the component.

use agent24_components::resident::{ContentError, ContentStatus};
use agent24_domain::http::error_response;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::server::AppState;

fn not_found(message: &str) -> Response {
    error_response(StatusCode::NOT_FOUND, "not_found", message)
}

fn unknown_component() -> Response {
    not_found("No component with a resident lock has this id")
}

pub async fn list(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(component) = state.resident_components.get(&id) else {
        return unknown_component();
    };
    match component.content_status() {
        Some(status) => Json(status).into_response(),
        None => not_found(&ContentError::NotDeclared.to_string()),
    }
}

fn respond(result: Result<ContentStatus, ContentError>, starting: bool) -> Response {
    let (code, kind, error) = match result {
        Ok(status) => {
            let code = if starting && status.download.is_some() {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            return (code, Json(status)).into_response();
        }
        Err(e @ (ContentError::NotDeclared | ContentError::UnknownItem(_))) => {
            (StatusCode::NOT_FOUND, "not_found", e)
        }
        Err(e @ ContentError::Busy) => (StatusCode::CONFLICT, "content_download_in_progress", e),
        Err(e @ ContentError::ShuttingDown) => {
            (StatusCode::SERVICE_UNAVAILABLE, "shutting_down", e)
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "content_storage_failed",
            e,
        ),
    };
    error_response(code, kind, &error.to_string())
}

pub async fn download(
    State(state): State<AppState>,
    Path((id, item)): Path<(String, String)>,
) -> Response {
    match state.resident_components.get(&id) {
        Some(component) => respond(component.start_content_download(&item), true),
        None => unknown_component(),
    }
}

pub async fn cancel(
    State(state): State<AppState>,
    Path((id, item)): Path<(String, String)>,
) -> Response {
    match state.resident_components.get(&id) {
        Some(component) => respond(component.cancel_content_download(&item), false),
        None => unknown_component(),
    }
}

pub async fn remove(
    State(state): State<AppState>,
    Path((id, item)): Path<(String, String)>,
) -> Response {
    match state.resident_components.get(&id) {
        Some(component) => respond(component.remove_content(&item), false),
        None => unknown_component(),
    }
}

fn name_ok(name: &str, max: usize) -> bool {
    (1..=max).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What the presence dialog shows for an elevated removal. Both names are only
/// shown when they have the shape of a lock id and a content id; unknown ones
/// are a 404 at the route.
pub(crate) fn elevation_summary(path: &str) -> Option<String> {
    let (id, item) = path
        .strip_prefix("/api/v1/components/")?
        .split_once("/content/")?;
    if !name_ok(id, 32) || !name_ok(item, 64) {
        return None;
    }
    Some(format!("remove content {item} from the {id} component"))
}

#[cfg(test)]
mod tests;
