#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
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
async fn path_param_routes_through_runtime_router_are_not_path_extractor_500s() {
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
        "every agent24_comm path-parameter route must be hit through runtime_router"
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

/// Same route, through `runtime_router`, for the two callers the host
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
        assert_eq!(result, matches!(status, 200 | 409));
        assert_eq!(done.exists(), result);
        if result {
            assert!(handover(&legacy, &done, &fake, |_| panic!("repeated lookup")).await);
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
        assert!(!handover(&legacy, &done, &fake, |_| panic!("unexpected lookup")).await);
        std::fs::write(&legacy, r#"{"salt":"test"}"#).unwrap();
    }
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
async fn absent_status_matches_the_desktop_contract() {
    let registry = Arc::new(crate::component_lifecycle::registry_on(
        "darwin-arm64",
        tempfile::tempdir().unwrap().path().join("components"),
    ));
    let (status, body) =
        raw_call(&build(&registry), "GET", "/api/v1/comm/daemon", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({
            "ok":true, "data":{
                "installable":true, "installed_version":null, "rejection":null,
                "process":{"state":"not_configured","reason":null,"generation":0,"consecutive_failures":0},
                "relay_probe":null, "catch_up":{"state":"unknown","last_incomplete_at_ms":null}
            }
        })
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "HY4_BUNDLE must contain the release lock and archive; build agent24d first"]
async fn isolated_comm_resident() {
    use agent24_components::{ResidentOptions, VerifiedLock, bundled_archive_name, sign::Codesign};
    use rustix::process::{Pid, Signal, kill_process, test_kill_process};
    use std::{fs, path::PathBuf, process::Command};

    let bundle = PathBuf::from(std::env::var_os("HY4_BUNDLE").unwrap());
    let exe = std::env::current_exe().unwrap();
    // Re-exec so the resident's inherited HOME is private, without changing
    // the environment of any other test thread.
    if std::env::var_os("HY4_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        let result = Command::new(exe)
            .args(["isolated_comm_resident", "--ignored", "--nocapture"])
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
        return;
    }
    assert_eq!(std::env::var_os("HOME"), std::env::var_os("HY4_CHILD"));
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut fixture: Value =
        serde_json::from_slice(&fs::read(bundle.join("hyphae.lock.json")).unwrap()).unwrap();
    fixture["run"]["env"] = json!({"HYPHAE_KEYCHAIN_DISABLE":"1"});
    // A locally built archive is ad-hoc signed; its lock still names the
    // release team. HY4_UNSIGNED runs the same scenario against such a build.
    if std::env::var_os("HY4_UNSIGNED").is_some() {
        fixture["signing"] = json!({"unsigned":"local development build"});
    }
    let lock = VerifiedLock::embedded(Box::leak(fixture.to_string().into_boxed_str())).unwrap();
    let base = root.join("components").join(&lock.id);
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
    let registry = Arc::new(ResidentRegistry::with_bundled_dir(
        vec![lock],
        &options,
        Some(staged),
    ));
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
    let pid = || {
        let record: Value =
            serde_json::from_slice(&fs::read(base.join("process.json")).unwrap()).unwrap();
        Pid::from_raw(i32::try_from(record["pid"].as_i64().unwrap()).unwrap()).unwrap()
    };
    let service = registry.provider(MESSAGING).unwrap().clone();
    service.install_bundled().await.unwrap();
    service.start().await.unwrap();
    let first = pid();
    let scenario = tokio::spawn(async move {
        let initial = read("daemon").await;
        assert!(matches!(
            initial["process"]["state"].as_str(),
            Some("running" | "locked")
        ));
        assert!(read("relay").await["configured"].is_boolean());
        assert!(read("contact").await.is_array());
        assert!(read("identity").await.is_array());
        kill_process(first, Signal::Kill).unwrap();
        let mut backoff = false;
        for _ in 0..600 {
            let (code, body) =
                raw_call(&app, "GET", "/api/v1/comm/daemon", Some(&host), None).await;
            if code == StatusCode::OK {
                let v: Value = serde_json::from_str(&body).unwrap();
                match v["data"]["process"]["state"].as_str() {
                    Some("backoff") => backoff = true,
                    Some("running" | "locked") if backoff => {
                        assert!(read("identity").await.is_array());
                        return;
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no recovery after backoff");
    })
    .await;
    let second = base.join("process.json").exists().then(pid);
    service.stop().await.unwrap();
    for process in [Some(first), second].into_iter().flatten() {
        assert_eq!(test_kill_process(process), Err(rustix::io::Errno::SRCH));
    }
    scenario.unwrap();
    assert_ne!(second, Some(first));
}
