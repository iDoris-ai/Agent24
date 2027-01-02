//! The HTTP side of comm: how a `/comm/*` request reaches the provider of the
//! messaging capability, a resident component that answers `/v1/*` on loopback.
//!
//! This crate keeps no HTTP client of its own (the COMM-5b dependency boundary,
//! `tests/comm_dependency_allowlist.rs`): the kernel hands it a [`Transport`] for
//! the provider's current endpoint, one that sends to `127.0.0.1:<port>` with the
//! secret of the current start as `Authorization: Bearer` and the same address as
//! `Host`. Everything about what is sent and how the answer is read is here.
//!
//! Answers use the CLI's `--json` envelope, `{ok:true,data}` or
//! `{ok:false,error,message,data?}`. A failure maps to [`CommError`] through
//! [`map_upstream_failure`], which follows the provider's v0.35.0 error contract
//! while keeping the outward code names the `/comm/*` contract already had; the
//! mapping table lives on that function.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

use crate::error::{CommError, map_envelope_failure};

/// Longest wait for an answer to a read.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for an answer to a write. The provider gives up on a request
/// after 30 seconds; a send waits up to 5 seconds per relay.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(35);

/// One request to the provider.
#[derive(Clone, PartialEq, Eq)]
pub struct UpstreamRequest {
    pub method: &'static str,
    /// Starts with `/`; path segments and query values already percent-encoded.
    pub path_and_query: String,
    /// A JSON body, sent as `application/json`. Held in a zero-on-drop buffer:
    /// bodies can carry passwords, and every copy this crate still owns is
    /// zeroized before the transport takes the request over (the HTTP client
    /// owns the buffer while the request is in flight, as any client does).
    pub body: Option<Zeroizing<Vec<u8>>>,
    pub timeout: Duration,
}

/// Written by hand, never derived: a derived `Debug` would print the body,
/// passwords included.
impl std::fmt::Debug for UpstreamRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamRequest")
            .field("method", &self.method)
            .field("path_and_query", &self.path_and_query)
            .field("body_bytes", &self.body.as_ref().map(|b| b.len()))
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// What came back: any status is an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamAnswer {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Why no answer came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Nothing accepted the connection.
    Unreachable(String),
    /// No complete answer in time; the request may still have taken effect.
    Timeout,
    Failed(String),
}

/// Sends one request to the provider's current endpoint.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(&self, request: UpstreamRequest) -> Result<UpstreamAnswer, TransportError>;
}

/// Public identity reads can succeed even while the provider cannot sign.
pub async fn locked(service: &dyn Transport) -> Option<bool> {
    let answer = service
        .send(UpstreamRequest {
            method: "GET",
            path_and_query: "/health".into(),
            body: None,
            timeout: Duration::from_secs(2),
        })
        .await
        .ok()?;
    if answer.status != 200 {
        return None;
    }
    serde_json::from_slice::<Value>(&answer.body).ok()?["locked"].as_bool()
}

/// Where the messaging capability stands right now, as the kernel sees it.
#[derive(Clone)]
pub enum Provider {
    /// Answering. `data_dir` is the provider's own data directory: a key backup is
    /// never written inside it.
    Ready {
        transport: Arc<dyn Transport>,
        data_dir: std::path::PathBuf,
    },
    /// Being started; requests are refused until it is ready.
    Starting,
    /// No component provides the capability, or it is not installed.
    Absent,
    /// Installed but not running (stopped, failed, …); the reason is shown.
    Unavailable(String),
}

/// A decoded answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    Ok(Value),
    Failed {
        status: u16,
        error: String,
        message: String,
        data: Option<Value>,
    },
}

impl Reply {
    /// The data of a success; a failure mapped to the closed set.
    pub(crate) fn into_data(self) -> Result<Value, CommError> {
        match self {
            Reply::Ok(data) => Ok(data),
            Reply::Failed {
                status,
                error,
                message,
                data,
            } => Err(map_upstream_failure(status, &error, &message, data)),
        }
    }
}

