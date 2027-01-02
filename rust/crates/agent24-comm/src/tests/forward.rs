//! `http_router` against a fake provider: a real loopback HTTP server that, like the
//! real one, refuses a request without the bearer secret or with another `Host`, and
//! answers each `METHOD /path` from a queue the test fills. Requests go through the
//! same generic endpoint client the kernel uses (`agent24-components`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent24_components::resident::{CallError, Endpoint};
use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::client::{Transport, TransportError, UpstreamAnswer, UpstreamRequest};
use crate::export::testkit;

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// One request the fake received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: Option<String>,
    body: Option<Value>,
}

#[derive(Default)]
struct Fake {
    port: Mutex<u16>,
    answers: Mutex<HashMap<String, VecDeque<(u16, Value)>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Fake {
    fn ok(&self, key: &str, data: Value) {
        self.push(key, 200, json!({"ok": true, "data": data}));
    }

    fn fail(&self, key: &str, status: u16, code: &str, message: &str) {
        self.push(
            key,
            status,
            json!({"ok": false, "error": code, "message": message}),
        );
    }

    fn push(&self, key: &str, status: u16, body: Value) {
        self.answers
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .push_back((status, body));
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn only(&self, method: &str, path: &str) -> Seen {
        let hits: Vec<Seen> = self
            .seen()
            .into_iter()
            .filter(|s| s.method == method && s.path == path)
            .collect();
        assert_eq!(hits.len(), 1, "{method} {path}: {:?}", self.seen());
        hits.into_iter().next().unwrap()
    }
}

async fn fake_handler(
    axum::extract::State(fake): axum::extract::State<Arc<Fake>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let port = *fake.port.lock().unwrap();
    let envelope = |status: u16, code: &str| {
        (
            axum::http::StatusCode::from_u16(status).unwrap(),
            axum::Json(json!({"ok": false, "error": code, "message": "refused"})),
        )
            .into_response()
    };
    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(&format!("127.0.0.1:{port}")) {
        return envelope(421, "user_error");
    }
    if headers.get("authorization").and_then(|h| h.to_str().ok())
        != Some(&format!("Bearer {SECRET}"))
    {
        return envelope(401, "auth_error");
    }
    let parsed = (!body.is_empty()).then(|| serde_json::from_slice::<Value>(&body).unwrap());
    if parsed.is_some() {
        assert_eq!(
            headers.get("content-type").unwrap(),
            "application/json",
            "a body is always JSON"
        );
    }
    fake.seen.lock().unwrap().push(Seen {
        method: method.to_string(),
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
        body: parsed,
    });
    let key = format!("{method} {}", uri.path());
    let next = fake
        .answers
        .lock()
        .unwrap()
        .get_mut(&key)
        .and_then(VecDeque::pop_front);
    match next {
        Some((status, body)) => (
            axum::http::StatusCode::from_u16(status).unwrap(),
            axum::Json(body),
        )
            .into_response(),
        None => (axum::http::StatusCode::NOT_FOUND, "404 page not found").into_response(),
    }
}

async fn start_fake() -> std::io::Result<(Arc<Fake>, u16)> {
    let fake = Arc::new(Fake::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr().unwrap().port();
    *fake.port.lock().unwrap() = port;
    let app = axum::Router::new()
        .fallback(fake_handler)
        .with_state(fake.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((fake, port))
}

/// What the kernel will wire: the generic endpoint client as comm's transport.
struct EndpointTransport(Endpoint);

#[async_trait]
impl Transport for EndpointTransport {
    async fn send(&self, r: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        self.0
            .call(
                r.method,
                &r.path_and_query,
                r.body.map(|mut b| std::mem::take(&mut *b)),
                r.timeout,
            )
            .await
            .map(|a| UpstreamAnswer {
                status: a.status,
                body: a.body,
            })
            .map_err(|e| match e {
                CallError::Unreachable(m) => TransportError::Unreachable(m),
                CallError::Timeout => TransportError::Timeout,
                CallError::Failed(m) => TransportError::Failed(m),
            })
    }
}

struct Harness {
    fake: Arc<Fake>,
    app: axum::Router,
    data_dir: tempfile::TempDir,
}

// Route conversions can be checked even where loopback bind is denied.
// The transport tests below always require a real socket.
struct Local(Arc<Fake>);

#[async_trait]
impl Transport for Local {
    async fn send(&self, r: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:0".parse().unwrap());
        headers.insert("content-type", "application/json".parse().unwrap());
        Endpoint::for_test(0, Some(SECRET)).authorize(&mut headers);
        let response = fake_handler(
            axum::extract::State(self.0.clone()),
            r.method.parse().unwrap(),
            r.path_and_query.parse().unwrap(),
            headers,
            r.body
                .map_or_else(Bytes::new, |b| Bytes::copy_from_slice(&b)),
        )
        .await;
        Ok(UpstreamAnswer {
            status: response.status().as_u16(),
            body: axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        })
    }
}

async fn harness() -> Harness {
    let (fake, transport): (_, Arc<dyn Transport>) = match start_fake().await {
        Ok((fake, port)) => (
            fake,
            Arc::new(EndpointTransport(Endpoint::for_test(port, Some(SECRET)))),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let fake = Arc::new(Fake::default());
            (fake.clone(), Arc::new(Local(fake)))
        }
        Err(e) => panic!("cannot start test server: {e}"),
    };
    let data_dir = tempfile::tempdir().unwrap();
    let dir = data_dir.path().to_path_buf();
    let app = http_router(move || Provider::Ready {
        transport: transport.clone(),
        data_dir: dir.clone(),
    });
    Harness {
        fake,
        app,
        data_dir,
    }
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            request = request.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn npub_a() -> String {
    testkit::npub()
}

// ---------------------------------------------------------------------
// provider state and transport
// ---------------------------------------------------------------------

#[tokio::test]
async fn provider_states_are_reported_not_hidden() {
    for (provider, code) in [
        (Provider::Starting, "starting"),
        (Provider::Absent, "not_configured"),
        (Provider::Unavailable("stopped".into()), "unavailable"),
    ] {
        let app = http_router(move || provider.clone());
        let (status, body) = call(&app, "GET", "/identity", None).await;
        assert_eq!((status, body["error"].as_str()), (503, Some(code)));
    }
}

#[tokio::test]
async fn a_provider_that_does_not_answer_is_unavailable() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let transport: Arc<dyn Transport> = Arc::new(EndpointTransport(Endpoint::for_test(port, None)));
    let app = http_router(move || Provider::Ready {
        transport: transport.clone(),
        data_dir: "/".into(),
    });
    let (status, body) = call(&app, "GET", "/contact", None).await;
    assert_eq!((status, body["error"].as_str()), (503, Some("unavailable")));
}

#[tokio::test]
async fn the_fake_refuses_a_wrong_secret_so_passing_tests_prove_the_bearer() {
    let (fake, port) = start_fake().await.unwrap();
    fake.ok("GET /v1/contacts", json!([]));
    let transport: Arc<dyn Transport> =
        Arc::new(EndpointTransport(Endpoint::for_test(port, Some("wrong"))));
    let app = http_router(move || Provider::Ready {
        transport: transport.clone(),
        data_dir: "/".into(),
    });
    let (status, _) = call(&app, "GET", "/contact", None).await;
    assert_ne!(status, 200);
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn an_error_envelope_maps_per_the_provider_table() {
    let h = harness().await;
    h.fake
        .fail("POST /v1/identities", 423, "keystore_locked", "locked");
    let (status, body) = call(&h.app, "POST", "/identity", Some(json!({"nickname": "me"}))).await;
    assert_eq!((status, body["error"].as_str()), (423, Some("locked")));
    h.fake.fail("POST /v1/identities", 400, "user_error", "bad");
    let (status, body) = call(&h.app, "POST", "/identity", Some(json!({"nickname": "me"}))).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("invalid")));
    // A refused kernel bearer is an internal error, not "locked".
    h.fake
        .fail("GET /v1/contacts", 401, "auth_error", "bad bearer");
    let (status, body) = call(&h.app, "GET", "/contact", None).await;
    assert_eq!((status, body["error"].as_str()), (503, Some("unavailable")));
    // A wrong password is 403 upstream and keeps the contract's `locked`.
    h.fake
        .fail("POST /v1/unlock", 403, "auth_error", "wrong password");
    let (status, body) = call(
        &h.app,
        "POST",
        "/unlock",
        Some(json!({"password": "pw", "remember": true})),
    )
    .await;
    assert_eq!((status, body["error"].as_str()), (423, Some("locked")));
    // No identity and no default one.
    h.fake.fail(
        "GET /v1/history/conversation",
        409,
        "no_identity",
        "no default",
    );
    let (status, body) = call(&h.app, "GET", "/history/conversation?with=bob", None).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("not_configured"))
    );
}

// ---------------------------------------------------------------------
// identity
// ---------------------------------------------------------------------

#[tokio::test]
async fn identity_list_create_and_default() {
    let h = harness().await;
    let list = json!([{"nickname": "me", "npub": npub_a(), "default": true, "encrypted": true}]);
    h.fake.ok("GET /v1/identities", list.clone());
    let (status, body) = call(&h.app, "GET", "/identity", None).await;
    assert_eq!((status, &body["data"]), (200, &list));

    h.fake.ok("POST /v1/identities", json!({"nickname": "me"}));
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity",
        Some(json!({"nickname": "me", "default": true})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("POST", "/v1/identities").body,
        Some(json!({"nickname": "me", "default": true}))
    );
    // Checked here first, as before: nothing reaches the provider.
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity",
        Some(json!({"nickname": "a\nb"})),
    )
    .await;
    assert_eq!(status, 400);

