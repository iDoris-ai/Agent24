//! v1 approvals endpoints (C4). Manual body/query parsing throughout — axum
//! extractor rejections would violate the v1 error envelope (SPEC-002).

use agent24_policy::ResolveError;
use agent24_protocol::{ApprovalStatus, Decision};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::routes::read_body_or_response;
use crate::server::{AppState, error_response};

pub async fn list_approvals(State(state): State<AppState>, req: Request<Body>) -> Response {
    let mut dormant = false;
    let mut status: Option<ApprovalStatus> = None;
    if let Some(raw) = req.uri().query() {
        for pair in raw.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key == "dormant" {
                let Ok(flag) = value.parse::<bool>() else {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "invalid dormant filter",
                    );
                };
                dormant = flag;
            } else if key == "status" {
                match serde_json::from_value::<ApprovalStatus>(serde_json::Value::String(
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
    let result = match (dormant, status) {
        (false, _) => state.store.list_approvals(status).await,
        (true, None | Some(ApprovalStatus::Pending)) => state.store.list_dormant_drafts().await,
        (true, _) => Ok(Vec::new()),
    };
    match result {
        Ok(approvals) => Json(serde_json::json!({ "approvals": approvals })).into_response(),
        Err(err) => {
            tracing::error!("list approvals failed: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "storage error",
            )
        }
    }
}

pub async fn get_approval(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_approval(&id).await {
        Ok(Some(approval)) => Json(approval).into_response(),
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("approval {id}"),
        ),
        Err(err) => {
            tracing::error!("get approval failed: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "storage error",
            )
        }
    }
}

pub async fn decide_approval(State(state): State<AppState>, req: Request<Body>) -> Response {
    // Path is parsed manually off the URI: the (Path, Request) extractor
    // combination is fine, but keeping Request whole preserves the shared
    // body-limit helper. URI shape is /api/v1/approvals/{id}.
    let id = req
        .uri()
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let body = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let decision: Decision = match serde_json::from_slice(&body) {
        Ok(d) => d,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("body must be a Decision {{type, reason?}}: {err}"),
            );
        }
    };
    match state.broker.resolve(&id, decision).await {
        Ok(approval) => {
            // H3: if this run was PARKED (its task gone — a restored approval
            // answered after a restart), continue it now off the persisted
            // thread. resume_run is idempotent and a no-op when a live dispatch
            // is already handling this approval (the normal interactive case: the
            // run is in `cancels`), so calling it unconditionally is safe and it
            // returns promptly (it spawns its own supervised task).
            if let Err(err) = state
                .runs
                .resume_run(approval.run_id.clone(), id.clone())
                .await
            {
                tracing::error!("resume after approval {id} failed: {err}");
            }
            Json(approval).into_response()
        }
        Err(ResolveError::NotFound(_)) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("approval {id}"),
        ),
        Err(ResolveError::AlreadyResolved(_)) => error_response(
            StatusCode::CONFLICT,
            "approval_already_resolved",
            &format!("approval {id} was already resolved"),
        ),
        Err(ResolveError::Invalid(msg)) => {
            error_response(StatusCode::BAD_REQUEST, "invalid_request", &msg)
        }
        Err(ResolveError::Store(err)) => {
            tracing::error!("decide approval failed: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "storage error",
            )
        }
    }
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn dormant_list_only_returns_pending_reminded_drafts() {
    let state = crate::server::tests::state().await;
    let pool = agent24_store::test_hooks::pool(&state.store);
    sqlx::raw_sql(
        r#"INSERT INTO runs (id,status,input,usage,created_at) VALUES ('r','completed','{}','{}','2026-12-01');
           INSERT INTO approvals (id,run_id,tool_call_id,kind,summary,payload,available_decisions,status,expires_at,created_at,dormant_at)
           SELECT id,'r',id,kind,'mail.send: ...','{"body":"hello"}','["approve","deny"]',status,'9999-12-31','2026-12-01',dormant_at
           FROM (SELECT 'waiting' id,'scheduled_draft' kind,'pending' status,'2026-12-02' dormant_at
                 UNION ALL SELECT 'fresh','scheduled_draft','pending',NULL
                 UNION ALL SELECT 'done','scheduled_draft','denied','2026-12-02'
                 UNION ALL SELECT 'other','exec','pending','2026-12-02');"#,
    )
    .execute(pool)
    .await
    .unwrap();
    let list = |query: &str| {
        let req = Request::builder()
            .uri(format!("/api/v1/approvals?{query}"))
            .body(Body::empty())
            .unwrap();
        let response = list_approvals(State(state.clone()), req);
        async move {
            let body = axum::body::to_bytes(response.await.into_body(), 4096)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    assert_eq!(
        list("dormant=yes").await["error"]["code"],
        "invalid_request"
    );
    let result = list("dormant=true").await;
    assert_eq!(result["approvals"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["approvals"][0]["id"], "waiting");
    assert_eq!(
        list("status=pending").await["approvals"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        list("status=denied&dormant=true").await["approvals"],
        serde_json::json!([])
    );
}
