//! Bearer gate layered onto the kernel router by `build_router_with_modules`.

use agent24_protocol::state_file::AuthMode;
use axum::body::Body;
use axum::extract::{MatchedPath, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::route_policy::LegacyElevation;
use crate::server::{AppState, error_response};

/// Bearer-token gate for everything except `GET /api/v1/health`
/// (SPEC-002 §4: health is the only unauthenticated endpoint — method
/// included, so a future POST on the same path never silently bypasses auth).
///
/// # If you are adding a kernel-private header, name it `X-A24-*`
///
/// An out-of-process module is reached through
/// [`agent24_os_proto::proxy`](../../../crates/agent24-os-proto/src/proxy.rs),
/// which strips every `X-A24-*` header in both directions by PREFIX, and strips
/// `Authorization` / `Cookie` from a hand-written list. The prefix rule keeps up
/// on its own; the list does not. A kernel-private header introduced here under
/// any other name reaches modules verbatim, and nothing will report it.
///
/// This note lives beside the auth middleware rather than beside the proxy
/// because the person adding such a header is reading this file
/// (SPEC-ME3-OUT-OF-PROCESS §2.1).
pub(crate) async fn auth(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if req.method() == Method::GET && req.uri().path() == "/api/v1/health" {
        return next.run(req).await;
    }
    match state.auth_mode {
        AuthMode::LegacySingleToken => legacy_auth(state, req, next).await,
        AuthMode::Capabilities => capability_auth(state, req, next).await,
    }
}

/// Routes that only the desktop's ProductHost may call, in any auth mode.
/// Private-key backup and restore, and the inbound allowlist / accept-mode
/// writes (X11-2f). Export lets the caller choose the password that encrypts
/// the key, and restore plants a key of the caller's choosing as one of the
/// user's identities, so a bearer that merely proves "same user, same
/// machine" (the legacy shared token, any FirstPartyShell or Creative token)
/// must not reach it: it would let any local process produce a backup it can
/// decrypt. The Lite's embed-only iDoris key (Loop 9 3c) is a secret of the
/// same kind: only the desktop that launches the Lite receives it. The inbound writes are the same kind of host action: a shell
/// token, even one that could elevate, must not change who is admitted.
fn host_only_route(method: &Method, path: &str) -> bool {
    // Keep every read-dir method host-only, including DELETE (revocation).
    path.strip_prefix("/api/v1/modules/")
        .and_then(|rest| rest.strip_suffix("/read-dir"))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
        || (method == Method::POST
            && (matches!(
                path,
                "/api/v1/comm/identity/export"
                    | "/api/v1/comm/identity/import"
                    | "/api/v1/idoris/lite-embedding"
            ) || is_component_report(path)))
        || (method == Method::PUT
            && matches!(path, "/api/v1/inbound/allowlist" | "/api/v1/inbound/policy"))
}

/// 旧令牌模式对 Elevated 路由的处理写在 route_policy 的每条路由行上
/// （`LegacyElevation`）。未写明的运行时一律按 `Unavailable` 拒绝。
fn legacy_elevation(policy: &super::RoutePolicy) -> LegacyElevation {
    policy.legacy.unwrap_or(LegacyElevation::Unavailable)
}

/// `/api/v1/components/{id}/report`: the desktop's status push (ADR-038 D5).
fn is_component_report(path: &str) -> bool {
    path.strip_prefix("/api/v1/components/")
        .and_then(|rest| rest.strip_suffix("/report"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// The shared token cannot prove presence or desktop authority.
async fn legacy_auth(state: AppState, req: Request<Body>, next: Next) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if bearer
        .is_some_and(|presented| constant_time_eq(presented.as_bytes(), state.token.as_bytes()))
    {
        // A pre-nested bundled proxy is not a route until publish_for_start.
        if state
            .late_board
            .hides(req.uri().path(), &state.module_namespaces)
        {
            return error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route");
        }
        let denial = req
            .extensions()
            .get::<MatchedPath>()
            .and_then(|path| super::route_policy::find_policy(req.method(), path.as_str()))
            .filter(|policy| policy.level == super::AssuranceLevel::Elevated)
            .map(legacy_elevation);
        if denial == Some(LegacyElevation::Unavailable) {
            return error_response(
                StatusCode::FORBIDDEN,
                "elevation_unavailable",
                "Legacy tokens cannot elevate. Use an enrolled first-party session or the desktop host.",
            );
        }
        if denial == Some(LegacyElevation::Forbidden)
            || host_only_route(req.method(), req.uri().path())
        {
            return error_response(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Operation not allowed in this auth mode",
            );
        }
        // Declared module operations apply here too: the table is closed, and
        // the shared token cannot prove presence, so `confirm` is unavailable.
        let caller = match legacy_module_decision(&state, &req) {
            Some(crate::capabilities::RouteDecision::OperationNotDeclared) => {
                return operation_not_declared();
            }
            Some(crate::capabilities::RouteDecision::ModuleOperation { declared, .. })
                if declared.access == agent24_domain::operation::OperationAccess::Confirm =>
            {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "elevation_unavailable",
                    "Legacy tokens cannot elevate. Use an enrolled first-party session or the desktop host.",
                );
            }
            Some(crate::capabilities::RouteDecision::ModuleOperation { declared, .. }) => {
                Some(caller_value("legacy", "everyday", Some(&declared.name)))
            }
            Some(crate::capabilities::RouteDecision::Module { .. }) => {
                Some(caller_value("legacy", "everyday", None))
            }
            _ => None,
        };
        let mut req = req;
        if let Some(caller) = caller {
            req.extensions_mut()
                .insert(agent24_os_proto::proxy::KernelCaller(caller));
        }
        next.run(req).await
    } else {
        error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing or invalid bearer token",
        )
    }
}

/// The route decision for a module path, with its declared operations, in
/// legacy mode. `None` for a path that is not a module route.
fn legacy_module_decision(
    state: &AppState,
    req: &Request<Body>,
) -> Option<crate::capabilities::RouteDecision> {
    let path = req.uri().path();
    let matched = req
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str());
    let (matched, namespaces) =
        crate::late_adopt::decide_view(&state.late_board, &state.module_namespaces, path, matched);
    let operations = state.late_board.module_operations(&state.os_reports, path);
    let decision = crate::capabilities::decide_with_operations(
        req.method(),
        matched,
        path,
        &namespaces,
        operations.as_ref(),
    );
    matches!(
        decision,
        crate::capabilities::RouteDecision::Module { .. }
            | crate::capabilities::RouteDecision::ModuleOperation { .. }
            | crate::capabilities::RouteDecision::OperationNotDeclared
    )
    .then_some(decision)
}