    h.fake
        .ok("POST /v1/identities/default", json!({"nickname": "me"}));
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity/default",
        Some(json!({"nickname": "me"})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("POST", "/v1/identities/default").body,
        Some(json!({"nickname": "me"}))
    );
}

#[tokio::test]
async fn export_gets_the_encrypted_key_and_the_kernel_writes_it() {
    let h = harness().await;
    let backup_password = "correct horse";
    let ncryptsec = testkit::encrypt_nip49(&testkit::sk(), backup_password, 4);
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "my name", "npub": npub_a(), "default": true}]),
    );
    h.fake.ok(
        "POST /v1/identities/my%20name/export",
        json!({"nickname": "my name", "npub": npub_a(), "ncryptsec": ncryptsec}),
    );
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("backup.txt");
    let (status, body) = call(
        &h.app,
        "POST",
        "/identity/export",
        Some(json!({
            "nickname": "my name",
            "path": dest.to_str().unwrap(),
            "backup_password": backup_password,
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"],
        json!({"nickname": "my name", "npub": npub_a(), "path": dest.to_str().unwrap(), "format": "ncryptsec"})
    );
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        format!("{ncryptsec}\n")
    );
    assert_eq!(
        h.fake.only("POST", "/v1/identities/my%20name/export").body,
        Some(json!({"backup_password": backup_password}))
    );

    // Never inside the provider's data directory.
    let inside = h.data_dir.path().join("x.txt");
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity/export",
        Some(json!({"nickname": "my name", "path": inside.to_str().unwrap(), "backup_password": backup_password})),
    )
    .await;
    assert_eq!(status, 400);
    assert!(!inside.exists());
}

