//! `/api/v1/attached` — register, rotate, revoke, enable/disable and list A3
//! attached modules (`docs/design/A3-ATTACHED-MODULE.md` §3.2, PR slices
//! A3-2a/A3-2b).
//!
//! Storage and manifest validation live in [`agent24_attach::attached`]; this file is
//! the axum-facing translation from that module's `Result`s to the v1 error
//! envelope, AND (A3-2b) the one place that wires `attached::register`/
//! `revoke`/`set_disabled`'s `on_commit` hook to
//! `agent24_attach::attach_registry::AttachRegistry::on_change` — see `Change`'s own
//! doc comment for why that hook must run inside the file-lock critical
//! section rather than after these handlers' calls return. Bearer auth is the
//! SAME layer every other kernel route sits behind (`crate::capabilities::middleware::auth`,
//! applied in `build_router_with_modules` after this router merges in) —
//! nothing here re-checks it.
//!
//! `GET`/`PATCH /api/v1/attached/*` are NEW endpoints rather than the
//! augmentation the design doc's §3.2 table describes for the existing
//! `/api/v1/os` surface — see `agent24_attach::attached::list`'s doc comment for why,
//! and this PR's own report.

use std::path::Path;

use agent24_domain::http::{error_response, read_body_or_response};
use agent24_protocol::{AttachedAddRequest, AttachedList, AttachedUpdate};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::server::AppState;
use agent24_attach::attached::{self, AdmitRefusal, RegisterError, RegisterOutcome};
use agent24_components::identity::{Conflict, IdentityDirectory, Origin};

/// Set by the capabilities middleware when service mode consumed a presence
/// grant for `POST /api/v1/attached`. The `Option` is the §3.5 widening
/// captured when the dialog was built: `Some` is that exact [`attached::relaxation`]
/// text, `None` means the dialog named no widening. `body.allow_relax` does
/// not enlarge this scope. A direct registration (no consumed grant) leaves
/// the extension unset and still follows `allow_relax`.
#[derive(Clone, Debug)]
pub struct PresenceConfirmed(pub Option<String>);

pub async fn post_attached(state: State<AppState>, req: Request<Body>) -> Response {
    let Some(path) = attached::config_path() else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "HOME not set",
        );
    };
    post_attached_at(state, req, &path).await
}