fn operation_not_declared() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "operation_not_declared",
        "This module does not declare that operation",
    )
}

/// The `X-A24-Caller` value (COMPONENT-SPEC-v1 甲.6 #8).
fn caller_value(audience: &str, assurance: &str, op: Option<&str>) -> String {
    match op {
        Some(op) => format!("shell; audience={audience}; assurance={assurance}; op={op}"),
        None => format!("shell; audience={audience}; assurance={assurance}"),
    }
}

/// Method + matched template → operation. Levels are metadata: they are not a
/// deny input (2b). Unknown paths are answered here so a fallback cannot run
/// unauthenticated. HEAD uses the GET row inside [`crate::capabilities::decide`].
/// 404 and 405 come after the bearer is live, so a missing, unknown, or revoked
/// token cannot enumerate routes. Explicit public routes skip that check.
async fn capability_auth(state: AppState, req: Request<Body>, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    // X11-2g: the wechat POST is not a product route. GET on the same path
    // would make `decide` answer 405. A live token gets 404; a missing token
    // still gets 401, so this does not enumerate the route.
    if method == Method::POST && path == "/api/v1/inbound/events" {
        if let Some(denied) = capability_token_rejected(&state, &req) {
            return finish_rejection(&state, denied).await;
        }
        // The dev gate opens the route in both auth modes. The handler, not
        // the catalog operation, accepts only a wechat-bridge component token.
        if !state.dev_wechat_events {
            return error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route");
        }
        return admit_inbound_ingest(state, req, next).await;
    }
    // Same darkness as the wechat POST. A live token sees 404 and nothing is
    // issued. 409 stays the legacy-mode answer when the gate is on.
    if method == Method::POST && path == "/api/v1/capabilities/bridge" && !state.dev_wechat_events {
        if let Some(denied) = capability_token_rejected(&state, &req) {
            return finish_rejection(&state, denied).await;
        }
        return error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route");
    }
    let matched = req
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned());
    let (matched_for_decide, namespaces) = crate::late_adopt::decide_view(
        &state.late_board,
        &state.module_namespaces,
        &path,
        matched.as_deref(),
    );
    let operations = state.late_board.module_operations(&state.os_reports, &path);
    match crate::capabilities::decide_with_operations(
        &method,
        matched_for_decide,
        &path,
        &namespaces,
        operations.as_ref(),
    ) {
        crate::capabilities::RouteDecision::OperationNotDeclared => {
            if let Some(denied) = capability_token_rejected(&state, &req) {
                return finish_rejection(&state, denied).await;
            }
            operation_not_declared()
        }
        crate::capabilities::RouteDecision::UnknownPath => {
            if let Some(denied) = capability_token_rejected(&state, &req) {
                return finish_rejection(&state, denied).await;
            }
            error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route")
        }
        crate::capabilities::RouteDecision::MethodNotAllowed => {
            if let Some(denied) = capability_token_rejected(&state, &req) {
                return finish_rejection(&state, denied).await;
            }
            next.run(req).await
        }
        crate::capabilities::RouteDecision::Mapped(policy)
            if policy.level == crate::capabilities::AssuranceLevel::Public =>
        {
            next.run(req).await
        }
        crate::capabilities::RouteDecision::Mapped(policy) => {
            authorize(
                &state,
                req,
                next,
                policy.operation,
                policy.template,
                &method,
                None,
            )
            .await
        }
        crate::capabilities::RouteDecision::Module { operation, .. } => {
            let template = matched.as_deref().unwrap_or("");
            authorize(&state, req, next, operation, template, &method, None).await
        }
        crate::capabilities::RouteDecision::ModuleOperation {
            operation,
            declared,
            ..
        } => {
            let template = declared.template.clone();
            authorize(
                &state,
                req,
                next,
                operation,
                &template,
                &method,
                Some(&declared),
            )
            .await
        }
    }
}