#[tokio::test]
async fn export_of_a_backup_that_is_not_this_identity_writes_nothing() {
    let h = harness().await;
    let other = testkit::encrypt_nip49(&[7u8; 32], "correct horse", 4);
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "me", "npub": npub_a()}]),
    );
    h.fake.ok(
        "POST /v1/identities/me/export",
        json!({"nickname": "me", "npub": npub_a(), "ncryptsec": other}),
    );
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("b.txt");
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity/export",
        Some(json!({"nickname": "me", "path": dest.to_str().unwrap(), "backup_password": "correct horse"})),
    )
    .await;
    assert_eq!(status, 502);
    assert!(!dest.exists());
}

/// A transport that answers identity reads but times out on the export.
struct TimeoutOnExport;

#[async_trait]
impl Transport for TimeoutOnExport {
    async fn send(&self, r: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        if r.method == "GET" {
            Ok(UpstreamAnswer {
                status: 200,
                body: json!({"ok": true, "data": [{"nickname": "me", "npub": npub_a(), "default": true}]})
                    .to_string()
                    .into_bytes(),
            })
        } else {
            Err(TransportError::Timeout)
        }
    }
}

#[tokio::test]
async fn the_export_gate_stays_held_after_an_upstream_timeout() {
    let data_dir = tempfile::tempdir().unwrap();
    let dir = data_dir.path().to_path_buf();
    let transport: Arc<dyn Transport> = Arc::new(TimeoutOnExport);
    let app = router_with_hold(
        move || Provider::Ready {
            transport: transport.clone(),
            data_dir: dir.clone(),
        },
        Duration::from_millis(500),
    );
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("b.txt");
    let request = || json!({"nickname": "me", "path": dest.to_str().unwrap(), "backup_password": "correct horse"});

    // The export itself times out (504)...
    let (status, _) = call(&app, "POST", "/identity/export", Some(request())).await;
    assert_eq!(status, 504);
    // ...and the gate is still held: a second export is refused as in-progress.
    let (status, body) = call(&app, "POST", "/identity/export", Some(request())).await;
    assert_eq!((status, body["error"].as_str()), (409, Some("conflict")));
    assert_eq!(body["data"]["reason"].as_str(), Some("export_in_progress"));
    // After the hold, exports are admitted again (this one times out too,
    // but it is not refused as in-progress).
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (status, _) = call(&app, "POST", "/identity/export", Some(request())).await;
    assert_eq!(status, 504);
}