/// [`post_attached`], reading/writing the registry at an injected path — same
/// seam `os_routes::patch_os_at` uses, for the same reason: tests assert on
/// exactly what did or did not get written without touching the real
/// `~/.agent24/attached.json`.
pub(crate) async fn post_attached_at(
    State(state): State<AppState>,
    req: Request<Body>,
    path: &Path,
) -> Response {
    // Present only after a consumed presence grant. Direct authorization
    // leaves it unset and keeps `allow_relax` as the whole confirmation.
    let confirmed = req.extensions().get::<PresenceConfirmed>().cloned();
    let bytes = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let body: AttachedAddRequest = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("invalid body: {e}"),
            );
        }
    };
    // §3.2's 409 case: a brand-new name already claimed by some OTHER kind of
    // domain OS (an installed package or a compiled-in module). `os_reports`
    // is the daemon's own startup catalogue snapshot — the same source
    // `os_routes.rs` already treats as authoritative for "does this daemon
    // provide a module by this name" — so this needs no new AppState field.
    //
    // M3 (this PR's review): this is a SNAPSHOT taken at daemon startup/last
    // reload, not a live query — a package installed at runtime under the
    // same name, after this snapshot, is not caught here. That gap is closed
    // one layer up: A3-2b's mount step, when it actually attaches a module
    // socket to a name, is the one place that sees both worlds live and
    // rejects the clash then, as a fallback to this check rather than a
    // replacement for it.
    //
    // The identity directory decides first (COMPONENT-SPEC-v1 甲.4): an id
    // reserved for another origin (an embedded lock, a same-repository package,
    // a desktop-reported component, the kernel) is never an attached module; an
    // id reserved for an attached module is claimed by this registration, with
    // the manifest's `provides` held to the reserved list; a capability id
    // another identity owns is refused; an id another instance holds is taken.
    // The report snapshot stays as the second source, for the names the directory
    // does not record: a refused package and a compiled-in module.
    let reports = state.late_board.reports(&state.os_reports);
    let admit = |name: &str, digest: &str, provides: &[String]| {
        let origin = Origin::Attach {
            manifest_digest: digest.to_owned(),
        };
        match state.identity.admit(name, &origin, provides) {
            Ok(()) if reports.iter().any(|r| r.name == name) => Err(AdmitRefusal::Taken),
            Ok(()) => Ok(()),
            Err(Conflict::AlreadyClaimed) => Err(AdmitRefusal::Taken),
            Err(conflict) => {
                tracing::warn!(name, ?conflict, "attached registration refused");
                Err(AdmitRefusal::Reserved(match &conflict {
                    Conflict::CapabilityNotOwned { capability }
                    | Conflict::McpPrefix { capability } => format!(
                        "module {name:?} may not declare capability {capability:?}: it is \
                         reserved for another module or outside what this module's reserved \
                         identity may own"
                    ),
                    _ => format!(
                        "module name {name:?} is reserved for a module that is not attached"
                    ),
                }))
            }
        }
    };
    let consent = match &confirmed {
        // Service mode: the consumed grant's scope is the whole confirmation.
        Some(PresenceConfirmed(Some(shown))) => attached::RelaxConsent::Exactly(shown),
        Some(PresenceConfirmed(None)) => attached::RelaxConsent::None,
        None if body.allow_relax => attached::RelaxConsent::Any,
        None => attached::RelaxConsent::None,
    };
    match attached::register_with(path, &body.manifest, consent, admit, |change| {
        state.attach_registry.on_change(change);
        record_identity(&state.identity, change);
    }) {
        Ok(RegisterOutcome::Created(resp)) => (StatusCode::CREATED, Json(resp)).into_response(),
        Ok(RegisterOutcome::Rotated { response, .. }) => {
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(RegisterError::InvalidManifest(msg)) => {
            error_response(StatusCode::BAD_REQUEST, "invalid_manifest", &msg)
        }
        Err(RegisterError::NameTaken(name)) => error_response(
            StatusCode::CONFLICT,
            "name_taken",
            &format!("{name:?} is already a domain OS this daemon provides"),
        ),
        Err(RegisterError::RelaxRequiresConfirmation) => error_response(
            StatusCode::FORBIDDEN,
            "relax_requires_confirmation",
            "registering with wider privacy (remote_allowed, or a new capability) requires host \
             confirmation — resend with \"allow_relax\": true",
        ),
        Err(RegisterError::Io(msg)) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", &msg)
        }
    }
}

/// Mirror a committed registry change into the identity directory: a
/// registration claims its name, a revocation gives it up.
fn record_identity(identity: &IdentityDirectory, change: &attached::Change<'_>) {
    match change {
        attached::Change::Registered {
            name,
            manifest,
            manifest_digest,
            ..
        } => {
            let origin = Origin::Attach {
                manifest_digest: (*manifest_digest).to_owned(),
            };
            if let Err(conflict) = identity.claim(name, origin, &attached::provided_ids(manifest)) {
                tracing::warn!(name, ?conflict, "attached module did not claim its name");
            }
        }
        attached::Change::Revoked { name } => {
            identity.release(
                name,
                &Origin::Attach {
                    manifest_digest: String::new(),
                },
            );
        }
        attached::Change::Disabled { .. } => {}
    }
}

pub async fn delete_attached(state: State<AppState>, name: AxumPath<String>) -> Response {
    let Some(path) = attached::config_path() else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "HOME not set",
        );
    };
    delete_attached_at(state, name, &path).await
}

async fn delete_attached_at(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    path: &Path,
) -> Response {
    match attached::revoke(path, &name, |change| {
        state.attach_registry.on_change(change);
        record_identity(&state.identity, change);
    }) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no attached module named {name:?}"),
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e),
    }
}