/// A failure answer as a [`CommError`], per the provider's v0.35.0 error
/// contract. The outward code keeps the name the `/comm/*` contract already
/// had for the same situation:
///
/// | provider answer (v0.35.0) | meaning | outward answer |
/// |---|---|---|
/// | 423, message names the "first-start migration" | service restart required | 423 `migration_pending` |
/// | other 423 (`keystore_locked`) | keystore locked | 423 `locked`, the provider's message kept |
/// | 401 `auth_error` | the kernel's own bearer was refused — a kernel-side credential bug, not a locked keystore | 503 `unavailable`, logged at error level |
/// | 403 `auth_error` | a password check failed (e.g. a wrong unlock password) | 423 `locked` (the name this contract always gave `auth_error`) |
/// | 403 `bad_backup_password` | wrong backup password | 400 `bad_backup_password` |
/// | 409 `no_identity` | no identity given and no default one | 409 `not_configured` |
/// | 404 `identity_not_found` | the named identity does not exist | 404 `not_found` |
/// | 409 `nickname_exists` | duplicate nickname or contact | 409 `nickname_exists` |
/// | 502 `network_error` | relay or network failure | 502 `network` |
/// | 400 `user_error` | bad argument | 400 `invalid` |
/// | 409 `write_conflict` | write conflict (e.g. already unlocked) | 409 `conflict` |
/// | anything else carrying `data` | partial result | 502 `partial` |
/// | anything else | unrecognized | 502 `upstream` |
///
/// Route-specific outward names that differ from this table (a contact rename
/// answers `conflict` for `nickname_exists`, an import keeps its established
/// `bad_backup_password`/`invalid_key` shapes) are applied by the route, before
/// this function is reached.
pub(crate) fn map_upstream_failure(
    status: u16,
    error: &str,
    message: &str,
    data: Option<Value>,
) -> CommError {
    if status == StatusCode::LOCKED.as_u16() {
        // The provider also uses keystore_locked for a pending migration.
        // Hyphae v0.35.0 reports a pending first-start migration as 423
        // `keystore_locked` whose message names the "first-start migration".
        if error == "migration_pending" || message.contains("first-start migration") {
            return CommError::Coded(StatusCode::LOCKED, "migration_pending", message.to_owned());
        }
        return CommError::Locked(message.to_owned());
    }
    match (status, error) {
        (401, "auth_error") => {
            tracing::error!(
                "the messaging service refused the kernel's own bearer (401 auth_error): \
                 a kernel-side credential bug, not a locked keystore"
            );
            CommError::Coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                format!("the messaging service refused the kernel's credentials: {message}"),
            )
        }
        (403, "auth_error") => CommError::Locked(message.to_owned()),
        (403, "bad_backup_password") => CommError::Coded(
            StatusCode::BAD_REQUEST,
            "bad_backup_password",
            message.to_owned(),
        ),
        (409, "no_identity") => CommError::NotConfigured(message.to_owned()),
        (404, "identity_not_found") => CommError::NotFound(message.to_owned()),
        (409, "nickname_exists") => {
            CommError::Coded(StatusCode::CONFLICT, "nickname_exists", message.to_owned())
        }
        _ => map_envelope_failure(error, message, data),
    }
}

fn map_transport_error(err: TransportError) -> CommError {
    match err {
        TransportError::Unreachable(m) => CommError::Coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            format!("the messaging service is not reachable: {m}"),
        ),
        TransportError::Timeout => CommError::Timeout,
        TransportError::Failed(m) => CommError::Upstream(m),
    }
}

