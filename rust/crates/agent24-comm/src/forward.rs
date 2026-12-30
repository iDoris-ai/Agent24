//! `/comm/*` answered by the provider of the messaging capability over HTTP
//! ([`crate::client`]) instead of by single-shot CLI runs. Same routes and request
//! bodies as [`crate::router`], and the same answer shapes, minus `/install` and
//! `/daemon*` (those stay with the kernel's generic component lifecycle). Where
//! the provider behaves differently the answer follows the provider (e.g.
//! `/inbox/pull` is a no-op).
//!
//! What this file adds on top of forwarding: the request checks the CLI router
//! already made (names, npubs, relay URLs, ids, confirm flags; the provider has
//! its own as well), the renames (`as`/`from` → `identity`), and the few answer
//! conversions listed per route (`/history`, `/unlock`, `/relay`,
//! `/identity/import`, `/import`, `/send`). The key backup is still written by
//! the kernel ([`crate::export`]): the provider only returns the encrypted text.
//! No message, identity or contact data is made up here; the only fixed values
//! are the old shape's `outbox: 0` / `db_files: []` in `/import`, which the
//! provider does not report.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::{
    Provider, Reply, Upstream, WRITE_TIMEOUT, enc, map_upstream_failure, with_query,
};
use crate::error::CommError;
use crate::groupchat::{MAX_BODY_BYTES, MAX_INVITEES, hex32, npub, text};
use crate::npub::is_valid_npub;
use crate::password::Password;
use crate::router::{
    MAX_RELAYS, UnlockSecret, check_nickname_len, check_relay_url, classify_send_result,
    conversation_peer_ok, invalid_if_bad_name, invalid_if_blank, validate_contact_target,
    with_event_id,
};

type CommResult = Result<Json<Value>, CommError>;

/// `/history` without `limit`: the CLI's `history inbox` default.
const HISTORY_DEFAULT_LIMIT: usize = 20;

/// How long the one-export-at-a-time gate stays held after an upstream
/// timeout. The provider's own write deadline is shorter than our write
/// timeout, but its handler is not killed by it; by the time our timeout plus
/// this hold has passed, it has long abandoned the request.
const EXPORT_HOLD_AFTER_TIMEOUT: Duration = WRITE_TIMEOUT;

type ProviderFn = dyn Fn() -> Provider + Send + Sync;

#[derive(Clone)]
struct Forward {
    provider: Arc<ProviderFn>,
    /// One key backup at a time (a second gets `export_in_progress`).
    export_gate: Arc<tokio::sync::Mutex<()>>,
    /// How long the export gate stays held after an upstream timeout, so a
    /// second backup does not overlap one the provider may still be finishing.
    export_hold_after_timeout: Duration,
}

impl Forward {
    /// The provider as it is now; asked again for every request (a restart
    /// changes its port and secret).
    fn ready(&self) -> Result<(Upstream, PathBuf), CommError> {
        let unavailable = |code, message: String| {
            CommError::Coded(StatusCode::SERVICE_UNAVAILABLE, code, message)
        };
        match (self.provider)() {
            Provider::Ready {
                transport,
                data_dir,
            } => Ok((Upstream(transport), data_dir)),
            Provider::Starting => Err(unavailable(
                "starting",
                "the messaging service is starting".to_owned(),
            )),
            Provider::Absent => Err(unavailable(
                "not_configured",
                "no messaging service is installed".to_owned(),
            )),
            Provider::Unavailable(reason) => Err(unavailable("unavailable", reason)),
        }
    }

    fn upstream(&self) -> Result<Upstream, CommError> {
        self.ready().map(|(upstream, _)| upstream)
    }
}

fn ok(data: Value) -> CommResult {
    Ok(Json(json!({"ok": true, "data": data})))
}

fn body<T>(parsed: Result<Json<T>, JsonRejection>) -> Result<T, CommError> {
    parsed
        .map(|Json(v)| v)
        .map_err(|e| CommError::Invalid(e.body_text()))
}

fn query<T>(parsed: Result<Query<T>, QueryRejection>) -> Result<T, CommError> {
    parsed
        .map(|Query(v)| v)
        .map_err(|e| CommError::Invalid(e.body_text()))
}

/// A JSON object of the pairs whose value is present (the provider refuses unknown
/// fields, and an absent one means its default).
fn object(pairs: Vec<(&str, Option<Value>)>) -> Value {
    let map: Map<String, Value> = pairs
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v)))
        .collect();
    Value::Object(map)
}

fn check_limit(limit: Option<u32>) -> Result<(), CommError> {
    match limit {
        Some(limit) if !(1..=200).contains(&limit) => Err(CommError::Invalid(format!(
            "limit must be in 1..=200, got {limit}"
        ))),
        _ => Ok(()),
    }
}

