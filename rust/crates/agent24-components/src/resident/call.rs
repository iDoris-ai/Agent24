//! The kernel's own HTTP request to a ready resident component, as a capability user
//! makes it: to `127.0.0.1:<port>` (which is also the `Host` header), with the secret of
//! the current start as `Authorization: Bearer`, never through a proxy, never following
//! a redirect. Nothing here knows a component by name; what the request means is the
//! caller's business.

use std::{sync::OnceLock, time::Duration};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};

use super::Endpoint;

/// The most of an answer that is read.
const ANSWER_MAX: usize = 8 * 1024 * 1024;

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// Nothing accepted the connection (not running, or just restarted elsewhere).
    Unreachable(String),
    /// No complete answer within the timeout. The request may still take effect.
    Timeout,
    /// Anything else: a broken connection, an answer over the size limit.
    Failed(String),
}

/// A finished request: the status and the body as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallAnswer {
    pub status: u16,
    pub body: Vec<u8>,
}

fn client() -> Result<&'static reqwest::Client, CallError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| CallError::Failed(e.to_string()))?;
    Ok(CLIENT.get_or_init(|| built))
}

impl Endpoint {
    /// `method` `path_and_query` (starting with `/`) with an optional JSON body, waiting
    /// at most `timeout` for the whole answer. Any status is an answer.
    pub async fn call(
        &self,
        method: &str,
        path_and_query: &str,
        json_body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<CallAnswer, CallError> {
        // The path is appended to the base URL as text: anything not starting
        // with `/` (e.g. `@host/x`) would parse as URL userinfo and send the
        // bearer to another host.
        if !path_and_query.starts_with('/') {
            return Err(CallError::Failed(format!(
                "a call path must start with '/', got {path_and_query:?}"
            )));
        }
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| CallError::Failed(e.to_string()))?;
        let url = format!("{}{path_and_query}", self.base_url());
        let mut headers = HeaderMap::new();
        self.authorize(&mut headers);
        let mut request = client()?.request(method, url).timeout(timeout);
        if let Some(body) = json_body {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            request = request.body(body);
        }
        let classify = |e: reqwest::Error| {
            if e.is_timeout() {
                CallError::Timeout
            } else if e.is_connect() {
                CallError::Unreachable(e.to_string())
            } else {
                CallError::Failed(e.to_string())
            }
        };
        let mut response = request.headers(headers).send().await.map_err(classify)?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify)? {
            if body.len() + chunk.len() > ANSWER_MAX {
                return Err(CallError::Failed("the answer is too large".to_owned()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(CallAnswer { status, body })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A port nothing listens on.
    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    #[tokio::test]
    async fn a_path_that_does_not_start_with_a_slash_is_refused_before_connecting() {
        let endpoint = Endpoint::for_test(closed_port(), Some("secret"));
        let err = endpoint
            .call("GET", "@example.com/x", None, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(err, CallError::Failed(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_normal_path_still_reaches_the_connect_step() {
        let endpoint = Endpoint::for_test(closed_port(), Some("secret"));
        let err = endpoint
            .call("GET", "/v1/x", None, Duration::from_secs(1))
            .await
            .unwrap_err();
        // Refused by the connect, not by the path check.
        assert!(matches!(err, CallError::Unreachable(_)), "{err:?}");
    }
}
