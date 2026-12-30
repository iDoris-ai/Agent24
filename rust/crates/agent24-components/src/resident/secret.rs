//! Two checks the kernel makes for every resident component, decided only by its lock
//! (COMPONENT-SPEC-v1 甲.1 形态 2, 甲.7 J-12, J-13).
//!
//! **Launch secret** (`run.secret: stdin`). Every start, restarts after a crash
//! included, gets a new [`LaunchSecret`]: 32 random bytes as 64 lowercase hex
//! characters, written to the process's stdin with a `\n`, after which stdin is closed.
//! It lives only in the component's state, next to the port, and is set and cleared
//! with it: never written to disk, never logged, never in [`super::ResidentStatus`].
//! The kernel's own requests carry it as `Authorization: Bearer` ([`Endpoint`],
//! [`super::CallGuard`]); the readiness probe does not.
//!
//! **Contract at ready** (`contract`). Once the readiness probe answers 2xx, a lock that
//! declares `contract` has the response body read as JSON: `service` must be the lock's
//! id and `contract_version` (`"1.6.0"` or `"2.0"`) must have the lock's major and at
//! least its `min_minor`. Otherwise the start fails with [`SERVICE_MISMATCH`] or
//! [`CONTRACT_MISMATCH`], the process group is ended, and no restart follows.

use std::{fmt, sync::Arc};

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

use crate::ComponentLock;

/// `reason` of a component whose ready answer names another service (or none).
pub const SERVICE_MISMATCH: &str = "service_mismatch";
/// `reason` of a component whose ready answer is not JSON, or whose `contract_version`
/// is missing, malformed or outside what the lock accepts.
pub const CONTRACT_MISMATCH: &str = "contract_mismatch";
/// The most of a ready answer that is read for the contract check.
const READY_BODY_MAX: usize = 64 * 1024;

/// The secret of one start of one component. Its `Debug` does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchSecret(Arc<str>);

impl fmt::Debug for LaunchSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LaunchSecret(..)")
    }
}

impl LaunchSecret {
    pub(super) fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)?;
        let mut hex = String::with_capacity(64);
        for byte in bytes {
            hex.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
            hex.push(char::from(b"0123456789abcdef"[usize::from(byte & 0xf)]));
        }
        Ok(Self(hex.into()))
    }

    /// The 64 hex characters. For the kernel's own use only.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The line written to the process's stdin.
    pub(super) fn stdin_line(&self) -> String {
        format!("{}\n", self.0)
    }

    fn bearer(&self) -> HeaderValue {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", self.0))
            .unwrap_or_else(|_| HeaderValue::from_static(""));
        value.set_sensitive(true);
        value
    }
}

/// Make `headers` carry the kernel's secret for a component that declares one: any
/// `Authorization` already there (a client's own) is removed first. A component
/// without a secret gets `headers` unchanged.
pub(super) fn authorize(secret: Option<&LaunchSecret>, headers: &mut HeaderMap) {
    if let Some(secret) = secret {
        headers.remove(AUTHORIZATION);
        headers.insert(AUTHORIZATION, secret.bearer());
    }
}

/// Where a ready component answers and the secret of its current start. A snapshot:
/// after a restart the port and the secret are new and this one is stale.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub port: u16,
    secret: Option<LaunchSecret>,
}

impl Endpoint {
    pub(super) fn new(port: u16, secret: Option<LaunchSecret>) -> Self {
        Self { port, secret }
    }

    /// An endpoint for a test server on `port` that expects `secret`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(port: u16, secret: Option<&str>) -> Self {
        Self {
            port,
            secret: secret.map(|s| LaunchSecret(s.into())),
        }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The secret of the current start, if the lock declares `run.secret`.
    pub fn secret(&self) -> Option<&LaunchSecret> {
        self.secret.as_ref()
    }

    /// See [`authorize`].
    pub fn authorize(&self, headers: &mut HeaderMap) {
        authorize(self.secret.as_ref(), headers);
    }
}

/// The ready answer checked against the lock's `contract`. `Ok` when the lock declares
/// none. `Err` is the fixed reason.
pub(super) async fn check_ready_answer(
    lock: &ComponentLock,
    response: reqwest::Response,
) -> Result<(), &'static str> {
    if lock.contract.is_none() {
        return Ok(());
    }
    let body = read_capped(response).await.ok_or(CONTRACT_MISMATCH)?;
    check_ready_body(lock, &body)
}

async fn read_capped(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > READY_BODY_MAX {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

fn check_ready_body(lock: &ComponentLock, body: &[u8]) -> Result<(), &'static str> {
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| CONTRACT_MISMATCH)?;
    let object = value.as_object().ok_or(CONTRACT_MISMATCH)?;
    if object.get("service").and_then(|s| s.as_str()) != Some(lock.id.as_str()) {
        return Err(SERVICE_MISMATCH);
    }
    match object.get("contract_version").and_then(|v| v.as_str()) {
        Some(version) if lock.accepts_contract(version) => Ok(()),
        _ => Err(CONTRACT_MISMATCH),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn each_secret_is_64_lowercase_hex_and_new() {
        let a = LaunchSecret::generate().unwrap();
        let b = LaunchSecret::generate().unwrap();
        for s in [&a, &b] {
            assert_eq!(s.expose().len(), 64);
            assert!(
                s.expose()
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            );
        }
        assert_ne!(a, b);
        assert!(!format!("{a:?}").contains(a.expose()));
    }

    #[test]
    fn authorize_replaces_a_client_header_only_when_there_is_a_secret() {
        let secret = LaunchSecret::generate().unwrap();
        let mut headers = HeaderMap::new();
        headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer forged"));
        headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer forged2"));
        let mut untouched = headers.clone();
        authorize(Some(&secret), &mut headers);
        let all: Vec<_> = headers.get_all(AUTHORIZATION).iter().collect();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0].to_str().unwrap(),
            format!("Bearer {}", secret.expose())
        );
        assert!(all[0].is_sensitive());
        authorize(None, &mut untouched);
        assert_eq!(untouched.get_all(AUTHORIZATION).iter().count(), 2);
    }

    #[test]
    fn the_ready_body_must_name_the_service_and_an_accepted_contract() {
        // contract: major 1, min_minor 1; id "demo".
        let lock = crate::lock::test_lock();
        let check = |body: &str| check_ready_body(&lock, body.as_bytes());
        assert_eq!(
            check(r#"{"service":"demo","contract_version":"1.6.0"}"#),
            Ok(())
        );
        assert_eq!(
            check(r#"{"service":"demo","contract_version":"1.1"}"#),
            Ok(())
        );
        assert_eq!(
            check(r#"{"service":"other","contract_version":"1.6.0"}"#),
            Err(SERVICE_MISMATCH)
        );
        assert_eq!(
            check(r#"{"contract_version":"1.6.0"}"#),
            Err(SERVICE_MISMATCH)
        );
        for bad in [
            r#"{"service":"demo","contract_version":"2.0"}"#,
            r#"{"service":"demo","contract_version":"1.0.9"}"#,
            r#"{"service":"demo","contract_version":"junk"}"#,
            r#"{"service":"demo","contract_version":16}"#,
            r#"{"service":"demo"}"#,
            r#"["demo"]"#,
            "ok",
            "",
        ] {
            assert_eq!(check(bad), Err(CONTRACT_MISMATCH), "{bad}");
        }
    }
}