#[tokio::test]
async fn import_reports_imported_or_already_present() {
    let h = harness().await;
    let ncryptsec = testkit::encrypt_nip49(&testkit::sk(), "correct horse", 4);
    let request =
        json!({"nickname": "me", "ncryptsec": ncryptsec, "backup_password": "correct horse"});
    // Before the import the keystore is empty; the read-back after it shows
    // the new identity as default.
    h.fake.ok("GET /v1/identities", json!([]));
    h.fake.ok(
        "POST /v1/identities/import",
        json!({"nickname": "me", "npub": npub_a()}),
    );
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "me", "npub": npub_a(), "default": true}]),
    );
    let (status, body) = call(&h.app, "POST", "/identity/import", Some(request.clone())).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"],
        json!({"status": "imported", "nickname": "me", "npub": npub_a(), "default": true})
    );
    assert_eq!(
        h.fake.only("POST", "/v1/identities/import").body,
        Some(
            json!({"nickname": "me", "ncryptsec": ncryptsec, "backup_password": "correct horse", "default": false})
        )
    );

    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "old", "npub": npub_a()}]),
    );
    h.fake.fail(
        "POST /v1/identities/import",
        409,
        "npub_exists",
        "this key is already stored as identity 'old'",
    );
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "old", "npub": npub_a()}]),
    );
    let (status, body) = call(&h.app, "POST", "/identity/import", Some(request)).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"],
        json!({"status": "already_present", "nickname": "old", "npub": npub_a()})
    );
}

#[tokio::test]
async fn import_of_a_first_identity_falls_back_to_default_when_the_readback_fails() {
    let h = harness().await;
    let ncryptsec = testkit::encrypt_nip49(&testkit::sk(), "correct horse", 4);
    // The keystore was empty before this import, and the read-back after it
    // fails: the answer falls back to `default || first identity`.
    h.fake.ok("GET /v1/identities", json!([]));
    h.fake.ok(
        "POST /v1/identities/import",
        json!({"nickname": "me", "npub": npub_a()}),
    );
    h.fake
        .fail("GET /v1/identities", 500, "other_error", "readback broke");
    let (status, body) = call(
        &h.app,
        "POST",
        "/identity/import",
        Some(json!({"nickname": "me", "ncryptsec": ncryptsec, "backup_password": "correct horse"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["default"], json!(true));

    // Not a first identity: the same read-back failure answers req.default.
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "old", "npub": npub_a()}]),
    );
    h.fake.ok(
        "POST /v1/identities/import",
        json!({"nickname": "me2", "npub": npub_a()}),
    );
    h.fake
        .fail("GET /v1/identities", 500, "other_error", "readback broke");
    let (status, body) = call(
        &h.app,
        "POST",
        "/identity/import",
        Some(
            json!({"nickname": "me2", "ncryptsec": ncryptsec, "backup_password": "correct horse"}),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["default"], json!(false));
}

#[tokio::test]
async fn import_keeps_the_providers_migration_reason() {
    let h = harness().await;
    let ncryptsec = testkit::encrypt_nip49(&testkit::sk(), "correct horse", 4);
    h.fake.ok("GET /v1/identities", json!([]));
    h.fake.fail(
        "POST /v1/identities/import",
        423,
        "keystore_locked",
        "keystore is locked: the first-start migration of the old data is pending; restart serve once the old hyphae daemon has stopped",
    );
    let (status, body) = call(
        &h.app,
        "POST",
        "/identity/import",
        Some(json!({"nickname": "me", "ncryptsec": ncryptsec, "backup_password": "correct horse"})),
    )
    .await;
    assert_eq!(status, 423);
    assert_eq!(body["error"].as_str(), Some("migration_pending"));
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("first-start migration")),
        "{body}"
    );
}

