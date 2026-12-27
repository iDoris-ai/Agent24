//! R-18 — `NetClient` (`_a24/net/fetch`): ask the kernel to make one HTTPS
//! request to a site the module's manifest lists in `requires_apis`. The
//! module needs the `net` kernel capability. GET or POST only; only
//! `content-type` and `accept` headers; no streaming, redirects are not
//! followed (a 3xx comes back as the status). Response bodies over 160 KiB
//! are `Unavailable { cause: ResponseTooLarge }`.

use std::collections::BTreeMap;
use std::sync::Arc;

use agent24_os_proto::module::Connection;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Core, malformed_result, set_opt};
use crate::error::ClientError;

pub const FETCH: &str = "_a24/net/fetch";
pub(crate) const METHODS: [&str; 1] = [FETCH];
const OFFER_PREFIX: &str = "_a24/net/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetMethod {
    Get,
    Post,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetRequest {
    pub url: String,
    pub method: NetMethod,
    /// Lower-case names; only `content-type` and `accept` are accepted.
    pub headers: BTreeMap<String, String>,
    /// POST only.
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NetResponse {
    pub status: u16,
    pub content_type: Option<String>,
    /// UTF-8 text (invalid bytes replaced), at most 160 KiB (one RPC frame).
    pub body: String,
}

pub struct NetClient(Core);

impl NetClient {
    #[must_use]
    pub fn new(conn: &Arc<Connection>) -> Option<Self> {
        Core::new(conn, OFFER_PREFIX).map(Self)
    }

    /// # Errors
    /// See [`ClientError`]. An origin outside `requires_apis` is `Forbidden`.
    pub async fn fetch(&self, req: &NetRequest) -> Result<NetResponse, ClientError> {
        let mut params = Map::new();
        params.insert("url".to_owned(), Value::String(req.url.clone()));
        let method = match req.method {
            NetMethod::Get => "GET",
            NetMethod::Post => "POST",
        };
        params.insert("method".to_owned(), Value::String(method.to_owned()));
        if !req.headers.is_empty() {
            params.insert("headers".to_owned(), json!(req.headers));
        }
        set_opt(&mut params, "body", req.body.clone().map(Value::String));
        let value = self.0.call(FETCH, Value::Object(params)).await?;
        serde_json::from_value(value).map_err(|e| malformed_result("net fetch result", e))
    }
}

#[cfg(all(test, feature = "test-util"))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::testing;

    #[tokio::test]
    async fn without_the_offer_prefix_new_returns_none() {
        let (conn, _peer) = testing::fake_kernel(vec![]).await;
        assert!(NetClient::new(&conn).is_none());
    }

    #[tokio::test]
    async fn fetch_sends_wire_shape_and_parses_the_result() {
        let (conn, mut peer) = testing::fake_kernel(vec![OFFER_PREFIX.to_owned()]).await;
        let client = NetClient::new(&conn).expect("offer covers net");
        let req = NetRequest {
            url: "https://blog.mushroom.cv/api/mcp".to_owned(),
            method: NetMethod::Post,
            headers: BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            body: Some("{}".to_owned()),
        };
        let call = tokio::spawn(async move { client.fetch(&req).await });
        let sent = testing::read_request(&mut peer).await;
        assert_eq!(sent["method"], FETCH);
        assert_eq!(sent["params"]["url"], "https://blog.mushroom.cv/api/mcp");
        assert_eq!(sent["params"]["method"], "POST");
        assert_eq!(
            sent["params"]["headers"]["content-type"],
            "application/json"
        );
        assert_eq!(sent["params"]["body"], "{}");
        testing::respond(
            &mut peer,
            &sent,
            json!({"status": 200, "content_type": "application/json", "body": "{\"ok\":true}"}),
        )
        .await;
        let result = call.await.unwrap().unwrap();
        assert_eq!(result.status, 200);
        assert_eq!(result.body, "{\"ok\":true}");
    }

    #[tokio::test]
    async fn a_get_omits_headers_and_body() {
        let (conn, mut peer) = testing::fake_kernel(vec![OFFER_PREFIX.to_owned()]).await;
        let client = NetClient::new(&conn).expect("offer covers net");
        let req = NetRequest {
            url: "https://a.example/".to_owned(),
            method: NetMethod::Get,
            headers: BTreeMap::new(),
            body: None,
        };
        let call = tokio::spawn(async move { client.fetch(&req).await });
        let sent = testing::read_request(&mut peer).await;
        let params = sent["params"].as_object().unwrap();
        assert!(params.get("headers").is_none());
        assert!(params.get("body").is_none());
        testing::respond(
            &mut peer,
            &sent,
            json!({"status": 204, "content_type": null, "body": ""}),
        )
        .await;
        assert_eq!(call.await.unwrap().unwrap().status, 204);
    }
}
