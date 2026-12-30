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
//! `{ok:false,error,message,data?}`, with the same error codes the CLI had, so a
//! failure maps to [`CommError`] through the same table ([`map_envelope_failure`]).
//! The one status read on its own is 423: the keystore is locked (or a first-start
//! migration is pending), which is `locked` whatever the code.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::Value;

use crate::error::{CommError, map_envelope_failure};

/// Longest wait for an answer to a read.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for an answer to a write. The provider gives up on a request
/// after 30 seconds; a send waits up to 5 seconds per relay.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(35);

/// One request to the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamRequest {
    pub method: &'static str,
    /// Starts with `/`; path segments and query values already percent-encoded.
    pub path_and_query: String,
    /// A JSON body, sent as `application/json`.
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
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

/// A failure answer as a [`CommError`]: 423 is `locked`; otherwise by code, as for
/// the CLI.
pub(crate) fn map_upstream_failure(
    status: u16,
    error: &str,
    message: &str,
    data: Option<Value>,
) -> CommError {
    if status == StatusCode::LOCKED.as_u16() {
        return CommError::Locked(message.to_owned());
    }
    map_envelope_failure(error, message, data)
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
pub(crate) struct Upstream(pub(crate) Arc<dyn Transport>);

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
            .map(|b| serde_json::to_vec(&b))
            .transpose()
            .map_err(|e| CommError::Upstream(e.to_string()))?;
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
    pub(crate) async fn data(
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
pub(crate) fn enc(text: &str) -> String {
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

    #[test]
    fn failures_map_like_the_cli_and_423_is_locked() {
        let cases = [
            (400, "user_error", 400),
            (401, "auth_error", 423),
            (409, "write_conflict", 409),
            (502, "network_error", 502),
            (500, "other_error", 502),
            (423, "keystore_locked", 423),
        ];
        for (status, code, want_status) in cases {
            let reply = decode(&answer(
                status,
                json!({"ok": false, "error": code, "message": "m"}),
            ))
            .unwrap();
            let response = axum::response::IntoResponse::into_response(
                reply.into_data().expect_err("a failure"),
            );
            assert_eq!(response.status().as_u16(), want_status, "{code}");
        }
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