/// Decodes the envelope. An answer that is not one is `upstream`.
pub(crate) fn decode(answer: &UpstreamAnswer) -> Result<Reply, CommError> {
    let bad = || {
        CommError::Upstream(format!(
            "the messaging service gave an unexpected answer (HTTP {})",
            answer.status
        ))
    };
    let value: Value = serde_json::from_slice(&answer.body).map_err(|_| bad())?;
    let ok = value.get("ok").and_then(Value::as_bool).ok_or_else(bad)?;
    if ok && (200..300).contains(&answer.status) {
        return Ok(Reply::Ok(value.get("data").cloned().unwrap_or(Value::Null)));
    }
    if ok {
        return Err(bad());
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(Reply::Failed {
        status: answer.status,
        error: text("error"),
        message: text("message"),
        data: value.get("data").cloned().filter(|d| !d.is_null()),
    })
}

/// A [`Transport`] with the request building and answer decoding comm needs.
#[derive(Clone)]
pub struct Upstream(pub Arc<dyn Transport>);

impl Upstream {
    /// `method path` with an optional JSON body, decoded. GET waits
    /// [`READ_TIMEOUT`], everything else [`WRITE_TIMEOUT`].
    pub(crate) async fn reply(
        &self,
        method: &'static str,
        path_and_query: String,
        body: Option<Value>,
    ) -> Result<Reply, CommError> {
        let timeout = if method == "GET" {
            READ_TIMEOUT
        } else {
            WRITE_TIMEOUT
        };
        let body = body
            .map(|mut value| -> Result<Zeroizing<Vec<u8>>, CommError> {
                let bytes =
                    serde_json::to_vec(&value).map_err(|e| CommError::Upstream(e.to_string()))?;
                // `json!` copied every string into the tree; zero those copies
                // now that the bytes are serialized, so no password copy
                // outlives the request inside this crate.
                zeroize_strings(&mut value);
                Ok(Zeroizing::new(bytes))
            })
            .transpose()?;
        let answer = self
            .0
            .send(UpstreamRequest {
                method,
                path_and_query,
                body,
                timeout,
            })
            .await
            .map_err(map_transport_error)?;
        decode(&answer)
    }

    /// [`Self::reply`], a failure mapped to the closed set.
    pub async fn data(
        &self,
        method: &'static str,
        path_and_query: String,
        body: Option<Value>,
    ) -> Result<Value, CommError> {
        self.reply(method, path_and_query, body).await?.into_data()
    }
}

/// Percent-encodes everything but RFC 3986 unreserved characters, for one path
/// segment or one query value.
pub fn enc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Zeroes every string inside a request `Value`: `json!` copies secret fields
/// into the tree, and the tree would otherwise drop them uncleared.
fn zeroize_strings(value: &mut Value) {
    match value {
        Value::String(s) => s.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(zeroize_strings),
        Value::Object(map) => map.values_mut().for_each(zeroize_strings),
        _ => {}
    }
}

/// `path?k=v&…` for the pairs whose value is present; values encoded.
pub(crate) fn with_query(path: &str, pairs: &[(&str, Option<&str>)]) -> String {
    let query: Vec<String> = pairs
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}={}", enc(v))))
        .collect();
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;

    fn answer(status: u16, body: Value) -> UpstreamAnswer {
        UpstreamAnswer {
            status,
            body: body.to_string().into_bytes(),
        }
    }

    #[test]
    fn a_success_envelope_gives_its_data() {
        let reply = decode(&answer(200, json!({"ok": true, "data": [1]}))).unwrap();
        assert_eq!(reply, Reply::Ok(json!([1])));
    }

    /// `(status, code)` of a mapped error, as the caller sees them.
    fn outward(err: &CommError) -> (u16, &'static str) {
        match err {
            CommError::Locked(_) => (423, "locked"),
            CommError::NotConfigured(_) => (409, "not_configured"),
            CommError::Invalid(_) => (400, "invalid"),
            CommError::NotFound(_) => (404, "not_found"),
            CommError::Conflict(..) => (409, "conflict"),
            CommError::Network(_) => (502, "network"),
            CommError::Partial(_) => (502, "partial"),
            CommError::Timeout => (504, "timeout"),
            CommError::Upstream(_) => (502, "upstream"),
            CommError::Coded(status, code, _) => (status.as_u16(), code),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn failure_answers_map_per_the_provider_table() {
        let cases = [
            (400, "user_error", 400, "invalid"),
            (401, "auth_error", 503, "unavailable"),
            (403, "auth_error", 423, "locked"),
            (403, "bad_backup_password", 400, "bad_backup_password"),
            (404, "identity_not_found", 404, "not_found"),
            (409, "no_identity", 409, "not_configured"),
            (409, "nickname_exists", 409, "nickname_exists"),
            (409, "write_conflict", 409, "conflict"),
            (423, "keystore_locked", 423, "locked"),
            (423, "migration_pending", 423, "migration_pending"),
            (502, "network_error", 502, "network"),
            (500, "other_error", 502, "upstream"),
        ];
        for (status, code, want_status, want_code) in cases {
            let reply = decode(&answer(
                status,
                json!({"ok": false, "error": code, "message": "m"}),
            ))
            .unwrap();
            let err = reply.into_data().expect_err("a failure");
            assert_eq!(outward(&err), (want_status, want_code), "{code}");
        }
        // Anything unrecognized that carries data is a partial result.
        let reply = decode(&answer(
            500,
            json!({"ok": false, "error": "other_error", "message": "m", "data": {"x": 1}}),
        ))
        .unwrap();
        let err = reply.into_data().expect_err("a failure");
        assert_eq!(outward(&err), (502, "partial"));
    }

    #[test]
    fn a_request_debug_never_prints_its_body() {
        let secret = "super-secret-password";
        let request = UpstreamRequest {
            method: "POST",
            path_and_query: "/v1/unlock".to_owned(),
            body: Some(Zeroizing::new(
                format!("{{\"password\":\"{secret}\"}}").into_bytes(),
            )),
            timeout: READ_TIMEOUT,
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains(secret), "{debug}");
        assert!(debug.contains("body_bytes"), "{debug}");
    }

    #[test]
    fn request_value_strings_are_zeroized() {
        let secret = "super-secret-password";
        let mut value = json!({"password": secret, "nested": {"k": [secret]}});
        zeroize_strings(&mut value);
        let debug = format!("{value:?}");
        assert!(!debug.contains(secret), "{debug}");
    }

    #[test]
    fn a_non_envelope_is_upstream() {
        let err = decode(&UpstreamAnswer {
            status: 404,
            body: b"404 page not found".to_vec(),
        })
        .unwrap_err();
        assert!(matches!(err, CommError::Upstream(_)));
        // ok:true with an error status is not trusted either.
        let err = decode(&answer(500, json!({"ok": true}))).unwrap_err();
        assert!(matches!(err, CommError::Upstream(_)));
    }

    #[test]
    fn unreachable_is_503_and_timeout_504() {
        let status = |e| {
            axum::response::IntoResponse::into_response(map_transport_error(e))
                .status()
                .as_u16()
        };
        assert_eq!(status(TransportError::Unreachable("refused".into())), 503);
        assert_eq!(status(TransportError::Timeout), 504);
        assert_eq!(status(TransportError::Failed("x".into())), 502);
    }

    #[test]
    fn query_values_and_segments_are_encoded() {
        assert_eq!(enc("a b/c?d&é"), "a%20b%2Fc%3Fd%26%C3%A9");
        assert_eq!(
            with_query("/v1/inbox", &[("identity", Some("a&b")), ("after", None)]),
            "/v1/inbox?identity=a%26b"
        );
        assert_eq!(with_query("/v1/x", &[("k", None)]), "/v1/x");
    }
}