#[tokio::test]
async fn unlock_distinguishes_pending_migration_from_a_wrong_password() {
    let h = harness().await;
    for (status, error, message, expected) in [
        (
            423,
            "keystore_locked",
            "keystore is locked: the first-start migration of the old data is pending; restart serve once the old hyphae daemon has stopped",
            "migration_pending",
        ),
        (403, "auth_error", "password verification failed", "locked"),
    ] {
        h.fake.fail("POST /v1/unlock", status, error, message);
        let (status, body) = call(
            &h.app,
            "POST",
            "/unlock",
            Some(json!({"password": "pw", "remember": true})),
        )
        .await;
        assert_eq!(status, 423);
        assert_eq!(body["error"], expected);
        assert_eq!(body["message"], message);
    }
}

#[tokio::test]
async fn unlock_answers_the_old_shape() {
    let h = harness().await;
    h.fake.ok("POST /v1/unlock", json!({"stored": "keychain"}));
    let (status, body) = call(
        &h.app,
        "POST",
        "/unlock",
        Some(json!({"password": "pw", "remember": true})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["data"], json!({"unlocked": true, "remembered": true}));
    assert_eq!(
        h.fake.only("POST", "/v1/unlock").body,
        Some(json!({"password": "pw"}))
    );
}

#[tokio::test]
async fn unlock_without_remember_is_forwarded_and_reports_what_was_stored() {
    for request in [
        json!({"password": "pw", "remember": false}),
        json!({"password": "pw"}),
    ] {
        let h = harness().await;
        h.fake.ok("POST /v1/unlock", json!({"stored": "keychain"}));
        let (status, body) = call(&h.app, "POST", "/unlock", Some(request)).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"], json!({"unlocked": true, "remembered": true}));
        assert_eq!(
            h.fake.only("POST", "/v1/unlock").body,
            Some(json!({"password": "pw"}))
        );
    }
}

// ---------------------------------------------------------------------
// contact
// ---------------------------------------------------------------------

#[tokio::test]
async fn contacts_list_add_rename_remove() {
    let h = harness().await;
    h.fake.ok("GET /v1/contacts", json!([]));
    assert_eq!(call(&h.app, "GET", "/contact", None).await.0, 200);

    h.fake.ok("POST /v1/contacts", json!({"nickname": "bob"}));
    let (status, _) = call(
        &h.app,
        "POST",
        "/contact",
        Some(json!({"nickname": "bob", "npub": npub_a()})),
    )
    .await;
    assert_eq!(status, 200);
    // No role: the provider's default applies.
    assert_eq!(
        h.fake.only("POST", "/v1/contacts").body,
        Some(json!({"nickname": "bob", "npub": npub_a()}))
    );
    let (status, _) = call(
        &h.app,
        "POST",
        "/contact",
        Some(json!({"nickname": "x", "npub": "npub1nope"})),
    )
    .await;
    assert_eq!(status, 400);

    h.fake.fail(
        "PATCH /v1/contacts/b%C3%B6b",
        409,
        "nickname_exists",
        "taken",
    );
    let (status, body) = call(
        &h.app,
        "PATCH",
        "/contact/b%C3%B6b",
        Some(json!({"nickname": "carol"})),
    )
    .await;
    assert_eq!((status, body["error"].as_str()), (409, Some("conflict")));
    assert_eq!(
        h.fake.only("PATCH", "/v1/contacts/b%C3%B6b").body,
        Some(json!({"nickname": "carol"}))
    );

    h.fake
        .ok("DELETE /v1/contacts/bob", json!({"removed": "bob"}));
    assert_eq!(call(&h.app, "DELETE", "/contact/bob", None).await.0, 200);
    assert!(h.fake.only("DELETE", "/v1/contacts/bob").body.is_none());
}

#[tokio::test]
async fn dot_segments_are_refused_before_they_reach_a_url_path() {
    let h = harness().await;
    // Contact rename/remove put the name into /v1/contacts/{name}.
    let (status, _) = call(
        &h.app,
        "PATCH",
        "/contact/%2E%2E",
        Some(json!({"nickname": "carol"})),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = call(&h.app, "DELETE", "/contact/%2E", None).await;
    assert_eq!(status, 400);
    // Export puts the nickname into /v1/identities/{nickname}/export.
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("b.txt");
    let (status, _) = call(
        &h.app,
        "POST",
        "/identity/export",
        Some(json!({"nickname": "..", "path": dest.to_str().unwrap(), "backup_password": "correct horse"})),
    )
    .await;
    assert_eq!(status, 400);
    // Outbox retry puts the event id into /v1/outbox/{id}/retry.
    let (status, _) = call(&h.app, "POST", "/outbox/%2E%2E/retry", None).await;
    assert_eq!(status, 400);
    // Nothing reached the provider.
    assert!(h.fake.seen().is_empty(), "{:?}", h.fake.seen());
}

// ---------------------------------------------------------------------
// relay
// ---------------------------------------------------------------------

#[tokio::test]
async fn relays_carry_configured() {
    let h = harness().await;
    h.fake.ok(
        "GET /v1/relays",
        json!({"relays": ["wss://a.example"], "source": "default"}),
    );
    let (_, body) = call(&h.app, "GET", "/relay", None).await;
    assert_eq!(body["data"]["configured"], json!(false));

    h.fake.ok(
        "PUT /v1/relays",
        json!({"relays": ["wss://b.example"], "source": "config"}),
    );
    let (status, body) = call(
        &h.app,
        "PUT",
        "/relay",
        Some(json!({"relays": ["wss://b.example"]})),
    )
    .await;
    assert_eq!((status, &body["data"]["configured"]), (200, &json!(true)));
    assert_eq!(
        h.fake.only("PUT", "/v1/relays").body,
        Some(json!({"relays": ["wss://b.example"]}))
    );
    let (status, _) = call(
        &h.app,
        "PUT",
        "/relay",
        Some(json!({"relays": ["ws://remote.example"]})),
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn relay_probe_names_the_target_and_folds_a_network_error() {
    let h = harness().await;
    h.fake.ok(
        "GET /v1/relays",
        json!({"relays": ["wss://first.example"], "source": "config"}),
    );
    h.fake.ok(
        "GET /v1/relays/info",
        json!({"url": "wss://first.example", "connected": true}),
    );
    let (status, body) = call(&h.app, "POST", "/relay/probe", Some(json!({}))).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"],
        json!({"url": "wss://first.example", "connected": true, "error": null})
    );
    assert_eq!(
        h.fake.only("GET", "/v1/relays/info").query.as_deref(),
        Some("url=wss%3A%2F%2Ffirst.example&timeout=5")
    );

    h.fake
        .fail("GET /v1/relays/info", 502, "network_error", "dial failed");
    let (status, body) = call(
        &h.app,
        "POST",
        "/relay/probe",
        Some(json!({"url": "wss://down.example"})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"],
        json!({"url": "wss://down.example", "connected": false, "error": "dial failed"})
    );
}

// ---------------------------------------------------------------------
// import of an outside directory
// ---------------------------------------------------------------------

#[tokio::test]
async fn import_merges_and_answers_counts() {
    let h = harness().await;
    let (status, body) = call(&h.app, "POST", "/import", Some(json!({"from": "/x"}))).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("confirm_required"))
    );
    let (status, _) = call(
        &h.app,
        "POST",
        "/import",
        Some(json!({"from": "/x", "confirm": true, "dry_run": true})),
    )
    .await;
    assert_eq!(status, 400);
    assert!(h.fake.seen().is_empty());

    h.fake.ok(
        "POST /v1/identities/import-legacy",
        json!({"identities": ["a", "b"], "skipped_identities": [], "contacts": ["c"], "skipped_contacts": ["d"]}),
    );
    let (status, body) = call(
        &h.app,
        "POST",
        "/import",
        Some(json!({"from": "/old/home", "confirm": true, "password": "pw"})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"],
        json!({"identities": 2, "contacts": 1, "outbox": 0, "db_files": []})
    );
    assert_eq!(
        h.fake.only("POST", "/v1/identities/import-legacy").body,
        Some(json!({"from": "/old/home", "password": "pw"}))
    );
}

// ---------------------------------------------------------------------
// send / history / inbox / outbox
// ---------------------------------------------------------------------

#[tokio::test]
async fn send_renames_from_and_classifies_the_result() {
    let h = harness().await;
    h.fake
        .ok("GET /v1/relays", json!({"relays": [], "source": "default"}));
    let (status, body) = call(
        &h.app,
        "POST",
        "/send",
        Some(json!({"to": "bob", "content": "hi"})),
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("not_configured"))
    );

    h.fake.ok(
        "GET /v1/relays",
        json!({"relays": ["wss://a.example"], "source": "config"}),
    );
    h.fake.ok(
        "POST /v1/messages",
        json!({"event_id": "e1", "published_to": 1}),
    );
    let (status, body) = call(
        &h.app,
        "POST",
        "/send",
        Some(json!({"to": "bob", "content": "hi", "from": "me", "encrypt": false})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["layer"], json!("L2"));
    assert_eq!(
        h.fake.only("POST", "/v1/messages").body,
        Some(json!({"to": "bob", "content": "hi", "encrypt": false, "identity": "me"}))
    );
}

#[tokio::test]
async fn history_asks_for_the_newest_page_desc_and_answers_it_as_sent() {
    let h = harness().await;
    h.fake.ok(
        "GET /v1/inbox",
        json!({"messages": [
            {"seq": 250, "id": "m250"},
            {"seq": 249, "id": "m249"},
            {"seq": 248, "id": "m248"}
        ], "next_after": 250}),
    );
    let (status, body) = call(&h.app, "GET", "/history?as=me&limit=3", None).await;
    assert_eq!(status, 200);
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["m250", "m249", "m248"]);
    assert_eq!(
        h.fake.only("GET", "/v1/inbox").query.as_deref(),
        Some("identity=me&order=desc&limit=3")
    );
    // One request only: desc returns the newest page directly, and an
    // explicit `as` is passed through without resolving a default.
    assert_eq!(h.fake.seen().len(), 1, "{:?}", h.fake.seen());
    assert_eq!(call(&h.app, "GET", "/history?limit=0", None).await.0, 400);
}

#[tokio::test]
async fn history_resolves_the_default_identity_once() {
    let h = harness().await;
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "me", "npub": npub_a(), "default": true}]),
    );
    h.fake
        .ok("GET /v1/inbox", json!({"messages": [], "next_after": 0}));
    let (status, body) = call(&h.app, "GET", "/history", None).await;
    assert_eq!((status, &body["data"]), (200, &json!([])));
    assert_eq!(
        h.fake.only("GET", "/v1/inbox").query.as_deref(),
        Some("identity=me&order=desc&limit=20")
    );
}