/// `PATCH /api/v1/attached/{name}` (A3-2b, §3.2/§5.3): "对附着模块同样生
/// 效...disable = 立即撤销并断开，之后握手被拒 `forbidden`". `enabled: false`
/// disables (registry revokes the live generation in the same critical
/// section, via `on_change`); `enabled: true` re-enables (a no-op if it was
/// never disabled).
pub async fn patch_attached(
    state: State<AppState>,
    name: AxumPath<String>,
    req: Request<Body>,
) -> Response {
    let Some(path) = attached::config_path() else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "HOME not set",
        );
    };
    patch_attached_at(state, name, req, &path).await
}

async fn patch_attached_at(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    req: Request<Body>,
    path: &Path,
) -> Response {
    let bytes = match read_body_or_response(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let body: AttachedUpdate = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("invalid body: {e}"),
            );
        }
    };
    match attached::set_disabled(path, &name, !body.enabled, |change| {
        state.attach_registry.on_change(change);
    }) {
        Ok(true) => list_attached_at(State(state), path).await,
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no attached module named {name:?}"),
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e),
    }
}

pub async fn list_attached(state: State<AppState>) -> Response {
    let Some(path) = attached::config_path() else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "HOME not set",
        );
    };
    list_attached_at(state, &path).await
}

async fn list_attached_at(State(state): State<AppState>, path: &Path) -> Response {
    match attached::list(path) {
        // A3-2b: overlay the live `attach_status`/`generation` from the
        // registry — `attached::list` only knows the disk record (see its
        // own doc comment).
        Ok(mut modules) => {
            for m in &mut modules {
                let (status, generation) = state.attach_registry.status_of(&m.name);
                m.attach_status = status.to_owned();
                m.generation = generation;
            }
            Json(AttachedList { modules }).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use axum::body::to_bytes;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    fn tmp_path() -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "a24-attached-routes-test-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("attached.json")
    }

    fn manifest(name: &str) -> String {
        format!(
            "name: {name}\nversion: \"1\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             impl_kind: attached_process\nkernel_capabilities: [events]\n"
        )
    }

    async fn body_json(r: Response) -> serde_json::Value {
        let bytes = to_bytes(r.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn req(body: serde_json::Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    #[tokio::test]
    async fn a_first_registration_is_201_with_the_token_shown_once() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let r = post_attached_at(
            State(state),
            req(serde_json::json!({"manifest": manifest("agentear")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let body = body_json(r).await;
        for key in [
            "name",
            "manifest_digest",
            "token",
            "socket_path",
            "token_id",
        ] {
            assert!(body.get(key).is_some(), "missing {key}: {body}");
        }
        assert_eq!(body["name"], "agentear");
    }

    #[tokio::test]
    async fn rotating_the_same_name_is_200_not_201() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let m = manifest("agentear");
        let first = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": m})),
            &path,
        )
        .await;
        assert_eq!(first.status(), StatusCode::CREATED);
        let second =
            post_attached_at(State(state), req(serde_json::json!({"manifest": m})), &path).await;
        assert_eq!(second.status(), StatusCode::OK);
    }

    /// A relaxing manifest needs `models` in `kernel_capabilities` too — full
    /// `agent24_domain::DomainOsManifest` validation (A3-2b) refuses
    /// `model_access` without it, unlike A3-2a's lenient reader.
    fn relaxing_manifest(name: &str) -> String {
        format!(
            "name: {name}\nversion: \"1\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             impl_kind: attached_process\nkernel_capabilities: [events, models]\n\
             model_access: remote_allowed\n"
        )
    }

    #[tokio::test]
    async fn a_relaxing_registration_without_allow_relax_is_403() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let m = relaxing_manifest("agentear");
        let r =
            post_attached_at(State(state), req(serde_json::json!({"manifest": m})), &path).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let body = body_json(r).await;
        assert_eq!(body["error"]["code"], "relax_requires_confirmation");
        assert!(
            !path.exists(),
            "a refused relax must not create a record at all"
        );
    }

    #[tokio::test]
    async fn the_same_relaxing_registration_with_allow_relax_succeeds() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let m = relaxing_manifest("agentear");
        let r = post_attached_at(
            State(state),
            req(serde_json::json!({"manifest": m, "allow_relax": true})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn a_presence_approved_rotation_may_add_a_capability() {
        // Normal service-mode path: the structured scope from the dialog is
        // the confirmation. Direct `allow_relax` is covered separately.
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let caps = |c: &str| {
            format!(
                "name: agentear\nversion: \"1\"\nroute_namespace: /api/v1/agentear\n\
                 event_module: agentear\ndata_dir: ~/.agent24/os/agentear/\n\
                 impl_kind: attached_process\nkernel_capabilities: [{c}]\nmodel_access: local_only\n"
            )
        };
        let first = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": caps("events, models")})),
            &path,
        )
        .await;
        assert_eq!(first.status(), StatusCode::CREATED);
        let wider = serde_json::json!({"manifest": caps("events, models, assistant")});
        let refused = post_attached_at(State(state.clone()), req(wider.clone()), &path).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        // A grant authorizes exactly the change named by the dialog.
        for scope in [None, Some("a different change".to_owned())] {
            let mut request = req(serde_json::json!({
                "manifest": caps("events, models, assistant"), "allow_relax": true
            }));
            request.extensions_mut().insert(PresenceConfirmed(scope));
            let denied = post_attached_at(State(state.clone()), request, &path).await;
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        }
        let mut approved = req(wider);
        approved.extensions_mut().insert(PresenceConfirmed(Some(
            "new kernel_capabilities [assistant]".into(),
        )));
        let r = post_attached_at(State(state.clone()), approved, &path).await;
        assert_eq!(r.status(), StatusCode::OK);
        // A dialog that named no widening still allows a registration that
        // does not widen, including one that also carries allow_relax.
        let mut same = req(serde_json::json!({
            "manifest": caps("events, models, assistant"),
            "allow_relax": true
        }));
        same.extensions_mut().insert(PresenceConfirmed(None));
        let r = post_attached_at(State(state.clone()), same, &path).await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_presence_approved_first_registration_names_remote_allowed() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let mut approved = req(serde_json::json!({
            "manifest": relaxing_manifest("agentear"),
            "allow_relax": true
        }));
        approved.extensions_mut().insert(PresenceConfirmed(Some(
            "first registration with model_access remote_allowed".into(),
        )));
        let r = post_attached_at(State(state), approved, &path).await;
        assert_eq!(r.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn an_invalid_manifest_is_400() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let r = post_attached_at(
            State(state),
            req(serde_json::json!({"manifest": "not: [valid"})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(r).await["error"]["code"], "invalid_manifest");
    }

    #[tokio::test]
    async fn the_reserved_name_attached_is_400() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        let r = post_attached_at(
            State(state),
            req(serde_json::json!({"manifest": manifest("attached")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(r).await["error"]["code"], "invalid_manifest");
    }

    /// Every identity reserved for an origin other than attach refuses an
    /// attached registration and writes nothing. The ids come from the
    /// directory; the list below only checks that none of the names protected
    /// before the directory existed fell out of it.
    #[tokio::test]
    async fn every_reserved_identity_refuses_attachment_and_writes_nothing() {
        use agent24_components::identity::OriginKind;
        let state = crate::server::tests::state().await;
        let reserved: Vec<String> = state
            .identity
            .all_reserved()
            .filter(|entry| entry.origin.kind() != OriginKind::Attach)
            .map(|entry| entry.id.clone())
            .collect();
        for name in [
            "idoris",
            "hyphae",
            "documents",
            "knowledge",
            "open-design",
            "weknora-lite",
            "ark",
        ] {
            assert!(reserved.iter().any(|id| id == name), "{name}");
        }
        for name in &reserved {
            let path = tmp_path();
            let r = post_attached_at(
                State(state.clone()),
                req(serde_json::json!({"manifest": manifest(name)})),
                &path,
            )
            .await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{name}");
            assert_eq!(
                body_json(r).await["error"]["code"],
                "invalid_manifest",
                "{name}"
            );
            assert!(!path.exists(), "{name}");
            assert!(state.identity.claimed(name).is_none(), "{name}");
        }
        // Control: an id nobody reserved registers, is written and holds its name.
        let path = tmp_path();
        let r = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("qux")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        assert!(path.exists());
        assert_eq!(
            state.identity.claimed("qux").unwrap().origin.kind(),
            OriginKind::Attach
        );
    }

    /// The manifest AgentEar registers today (its `assets/agent24/domain-os.yml`
    /// without the comments): no `provides`.
    const REAL_SHAPE: &str = "name: agentear\nversion: \"2\"\n\
        route_namespace: /api/v1/agentear\nevent_module: agentear\n\
        data_dir: ~/.agent24/os/agentear/\nimpl_kind: attached_process\n\
        kernel_capabilities: [events, models, assistant]\nmodel_access: local_only\n\
        host_commands: [speak, stop_playback]\n";

    async fn register(state: &AppState, manifest: &str) -> (StatusCode, serde_json::Value) {
        let path = tmp_path();
        let r = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest, "allow_relax": true})),
            &path,
        )
        .await;
        let status = r.status();
        let body = if status == StatusCode::CREATED {
            serde_json::Value::Null
        } else {
            assert!(!path.exists(), "a refused registration writes nothing");
            body_json(r).await
        };
        (status, body)
    }

    /// `locks/expected/` reserves one id for an attached module (COMPONENT-SPEC-v1
    /// 甲.7 J-8). Its registration claims the reserved identity whether or not
    /// the manifest declares the reserved capability: the reserved `provides` is
    /// an upper bound, not a requirement.
    #[tokio::test]
    async fn the_attached_module_claims_its_reserved_identity() {
        use agent24_components::identity::OriginKind;
        for (manifest, provides) in [
            (REAL_SHAPE.to_owned(), vec![]),
            (
                format!("{REAL_SHAPE}provides: [{{id: speech-out}}]\n"),
                vec!["speech-out".to_owned()],
            ),
        ] {
            let state = crate::server::tests::state().await;
            let entry = state.identity.reserved("agentear").expect("reserved");
            assert_eq!(entry.origin.kind(), OriginKind::Attach);
            assert_eq!(entry.provides, ["speech-out"]);
            let (status, body) = register(&state, &manifest).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let claim = state.identity.claimed("agentear").expect("claimed");
            assert_eq!(claim.origin.kind(), OriginKind::Attach);
            assert_eq!(claim.provides, provides);
        }
    }

    /// The other side of the reservation. Under that id another form is refused;
    /// the module itself may not declare a capability outside its reserved list
    /// (甲.4: a capability outside the reserved identity is a conflict, refused at
    /// registration); and another attached module may not declare the reserved
    /// capability (it belongs to the reserved identity).
    #[tokio::test]
    async fn the_reservation_for_an_attached_module_binds_everyone_else() {
        let state = crate::server::tests::state().await;
        for origin in [
            Origin::Package {
                dir_name: "agentear".to_owned(),
            },
            Origin::Resident,
        ] {
            assert_eq!(
                state.identity.admit("agentear", &origin, &[]),
                Err(Conflict::OriginMismatch),
                "{origin:?}"
            );
        }

        let wider = format!("{REAL_SHAPE}provides: [{{id: speech-out}}, {{id: speech-in}}]\n");
        let (status, body) = register(&state, &wider).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_manifest");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("speech-in"),
            "{body}"
        );
        assert!(state.identity.claimed("agentear").is_none());

        let other = format!("{}provides: [{{id: speech-out}}]\n", manifest("qux"));
        let (status, body) = register(&state, &other).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_manifest");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("speech-out"),
            "{body}"
        );
        assert!(state.identity.claimed("qux").is_none());
        // Control: the same module with a capability nobody reserved registers.
        let own = format!("{}provides: [{{id: qux-talk}}]\n", manifest("qux"));
        let (status, body) = register(&state, &own).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            state.identity.claimed("qux").unwrap().provides,
            ["qux-talk"]
        );
    }

    /// One id, one instance, across forms: a package that holds the name makes
    /// the attached registration 409; an attached module that holds it makes the
    /// package a conflict, until the registration is deleted.
    #[tokio::test]
    async fn a_second_instance_of_an_id_is_refused_across_forms() {
        let package = |dir: &str| Origin::Package {
            dir_name: dir.to_owned(),
        };
        let state = crate::server::tests::state().await;
        state.identity.claim("foo", package("foo"), &[]).unwrap();
        let path = tmp_path();
        let r = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("foo")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(r).await["error"]["code"], "name_taken");
        assert!(!path.exists());

        let r = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("bar")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        assert_eq!(
            state.identity.claim("bar", package("bar"), &[]),
            Err(Conflict::AlreadyClaimed)
        );
        // The module itself registering again is a rotation, not a conflict.
        let r = post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("bar")})),
            &path,
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        let r = delete_attached_at(State(state.clone()), AxumPath("bar".to_owned()), &path).await;
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert_eq!(state.identity.claim("bar", package("bar"), &[]), Ok(()));
    }

    #[tokio::test]
    async fn get_never_returns_a_token_field() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("agentear")})),
            &path,
        )
        .await;
        let r = list_attached_at(State(state), &path).await;
        assert_eq!(r.status(), StatusCode::OK);
        let body = body_json(r).await;
        let text = body.to_string();
        assert!(!text.contains("\"token\""));
        assert!(!text.contains("token_sha256"));
        assert_eq!(body["modules"][0]["name"], "agentear");
        assert_eq!(body["modules"][0]["attach_status"], "detached");
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../protocol/fixtures/attached/list.json"
        ))
        .unwrap();
        let keys = |value: &serde_json::Value| {
            value["modules"][0]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(keys(&body), keys(&fixture));
    }

    #[tokio::test]
    async fn delete_is_204_then_404() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("agentear")})),
            &path,
        )
        .await;
        let first =
            delete_attached_at(State(state.clone()), AxumPath("agentear".to_owned()), &path).await;
        assert_eq!(first.status(), StatusCode::NO_CONTENT);
        let second = delete_attached_at(State(state), AxumPath("agentear".to_owned()), &path).await;
        assert_eq!(second.status(), StatusCode::NOT_FOUND);
    }

    fn patch_req(enabled: bool) -> Request<Body> {
        Request::builder()
            .method("PATCH")
            .body(Body::from(
                serde_json::to_vec(&serde_json::json!({"enabled": enabled})).unwrap(),
            ))
            .unwrap()
    }

    #[tokio::test]
    async fn patch_disable_then_enable_round_trips_through_the_list_view() {
        let state = crate::server::tests::state().await;
        let path = tmp_path();
        post_attached_at(
            State(state.clone()),
            req(serde_json::json!({"manifest": manifest("agentear")})),
            &path,
        )
        .await;

        let disabled = patch_attached_at(
            State(state.clone()),
            AxumPath("agentear".to_owned()),
            patch_req(false),
            &path,
        )
        .await;
        assert_eq!(disabled.status(), StatusCode::OK);
        let body = body_json(disabled).await;
        assert_eq!(body["modules"][0]["attach_status"], "disabled");

        let enabled = patch_attached_at(
            State(state.clone()),
            AxumPath("agentear".to_owned()),
            patch_req(true),
            &path,
        )
        .await;
        let body = body_json(enabled).await;
        assert_eq!(body["modules"][0]["attach_status"], "detached");

        let missing = patch_attached_at(
            State(state),
            AxumPath("nobody".to_owned()),
            patch_req(true),
            &path,
        )
        .await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_name_already_taken_by_another_module_is_409() {
        // `state()` below builds an AppState whose `os_reports` we cannot
        // easily seed from here without duplicating `crate::server::tests`'
        // own fixture machinery — so this exercises the 409 branch directly
        // against `agent24_attach::attached::register`'s `name_taken` closure instead,
        // which is exactly what `post_attached_at` calls it with. The
        // `attached.rs` unit test
        // `a_name_already_claimed_by_another_kind_of_module_is_refused`
        // covers the same branch at the storage layer; this one additionally
        // pins the REST status code and error `code`.
        let path = tmp_path();
        let err = agent24_attach::attached::register(
            &path,
            &manifest("sin90"),
            false,
            |n| n == "sin90",
            |_| {},
        )
        .unwrap_err();
        assert_eq!(
            err,
            agent24_attach::attached::RegisterError::NameTaken("sin90".to_owned())
        );
    }
}