/// Live bearer, no operation check. `post_wechat_event` checks audience,
/// component id, and `InboundIngest` itself.
async fn admit_inbound_ingest(state: AppState, mut req: Request<Body>, next: Next) -> Response {
    let Some(store) = state.capabilities.as_ref() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "host_authority_unavailable",
            "Capability authority unavailable",
        );
    };
    let Some(bearer) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing or invalid bearer token",
        );
    };
    match store.authenticate_bearer(bearer, crate::capabilities::unix_now()) {
        Ok(authorization) => {
            req.extensions_mut().insert(authorization);
            next.run(req).await
        }
        Err(err) => {
            finish_rejection(
                &state,
                TokenRejection {
                    response: error_response(
                        StatusCode::UNAUTHORIZED,
                        "unauthorized",
                        "Missing or invalid bearer token",
                    ),
                    denial: component_liveness_denial(store, bearer, err),
                },
            )
            .await
        }
    }
}

struct TokenRejection {
    response: Response,
    /// Known component-runtime token that failed liveness. Written after the
    /// borrow of the request ends, so the middleware future stays `Send`.
    denial: Option<(
        crate::capabilities::Authorization,
        agent24_store::CapabilityDenyReason,
    )>,
}

/// Missing, unparseable, unknown, revoked, expired, or stale bearers are 401.
/// A live token returns `None` so the caller can answer 404 or 405.
/// A known component-runtime token that fails liveness also carries a denial
/// to audit. An unknown bearer does not.
fn capability_token_rejected(state: &AppState, req: &Request<Body>) -> Option<TokenRejection> {
    let Some(store) = state.capabilities.as_ref() else {
        return Some(TokenRejection {
            response: error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "host_authority_unavailable",
                "Capability authority unavailable",
            ),
            denial: None,
        });
    };
    let Some(bearer) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return Some(TokenRejection {
            response: error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Missing or invalid bearer token",
            ),
            denial: None,
        });
    };
    match store.authenticate_bearer(bearer, crate::capabilities::unix_now()) {
        Ok(_) => None,
        Err(err) => Some(TokenRejection {
            response: error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Missing or invalid bearer token",
            ),
            denial: component_liveness_denial(store, bearer, err),
        }),
    }
}

/// The id in a shell revoke path is not in this process. ProductHost is
/// not this check: an unknown id there stays the idempotent 200.
fn shell_revoke_target_missing(store: &crate::capabilities::CapabilityStore, path: &str) -> bool {
    let Some(id) = path
        .strip_prefix("/api/v1/capabilities/")
        .and_then(|rest| rest.strip_suffix("/revoke"))
    else {
        return false;
    };
    if id.is_empty() || id.contains('/') {
        return false;
    }
    store.claims_by_id(id).is_none()
}