#[tokio::test]
async fn history_without_any_identity_is_not_configured() {
    let h = harness().await;
    h.fake.ok(
        "GET /v1/identities",
        json!([{"nickname": "me", "npub": npub_a(), "default": false}]),
    );
    let (status, body) = call(&h.app, "GET", "/history", None).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("not_configured"))
    );
    // The inbox is never asked.
    assert!(
        h.fake.seen().iter().all(|s| s.path != "/v1/inbox"),
        "{:?}",
        h.fake.seen()
    );
}

#[tokio::test]
async fn conversation_renames_as() {
    let h = harness().await;
    h.fake.ok("GET /v1/history/conversation", json!([]));
    let (status, _) = call(
        &h.app,
        "GET",
        "/history/conversation?with=bob&as=me&limit=5",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake
            .only("GET", "/v1/history/conversation")
            .query
            .as_deref(),
        Some("with=bob&identity=me&limit=5")
    );
    assert_eq!(
        call(&h.app, "GET", "/history/conversation?with=-x", None)
            .await
            .0,
        400
    );
}

#[tokio::test]
async fn inbox_pull_is_a_no_op() {
    let h = harness().await;
    let (status, body) = call(&h.app, "POST", "/inbox/pull", Some(json!({"as": "me"}))).await;
    assert_eq!((status, &body["data"]), (200, &json!([])));
    assert!(h.fake.seen().is_empty());
}