/// Refuses `.` and `..`: `enc()` leaves dots alone and dot segments get
/// collapsed while the URL is parsed, which would send the request to a
/// different path than the one built here.
fn reject_dot_segment(field: &'static str, value: &str) -> Result<(), CommError> {
    if value == "." || value == ".." {
        return Err(CommError::Invalid(format!(
            "{field} must not be \".\" or \"..\""
        )));
    }
    Ok(())
}

/// A name about to become one URL path segment: the usual name rules, plus
/// the dot-segment refusal.
fn path_name(field: &'static str, value: &str) -> Result<(), CommError> {
    invalid_if_bad_name(field, value)?;
    reject_dot_segment(field, value)
}

/// The comm routes backed by the provider `provider` returns, relative to where
/// the caller nests them (`/api/v1/comm`).
pub fn http_router(provider: impl Fn() -> Provider + Send + Sync + 'static) -> Router {
    router_with_hold(provider, EXPORT_HOLD_AFTER_TIMEOUT)
}

/// [`http_router`] with an explicit post-timeout export-gate hold (tests).
fn router_with_hold(
    provider: impl Fn() -> Provider + Send + Sync + 'static,
    hold: Duration,
) -> Router {
    Router::new()
        .route("/identity", get(list_identity).post(create_identity))
        .route("/identity/default", post(use_identity))
        .route("/identity/export", post(export_identity))
        .route("/identity/import", post(import_identity))
        .route("/unlock", post(unlock))
        .route("/contact", get(list_contact).post(add_contact))
        .route(
            "/contact/{name}",
            patch(rename_contact).delete(remove_contact),
        )
        .route("/relay", get(list_relay).put(set_relay))
        .route("/relay/probe", post(probe_relay))
        .route("/import", post(import))
        .route("/send", post(send_message))
        .route("/history", get(get_history))
        .route("/history/conversation", get(get_conversation))
        .route("/inbox/pull", post(pull_inbox))
        .route("/outbox", get(list_outbox))
        .route("/outbox/{event_id}/retry", post(retry_outbox))
        .route("/outbox/clear", post(clear_outbox))
        .route("/groupchat", get(list_groups).post(create_group))
        .route("/groupchat/{group_id}/members", get(group_members))
        .route("/groupchat/{group_id}/invites", get(group_invites))
        .route(
            "/groupchat/{group_id}/messages",
            get(group_history).post(group_send),
        )
        .route(
            "/groupchat/{group_id}/messages/{logical_id}",
            get(group_status),
        )
        .route(
            "/groupchat/{group_id}/messages/{logical_id}/retry",
            post(group_retry),
        )
        .route("/groupchat/invites/{invite_id}/accept", post(group_accept))
        .with_state(Forward {
            provider: Arc::new(provider),
            export_gate: Arc::new(tokio::sync::Mutex::new(())),
            export_hold_after_timeout: hold,
        })
}

// ---------------------------------------------------------------------
// identity
// ---------------------------------------------------------------------

async fn list_identity(State(f): State<Forward>) -> CommResult {
    ok(f.upstream()?
        .data("GET", "/v1/identities".to_owned(), None)
        .await?)
}

#[derive(Deserialize)]
struct IdentityCreateReq {
    nickname: String,
    #[serde(default)]
    default: bool,
}

async fn create_identity(
    State(f): State<Forward>,
    Json(req): Json<IdentityCreateReq>,
) -> CommResult {
    let upstream = f.upstream()?;
    invalid_if_bad_name("nickname", &req.nickname)?;
    check_nickname_len(&req.nickname)?;
    let body = json!({"nickname": req.nickname, "default": req.default});
    ok(upstream
        .data("POST", "/v1/identities".to_owned(), Some(body))
        .await?)
}

#[derive(Deserialize)]
struct IdentityDefaultReq {
    nickname: String,
}

async fn use_identity(State(f): State<Forward>, Json(req): Json<IdentityDefaultReq>) -> CommResult {
    let upstream = f.upstream()?;
    invalid_if_bad_name("nickname", &req.nickname)?;
    let body = json!({"nickname": req.nickname});
    ok(upstream
        .data("POST", "/v1/identities/default".to_owned(), Some(body))
        .await?)
}