/// Revoked, expired, or stale component-runtime rows are audited. An unknown
/// bearer is not: `known_component_bearer` returns `None`.
fn component_liveness_denial(
    store: &crate::capabilities::CapabilityStore,
    bearer: &str,
    err: crate::capabilities::CapabilityError,
) -> Option<(
    crate::capabilities::Authorization,
    agent24_store::CapabilityDenyReason,
)> {
    crate::capabilities::bridge::liveness_deny(err).and_then(|reason| {
        store
            .known_component_bearer(bearer)
            .map(|auth| (auth, reason))
    })
}

async fn finish_rejection(state: &AppState, rejection: TokenRejection) -> Response {
    if let Some((authorization, reason)) = rejection.denial
        && let Some(store) = state.capabilities.as_ref()
    {
        crate::capabilities::bridge::write_component_denial(
            store,
            &state.store,
            &authorization,
            reason,
        )
        .await;
    }
    rejection.response
}

/// `declared`: the module operation this request matched, when the module
/// declares a table (COMPONENT-SPEC-v1 甲.6 #8).
async fn authorize(
    state: &AppState,
    mut req: Request<Body>,
    next: Next,
    operation: crate::capabilities::Operation,
    template: &str,
    method: &Method,
    declared: Option<&crate::capabilities::DeclaredOperation>,
) -> Response {
    use agent24_domain::operation::OperationAccess;
    let module_route = matches!(
        operation,
        crate::capabilities::Operation::ModuleRoute | crate::capabilities::Operation::ModuleConfirm
    );
    // Delegation: a declared `write`, or any non-read method on a module
    // without a table (today's rule, unchanged).
    let needs_delegation = match declared {
        Some(declared) => declared.access == OperationAccess::Write,
        None => {
            operation == crate::capabilities::Operation::ModuleRoute
                && method != Method::GET
                && method != Method::HEAD
        }
    };
    let mut assurance = "everyday";
    let Some(store) = state.capabilities.as_ref() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "host_authority_unavailable",
            "Capability authority unavailable",
        );
    };
    let Some(bearer) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing or invalid bearer token",
        );
    };
    match store.validate_bearer(
        bearer,
        operation,
        &crate::capabilities::Resource::global(),
        crate::capabilities::unix_now(),
    ) {
        Ok(authorization) => {
            if let Some(role) = authorization
                .claims
                .first_party
                .as_ref()
                .and_then(|c| c.peer.bridge)
                && !role.permits(method.as_str(), template)
            {
                return error_response(StatusCode::FORBIDDEN, "forbidden", "Operation not allowed");
            }
            if host_only_route(method, req.uri().path())
                && authorization.claims.audience != crate::capabilities::Audience::ProductHost
            {
                if authorization.claims.audience == crate::capabilities::Audience::ComponentRuntime
                {
                    crate::capabilities::bridge::write_component_denial(
                        store,
                        &state.store,
                        &authorization,
                        agent24_store::CapabilityDenyReason::Route,
                    )
                    .await;
                }
                return error_response(StatusCode::FORBIDDEN, "forbidden", "Operation not allowed");
            }
            // R5: a Creative token that validates still cannot call a route
            // this mapping newly exposed. Resource scope is not this gate.
            if authorization.claims.audience == crate::capabilities::Audience::CreativeRuntime
                && !crate::capabilities::creative_route_permitted(method, template)
            {
                return error_response(StatusCode::FORBIDDEN, "forbidden", "Operation not allowed");
            }
            // Same shape as the creative gate: operation equality is not
            // enough, and host-only / module routes are not on the list.
            if authorization.claims.audience == crate::capabilities::Audience::ComponentRuntime
                && (host_only_route(method, req.uri().path())
                    || module_route
                    || !crate::capabilities::component_route_permitted(method, template))
            {
                crate::capabilities::bridge::write_component_denial(
                    store,
                    &state.store,
                    &authorization,
                    agent24_store::CapabilityDenyReason::Route,
                )
                .await;
                return error_response(StatusCode::FORBIDDEN, "forbidden", "Operation not allowed");
            }
            // §10 R1 guards daily first-party tokens. ProductHost is the
            // parent's full authority and must keep reaching module routes
            // (desktop documents/knowledge) without a delegation record.
            if authorization.claims.audience == crate::capabilities::Audience::FirstPartyShell
                && needs_delegation
            {
                assurance = "delegated";
                let path = req.uri().path();
                let delegated = if let Some(surface) =
                    state.module_surfaces.iter().find(|surface| {
                        path.strip_prefix(&surface.namespace)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    }) {
                    state.delegations.permits(surface)
                } else {
                    state
                        .late_board
                        .surface_for_path(path)
                        .is_some_and(|surface| state.delegations.permits(&surface))
                };
                if !delegated {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        "module_delegation_required",
                        "Module surface requires delegation",
                    );
                }
            }
            if authorization.claims.audience == crate::capabilities::Audience::FirstPartyShell {
                // A restarted daemon no longer has the id. Say so before
                // elevation, so `--revoke` is not `not_elevated_operation`.
                if *method == Method::POST
                    && template == "/api/v1/capabilities/{capability_id}/revoke"
                    && shell_revoke_target_missing(store, req.uri().path())
                {
                    return error_response(
                        StatusCode::NOT_FOUND,
                        "bridge_token_unknown",
                        "daemon 重启后查不到该令牌",
                    );
                }
                let elevated = operation.assurance_level()
                    == Some(crate::capabilities::AssuranceLevel::Elevated);
                let grant = req
                    .headers()
                    .get("X-Agent24-Elevation")
                    .map(|v| v.to_str().unwrap_or("").to_owned());
                if elevated && grant.is_none() {
                    if method == Method::POST
                        && matches!(
                            template,
                            "/api/v1/idoris/install" | "/api/v1/idoris/connect"
                        )
                    {
                        // I-1: the presence summary comes from this body.
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        };
                        if let Some(authority) = &state.first_party {
                            authority.remember_idoris_request(
                                &authorization.claims.capability_id,
                                template,
                                &bytes,
                            );
                        }
                    } else if method == Method::POST && template == "/api/v1/skills/{id}/activate" {
                        // SL-4: the summary is built from stored revisions,
                        // never from anything the caller sent besides ids.
                        let path = req.uri().path().to_owned();
                        let bearer = bearer.to_owned();
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            // Same answer as the handler: this request has no
                            // skill body, so an oversized one is just invalid.
                            return error_response(
                                StatusCode::BAD_REQUEST,
                                "invalid_request",
                                "请求体过大",
                            );
                        };
                        // A slow body may outlive the token. Check it again
                        // before any pointer or eval state is read.
                        if store
                            .validate_bearer(
                                &bearer,
                                operation,
                                &crate::capabilities::Resource::global(),
                                crate::capabilities::unix_now(),
                            )
                            .is_err()
                        {
                            return error_response(
                                StatusCode::UNAUTHORIZED,
                                "unauthorized",
                                "Missing or invalid bearer token",
                            );
                        }
                        if let Some(authority) = &state.first_party
                            && let Some(skill_id) = path
                                .strip_prefix("/api/v1/skills/")
                                .and_then(|rest| rest.strip_suffix("/activate"))
                        {
                            // Business failures and a no-op answer here, before
                            // any elevation. Only a request that would move the
                            // pointer gets a summary and a dialog.
                            match crate::skill_routes::activation_precheck(
                                &state.store,
                                skill_id,
                                &bytes,
                            )
                            .await
                            {
                                crate::skill_routes::Precheck::Respond(response) => {
                                    return response;
                                }
                                crate::skill_routes::Precheck::Elevate(summary) => {
                                    authority.remember_skill_activation(
                                        &authorization.claims.capability_id,
                                        &path,
                                        &bytes,
                                        summary,
                                    );
                                }
                                crate::skill_routes::Precheck::Refuse => {}
                            }
                        }
                    } else if method == Method::POST && template == "/api/v1/attached" {
                        let bytes = match axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        {
                            Ok(bytes) => bytes,
                            Err(_) => {
                                return error_response(
                                    StatusCode::PAYLOAD_TOO_LARGE,
                                    "payload_too_large",
                                    "Request body exceeds limit",
                                );
                            }
                        };
                        if let Some(authority) = &state.first_party
                            && let Some(path) = agent24_attach::attached::config_path()
                            && let Ok(registrations) = agent24_attach::attached::list(&path)
                        {
                            authority.remember_attached_request(
                                &authorization.claims.capability_id,
                                &bytes,
                                &registrations,
                                |manifest| agent24_attach::attached::relaxation(&path, manifest),
                            );
                        }
                    } else if matches!(
                        (method.as_str(), template),
                        (
                            "PUT" | "DELETE",
                            "/api/v1/host/knowledge/bindings/{binding_id}"
                                | "/api/v1/host/knowledge/bindings/{binding_id}/credential"
                        )
                    ) {
                        // The host first, as the handler decides (K-B6): a CLI
                        // shell is not a Knowledge host, so it never gets an
                        // approval dialog for a change it could not make.
                        if !crate::knowledge_routes::is_desktop_shell(&authorization.claims) {
                            return crate::knowledge_routes::not_host();
                        }
                        // A query is never part of these routes, and the grant
                        // gate below refuses one anyway: answer 400 now rather
                        // than ask the user to approve a request that cannot run.
                        if req.uri().query().is_some() {
                            return crate::knowledge_routes::invalid_request();
                        }
                        let request_path = req.uri().path().to_owned();
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        };
                        if let Some(authority) = &state.first_party {
                            authority.remember_knowledge_request(
                                &authorization.claims.capability_id,
                                method.as_str(),
                                template,
                                &request_path,
                                &bytes,
                            );
                        }
                    } else if method == Method::POST
                        && template == "/api/v1/os/{name}/kernel-consent"
                    {
                        // 409 before any dialog: empty, fingerprint mismatch,
                        // or a bundled module that does not take a card.
                        let request_path = req.uri().path().to_owned();
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        };
                        match crate::kernel_consent_routes::shell_summary(
                            state,
                            &request_path,
                            &bytes,
                        ) {
                            crate::kernel_consent_routes::ShellPrecheck::Refuse(response) => {
                                return response;
                            }
                            crate::kernel_consent_routes::ShellPrecheck::Ask(summary) => {
                                if let Some(authority) = &state.first_party {
                                    authority.remember_kernel_consent(
                                        &authorization.claims.capability_id,
                                        &request_path,
                                        &bytes,
                                        summary,
                                    );
                                }
                            }
                        }
                    } else if let Some(declared) =
                        declared.filter(|declared| declared.access == OperationAccess::Confirm)
                    {
                        // A query is none of what a grant binds (refused
                        // below), so none is remembered.
                        let query = req.uri().query().is_some();
                        let request_path = req.uri().path().to_owned();
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        };
                        if !query && let Some(authority) = &state.first_party {
                            authority.remember_module_confirm(
                                &authorization.claims.capability_id,
                                crate::capabilities::first_party::Target {
                                    operation,
                                    method: method.to_string(),
                                    template: template.to_owned(),
                                    path: request_path.clone(),
                                    body_sha256: crate::capabilities::first_party::body_digest(
                                        &bytes,
                                    ),
                                },
                                module_confirm_summary(declared, method, &request_path),
                            );
                        }
                    } else if crate::capabilities::first_party::derived_route(
                        method.as_str(),
                        template,
                    ) {
                        // K-B3b: an approval decision, a schedule change or
                        // shutdown. The text comes from the daemon's own
                        // records and this body. A query is none of what a
                        // grant binds (refused below), so none is remembered.
                        let query = req.uri().query().is_some();
                        let request_path = req.uri().path().to_owned();
                        let Ok(bytes) = axum::body::to_bytes(
                            req.into_body(),
                            agent24_domain::http::MAX_BODY_BYTES,
                        )
                        .await
                        else {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        };
                        // An id the handler rejects is 400 here, before presence.
                        if method == Method::PUT
                            && template == "/api/v1/models/default"
                            && let Err(message) = crate::default_model::validate_put_body(&bytes)
                        {
                            return error_response(
                                StatusCode::BAD_REQUEST,
                                "invalid_request",
                                message,
                            );
                        }
                        if !query
                            && let Some(authority) = &state.first_party
                            && let Some(summary) = crate::elevation_summaries::derive(
                                state,
                                method.as_str(),
                                template,
                                &request_path,
                                &bytes,
                            )
                            .await
                        {
                            authority.remember_derived(
                                &authorization.claims.capability_id,
                                method.as_str(),
                                template,
                                &request_path,
                                &bytes,
                                summary,
                            );
                        }
                    }
                    return (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({"error":{"code":"presence_required","message":"Presence confirmation required","operation":format!("{operation:?}")}}))).into_response();
                }
                if let Some(grant) = grant {
                    let (parts, body) = req.into_parts();
                    // A grant binds method, path and body; a query string is
                    // none of those, so the approved text could not describe
                    // it (`/candidates?endpoint=` would reach another port).
                    // No CLI request carries one: refuse before consuming.
                    if parts.uri.query().is_some() {
                        return error_response(
                            StatusCode::FORBIDDEN,
                            "elevation_invalid",
                            "Elevation grant is invalid",
                        );
                    }
                    let bytes = match axum::body::to_bytes(
                        body,
                        agent24_domain::http::MAX_BODY_BYTES,
                    )
                    .await
                    {
                        Ok(bytes) => bytes,
                        Err(_) => {
                            return error_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                "payload_too_large",
                                "Request body exceeds limit",
                            );
                        }
                    };
                    let target = crate::capabilities::first_party::Target {
                        operation,
                        method: method.to_string(),
                        template: template.to_owned(),
                        path: parts.uri.path().to_owned(),
                        body_sha256: crate::capabilities::first_party::body_digest(&bytes),
                    };
                    // Revalidate after buffering, immediately before the atomic
                    // consume. A process may exit while supplying a slow body.
                    let bearer = parts
                        .headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .unwrap_or("");
                    if store
                        .validate_bearer(
                            bearer,
                            operation,
                            &crate::capabilities::Resource::global(),
                            crate::capabilities::unix_now(),
                        )
                        .is_err()
                    {
                        return error_response(
                            StatusCode::FORBIDDEN,
                            "elevation_invalid",
                            "Elevation grant is invalid",
                        );
                    }
                    let Some(consumed) = state.first_party.as_ref().and_then(|authority| {
                        authority.consume_approved(
                            &grant,
                            &authorization.claims.capability_id,
                            &target,
                            crate::capabilities::unix_now(),
                        )
                    }) else {
                        return error_response(
                            StatusCode::FORBIDDEN,
                            "elevation_invalid",
                            "Elevation grant is invalid",
                        );
                    };
                    req = Request::from_parts(parts, Body::from(bytes));
                    // §3.5: the grant carries the widening captured when the
                    // dialog was built (`None` when it named none). The
                    // handler confirms only that scope. `allow_relax` on the
                    // body does not enlarge it.
                    if method == Method::POST && template == "/api/v1/attached" {
                        req.extensions_mut()
                            .insert(crate::attached_routes::PresenceConfirmed(
                                consumed.approved_scope,
                            ));
                    }
                    assurance = "elevated";
                }
            }
            if module_route {
                let audience = match authorization.claims.audience {
                    crate::capabilities::Audience::ProductHost => {
                        // The host's own authority satisfies every level.
                        if operation == crate::capabilities::Operation::ModuleConfirm {
                            assurance = "elevated";
                        }
                        "product_host"
                    }
                    _ => "first_party_shell",
                };
                req.extensions_mut()
                    .insert(agent24_os_proto::proxy::KernelCaller(caller_value(
                        audience,
                        assurance,
                        declared.map(|declared| declared.name.as_str()),
                    )));
            }
            req.extensions_mut().insert(authorization);
            next.run(req).await
        }
        Err(
            err @ (crate::capabilities::CapabilityError::OperationDenied
            | crate::capabilities::CapabilityError::ResourceDenied
            | crate::capabilities::CapabilityError::HostRequired),
        ) => {
            if matches!(err, crate::capabilities::CapabilityError::OperationDenied)
                && let Ok(auth) = store.authenticate_bearer(bearer, crate::capabilities::unix_now())
            {
                crate::capabilities::bridge::write_component_denial(
                    store,
                    &state.store,
                    &auth,
                    agent24_store::CapabilityDenyReason::Operation,
                )
                .await;
            }
            error_response(StatusCode::FORBIDDEN, "forbidden", "Operation not allowed")
        }
        Err(err) => {
            finish_rejection(
                state,
                TokenRejection {
                    response: error_response(
                        StatusCode::UNAUTHORIZED,
                        "unauthorized",
                        "Missing or invalid bearer token",
                    ),
                    denial: component_liveness_denial(store, bearer, err),
                },
            )
            .await
        }
    }
}

