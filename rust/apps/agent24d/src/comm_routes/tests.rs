#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

fn braced_route_templates(source: &str, anchor: &str) -> std::collections::BTreeSet<String> {
    let start = source
        .find(anchor)
        .unwrap_or_else(|| panic!("{anchor} missing"));
    let body = &source[start..];
    let end = body
        .find("\n}\n")
        .unwrap_or_else(|| panic!("{anchor} is not brace-terminated"));
    let body = &body[..end];
    body.match_indices(".route(")
        .filter_map(|(offset, _)| {
            let rest = &body[offset + ".route(".len()..];
            let rest = &rest[rest.find('"')? + 1..];
            let path = rest[..rest.find('"')?].to_owned();
            path.contains('{').then_some(path)
        })
        .collect()
}

/// Every `{param}` route merged into `agent24_comm::http_router`. The scanner
/// fails this test when a new one appears and is not listed below.
fn path_param_templates() -> std::collections::BTreeSet<String> {
    braced_route_templates(
        include_str!("../../../../crates/agent24-comm/src/forward.rs"),
        "fn router_with_hold(",
    )
}

async fn raw_call(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(bearer) = bearer {
        builder = builder.header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {bearer}"),
        );
    }
    let body = match body {
        Some(body) => {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(body.to_owned())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (status, text)
}

#[tokio::test]
async fn path_param_routes_through_build_are_not_path_extractor_500s() {
    const GID: &str = "0123456789abcdef0123456789abcdef";
    const LID: &str = "fedcba9876543210fedcba9876543210";
    // (method, template, concrete uri, json body)
    let hits = [
        (
            "PATCH",
            "/contact/{name}",
            "/api/v1/comm/contact/bob".to_string(),
            Some(r#"{"nickname":"Robert"}"#),
        ),
        (
            "DELETE",
            "/contact/{name}",
            "/api/v1/comm/contact/bob".to_string(),
            None,
        ),
        (
            "POST",
            "/outbox/{event_id}/retry",
            "/api/v1/comm/outbox/evt-1/retry".to_string(),
            None,
        ),
        (
            "GET",
            "/groupchat/{group_id}/members",
            format!("/api/v1/comm/groupchat/{GID}/members"),
            None,
        ),
        (
            "GET",
            "/groupchat/{group_id}/invites",
            format!("/api/v1/comm/groupchat/{GID}/invites"),
            None,
        ),
        (
            "GET",
            "/groupchat/{group_id}/messages",
            format!("/api/v1/comm/groupchat/{GID}/messages"),
            None,
        ),
        (
            "POST",
            "/groupchat/{group_id}/messages",
            format!("/api/v1/comm/groupchat/{GID}/messages"),
            Some(r#"{"body":"hi"}"#),
        ),
        (
            "GET",
            "/groupchat/{group_id}/messages/{logical_id}",
            format!("/api/v1/comm/groupchat/{GID}/messages/{LID}"),
            None,
        ),
        (
            "POST",
            "/groupchat/{group_id}/messages/{logical_id}/retry",
            format!("/api/v1/comm/groupchat/{GID}/messages/{LID}/retry"),
            Some("{}"),
        ),
        (
            "POST",
            "/groupchat/invites/{invite_id}/accept",
            format!("/api/v1/comm/groupchat/invites/{GID}/accept"),
            Some("{}"),
        ),
    ];
    let tested: std::collections::BTreeSet<String> = hits
        .iter()
        .map(|(_, template, _, _)| (*template).to_owned())
        .collect();
    assert_eq!(
        tested,
        path_param_templates(),
        "every agent24_comm path-parameter route must be hit through build"
    );

    let app = build(&Arc::default());
    for (method, template, uri, body) in hits {
        let (status, text) = raw_call(&app, method, &uri, None, body).await;
        assert_ne!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{method} {template} returned the path-extractor 500: {text}"
        );
        assert!(
            !text.contains("Wrong number of path arguments"),
            "{method} {template}: {text}"
        );
        let value: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{method} {template} is not JSON ({e}): {text}"));
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {template} body={value}"
        );
        assert_eq!(value["error"], "not_configured", "{method} {template}");
    }
}

/// The parent auth layer reads `MatchedPath` before dispatch. A host
/// token must reach the handler (503), not the path-extractor 500.
#[tokio::test]
async fn path_param_route_lets_the_host_reach_the_handler() {
    let (state, host) = crate::server::tests::capability_state().await;
    let app = crate::server::build_router_with_modules(state, build(&Arc::default()));
    let uri = "/api/v1/comm/outbox/evt-1/retry";

    let (status, text) = raw_call(&app, "POST", uri, Some(&host), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    let allowed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(allowed["error"], "not_configured");
}

/// Same route, through `build`, for the two callers the host
/// case does not cover. A docked shell has no `comm.write`, so the outer
/// match must still classify the template and forbid it. A legacy token
/// must reach the handler (503), not the path-extractor 500.
#[tokio::test]
async fn path_param_route_auth_covers_docked_shell_and_legacy_token() {
    use crate::enroll_api::EnrollAuthority;

    let uri = "/api/v1/comm/outbox/evt-1/retry";
    let routes = build(&Arc::default());

    let (state, _host) = crate::server::tests::capability_state().await;
    let store = state.capabilities.clone().unwrap();
    let docked = crate::capabilities::first_party::FirstPartyAuthority::new_docked(store)
        .issue(&crate::capabilities::first_party::test_peer("daemon-test"))
        .unwrap()
        .secret
        .to_string();
    let app = crate::server::build_router_with_modules(state, routes.clone());
    let (status, text) = raw_call(&app, "POST", uri, Some(&docked), None).await;
    assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(!text.contains("Wrong number of path arguments"), "{text}");
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let denied: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(denied["error"]["code"], "forbidden");

    let legacy = crate::server::tests::state().await;
    let legacy_app = crate::server::build_router_with_modules(legacy, routes);
    let (status, text) = raw_call(&legacy_app, "POST", uri, Some("testtoken"), None).await;
    assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(!text.contains("Wrong number of path arguments"), "{text}");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    let allowed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(allowed["error"], "not_configured");
}

struct LegacyService {
    locked: bool,
    status: u16,
}

#[async_trait::async_trait]
impl Transport for LegacyService {
    async fn send(&self, r: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        match (r.method, r.path_and_query.as_str()) {
            ("GET", "/health") => Ok(UpstreamAnswer {
                status: 200,
                body: json!({"locked": self.locked}).to_string().into_bytes(),
            }),
            ("POST", "/v1/unlock") => {
                assert_eq!(
                    serde_json::from_slice::<Value>(&r.body.unwrap()).unwrap(),
                    json!({"password":"demo"})
                );
                Ok(UpstreamAnswer {
                    status: self.status,
                    body: Vec::new(),
                })
            }
            _ => panic!("unexpected call"),
        }
    }
}

#[tokio::test]
async fn handover_decodes_the_old_entry_and_only_marks_200_or_409() {
    for status in [200, 409, 423, 403, 503] {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("fixture.json");
        let done = dir.path().join("done");
        std::fs::write(&legacy, r#"{"salt":"dGVzdHNhbHQ="}"#).unwrap();
        let fake = LegacyService {
            locked: true,
            status,
        };
        let result = handover(&legacy, &done, &fake, |account| {
            assert_eq!(
                account,
                "ef28e2e6904611a98ee6fec773bff1b12fe8756a3396000dfda0b9b508509752"
            );
            Some("ZGVtbw".into())
        })
        .await;
        let expected = match status {
            200 | 409 => Handover::Done,
            423 => Handover::MigrationPending,
            _ => Handover::Failed,
        };
        assert_eq!(result, expected);
        assert_eq!(done.exists(), result == Handover::Done);
        if result == Handover::Done {
            assert_eq!(
                handover(&legacy, &done, &fake, |_| panic!("repeated lookup")).await,
                Handover::Done
            );
        }
    }
}

#[tokio::test]
async fn handover_requires_a_locked_service_and_an_existing_salt() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("fixture.json");
    let done = dir.path().join("done");
    for locked in [true, false] {
        let fake = LegacyService {
            locked,
            status: 200,
        };
        assert_eq!(
            handover(&legacy, &done, &fake, |_| panic!("unexpected lookup")).await,
            Handover::Failed
        );
        std::fs::write(&legacy, r#"{"salt":"test"}"#).unwrap();
    }
}

/// The unlock answers of successive generations; a restart moves to the next.
#[derive(Clone)]
struct Generations {
    answers: Arc<Vec<u16>>,
    current: Arc<std::sync::atomic::AtomicUsize>,
    restarts: Arc<std::sync::atomic::AtomicUsize>,
}

impl Generations {
    fn new(answers: &[u16]) -> Self {
        Self {
            answers: Arc::new(answers.to_vec()),
            current: Arc::default(),
            restarts: Arc::default(),
        }
    }

    fn service(&self) -> Option<Arc<dyn Transport>> {
        use std::sync::atomic::Ordering::SeqCst;
        let status = self.answers[self.current.load(SeqCst).min(self.answers.len() - 1)];
        Some(Arc::new(LegacyService {
            locked: true,
            status,
        }))
    }

    fn restart(&self) -> impl FnOnce() -> std::future::Ready<()> + use<> {
        let this = self.clone();
        move || {
            use std::sync::atomic::Ordering::SeqCst;
            this.restarts.fetch_add(1, SeqCst);
            this.current.fetch_add(1, SeqCst);
            std::future::ready(())
        }
    }
}

#[tokio::test]
async fn pending_migration_restarts_once_then_hands_over() {
    use std::sync::atomic::Ordering::SeqCst;
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("fixture.json");
    let done = dir.path().join("done");
    std::fs::write(&legacy, r#"{"salt":"dGVzdHNhbHQ="}"#).unwrap();
    let fake = Generations::new(&[423, 200]);
    let mut restart = Some(fake.restart());
    let password = |_: &str| Some("ZGVtbw".to_owned());
    assert!(attempt_handover(&legacy, &done, || fake.service(), &mut restart, password).await);
    assert_eq!(fake.restarts.load(SeqCst), 1);
    assert!(done.exists());
}

#[tokio::test]
async fn missing_or_unusable_password_restarts_once_for_manual_unlock() {
    use std::sync::atomic::Ordering::SeqCst;
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("fixture.json");
    let done = dir.path().join("done");
    std::fs::write(&legacy, r#"{"salt":"test"}"#).unwrap();
    for entry in [None, Some("not base64url")] {
        let fake = Generations::new(&[423, 200]);
        let mut restart = Some(fake.restart());
        let password = move |_: &str| entry.map(str::to_owned);
        assert!(!attempt_handover(&legacy, &done, || fake.service(), &mut restart, password).await);
        assert_eq!(fake.restarts.load(SeqCst), 1);
        assert!(!done.exists());
        let answer = fake
            .service()
            .unwrap()
            .send(UpstreamRequest {
                method: "POST",
                path_and_query: "/v1/unlock".into(),
                body: Some(Zeroizing::new(br#"{"password":"demo"}"#.to_vec())),
                timeout: agent24_comm::WRITE_TIMEOUT,
            })
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
    }
}

#[tokio::test]
async fn migration_still_pending_after_the_restart_is_never_restarted_again() {
    use std::sync::atomic::Ordering::SeqCst;
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("fixture.json");
    let done = dir.path().join("done");
    std::fs::write(&legacy, r#"{"salt":"dGVzdHNhbHQ="}"#).unwrap();
    let fake = Generations::new(&[423, 423, 423]);
    let mut restart = Some(fake.restart());
    let password = |_: &str| Some("ZGVtbw".to_owned());
    assert!(!attempt_handover(&legacy, &done, || fake.service(), &mut restart, password).await);
    // A later generation (the supervisor's own restart) gets one more try
    // but no further restart.
    assert!(!attempt_handover(&legacy, &done, || fake.service(), &mut restart, password).await);
    assert_eq!(fake.restarts.load(SeqCst), 1);
    assert!(!done.exists());
}

#[tokio::test]
async fn a_withdrawn_endpoint_cannot_receive_another_request() {
    let dir = tempfile::tempdir().unwrap();
    let registry = crate::component_lifecycle::registry_on("darwin-arm64", dir.path().to_owned());
    let service = ResidentTransport {
        component: registry.provider(MESSAGING).unwrap().clone(),
        endpoint: Endpoint::for_test(0, Some("obsolete")),
    };
    let result = service
        .send(UpstreamRequest {
            method: "GET",
            path_and_query: "/health".into(),
            body: None,
            timeout: Duration::from_secs(1),
        })
        .await;
    assert!(matches!(
        result,
        Err(TransportError::Unreachable(reason)) if reason == "service restarted"
    ));
}

#[tokio::test]
async fn lifecycle_is_not_mounted_under_comm() {
    let app = build(&Arc::default());
    for (method, suffix) in [
        ("GET", "daemon"),
        ("POST", "daemon/start"),
        ("POST", "daemon/stop"),
        ("POST", "install"),
    ] {
        let uri = format!("/api/v1/comm/{suffix}");
        let (status, _) = raw_call(&app, method, &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn identity_can_require_an_unlocked_provider_before_listing_public_keys() {
    let app = agent24_comm::http_router(|| Provider::Ready {
        transport: Arc::new(LegacyService {
            locked: true,
            status: 200,
        }),
        data_dir: std::path::PathBuf::new(),
    });
    let uri = "/identity?require_unlocked=true";
    let (status, body) = raw_call(&app, "GET", uri, None, None).await;
    assert_eq!(status, StatusCode::LOCKED);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["error"], "locked");
}

/// Runs `test` again in a child process whose HOME and TMPDIR are a fresh
/// temporary directory and whose network is limited to loopback
/// (`sandbox-exec`), so nothing it starts can reach a real account, keychain
/// or public relay. Returns false in that child, true in the parent once the
/// child passed.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn reexec_isolated(test: &str) -> bool {
    use std::process::Command;
    if std::env::var_os("HY4_CHILD").is_some() {
        assert_eq!(std::env::var_os("HOME"), std::env::var_os("HY4_CHILD"));
        return false;
    }
    let bundle = std::env::var_os("HY4_BUNDLE").unwrap();
    let home = tempfile::Builder::new()
        .prefix("a24-run-")
        .tempdir_in("/tmp")
        .unwrap();
    let profile = home.path().join("loopback.sb");
    std::fs::write(
        &profile,
        "(version 1)\n(allow default)\n(deny network-outbound)\n\
         (allow network-outbound (remote ip \"localhost:*\"))\n\
         (allow network-outbound (remote unix-socket))\n",
    )
    .unwrap();
    let result = Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(&profile)
        .arg(std::env::current_exe().unwrap())
        .args([test, "--exact", "--ignored", "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("HY4_CHILD", home.path())
        .env("HY4_BUNDLE", bundle)
        .envs(std::env::var_os("HY4_UNSIGNED").map(|v| ("HY4_UNSIGNED", v)))
        .status()
        .unwrap();
    assert!(result.success());
    true
}

/// A registry with just the messaging component from `HY4_BUNDLE`'s lock,
/// installable from a staged copy of its archive, storing under `root`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn isolated_registry(root: &Path) -> Arc<ResidentRegistry> {
    use agent24_components::{ResidentOptions, VerifiedLock, bundled_archive_name, sign::Codesign};
    use std::fs;
    let bundle = std::path::PathBuf::from(std::env::var_os("HY4_BUNDLE").unwrap());
    let exe = std::env::current_exe().unwrap();
    let mut fixture: Value =
        serde_json::from_slice(&fs::read(bundle.join("hyphae.lock.json")).unwrap()).unwrap();
    fixture["run"]["env"] = json!({"HYPHAE_KEYCHAIN_DISABLE":"1"});
    // A locally built archive is ad-hoc signed; its lock still names the
    // release team. HY4_UNSIGNED runs the same scenario against such a build.
    if std::env::var_os("HY4_UNSIGNED").is_some() {
        fixture["signing"] = json!({"unsigned":"local development build"});
    }
    let lock = VerifiedLock::embedded(Box::leak(fixture.to_string().into_boxed_str())).unwrap();
    let asset = lock.asset_for("darwin-arm64").unwrap();
    // Published archives lack the staging prefix. Never change the download directory.
    let staged = root.join("bundle");
    fs::create_dir(&staged).unwrap();
    fs::copy(
        bundle.join(&asset.name),
        staged.join(bundled_archive_name(asset)),
    )
    .unwrap();
    let options = ResidentOptions {
        root: root.join("components"),
        child_program: exe
            .ancestors()
            .map(|dir| dir.join("agent24d"))
            .find(|p| p.is_file())
            .unwrap(),
        child_args: vec![crate::component_lifecycle::INSTALL_CHILD_ARG.into()],
        platform: "darwin-arm64".into(),
        verifier: Arc::new(Codesign),
        ready_timeout: Duration::from_secs(30),
    };
    Arc::new(ResidentRegistry::with_bundled_dir(
        vec![lock],
        &options,
        Some(staged),
    ))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn resident_pid(component: &ResidentComponent) -> rustix::process::Pid {
    let record: Value = serde_json::from_slice(
        &std::fs::read(component.data_dir().parent().unwrap().join("process.json")).unwrap(),
    )
    .unwrap();
    rustix::process::Pid::from_raw(i32::try_from(record["pid"].as_i64().unwrap()).unwrap()).unwrap()
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "HY4_BUNDLE must contain the release lock and archive; build agent24d first"]
async fn isolated_comm_resident() {
    use rustix::process::{Signal, kill_process, test_kill_process};

    if reexec_isolated("comm_routes::tests::isolated_comm_resident") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let registry = isolated_registry(tmp.path());
    let (mut state, host) = crate::server::tests::capability_state().await;
    state.resident_components = registry.clone();
    let app = crate::server::build_router_with_modules(state, build(&registry));
    let read_app = app.clone();
    let read_host = host.clone();
    let read = move |path: &'static str| {
        let app = read_app.clone();
        let host = read_host.clone();
        async move {
            let (code, body) = raw_call(
                &app,
                "GET",
                &format!("/api/v1/comm/{path}"),
                Some(&host),
                None,
            )
            .await;
            assert_eq!(code, StatusCode::OK, "{path}: {body}");
            let value: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(value["ok"], true);
            value["data"].clone()
        }
    };
    let service = registry.provider(MESSAGING).unwrap().clone();
    let process_record = service.data_dir().parent().unwrap().join("process.json");
    service.install_bundled().await.unwrap();
    service.start().await.unwrap();
    let first = resident_pid(&service);
    let monitored = service.clone();
    let scenario = tokio::spawn(async move {
        assert_eq!(monitored.status().state, ComponentState::Ready);
        assert!(read("relay").await["configured"].is_boolean());
        assert!(read("contact").await.is_array());
        assert!(read("identity").await.is_array());
        kill_process(first, Signal::Kill).unwrap();
        let mut backoff = false;
        for _ in 0..600 {
            let status = monitored.status();
            if status.reason.as_deref() == Some(agent24_components::resident::RESTARTING) {
                backoff = true;
            } else if backoff && status.state == ComponentState::Ready {
                assert!(read("identity").await.is_array());
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no recovery after backoff");
    })
    .await;
    let second = process_record.exists().then(|| resident_pid(&service));
    service.stop().await.unwrap();
    for process in [Some(first), second].into_iter().flatten() {
        assert_eq!(test_kill_process(process), Err(rustix::io::Errno::SRCH));
    }
    scenario.unwrap();
    assert_ne!(second, Some(first));
}

/// One kernel call during the write-path run, printed as it came back (the
/// request body is not printed: some carry passwords).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn step(
    app: &Router,
    host: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let text = body.map(|b| b.to_string());
    let uri = format!("/api/v1/comm{path}");
    let (code, answer) = raw_call(app, method, &uri, Some(host), text.as_deref()).await;
    let shown: String = answer.chars().take(600).collect();
    println!("[e2e] {method} {uri} -> {} {shown}", code.as_u16());
    (
        code.as_u16(),
        serde_json::from_str(&answer).unwrap_or(Value::Null),
    )
}

/// One call to the peer (a second, independent service on the same local
/// relay, standing in for another person).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn peer(endpoint: &Endpoint, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let answer = endpoint
        .call(
            method,
            path,
            body.map(|b| b.to_string().into_bytes()),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&answer.body);
    let shown: String = text.chars().take(400).collect();
    println!("[peer] {method} {path} -> {} {shown}", answer.status);
    (
        answer.status,
        serde_json::from_slice(&answer.body).unwrap_or(Value::Null),
    )
}

/// `hyphae --json --data-dir <dir> <args>` with the keychain disabled.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn hyphae_cli(binary: &Path, dir: &Path, args: &[&str], stdin: Option<&str>) -> Value {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(binary)
        .arg("--json")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .env("HYPHAE_KEYCHAIN_DISABLE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    if let Some(text) = stdin {
        input.write_all(text.as_bytes()).unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "hyphae {args:?} failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn wait_for<F, Fut>(what: &str, seconds: u64, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while std::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    println!("[e2e] gave up waiting for {what} after {seconds}s");
    false
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn inbound_rows(store: &agent24_store::Store) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM inbound_events")
        .fetch_one(agent24_store::test_hooks::pool(store))
        .await
        .unwrap()
}

/// The write path through the kernel's `/api/v1/comm/*` routes against the
/// real service, with a local relay and a second service as the other party.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "HY4_BUNDLE must contain the lock, archive and local relay; build agent24d first"]
async fn isolated_comm_write_path() {
    use rustix::process::{Pid, test_kill_process};
    use std::io::Write;
    use std::process::{Command, Stdio};

    if reexec_isolated("comm_routes::tests::isolated_comm_write_path") {
        return;
    }
    let bundle = std::path::PathBuf::from(std::env::var_os("HY4_BUNDLE").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_owned();
    let registry = isolated_registry(&root);
    let service = registry.provider(MESSAGING).unwrap().clone();
    service.install_bundled().await.unwrap();
    let hyphae = service.installed_binary().unwrap();
    let free_port = || {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let relay_port = free_port();
    let relay_url = format!("ws://127.0.0.1:{relay_port}");

    // Before the service first starts: a plaintext keystore (read as unlocked)
    // and the local relay, so it never falls back to its public defaults.
    let alice_dir = service.data_dir();
    std::fs::create_dir_all(&alice_dir).unwrap();
    hyphae_cli(
        &hyphae,
        &alice_dir,
        &["relay", "set", "-r", &relay_url],
        None,
    );
    let alice_npub = hyphae_cli(
        &hyphae,
        &alice_dir,
        &["identity", "create", "--nickname", "alice"],
        None,
    )["data"]["npub"]
        .as_str()
        .unwrap()
        .to_owned();
    let carol_dir = root.join("carol");
    std::fs::create_dir_all(&carol_dir).unwrap();
    hyphae_cli(
        &hyphae,
        &carol_dir,
        &["relay", "set", "-r", &relay_url],
        None,
    );
    let carol_npub = hyphae_cli(
        &hyphae,
        &carol_dir,
        &["identity", "create", "--nickname", "carol"],
        None,
    )["data"]["npub"]
        .as_str()
        .unwrap()
        .to_owned();

    let relay_data = root.join("relay");
    std::fs::create_dir_all(&relay_data).unwrap();
    let mut relay = Command::new(bundle.join("hyphae-relay-darwin-arm64"))
        .args(["-listen", "127.0.0.1", "-port", &relay_port.to_string()])
        .arg("-data-dir")
        .arg(&relay_data)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let carol_port = free_port();
    let carol_secret = "isolated-peer-secret-0123456789abcdef";
    let mut carol = Command::new(&hyphae)
        .args(["serve", "--port", &carol_port.to_string(), "--data-dir"])
        .arg(&carol_dir)
        .arg("--launch-secret-stdin")
        .env("HYPHAE_KEYCHAIN_DISABLE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    carol
        .stdin
        .take()
        .unwrap()
        .write_all(carol_secret.as_bytes())
        .unwrap();
    let helpers = [relay.id(), carol.id()];
    println!(
        "[e2e] relay pid {} port {relay_port}; peer pid {} port {carol_port}",
        helpers[0], helpers[1]
    );
    let carol_ep = Endpoint::for_test(carol_port, Some(carol_secret));

    service.start().await.unwrap();
    let pids = Arc::new(std::sync::Mutex::new(vec![resident_pid(&service)]));
    let (mut state, host) = crate::server::tests::capability_state().await;
    state.resident_components = registry.clone();
    let app = crate::server::build_router_with_modules(state, build(&registry));

    let scenario = {
        let (registry, service, pids) = (registry.clone(), service.clone(), pids.clone());
        let (root, hyphae, alice_dir) = (root.clone(), hyphae.clone(), alice_dir.clone());
        tokio::spawn(async move {
            let app = &app;
            let host = host.as_str();
            let carol_ep = &carol_ep;
            wait_for("the peer service", 30, || async {
                carol_ep
                    .call("GET", "/health", None, Duration::from_secs(2))
                    .await
                    .is_ok_and(|a| a.status == 200)
            })
            .await;

            // 1. Running, unlocked, the pre-made identity listed.
            let identity_path = "/identity?require_unlocked=true";
            let (code, ids) = step(app, host, "GET", identity_path, None).await;
            assert_eq!(code, 200);
            assert_eq!(ids["data"][0]["nickname"], "alice");
            assert_eq!(ids["data"][0]["default"], true);

            // 2. A second identity; the relay through the kernel.
            let (code, bob) = step(
                app,
                host,
                "POST",
                "/identity",
                Some(json!({"nickname":"bob"})),
            )
            .await;
            assert_eq!(code, 200);
            let bob_npub = bob["data"]["npub"].as_str().unwrap().to_owned();
            let (code, relays) = step(
                app,
                host,
                "PUT",
                "/relay",
                Some(json!({"relays":[relay_url]})),
            )
            .await;
            assert_eq!(code, 200);
            assert_eq!(relays["data"]["configured"], true);
            let (code, probe) = step(app, host, "POST", "/relay/probe", Some(json!({}))).await;
            assert_eq!(code, 200);
            assert_eq!(probe["data"]["connected"], true);

            // 3. Contacts, a send, the outbox, both inboxes.
            let (code, _) = step(
                app,
                host,
                "POST",
                "/contact",
                Some(json!({"nickname":"bobc","npub":bob_npub})),
            )
            .await;
            assert_eq!(code, 200);
            let (code, _) = step(
                app,
                host,
                "POST",
                "/contact",
                Some(json!({"nickname":"carol","npub":carol_npub})),
            )
            .await;
            assert_eq!(code, 200);
            let (code, _) = step(
                app,
                host,
                "POST",
                "/contact",
                Some(json!({"nickname":"bobc","npub":bob_npub})),
            )
            .await;
            assert_eq!(code, 409, "a duplicate contact");
            assert_eq!(
                peer(
                    carol_ep,
                    "POST",
                    "/v1/contacts",
                    Some(json!({"nickname":"alice","npub":alice_npub}))
                )
                .await
                .0,
                200
            );
            let (code, sent) = step(
                app,
                host,
                "POST",
                "/send",
                Some(json!({"to":"bobc","content":"hello bob"})),
            )
            .await;
            assert_eq!(code, 200);
            assert_eq!(sent["data"]["layer"], "L2");
            let (code, outbox) = step(app, host, "GET", "/outbox", None).await;
            assert_eq!((code, outbox["data"].clone()), (200, json!([])));
            let (code, bob_inbox) = step(app, host, "GET", "/history?as=bob&limit=5", None).await;
            assert_eq!(code, 200);
            assert_eq!(bob_inbox["data"][0]["plaintext"], "hello bob");
            let (code, _) = step(app, host, "GET", "/history/conversation?with=bobc", None).await;
            assert_eq!(code, 200);

            let first = peer(
                carol_ep,
                "POST",
                "/v1/messages",
                Some(json!({"to":alice_npub,"content":"hi alice from carol","encrypt":true})),
            )
            .await
            .1["data"]["event_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let newest = |expect: String| async move {
                let (_, page) = step(app, host, "GET", "/history?limit=20", None).await;
                page["data"][0]["id"].as_str() == Some(expect.as_str())
            };
            assert!(wait_for("the first peer message", 150, || newest(first.clone())).await);
            let second = peer(
                carol_ep,
                "POST",
                "/v1/messages",
                Some(json!({"to":alice_npub,"content":"second from carol","encrypt":true})),
            )
            .await
            .1["data"]["event_id"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(wait_for("the second peer message", 150, || newest(second.clone())).await);
            let (_, page) = step(app, host, "GET", "/history?limit=20", None).await;
            assert_eq!(page["data"][1]["id"], first.as_str(), "newest first");
            let head_seq = page["data"][0]["seq"].as_u64().unwrap();

            // 4. The inbound poller against the real service.
            let live = crate::inbound::LivePoller::new(&registry).await;
            let attempts = live.round().await;
            let rows = inbound_rows(&live.store).await;
            println!(
                "[e2e] poll round 1: direct attempts {attempts}, inbound rows {rows}, alice cursor {:?}, bob cursor {:?}",
                live.inbox_cursor(&alice_npub).await,
                live.inbox_cursor(&bob_npub).await
            );
            assert_eq!(attempts, 2);
            for id in [&first, &second] {
                let stored = live
                    .store
                    .get_inbound_event(&format!("{}:{id}", live.source))
                    .await
                    .unwrap();
                println!(
                    "[e2e] inbound {id}: {:?}",
                    stored
                        .as_ref()
                        .map(|e| (&e.category, &e.actor, &e.disposition))
                );
                assert!(stored.is_some());
            }
            assert_eq!(
                live.inbox_cursor(&alice_npub).await,
                Some(head_seq.to_string())
            );
            assert_eq!(
                live.round().await,
                2,
                "a second round ingests nothing again"
            );
            assert_eq!(inbound_rows(&live.store).await, rows);

            // 5. Group chat.
            let (code, group) = step(
                app,
                host,
                "POST",
                "/groupchat",
                Some(json!({"name":"team","invitees":[bob_npub]})),
            )
            .await;
            assert_eq!(code, 200);
            let pending = group["data"]["group_id"].as_str().unwrap().to_owned();
            step(
                app,
                host,
                "POST",
                &format!("/groupchat/{pending}/messages"),
                Some(json!({"body":"hello team"})),
            )
            .await;
            let (code, _) = step(
                app,
                host,
                "GET",
                &format!("/groupchat/{pending}/messages?limit=201"),
                None,
            )
            .await;
            assert_eq!(code, 400);
            step(
                app,
                host,
                "GET",
                &format!("/groupchat/{pending}/messages?limit=200"),
                None,
            )
            .await;

            let joined = peer(
                carol_ep,
                "POST",
                "/v1/groups",
                Some(json!({"name":"carolteam","invitees":[alice_npub]})),
            )
            .await
            .1["data"]["group_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let invites_path = format!("/groupchat/{joined}/invites");
            let mut invite = None;
            for _ in 0..80 {
                let (_, v) = step(app, host, "GET", &invites_path, None).await;
                invite = v["data"]["invites"][0]["invite_id"]
                    .as_str()
                    .map(str::to_owned);
                if invite.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let invite = invite.expect("invite reached the kernel's user");
            let (code, _) = step(
                app,
                host,
                "POST",
                &format!("/groupchat/invites/{invite}/accept"),
                Some(json!({})),
            )
            .await;
            assert_eq!(code, 200);
            let members = format!("/groupchat/{joined}/members");
            let active = wait_for("the group to become active", 360, || {
                let members = members.clone();
                let me = alice_npub.clone();
                async move {
                    let (_, v) = step(app, host, "GET", &members, None).await;
                    v["data"]["members"].as_array().is_some_and(|m| {
                        m.iter()
                            .any(|x| x["npub"] == me.as_str() && x["state"] == "active")
                    })
                }
            })
            .await;
            assert!(active, "group never became active");
            let (code, _) = step(
                app,
                host,
                "POST",
                &format!("/groupchat/{joined}/messages"),
                Some(json!({"body":"hello carol"})),
            )
            .await;
            assert_eq!(code, 200);
            let (code, history) = step(
                app,
                host,
                "GET",
                &format!("/groupchat/{joined}/messages?limit=200"),
                None,
            )
            .await;
            assert_eq!(code, 200);
            assert!(history["data"]["messages"].is_array());
            let (code, _) = step(
                app,
                host,
                "GET",
                &format!("/groupchat/{joined}/messages?limit=201"),
                None,
            )
            .await;
            assert_eq!(code, 400);
            assert_eq!(
                peer(
                    carol_ep,
                    "POST",
                    &format!("/v1/groups/{joined}/messages"),
                    Some(json!({"body":"hello from carol"}))
                )
                .await
                .0,
                200
            );
            let history_path = format!("/groupchat/{joined}/messages?limit=200");
            let carol_in = carol_npub.clone();
            assert!(
                wait_for("the peer's group message", 240, || {
                    let history_path = history_path.clone();
                    let carol_in = carol_in.clone();
                    async move {
                        let (_, v) = step(app, host, "GET", &history_path, None).await;
                        v["data"]["messages"]
                            .as_array()
                            .is_some_and(|m| m.iter().any(|x| x["sender"] == carol_in.as_str()))
                    }
                })
                .await
            );
            let before = inbound_rows(&live.store).await;
            live.round().await;
            let after = inbound_rows(&live.store).await;
            println!("[e2e] group poll: inbound rows {before} -> {after}");
            assert_eq!(after, before + 1);
            live.round().await;
            assert_eq!(
                inbound_rows(&live.store).await,
                after,
                "no duplicate group row"
            );

            // 6. Error mapping the isolated service can produce.
            let (code, v) = step(app, host, "GET", "/history?as=zed", None).await;
            assert_eq!((code, v["error"].as_str()), (404, Some("not_found")));
            let (code, v) = step(
                app,
                host,
                "POST",
                "/send",
                Some(json!({"to":"bobc","content":"x","from":"zed"})),
            )
            .await;
            assert_eq!((code, v["error"].as_str()), (404, Some("not_found")));
            let (code, v) = step(
                app,
                host,
                "POST",
                "/unlock",
                Some(json!({"password":"not-needed-now"})),
            )
            .await;
            assert_eq!((code, v["error"].as_str()), (409, Some("conflict")));

            // 7. Key backup: export, a wrong restore password, a restore.
            let backup = root.join("bob.ncryptsec");
            let (code, _) = step(app, host, "POST", "/identity/export", Some(json!({"nickname":"bob","path":backup,"backup_password":"correct horse battery staple"}))).await;
            assert_eq!(code, 200);
            // The shells trim the file before sending it (desktop `parseBackupText`).
            let text = std::fs::read_to_string(&backup).unwrap().trim().to_owned();
            let (code, v) = step(app, host, "POST", "/identity/import", Some(json!({"nickname":"bob2","ncryptsec":text,"backup_password":"wrong horse battery staple"}))).await;
            assert_eq!(
                (code, v["error"].as_str()),
                (400, Some("bad_backup_password"))
            );
            let (code, v) = step(app, host, "POST", "/identity/import", Some(json!({"nickname":"bob2","ncryptsec":text,"backup_password":"correct horse battery staple"}))).await;
            assert_eq!(
                (code, v["data"]["status"].as_str()),
                (200, Some("already_present"))
            );
            let (code, v) = peer(carol_ep, "POST", "/v1/identities/import", Some(json!({"nickname":"bobcopy","ncryptsec":text,"backup_password":"correct horse battery staple","default":false}))).await;
            assert_eq!(
                (code, v["data"]["npub"].as_str()),
                (200, Some(bob_npub.as_str()))
            );

            // 8. A locked keystore (password-protected, keychain disabled).
            service.stop().await.unwrap();
            std::fs::rename(&alice_dir, root.join("alice-unlocked")).unwrap();
            std::fs::create_dir_all(&alice_dir).unwrap();
            hyphae_cli(
                &hyphae,
                &alice_dir,
                &["relay", "set", "-r", &relay_url],
                None,
            );
            hyphae_cli(
                &hyphae,
                &alice_dir,
                &["identity", "create", "-n", "locky", "--password-stdin"],
                Some("locky-password-123\n"),
            );
            service.start().await.unwrap();
            pids.lock().unwrap().push(resident_pid(&service));
            let (code, v) = step(app, host, "GET", identity_path, None).await;
            assert_eq!((code, v["error"].as_str()), (423, Some("locked")));
            let (code, v) = step(
                app,
                host,
                "POST",
                "/send",
                Some(json!({"to":carol_npub,"content":"x"})),
            )
            .await;
            assert_eq!((code, v["error"].as_str()), (423, Some("locked")));
            let (code, v) = step(
                app,
                host,
                "POST",
                "/unlock",
                Some(json!({"password":"wrong-password-1"})),
            )
            .await;
            assert_eq!((code, v["error"].as_str()), (423, Some("locked")));
            step(
                app,
                host,
                "POST",
                "/unlock",
                Some(json!({"password":"locky-password-123","remember":false})),
            )
            .await;
            let (code, _) = step(app, host, "GET", identity_path, None).await;
            assert_eq!(code, 200);
        })
    };
    let outcome = scenario.await;

    // Cleanup by PID, whatever the scenario did.
    if service
        .data_dir()
        .parent()
        .unwrap()
        .join("process.json")
        .exists()
    {
        pids.lock().unwrap().push(resident_pid(&service));
    }
    service.stop().await.unwrap();
    relay.kill().unwrap();
    relay.wait().unwrap();
    carol.kill().unwrap();
    carol.wait().unwrap();
    let mut all: Vec<Pid> = pids.lock().unwrap().clone();
    all.extend(
        helpers
            .iter()
            .map(|p| Pid::from_raw(i32::try_from(*p).unwrap()).unwrap()),
    );
    for pid in &all {
        assert_eq!(
            test_kill_process(*pid),
            Err(rustix::io::Errno::SRCH),
            "{pid:?} still alive"
        );
    }
    println!(
        "[e2e] exited: {:?}",
        all.iter().map(|p| p.as_raw_nonzero()).collect::<Vec<_>>()
    );
    outcome.unwrap();
}