/// `(npub, is_default)` of the identity called `nickname`.
async fn identity_entry(
    upstream: &Upstream,
    nickname: &str,
) -> Result<Option<(String, bool)>, CommError> {
    let listed = upstream
        .data("GET", "/v1/identities".to_owned(), None)
        .await?;
    Ok(listed.as_array().and_then(|items| {
        items
            .iter()
            .find(|i| i.get("nickname").and_then(Value::as_str) == Some(nickname))
            .and_then(|i| {
                Some((
                    i.get("npub").and_then(Value::as_str)?.to_owned(),
                    i.get("default").and_then(Value::as_bool).unwrap_or(false),
                ))
            })
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityExportReq {
    nickname: String,
    path: String,
    backup_password: UnlockSecret,
}

/// `POST /comm/identity/export`: the provider encrypts the key
/// (`POST /v1/identities/{nickname}/export`), the kernel verifies the backup and
/// writes it at `path`, outside the provider's data directory, never replacing
/// anything. Answers `{nickname, npub, path, format, warnings?}`.
async fn export_identity(
    State(f): State<Forward>,
    payload: Result<Json<IdentityExportReq>, JsonRejection>,
) -> CommResult {
    let Json(req) = payload.map_err(|_| CommError::Invalid("invalid export request".to_owned()))?;
    let (upstream, data_dir) = f.ready()?;
    path_name("nickname", &req.nickname)?;
    check_nickname_len(&req.nickname)?;
    invalid_if_blank("path", &req.path)?;
    crate::export::validate_backup_password(&req.backup_password.0)?;
    let dest = PathBuf::from(&req.path);
    let _single = Arc::clone(&f.export_gate).try_lock_owned().map_err(|_| {
        CommError::Conflict(
            "export_in_progress: another key backup is already running".to_owned(),
            Some(json!({"reason": "export_in_progress"})),
        )
    })?;
    let staged = crate::export::Staged::begin(&dest, &data_dir)?;
    let (npub, _) = identity_entry(&upstream, &req.nickname)
        .await?
        .ok_or_else(|| CommError::NotFound("identity not found".to_owned()))?;
    let path = format!("/v1/identities/{}/export", enc(&req.nickname));
    let body = json!({"backup_password": req.backup_password.0.as_str()});
    let reply = match upstream.reply("POST", path, Some(body)).await {
        Ok(reply) => reply,
        Err(err) => {
            if matches!(err, CommError::Timeout) {
                // The provider may still be finishing the backup (its handler
                // is not killed by its own write deadline); keep the gate held
                // for a while so a second export does not overlap it.
                let hold = f.export_hold_after_timeout;
                tokio::spawn(async move {
                    tokio::time::sleep(hold).await;
                    drop(_single);
                });
            }
            return Err(err);
        }
    };
    let data = match reply {
        Reply::Ok(data) => data,
        Reply::Failed {
            status,
            error,
            message,
            data,
        } => return Err(map_upstream_failure(status, &error, &message, data)),
    };
    let outcome =
        crate::export::publish_verified_backup(&data, &npub, &req.backup_password.0, staged)
            .await?;
    tracing::info!(nickname = %req.nickname, "identity key backup exported");
    let mut data = json!({
        "nickname": req.nickname,
        "npub": npub,
        "path": req.path,
        "format": "ncryptsec",
    });
    if let Some(warnings) = outcome.warnings_json() {
        data["warnings"] = warnings;
    }
    ok(data)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityImportReq {
    nickname: String,
    ncryptsec: String,
    backup_password: UnlockSecret,
    #[serde(default)]
    default: bool,
}

/// `POST /comm/identity/import` → `POST /v1/identities/import`. Answers
/// `{status:"imported", nickname, npub, default}`, `default` read back from the
/// identity list; the key already being present answers
/// `{status:"already_present", nickname?, npub?}`.
async fn import_identity(
    State(f): State<Forward>,
    payload: Result<Json<IdentityImportReq>, JsonRejection>,
) -> CommResult {
    let Json(req) =
        payload.map_err(|_| CommError::Invalid("invalid restore request".to_owned()))?;
    let upstream = f.upstream()?;
    invalid_if_bad_name("nickname", &req.nickname)?;
    check_nickname_len(&req.nickname)?;
    let ncryptsec = crate::export::parse_backup_text(&req.ncryptsec)?;
    crate::export::validate_restore_password(&req.backup_password.0)?;
    crate::export::check_backup_structure(ncryptsec)?;
    // Whether this import is the keystore's first identity, for the `default`
    // fallback below: the CLI made a first identity the default even when the
    // answer could not be read back.
    let prior = upstream
        .data("GET", "/v1/identities".to_owned(), None)
        .await?;
    let is_first_identity = prior
        .as_array()
        .ok_or_else(|| CommError::Upstream("identity list did not return an array".to_owned()))?
        .is_empty();
    let body = json!({
        "nickname": req.nickname,
        "ncryptsec": ncryptsec,
        "backup_password": req.backup_password.0.as_str(),
        "default": req.default,
    });
    match upstream
        .reply("POST", "/v1/identities/import".to_owned(), Some(body))
        .await?
    {
        Reply::Ok(data) => {
            let nickname = data
                .get("nickname")
                .and_then(Value::as_str)
                .unwrap_or(&req.nickname)
                .to_owned();
            let became_default = identity_entry(&upstream, &nickname)
                .await
                .ok()
                .flatten()
                .map_or(req.default || is_first_identity, |(_, is_default)| {
                    is_default
                });
            ok(json!({
                "status": "imported",
                "nickname": nickname,
                "npub": data.get("npub").cloned().unwrap_or(Value::Null),
                "default": became_default,
            }))
        }
        Reply::Failed {
            status,
            error,
            message,
            data,
        } => {
            // The codes every route shares go through the common table (a 423
            // keeps the provider's own reason); only the import-specific codes
            // keep their established answer shapes.
            match error.as_str() {
                "npub_exists" | "bad_backup_password" | "invalid_key" => {
                    match crate::export::classify_import_failure(&error, &message, data) {
                        crate::export::ImportFailure::AlreadyPresent { message } => {
                            let named = crate::export::nickname_from_npub_exists(&message);
                            let npub = match named {
                                Some(nickname) => identity_entry(&upstream, nickname)
                                    .await
                                    .ok()
                                    .flatten()
                                    .map(|(npub, _)| npub),
                                None => None,
                            };
                            let nickname = npub.as_ref().and(named);
                            ok(
                                json!({"status": "already_present", "nickname": nickname, "npub": npub}),
                            )
                        }
                        crate::export::ImportFailure::Failed(e) => Err(e),
                    }
                }
                _ => Err(map_upstream_failure(status, &error, &message, data)),
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnlockReq {
    password: UnlockSecret,
    /// Accepted to keep the request shape. The provider always keeps the
    /// password in its own keychain entry on a successful unlock, so
    /// `remember:false` cannot be honoured: the answer reports what actually
    /// happened and the request is logged. Refusing it instead is a
    /// wiring-slice decision to make together with the desktop, whose
    /// remember checkbox defaults to false.
    #[serde(default)]
    remember: bool,
}

/// `POST /comm/unlock` → `POST /v1/unlock`. The provider's `{stored:"keychain"}`
/// answers as `{unlocked:true, remembered:true}`.
async fn unlock(
    State(f): State<Forward>,
    payload: Result<Json<UnlockReq>, JsonRejection>,
) -> CommResult {
    let Json(req) = payload.map_err(|_| CommError::Invalid("invalid unlock request".to_owned()))?;
    let upstream = f.upstream()?;
    Password::new(req.password.0.as_bytes().to_vec())
        .map_err(|e| CommError::Invalid(e.to_string()))?;
    let body = json!({"password": req.password.0.as_str()});
    let data = upstream
        .data("POST", "/v1/unlock".to_owned(), Some(body))
        .await?;
    let remembered = data.get("stored").and_then(Value::as_str) == Some("keychain");
    if !req.remember && remembered {
        tracing::warn!(
            "unlock was asked to keep the password for the session only (remember:false), \
             but the messaging service always stores it in its own keychain"
        );
    }
    ok(json!({"unlocked": true, "remembered": remembered}))
}

// ---------------------------------------------------------------------
// contact
// ---------------------------------------------------------------------

async fn list_contact(State(f): State<Forward>) -> CommResult {
    ok(f.upstream()?
        .data("GET", "/v1/contacts".to_owned(), None)
        .await?)
}

#[derive(Deserialize)]
struct ContactAddReq {
    nickname: String,
    npub: String,
    #[serde(default)]
    role: Option<String>,
}

async fn add_contact(State(f): State<Forward>, Json(req): Json<ContactAddReq>) -> CommResult {
    let upstream = f.upstream()?;
    invalid_if_bad_name("nickname", &req.nickname)?;
    check_nickname_len(&req.nickname)?;
    if !is_valid_npub(&req.npub) {
        return Err(CommError::Invalid(format!(
            "{:?} is not a well-formed npub",
            req.npub
        )));
    }
    let body = object(vec![
        ("nickname", Some(json!(req.nickname))),
        ("npub", Some(json!(req.npub))),
        ("role", req.role.map(Value::String)),
    ]);
    ok(upstream
        .data("POST", "/v1/contacts".to_owned(), Some(body))
        .await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContactRenameReq {
    nickname: String,
}

/// A contact edit; `nickname_exists` is a `conflict`, as before.
async fn edit_contact(
    upstream: &Upstream,
    method: &'static str,
    name: &str,
    body: Option<Value>,
) -> CommResult {
    let path = format!("/v1/contacts/{}", enc(name));
    match upstream.reply(method, path, body).await? {
        Reply::Ok(data) => ok(data),
        Reply::Failed {
            error,
            message,
            data,
            ..
        } if error == "nickname_exists" => Err(CommError::Conflict(message, data)),
        failed => Err(failed
            .into_data()
            .err()
            .unwrap_or_else(|| CommError::Upstream("unexpected answer".to_owned()))),
    }
}

async fn rename_contact(
    State(f): State<Forward>,
    AxumPath(name): AxumPath<String>,
    payload: Result<Json<ContactRenameReq>, JsonRejection>,
) -> CommResult {
    let Json(req) =
        payload.map_err(|_| CommError::Invalid("invalid contact rename request".to_owned()))?;
    let upstream = f.upstream()?;
    validate_contact_target(&name)?;
    reject_dot_segment("name", &name)?;
    invalid_if_bad_name("nickname", &req.nickname)?;
    check_nickname_len(&req.nickname)?;
    let body = json!({"nickname": req.nickname});
    edit_contact(&upstream, "PATCH", &name, Some(body)).await
}

async fn remove_contact(State(f): State<Forward>, AxumPath(name): AxumPath<String>) -> CommResult {
    let upstream = f.upstream()?;
    validate_contact_target(&name)?;
    reject_dot_segment("name", &name)?;
    edit_contact(&upstream, "DELETE", &name, None).await
}

// ---------------------------------------------------------------------
// relay
// ---------------------------------------------------------------------

/// The provider's `{relays, source}` plus `configured` (`source == "config"`).
fn with_configured(mut data: Value) -> Value {
    let configured = data.get("source").and_then(Value::as_str) == Some("config");
    if let Value::Object(map) = &mut data {
        map.insert("configured".to_owned(), Value::Bool(configured));
    }
    data
}

async fn list_relay(State(f): State<Forward>) -> CommResult {
    let data = f
        .upstream()?
        .data("GET", "/v1/relays".to_owned(), None)
        .await?;
    ok(with_configured(data))
}

#[derive(Deserialize)]
struct RelaySetReq {
    relays: Vec<String>,
}

async fn set_relay(State(f): State<Forward>, Json(req): Json<RelaySetReq>) -> CommResult {
    let upstream = f.upstream()?;
    if req.relays.is_empty() || req.relays.len() > MAX_RELAYS {
        return Err(CommError::Invalid(format!(
            "relays must have 1..={MAX_RELAYS} entries, got {}",
            req.relays.len()
        )));
    }
    for url in &req.relays {
        check_relay_url(url)?;
    }
    let body = json!({"relays": req.relays});
    let data = upstream
        .data("PUT", "/v1/relays".to_owned(), Some(body))
        .await?;
    ok(with_configured(data))
}

#[derive(Deserialize, Default)]
struct RelayProbeReq {
    url: Option<String>,
}

/// `POST /comm/relay/probe` → `GET /v1/relays/info?url=&timeout=5`. Without a
/// `url`, the first configured relay is named explicitly so a failure can still
/// say which one. A relay that cannot be reached (`network_error`) is the probe's
/// negative result, `{url, connected:false, error}`, not an error.
async fn probe_relay(State(f): State<Forward>, Json(req): Json<RelayProbeReq>) -> CommResult {
    let upstream = f.upstream()?;
    let target = match req.url.filter(|url| !url.is_empty()) {
        Some(url) => Some(url),
        None => upstream
            .data("GET", "/v1/relays".to_owned(), None)
            .await
            .ok()
            .and_then(|d| {
                d.get("relays")?
                    .as_array()?
                    .first()?
                    .as_str()
                    .map(str::to_owned)
            }),
    };
    let path = with_query(
        "/v1/relays/info",
        &[("url", target.as_deref()), ("timeout", Some("5"))],
    );
    let (url, connected, error) = match upstream.reply("GET", path, None).await? {
        Reply::Ok(data) => (
            data.get("url")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(target),
            data.get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            None,
        ),
        Reply::Failed { error, message, .. } if error == "network_error" => {
            (target, false, Some(message))
        }
        failed => return Err(failed.into_data().err().unwrap_or(CommError::Timeout)),
    };
    ok(json!({"url": url, "connected": connected, "error": error}))
}

// ---------------------------------------------------------------------
// import of an outside data directory
// ---------------------------------------------------------------------

#[derive(Deserialize)]
struct ImportReq {
    from: String,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

/// `POST /comm/import` → `POST /v1/identities/import-legacy`: the identities and
/// contacts of the outside directory are merged in (its history and outbox are
/// not). Answers the old counts; `outbox` is 0 and `db_files` empty.
async fn import(State(f): State<Forward>, Json(req): Json<ImportReq>) -> CommResult {
    let upstream = f.upstream()?;
    if !req.confirm {
        return Err(CommError::ConfirmRequired);
    }
    if req.dry_run {
        return Err(CommError::Invalid(
            "dry_run is not supported by the messaging service".to_owned(),
        ));
    }
    if let Some(password) = &req.password {
        Password::new(password.as_bytes().to_vec())
            .map_err(|e| CommError::Invalid(e.to_string()))?;
    }
    let body = object(vec![
        ("from", Some(json!(req.from))),
        ("password", req.password.map(Value::String)),
    ]);
    let data = upstream
        .data(
            "POST",
            "/v1/identities/import-legacy".to_owned(),
            Some(body),
        )
        .await?;
    let count = |key: &str| data.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    ok(json!({
        "identities": count("identities"),
        "contacts": count("contacts"),
        "outbox": 0,
        "db_files": [],
    }))
}

// ---------------------------------------------------------------------
// send / history / inbox / outbox
// ---------------------------------------------------------------------

#[derive(Deserialize)]
struct SendReq {
    to: String,
    content: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default = "default_encrypt")]
    encrypt: bool,
}

fn default_encrypt() -> bool {
    true
}

/// `POST /comm/send` → `POST /v1/messages` (`from` → `identity`). As before, it
/// refuses while no relay is configured by the user, and a send that reached a
/// relay but left local bookkeeping unsure is `partial`.
async fn send_message(State(f): State<Forward>, Json(req): Json<SendReq>) -> CommResult {
    let upstream = f.upstream()?;
    invalid_if_blank("to", &req.to)?;
    invalid_if_blank("content", &req.content)?;
    let relays = upstream.data("GET", "/v1/relays".to_owned(), None).await?;
    if relays.get("source").and_then(Value::as_str) != Some("config") {
        return Err(CommError::NotConfigured(
            "no relay is configured".to_owned(),
        ));
    }
    let body = object(vec![
        ("to", Some(json!(req.to))),
        ("content", Some(json!(req.content))),
        ("encrypt", Some(json!(req.encrypt))),
        ("identity", req.from.map(Value::String)),
    ]);
    let data = upstream
        .data("POST", "/v1/messages".to_owned(), Some(body))
        .await?;
    ok(classify_send_result(data)?)
}

#[derive(Deserialize, Default)]
struct HistoryQuery {
    #[serde(rename = "as")]
    as_: Option<String>,
    limit: Option<u32>,
}

/// `GET /comm/history?as=&limit=`: the newest `limit` (default 20) inbox
/// messages, newest first, as an array.
///
/// The identity is resolved once: with no `as`, the default identity is read
/// up front and named on the request, so a default switch cannot mix two
/// identities into one answer; with no default either, the answer is 409
/// `not_configured`, as the CLI router answered.
///
/// The provider's `order=desc` returns the newest `limit` messages directly,
/// so the old page-to-the-end splice is gone. Should the contract ever allow
/// a `limit` beyond one page, paging towards older messages must use the
/// page's smallest `seq` as `before` — never `next_after`.
async fn get_history(
    State(f): State<Forward>,
    q: Result<Query<HistoryQuery>, QueryRejection>,
) -> CommResult {
    let upstream = f.upstream()?;
    let q = query(q)?;
    check_limit(q.limit)?;
    let limit = q.limit.map_or(HISTORY_DEFAULT_LIMIT, |l| l as usize);
    let identity = match q.as_.as_deref() {
        Some(name) => name.to_owned(),
        None => default_identity_nickname(&upstream).await?,
    };
    let limit_text = limit.to_string();
    let path = with_query(
        "/v1/inbox",
        &[
            ("identity", Some(identity.as_str())),
            ("order", Some("desc")),
            ("limit", Some(&limit_text)),
        ],
    );
    let page = upstream.data("GET", path, None).await?;
    let messages = page
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| CommError::Upstream("inbox page has no messages".to_owned()))?;
    ok(Value::Array(messages.clone()))
}

/// The default identity's nickname, read once. No default: 409
/// `not_configured`, as the CLI router answered.
async fn default_identity_nickname(upstream: &Upstream) -> Result<String, CommError> {
    let listed = upstream
        .data("GET", "/v1/identities".to_owned(), None)
        .await?;
    listed
        .as_array()
        .ok_or_else(|| CommError::Upstream("identity list did not return an array".to_owned()))?
        .iter()
        .find(|item| item.get("default").and_then(Value::as_bool) == Some(true))
        .and_then(|item| item.get("nickname").and_then(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| CommError::NotConfigured("no default identity is configured".to_owned()))
}

#[derive(Deserialize, Default)]
struct ConversationQuery {
    with: Option<String>,
    #[serde(rename = "as")]
    as_: Option<String>,
    limit: Option<u32>,
}

async fn get_conversation(
    State(f): State<Forward>,
    q: Result<Query<ConversationQuery>, QueryRejection>,
) -> CommResult {
    let upstream = f.upstream()?;
    let q = query(q)?;
    let with = q
        .with
        .filter(|name| conversation_peer_ok(name))
        .ok_or_else(|| CommError::Invalid("with must be a nickname or valid npub".to_owned()))?;
    check_limit(q.limit)?;
    let limit = q.limit.map(|l| l.to_string());
    let path = with_query(
        "/v1/history/conversation",
        &[
            ("with", Some(&with)),
            ("identity", q.as_.as_deref()),
            ("limit", limit.as_deref()),
        ],
    );
    ok(upstream.data("GET", path, None).await?)
}

#[derive(Deserialize, Default)]
struct InboxPullReq {
    #[serde(rename = "as", default)]
    #[allow(dead_code)]
    as_: Option<String>,
}

/// `POST /comm/inbox/pull`: nothing to do, the provider receives all the time.
async fn pull_inbox(State(f): State<Forward>, Json(_req): Json<InboxPullReq>) -> CommResult {
    f.upstream()?;
    ok(json!([]))
}

#[derive(Deserialize, Default)]
struct OutboxQuery {
    failed_only: Option<bool>,
}

async fn list_outbox(
    State(f): State<Forward>,
    q: Result<Query<OutboxQuery>, QueryRejection>,
) -> CommResult {
    let upstream = f.upstream()?;
    let q = query(q)?;
    let failed_only = (q.failed_only == Some(true)).then_some("true");
    let path = with_query("/v1/outbox", &[("failed_only", failed_only)]);
    ok(upstream.data("GET", path, None).await?)
}

/// `POST /comm/outbox/{event_id}/retry` → `POST /v1/outbox/{event_id}/retry`. The
/// entry is looked up first (`not_found`), and the answer always carries the
/// `event_id` that was asked for.
async fn retry_outbox(
    State(f): State<Forward>,
    AxumPath(event_id): AxumPath<String>,
) -> CommResult {
    let upstream = f.upstream()?;
    invalid_if_blank("event_id", &event_id)?;
    reject_dot_segment("event_id", &event_id)?;
    let listed = upstream.data("GET", "/v1/outbox".to_owned(), None).await?;
    let known = listed.as_array().is_some_and(|entries| {
        entries
            .iter()
            .any(|e| e.get("id").and_then(Value::as_str) == Some(event_id.as_str()))
    });
    if !known {
        return Err(CommError::NotFound(format!(
            "no outbox entry with id {event_id:?}"
        )));
    }
    let path = format!("/v1/outbox/{}/retry", enc(&event_id));
    match upstream.reply("POST", path, None).await? {
        Reply::Ok(data) => ok(with_event_id(data, &event_id)),
        Reply::Failed {
            status,
            error,
            message,
            data,
        } => Err(map_upstream_failure(
            status,
            &error,
            &message,
            data.map(|d| with_event_id(d, &event_id)),
        )),
    }
}

#[derive(Deserialize)]
struct OutboxClearReq {
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    min_failures: Option<u32>,
}

async fn clear_outbox(State(f): State<Forward>, Json(req): Json<OutboxClearReq>) -> CommResult {
    let upstream = f.upstream()?;
    if !req.confirm {
        return Err(CommError::ConfirmRequired);
    }
    let min = req.min_failures.map(|n| n.to_string());
    let path = with_query(
        "/v1/outbox",
        &[("failed", Some("true")), ("min_failures", min.as_deref())],
    );
    ok(upstream.data("DELETE", path, None).await?)
}

// ---------------------------------------------------------------------
// group chat
// ---------------------------------------------------------------------

/// A list the provider may answer as `null` is always an array.
fn arrayify(mut data: Value, key: &str) -> Value {
    if let Some(slot) = data.get_mut(key)
        && slot.is_null()
    {
        *slot = json!([]);
    }
    data
}

fn check_identity(identity: Option<&str>) -> Result<(), CommError> {
    match identity {
        Some(i) => text("identity", i, 128),
        None => Ok(()),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct IdentityQuery {
    identity: Option<String>,
}

async fn group_read(
    f: &Forward,
    path: &str,
    pairs: &[(&str, Option<&str>)],
    list_key: Option<&str>,
) -> CommResult {
    let upstream = f.upstream()?;
    let data = upstream.data("GET", with_query(path, pairs), None).await?;
    ok(match list_key {
        Some(key) => arrayify(data, key),
        None => data,
    })
}

async fn list_groups(
    State(f): State<Forward>,
    q: Result<Query<IdentityQuery>, QueryRejection>,
) -> CommResult {
    let q = query(q)?;
    check_identity(q.identity.as_deref())?;
    group_read(
        &f,
        "/v1/groups",
        &[("identity", q.identity.as_deref())],
        Some("groups"),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupCreateReq {
    name: String,
    #[serde(default)]
    invitees: Vec<String>,
    identity: Option<String>,
}

async fn create_group(
    State(f): State<Forward>,
    req: Result<Json<GroupCreateReq>, JsonRejection>,
) -> CommResult {
    let req = body(req)?;
    let upstream = f.upstream()?;
    text("name", &req.name, 256)?;
    if req.invitees.is_empty() {
        return Err(CommError::Invalid(
            "invitees must name at least one npub".to_owned(),
        ));
    }
    if req.invitees.len() > MAX_INVITEES {
        return Err(CommError::Invalid(format!(
            "at most {MAX_INVITEES} invitees"
        )));
    }
    for invitee in &req.invitees {
        npub("invitees[]", invitee)?;
    }
    check_identity(req.identity.as_deref())?;
    let body = object(vec![
        ("name", Some(json!(req.name))),
        ("invitees", Some(json!(req.invitees))),
        ("identity", req.identity.map(Value::String)),
    ]);
    ok(upstream
        .data("POST", "/v1/groups".to_owned(), Some(body))
        .await?)
}

async fn group_members(
    State(f): State<Forward>,
    AxumPath(group_id): AxumPath<String>,
    q: Result<Query<IdentityQuery>, QueryRejection>,
) -> CommResult {
    hex32("group_id", &group_id)?;
    let q = query(q)?;
    check_identity(q.identity.as_deref())?;
    let path = format!("/v1/groups/{group_id}/members");
    group_read(
        &f,
        &path,
        &[("identity", q.identity.as_deref())],
        Some("members"),
    )
    .await
}

async fn group_invites(
    State(f): State<Forward>,
    AxumPath(group_id): AxumPath<String>,
    q: Result<Query<IdentityQuery>, QueryRejection>,
) -> CommResult {
    hex32("group_id", &group_id)?;
    let q = query(q)?;
    check_identity(q.identity.as_deref())?;
    let path = format!("/v1/groups/{group_id}/invites");
    group_read(
        &f,
        &path,
        &[("identity", q.identity.as_deref())],
        Some("invites"),
    )
    .await
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct GroupHistoryQuery {
    identity: Option<String>,
    limit: Option<u32>,
    before_id: Option<String>,
    after_id: Option<String>,
}

async fn group_history(
    State(f): State<Forward>,
    AxumPath(group_id): AxumPath<String>,
    q: Result<Query<GroupHistoryQuery>, QueryRejection>,
) -> CommResult {
    hex32("group_id", &group_id)?;
    let q = query(q)?;
    check_limit(q.limit)?;
    if q.before_id.is_some() && q.after_id.is_some() {
        return Err(CommError::Invalid(
            "use only one of before_id and after_id".to_owned(),
        ));
    }
    for (field, v) in [("before_id", &q.before_id), ("after_id", &q.after_id)] {
        if let Some(v) = v {
            text(field, v, 128)?;
        }
    }
    check_identity(q.identity.as_deref())?;
    let limit = q.limit.map(|n| n.to_string());
    let path = format!("/v1/groups/{group_id}/history");
    group_read(
        &f,
        &path,
        &[
            ("identity", q.identity.as_deref()),
            ("limit", limit.as_deref()),
            ("before_id", q.before_id.as_deref()),
            ("after_id", q.after_id.as_deref()),
        ],
        Some("messages"),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSendReq {
    body: String,
    logical_id: Option<String>,
    max_retries: Option<u32>,
    identity: Option<String>,
}

async fn group_send(
    State(f): State<Forward>,
    AxumPath(group_id): AxumPath<String>,
    req: Result<Json<GroupSendReq>, JsonRejection>,
) -> CommResult {
    let req = body(req)?;
    let upstream = f.upstream()?;
    hex32("group_id", &group_id)?;
    text("body", &req.body, MAX_BODY_BYTES)?;
    if let Some(l) = &req.logical_id {
        hex32("logical_id", l)?;
    }
    check_identity(req.identity.as_deref())?;
    let body = object(vec![
        ("body", Some(json!(req.body))),
        ("logical_id", req.logical_id.map(Value::String)),
        ("max_retries", req.max_retries.map(|n| json!(n))),
        ("identity", req.identity.map(Value::String)),
    ]);
    let path = format!("/v1/groups/{group_id}/messages");
    ok(upstream.data("POST", path, Some(body)).await?)
}

async fn group_status(
    State(f): State<Forward>,
    AxumPath((group_id, logical_id)): AxumPath<(String, String)>,
    q: Result<Query<IdentityQuery>, QueryRejection>,
) -> CommResult {
    hex32("group_id", &group_id)?;
    hex32("logical_id", &logical_id)?;
    let q = query(q)?;
    check_identity(q.identity.as_deref())?;
    let path = format!("/v1/groups/{group_id}/status");
    group_read(
        &f,
        &path,
        &[
            ("logical_id", Some(&logical_id)),
            ("identity", q.identity.as_deref()),
        ],
        None,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupRetryReq {
    recipient: Option<String>,
    identity: Option<String>,
}

async fn group_retry(
    State(f): State<Forward>,
    AxumPath((group_id, logical_id)): AxumPath<(String, String)>,
    req: Result<Json<GroupRetryReq>, JsonRejection>,
) -> CommResult {
    let req = body(req)?;
    let upstream = f.upstream()?;
    hex32("group_id", &group_id)?;
    hex32("logical_id", &logical_id)?;
    if let Some(r) = &req.recipient {
        npub("recipient", r)?;
    }
    check_identity(req.identity.as_deref())?;
    let body = object(vec![
        ("logical_id", Some(json!(logical_id))),
        ("recipient", req.recipient.map(Value::String)),
        ("identity", req.identity.map(Value::String)),
    ]);
    let path = format!("/v1/groups/{group_id}/retry");
    ok(upstream.data("POST", path, Some(body)).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupAcceptReq {
    identity: Option<String>,
}

async fn group_accept(
    State(f): State<Forward>,
    AxumPath(invite_id): AxumPath<String>,
    req: Result<Json<GroupAcceptReq>, JsonRejection>,
) -> CommResult {
    let req = body(req)?;
    let upstream = f.upstream()?;
    hex32("invite_id", &invite_id)?;
    check_identity(req.identity.as_deref())?;
    let body = object(vec![("identity", req.identity.map(Value::String))]);
    let path = format!("/v1/invites/{invite_id}/accept");
    ok(upstream.data("POST", path, Some(body)).await?)
}

#[cfg(test)]
#[path = "tests/forward.rs"]
mod tests;