/// The dialog text for a `confirm` module operation: the module name, its
/// declared summary, then method and quoted path. A path that cannot be shown
/// as-is is shown as the declared template.
fn module_confirm_summary(
    declared: &crate::capabilities::DeclaredOperation,
    method: &Method,
    path: &str,
) -> String {
    // Quoted like every request value a dialog shows (`shown`). The template
    // is the manifest's, already restricted to plain characters.
    let shown = crate::capabilities::first_party::shown(path)
        .unwrap_or_else(|| format!("\"{}\"", declared.template));
    format!(
        "{}: {} ({} {})",
        declared.module,
        declared.summary.as_deref().unwrap_or(&declared.name),
        method,
        shown
    )
}

/// Constant-time comparison — a timing oracle on a localhost token is a small
/// risk, but the cost of doing it right is one function.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod legacy_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::capabilities::{AssuranceLevel, policies};
    use axum::Router;
    use tower::ServiceExt;

    fn check_catalog(policies: &[crate::capabilities::RoutePolicy]) {
        for policy in policies {
            let route = (policy.method, policy.template);
            if policy.level == AssuranceLevel::Elevated {
                assert!(
                    policy.legacy.is_some(),
                    "新增 Elevated 路由必须显式归类 {route:?}"
                );
            } else {
                assert!(policy.legacy.is_none(), "非 Elevated 不应带归类 {route:?}");
            }
        }
    }

    fn with_legacy(
        pick: impl Fn(LegacyElevation) -> bool,
    ) -> Vec<&'static crate::capabilities::RoutePolicy> {
        policies()
            .iter()
            .filter(|p| p.legacy.is_some_and(&pick))
            .collect()
    }

    #[test]
    #[should_panic(expected = "新增 Elevated 路由必须显式归类")]
    fn unclassified_elevated_fails_the_catalog() {
        let mut catalog = policies().to_vec();
        let mut extra = *catalog
            .iter()
            .find(|p| p.level == AssuranceLevel::Elevated)
            .unwrap();
        extra.template = "/api/v1/future";
        extra.legacy = None;
        assert_eq!(legacy_elevation(&extra), LegacyElevation::Unavailable);
        catalog.push(extra);
        check_catalog(&catalog);
    }

    fn example(template: &str) -> String {
        template
            .split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/")
    }

    #[tokio::test]
    async fn legacy_elevation_catalog() {
        check_catalog(policies());
        assert_eq!(with_legacy(LegacyElevation::is_denied).len(), 24);
        assert_eq!(
            policies()
                .iter()
                .filter(|p| p.level == AssuranceLevel::Elevated)
                .count(),
            73
        );
        let historical = with_legacy(|l| l == LegacyElevation::Historical);
        let exempt = with_legacy(|l| l == LegacyElevation::Exempt);
        assert_eq!(historical.len(), 45);
        assert_eq!(exempt.len(), 4);
        let state = crate::server::tests::state().await;
        // Exercise the original bearer contract without running any business handler.
        for (method, template) in historical
            .iter()
            .chain(&exempt)
            .map(|p| (p.method, p.template))
            .chain([("GET", "/api/v1/models")])
        {
            let app: Router = Router::new()
                .route(
                    template,
                    axum::routing::any(|| async { StatusCode::NO_CONTENT }),
                )
                .layer(axum::middleware::from_fn_with_state(state.clone(), auth));
            for (token, status) in [
                ("wrong", StatusCode::UNAUTHORIZED),
                ("testtoken", StatusCode::NO_CONTENT),
            ] {
                let request = Request::builder()
                    .method(method)
                    .uri(example(template))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), status, "{method} {template}");
            }
        }
    }

    #[tokio::test]
    async fn legacy_denied_routes_keep_their_errors() {
        let state = crate::server::tests::state().await;
        let comm = Router::new().nest(
            "/api/v1/comm",
            agent24_comm::router(agent24_comm::CommState::unconfigured("test")),
        );
        let app = crate::server::build_router_with_modules(state, comm);
        for policy in with_legacy(LegacyElevation::is_denied) {
            let (method, template) = (policy.method, policy.template);
            let (status, code) = match template {
                "/api/v1/standing-grants/{id}"
                | "/api/v1/tool-overrides/{pattern}"
                | "/api/v1/memory/settings"
                | "/api/v1/os/{name}/commands/{command}"
                | "/api/v1/skills/{id}/trajectory-consent" => {
                    (StatusCode::FORBIDDEN, "elevation_unavailable")
                }
                "/api/v1/capabilities/creative" | "/api/v1/capabilities/{capability_id}/revoke" => {
                    (StatusCode::CONFLICT, "capability_mode_required")
                }
                "/api/v1/capabilities/bridge"
                | "/api/v1/os/{name}/delegation"
                | "/api/v1/os/{name}/bundled-install"
                | "/api/v1/os/{name}/kernel-consent" => (StatusCode::NOT_FOUND, "not_found"),
                path if path.starts_with("/api/v1/host/knowledge/") => {
                    (StatusCode::FORBIDDEN, "host_authority_required")
                }
                _ => (StatusCode::FORBIDDEN, "forbidden"),
            };
            let request = Request::builder()
                .method(method)
                .uri(example(template))
                .header(header::AUTHORIZATION, "Bearer testtoken")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"workspace_id":"w","attachment_id":"a","principal_id":"p","sidecar_generation":"g"}"#))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status, "{method} {template}");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["error"]["code"], code, "{method} {template}");
        }
    }
}