#[tokio::test]
async fn outbox_list_retry_and_clear() {
    let h = harness().await;
    h.fake.ok("GET /v1/outbox", json!([]));
    assert_eq!(
        call(&h.app, "GET", "/outbox?failed_only=true", None)
            .await
            .0,
        200
    );
    assert_eq!(
        h.fake.only("GET", "/v1/outbox").query.as_deref(),
        Some("failed_only=true")
    );

    h.fake.ok("GET /v1/outbox", json!([{"id": "e1"}]));
    let (status, body) = call(&h.app, "POST", "/outbox/e2/retry", None).await;
    assert_eq!((status, body["error"].as_str()), (404, Some("not_found")));

    h.fake.ok("GET /v1/outbox", json!([{"id": "e1"}]));
    h.fake.ok("POST /v1/outbox/e1/retry", json!({"sent": true}));
    let (status, body) = call(&h.app, "POST", "/outbox/e1/retry", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["data"], json!({"sent": true, "event_id": "e1"}));

    let (status, _) = call(&h.app, "POST", "/outbox/clear", Some(json!({}))).await;
    assert_eq!(status, 400);
    h.fake.ok("DELETE /v1/outbox", json!({"removed": 2}));
    let (status, _) = call(
        &h.app,
        "POST",
        "/outbox/clear",
        Some(json!({"confirm": true, "min_failures": 3})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("DELETE", "/v1/outbox").query.as_deref(),
        Some("failed=true&min_failures=3")
    );
}

// ---------------------------------------------------------------------
// group chat
// ---------------------------------------------------------------------

const GROUP: &str = "0123456789abcdef0123456789abcdef";
const LOGICAL: &str = "fedcba9876543210fedcba9876543210";

#[tokio::test]
async fn group_reads_forward_and_null_lists_become_arrays() {
    let h = harness().await;
    h.fake.ok("GET /v1/groups", json!({"groups": null}));
    let (status, body) = call(&h.app, "GET", "/groupchat?identity=me", None).await;
    assert_eq!((status, &body["data"]["groups"]), (200, &json!([])));
    assert_eq!(
        h.fake.only("GET", "/v1/groups").query.as_deref(),
        Some("identity=me")
    );

    let members = format!("/v1/groups/{GROUP}/members");
    h.fake
        .ok(&format!("GET {members}"), json!({"members": null}));
    let (_, body) = call(&h.app, "GET", &format!("/groupchat/{GROUP}/members"), None).await;
    assert_eq!(body["data"]["members"], json!([]));

    let invites = format!("/v1/groups/{GROUP}/invites");
    h.fake.ok(&format!("GET {invites}"), json!({"invites": []}));
    assert_eq!(
        call(&h.app, "GET", &format!("/groupchat/{GROUP}/invites"), None)
            .await
            .0,
        200
    );

    let too_many = format!("/groupchat/{GROUP}/messages?limit=201");
    assert_eq!(call(&h.app, "GET", &too_many, None).await.0, 400);
    let history = format!("/v1/groups/{GROUP}/history");
    h.fake
        .ok(&format!("GET {history}"), json!({"messages": null}));
    let (_, body) = call(
        &h.app,
        "GET",
        &format!("/groupchat/{GROUP}/messages?limit=10&before_id=abc"),
        None,
    )
    .await;
    assert_eq!(body["data"]["messages"], json!([]));
    assert_eq!(
        h.fake.only("GET", &history).query.as_deref(),
        Some("limit=10&before_id=abc")
    );

    let status_path = format!("/v1/groups/{GROUP}/status");
    h.fake
        .ok(&format!("GET {status_path}"), json!({"state": "sent"}));
    assert_eq!(
        call(
            &h.app,
            "GET",
            &format!("/groupchat/{GROUP}/messages/{LOGICAL}"),
            None
        )
        .await
        .0,
        200
    );
    assert_eq!(
        h.fake.only("GET", &status_path).query.unwrap(),
        format!("logical_id={LOGICAL}")
    );

    // A malformed group id never reaches the provider.
    assert_eq!(
        call(&h.app, "GET", "/groupchat/XYZ/members", None).await.0,
        400
    );
}

#[tokio::test]
async fn group_writes_forward_their_bodies() {
    let h = harness().await;
    h.fake.ok("POST /v1/groups", json!({"group_id": GROUP}));
    let (status, _) = call(
        &h.app,
        "POST",
        "/groupchat",
        Some(json!({"name": "team", "invitees": [npub_a()]})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("POST", "/v1/groups").body,
        Some(json!({"name": "team", "invitees": [npub_a()]}))
    );

    let send = format!("/v1/groups/{GROUP}/messages");
    h.fake
        .ok(&format!("POST {send}"), json!({"logical_id": LOGICAL}));
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/groupchat/{GROUP}/messages"),
        Some(json!({"body": "hello", "identity": "me"})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("POST", &send).body,
        Some(json!({"body": "hello", "identity": "me"}))
    );

    let retry = format!("/v1/groups/{GROUP}/retry");
    h.fake.ok(&format!("POST {retry}"), json!({"requeued": 1}));
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/groupchat/{GROUP}/messages/{LOGICAL}/retry"),
        Some(json!({"recipient": npub_a()})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.fake.only("POST", &retry).body,
        Some(json!({"logical_id": LOGICAL, "recipient": npub_a()}))
    );

    let accept = format!("/v1/invites/{LOGICAL}/accept");
    h.fake
        .ok(&format!("POST {accept}"), json!({"group_id": GROUP}));
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/groupchat/invites/{LOGICAL}/accept"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200);
    // `{}`, never an empty body: the provider wants JSON here.
    assert_eq!(h.fake.only("POST", &accept).body, Some(json!({})));
}
