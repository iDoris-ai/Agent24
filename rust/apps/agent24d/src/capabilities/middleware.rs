//! Bearer gate layered onto the kernel router by `build_router_with_modules`.

use agent24_protocol::state_file::AuthMode;
use axum::body::Body;
use axum::extract::{MatchedPath, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyDenial {
    ElevationUnavailable,
    Forbidden,
    Downstream,
}

/// 拒绝。★ 为 #2353 的五项。其余保留原有错误码及拒绝位置。
#[rustfmt::skip]
const LEGACY_DENIED: &[((&str, &str), LegacyDenial)] = &[
    // ★ 旧令牌没有桌面确认通道。
    (("DELETE", "/api/v1/standing-grants/{id}"), LegacyDenial::ElevationUnavailable),
    (("PUT", "/api/v1/tool-overrides/{pattern}"), LegacyDenial::ElevationUnavailable),
    (("DELETE", "/api/v1/tool-overrides/{pattern}"), LegacyDenial::ElevationUnavailable),
    (("PUT", "/api/v1/memory/settings"), LegacyDenial::ElevationUnavailable),
    (("POST", "/api/v1/os/{name}/commands/{command}"), LegacyDenial::ElevationUnavailable),
    // 原有中间件拒绝。
    (("PUT", "/api/v1/models/default"), LegacyDenial::Forbidden),
    (("PUT", "/api/v1/modules/{name}/read-dir"), LegacyDenial::Forbidden),
    (("DELETE", "/api/v1/modules/{name}/read-dir"), LegacyDenial::Forbidden),
    (("POST", "/api/v1/comm/identity/export"), LegacyDenial::Forbidden),
    (("POST", "/api/v1/comm/identity/import"), LegacyDenial::Forbidden),
    (("PUT", "/api/v1/inbound/allowlist"), LegacyDenial::Forbidden),
    (("PUT", "/api/v1/inbound/policy"), LegacyDenial::Forbidden),
    (("POST", "/api/v1/skills/{id}/activate"), LegacyDenial::Forbidden),
    // 原处理器拒绝，保留其校验顺序和 403、404、409 等响应。
    (("POST", "/api/v1/capabilities/creative"), LegacyDenial::Downstream),
    (("POST", "/api/v1/capabilities/bridge"), LegacyDenial::Downstream),
    (("POST", "/api/v1/capabilities/{capability_id}/revoke"), LegacyDenial::Downstream),
    (("POST", "/api/v1/os/{name}/delegation"), LegacyDenial::Downstream),
    (("POST", "/api/v1/os/{name}/kernel-consent"), LegacyDenial::Downstream),
    (("POST", "/api/v1/os/{name}/bundled-install"), LegacyDenial::Downstream),
    (("PUT", "/api/v1/host/knowledge/bindings/{binding_id}"), LegacyDenial::Downstream),
    (("DELETE", "/api/v1/host/knowledge/bindings/{binding_id}"), LegacyDenial::Downstream),
    (("PUT", "/api/v1/host/knowledge/bindings/{binding_id}/credential"), LegacyDenial::Downstream),
    (("DELETE", "/api/v1/host/knowledge/bindings/{binding_id}/credential"), LegacyDenial::Downstream),
];

/// 历史放行（待裁决）。这仅记录历史行为，不代表认可。
/// 待作者裁决「无桌面时的确认方式」后统一处理。
#[rustfmt::skip]
const LEGACY_HISTORICAL: &[(&str, &str)] = &[
    ("POST", "/api/v1/components/{id}/install"),
    ("POST", "/api/v1/components/{id}/start"),
    ("POST", "/api/v1/components/{id}/stop"),
    ("DELETE", "/api/v1/components/ark/packs/{pack}"),
    ("POST", "/api/v1/idoris/install"),
    ("POST", "/api/v1/idoris/connect"),
    ("GET", "/api/v1/idoris/omlx/candidates"),
    ("POST", "/api/v1/idoris/start"),
    ("POST", "/api/v1/idoris/stop"),
    ("POST", "/api/v1/idoris/operations/{id}/cancel"),
    ("POST", "/api/v1/module-consents/modules/{module}/tools/{tool}"),
    ("POST", "/api/v1/module-consents/modules/{module}/tools"),
    ("POST", "/api/v1/approvals/{id}"),
    ("POST", "/api/v1/module-approvals/{id}"),
    ("POST", "/api/v1/schedules"),
    ("PATCH", "/api/v1/schedules/{id}"),
    ("DELETE", "/api/v1/schedules/{id}"),
    ("POST", "/api/v1/schedules/{id}/run_now"),
    ("POST", "/api/v1/schedules/{id}/suspend"),
    ("POST", "/api/v1/schedules/{id}/resume"),
    ("POST", "/api/v1/attached"),
    ("DELETE", "/api/v1/attached/{name}"),
    ("PATCH", "/api/v1/attached/{name}"),
    ("PUT", "/api/v1/os/trusted-teams/{team}"),
    ("DELETE", "/api/v1/os/trusted-teams/{team}"),
    ("PATCH", "/api/v1/os/{name}"),
    ("POST", "/api/v1/os/{name}/adopt"),
    ("POST", "/api/v1/comm/install"),
    ("POST", "/api/v1/comm/identity"),
    ("POST", "/api/v1/comm/identity/default"),
    ("POST", "/api/v1/comm/unlock"),
    ("POST", "/api/v1/comm/contact"),
    ("PATCH", "/api/v1/comm/contact/{name}"),
    ("DELETE", "/api/v1/comm/contact/{name}"),
    ("PUT", "/api/v1/comm/relay"),
    ("POST", "/api/v1/comm/relay/probe"),
    ("POST", "/api/v1/comm/import"),
    ("POST", "/api/v1/comm/daemon/start"),
    ("POST", "/api/v1/comm/daemon/stop"),
    ("POST", "/api/v1/comm/send"),
    ("POST", "/api/v1/comm/outbox/{event_id}/retry"),
    ("POST", "/api/v1/comm/groupchat"),
    ("POST", "/api/v1/comm/groupchat/{group_id}/messages"),
    ("POST", "/api/v1/comm/groupchat/{group_id}/messages/{logical_id}/retry"),
    ("POST", "/api/v1/comm/groupchat/invites/{invite_id}/accept"),
];

/// 明确保留的四项豁免，供 CLI 停机、卸载和 Comm 维护使用。
const LEGACY_EXCEPTIONS: &[(&str, &str)] = &[
    // CLI daemon stop and desktop takeover of a CLI-started daemon.
    ("POST", "/api/v1/shutdown"),
    // Uninstall must stop a live module without persisting a disabled entry.
    ("POST", "/api/v1/os/{name}/stop"),
    // CLI-only maintenance. Neither has a shell elevation summary or desktop IPC.
    ("POST", "/api/v1/comm/inbox/pull"),
    ("POST", "/api/v1/comm/outbox/clear"),
];

fn legacy_denial(route: (&str, &str)) -> Option<LegacyDenial> {
    if let Some((_, reason)) = LEGACY_DENIED.iter().find(|(entry, _)| *entry == route) {
        return Some(*reason);
    }
    if LEGACY_HISTORICAL.contains(&route) || LEGACY_EXCEPTIONS.contains(&route) {
        return None;
    }
    // 未归类的 Elevated 路由一律拒绝，目录测试要求显式归类。
    Some(LegacyDenial::ElevationUnavailable)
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
            .and_then(|policy| legacy_denial((policy.method, policy.template)));
        if denial == Some(LegacyDenial::ElevationUnavailable) {
            return error_response(
                StatusCode::FORBIDDEN,
                "elevation_unavailable",
                "Legacy tokens cannot elevate. Use an enrolled first-party session or the desktop host.",
            );
        }
        if denial == Some(LegacyDenial::Forbidden)
            || host_only_route(req.method(), req.uri().path())
        {
            return error_response(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Operation not allowed in this auth mode",
            );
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
    match crate::capabilities::decide(&method, matched_for_decide, &path, &namespaces) {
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
            )
            .await
        }
        crate::capabilities::RouteDecision::Module { operation, .. } => {
            let template = matched.as_deref().unwrap_or("");
            authorize(&state, req, next, operation, template, &method).await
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

async fn authorize(
    state: &AppState,
    mut req: Request<Body>,
    next: Next,
    operation: crate::capabilities::Operation,
    template: &str,
    method: &Method,
) -> Response {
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
                    || operation == crate::capabilities::Operation::ModuleRoute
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
                && operation == crate::capabilities::Operation::ModuleRoute
                && method != Method::GET
                && method != Method::HEAD
            {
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
                }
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
        let mut classified = std::collections::BTreeSet::new();
        for route in LEGACY_DENIED
            .iter()
            .map(|&(route, _)| route)
            .chain(LEGACY_HISTORICAL.iter().copied())
            .chain(LEGACY_EXCEPTIONS.iter().copied())
        {
            assert!(classified.insert(route), "重复归类 {route:?}");
        }
        for policy in policies
            .iter()
            .filter(|p| p.level == AssuranceLevel::Elevated)
        {
            let route = (policy.method, policy.template);
            assert!(
                classified.remove(&route),
                "新增 Elevated 路由必须显式归类 {route:?}"
            );
        }
        assert!(classified.is_empty(), "非 Elevated 或失效项 {classified:?}");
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
        assert_eq!(
            legacy_denial((extra.method, extra.template)),
            Some(LegacyDenial::ElevationUnavailable)
        );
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
        assert_eq!(LEGACY_DENIED.len(), 23);
        assert_eq!(
            policies()
                .iter()
                .filter(|p| p.level == AssuranceLevel::Elevated)
                .count(),
            72
        );
        assert_eq!(LEGACY_HISTORICAL.len(), 45);
        assert_eq!(LEGACY_EXCEPTIONS.len(), 4);
        let state = crate::server::tests::state().await;
        // Exercise the original bearer contract without running any business handler.
        for &(method, template) in LEGACY_HISTORICAL
            .iter()
            .chain(LEGACY_EXCEPTIONS)
            .chain(&[("GET", "/api/v1/models")])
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
        for &((method, template), _) in LEGACY_DENIED {
            let (status, code) = match template {
                "/api/v1/standing-grants/{id}"
                | "/api/v1/tool-overrides/{pattern}"
                | "/api/v1/memory/settings"
                | "/api/v1/os/{name}/commands/{command}" => {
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
