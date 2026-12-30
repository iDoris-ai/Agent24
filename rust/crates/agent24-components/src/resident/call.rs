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
