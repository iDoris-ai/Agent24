//! `POST /api/v1/components/{id}/ensure` and the `ui.url` projection, over HTTP, with
//! a fixture component that belongs to no real module.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::capabilities::{
    AssuranceLevel, Operation, bridge, first_party::test_peer, required_operation, unix_now,
};
use crate::enroll_api::{BridgeRole, EnrollAuthority};
use agent24_components::{ComponentLock, ComponentState, integrity::set_unix_mode};
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::fs;
use tower::ServiceExt;

const PLATFORM: &str = "darwin-arm64";
const ASSET: &str = "demo-v1.2.3-darwin-arm64.tar.gz";

/// Answers ready only after one second, so `starting` can be observed. The answer
/// names the component (the directory above its working directory) and a contract
/// version `TEST_LOCK` accepts.
const SERVER: &str = r#"#!/bin/sh
sleep 1
exec python3 - "$2" <<'PY'
import http.server, json, os, socketserver, sys
BODY = json.dumps({"service": os.path.basename(os.path.dirname(os.getcwd())), "contract_version": "1.2.0"}).encode()
class Server(socketserver.TCPServer):
    allow_reuse_address = True
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(BODY)
    def log_message(self, *args):
        pass
Server(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY
"#;

/// A verified lock for the fixture `id`, whose lock declares a `ui` and, when given,
/// a `start`. `installed` puts the verified archive in the cache and the unpacked tree
/// where the installer would.
fn fixture_lock(root: &Path, id: &str, start: Option<&str>, installed: bool) -> VerifiedLock {
    fixture_lock_run(root, id, start, installed, false)
}

/// [`fixture_lock`], and with `secret` the lock declares `run.secret: stdin`.
fn fixture_lock_run(
    root: &Path,
    id: &str,
    start: Option<&str>,
    installed: bool,
    secret: bool,
) -> VerifiedLock {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let mut header = tar::Header::new_gnu();
    header.set_path("demo").unwrap();
    header.set_size(SERVER.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append(&header, SERVER.as_bytes()).unwrap();
    let archive = tar.into_inner().unwrap().finish().unwrap();

    let mut value: serde_json::Value =
        serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
    value["id"] = id.into();
    value["assets"][PLATFORM] = serde_json::json!({
        "name": ASSET,
        "sha256": format!("{:x}", Sha256::digest(&archive)),
        "files": ["demo"],
        "executables": ["demo"],
    });
    value["run"] = serde_json::json!({
        "form": "resident", "args": ["--port", "{port}"], "ready_http_path": "/"
    });
    value["ui"] = serde_json::json!({ "path": "/viewer/" });
    if secret {
        value["run"]["secret"] = "stdin".into();
    }
    if let Some(start) = start {
        value["start"] = start.into();
    }

    let components = root.join("components");
    if installed {
        let private = |path: &Path| {
            fs::create_dir_all(path).unwrap();
            set_unix_mode(path, 0o700).unwrap();
        };
        let cache = components.join(id).join("cache");
        private(&components);
        private(&components.join(id));
        private(&cache);
        fs::write(cache.join(format!("{ASSET}.verified")), &archive).unwrap();
        let release = components.join(id).join("releases/1.2.3");
        private(&components.join(id).join("releases"));
        private(&release);
        fs::write(release.join("demo"), SERVER).unwrap();
        set_unix_mode(&release.join("demo"), 0o500).unwrap();
    }
    VerifiedLock::for_test(ComponentLock::parse(&value.to_string()).unwrap())
}

fn options(root: &Path) -> ResidentOptions {
    ResidentOptions {
        root: root.join("components"),
        child_program: "/usr/bin/false".into(),
        child_args: Vec::new(),
        platform: PLATFORM.into(),
        verifier: Arc::new(agent24_components::sign::Unsigned),
        ready_timeout: Duration::from_secs(30),
    }
}

/// A registry holding `demo` alone.
fn registry(root: &Path, installed: bool) -> ResidentRegistry {
    ResidentRegistry::new(
        vec![fixture_lock(root, "demo", None, installed)],
        &options(root),
    )
}

/// What `serve` runs after the ready line, by what it does: the component that
/// declares `background` comes up without anyone asking, the one that declares nothing
/// does not, and from then on an idle on-demand component is stopped. With
/// `spawn_after_ready` emptied out, the first wait below never ends.
#[tokio::test(flavor = "multi_thread")]
async fn after_ready_background_components_start_and_idle_ones_are_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut registry = ResidentRegistry::new(
        vec![
            fixture_lock(&root, "demo", None, true),
            fixture_lock(&root, "eager", Some("background"), true),
        ],
        &options(&root),
    );
    registry.set_usage_timing(agent24_components::resident::UsageTiming {
        idle_after: Duration::from_millis(300),
        lease_ttl: Duration::from_millis(300),
    });
    let registry = Arc::new(registry);
    let (demo, eager) = (
        registry.get("demo").unwrap().clone(),
        registry.get("eager").unwrap().clone(),
    );
    let wait = |component: Arc<ResidentComponent>, state: ComponentState| async move {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while component.status().state != state {
            assert!(
                std::time::Instant::now() < deadline,
                "{:?}",
                component.status()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };

    let cancel = tokio_util::sync::CancellationToken::new();
    let began = std::time::Instant::now();
    spawn_after_ready(&registry, cancel.clone());
    // The fixture needs a second to answer ready; the call did not wait for it.
    assert!(
        began.elapsed() < Duration::from_millis(500),
        "{:?}",
        began.elapsed()
    );
    wait(eager.clone(), ComponentState::Ready).await;
    assert_eq!(demo.status().state, ComponentState::Installed);

    // The on-demand one, once started and left alone, is stopped by the monitor; the
    // background one stays.
    demo.start().await.unwrap();
    wait(demo.clone(), ComponentState::Stopped).await;
    assert_eq!(demo.status().reason.as_deref(), Some("idle_stopped"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(eager.status().state, ComponentState::Ready);

    // Cancelled: the monitor is gone and nothing is stopped for being idle any more.
    cancel.cancel();
    demo.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(demo.status().state, ComponentState::Ready);
    demo.stop().await.unwrap();
    eager.stop().await.unwrap();
}

async fn json(res: Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap()
}

#[test]
fn ensure_is_an_everyday_operation_of_its_own() {
    assert_eq!(
        required_operation(&Method::POST, "/api/v1/components/{id}/ensure"),
        Some(Operation::ComponentEnsure)
    );
    assert_eq!(
        Operation::ComponentEnsure.assurance_level(),
        Some(AssuranceLevel::Everyday)
    );
    assert_eq!(
        Operation::canonical("component.ensure"),
        Some(Operation::ComponentEnsure)
    );
    // Control: starting by hand stays elevated.
    assert_eq!(
        required_operation(&Method::POST, "/api/v1/components/{id}/start"),
        Some(Operation::ComponentInstall)
    );
}

/// The components start by their declared `start` only after the ready line, next to
/// the module warm-up, and nothing in `serve` awaits them.
#[test]
fn lock_run_components_are_scheduled_after_the_ready_line() {
    let src = include_str!("../server/serve.rs");
    let start = src.find("pub async fn serve(").unwrap();
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let ready = body.find("advertise_readiness(").unwrap();
    let still = body.find("let Some(still) = still").unwrap();
    let scheduled = body
        .find("crate::component_lifecycle::spawn_after_ready(")
        .unwrap();
    assert!(scheduled > ready && scheduled > still);
    let line = body[scheduled..].lines().next().unwrap();
    assert!(!line.contains(".await"), "{line}");
    // Nothing else in the daemon starts a lock-run component on its own.
    for (name, text) in [
        ("serve.rs", src),
        ("serve_steps.rs", include_str!("../serve_steps.rs")),
    ] {
        let production = text.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains("start_background("), "{name}");
    }
}

struct Tokens {
    host: String,
    shell: String,
    refused: Vec<(&'static str, String)>,
}

async fn app(registry: ResidentRegistry) -> (axum::Router, Arc<ResidentRegistry>, Tokens) {
    let (mut state, host) = crate::server::tests::capability_state().await;
    state.resident_components = Arc::new(registry);
    let issue = |role| {
        let mut peer = test_peer("daemon-test");
        peer.bridge = role;
        state.first_party.as_ref().unwrap().issue(&peer).unwrap()
    };
    let shell = issue(None);
    let acp = issue(Some(BridgeRole::Acp));
    let mcp = issue(Some(BridgeRole::Mcp));
    let store = state.capabilities.as_ref().unwrap();
    let auth = store
        .authenticate_bearer(&shell.secret, unix_now())
        .unwrap();
    let (module, _, _) =
        bridge::issue_wechat_bridge(store, &auth, unix_now(), |_| async { Ok(()) })
            .await
            .unwrap()
            .into_bearer_parts();
    let registry = state.resident_components.clone();
    let tokens = Tokens {
        host,
        shell: shell.secret.to_string(),
        refused: vec![
            ("acp-bridge", acp.secret.to_string()),
            ("mcp-bridge", mcp.secret.to_string()),
            ("component", module.to_string()),
        ],
    };
    (crate::server::build_router(state), registry, tokens)
}

async fn call(app: &axum::Router, token: &str, method: &str, path: &str, body: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/v1/components{path}"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn ensure_is_refused_to_bridges_and_module_tokens_and_never_installs() {
    let dir = tempfile::tempdir().unwrap();
    let (app, registry, tokens) = app(registry(dir.path(), false)).await;

    for (role, token) in &tokens.refused {
        let res = call(&app, token, "POST", "/demo/ensure", "").await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role}");
        assert_eq!(json(res).await["error"]["code"], "forbidden", "{role}");
    }

    // The shell, without presence: an answer, and it says there is nothing to start.
    for token in [&tokens.shell, &tokens.host] {
        let res = call(&app, token, "POST", "/demo/ensure", "").await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            json(res).await,
            serde_json::json!({ "id": "demo", "state": "not_installed", "started": false })
        );
    }
    assert_eq!(
        registry.get("demo").unwrap().status().state,
        ComponentState::Absent
    );
    assert!(!dir.path().join("components/demo/releases").exists());

    let unknown = call(&app, &tokens.shell, "POST", "/nope/ensure", "").await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    for body in [
        r#"{"lease":"Not A Lease"}"#,
        r#"{"release":true}"#,
        r#"{"url":"http://example.invalid"}"#,
        "not json",
    ] {
        let res = call(&app, &tokens.shell, "POST", "/demo/ensure", body).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            json(res).await["error"]["code"],
            "invalid_request",
            "{body}"
        );
    }
}

fn row(list: &serde_json::Value) -> &serde_json::Value {
    list["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "demo")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ensure_starts_an_installed_component_and_ui_url_appears_only_when_ready() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (app, registry, tokens) = app(registry(&root, true)).await;
    let demo = registry.get("demo").unwrap().clone();
    assert_eq!(demo.status().state, ComponentState::Installed);
    let list = |token: String| {
        let app = app.clone();
        async move { json(call(&app, &token, "GET", "", "").await).await }
    };
    assert!(row(&list(tokens.shell.clone()).await).get("ui").is_none());

    // Not running: the call returns at once and the start is on its way.
    let began = std::time::Instant::now();
    let first = json(call(&app, &tokens.shell, "POST", "/demo/ensure", "").await).await;
    assert!(
        began.elapsed() < Duration::from_millis(900),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(first["state"], "starting");
    assert_eq!(first["started"], true);
    assert_eq!(first["lease_ttl_seconds"], 150);
    assert!(first.get("ui").is_none());
    let lease = first["lease"].as_str().unwrap().to_owned();
    let renew = format!(r#"{{"lease":"{lease}"}}"#);

    // Starting: reported as such, to ensure and in the list, and no address yet.
    while demo.status().state == ComponentState::Installed {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second = json(call(&app, &tokens.shell, "POST", "/demo/ensure", &renew).await).await;
    assert_eq!(second["state"], "starting");
    assert_eq!(second["started"], false);
    assert_eq!(second["lease"], lease.as_str());
    for token in [&tokens.shell, &tokens.host] {
        let listed = list(token.clone()).await;
        assert_eq!(row(&listed)["state"], "starting");
        assert!(row(&listed).get("ui").is_none());
    }

    // Ready: the address the kernel built from the lock's `ui.path` and the real port.
    while demo.status().state == ComponentState::Starting {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = demo.status();
    assert_eq!(status.state, ComponentState::Ready, "{status:?}");
    let url = format!("http://127.0.0.1:{}/viewer/", status.port.unwrap());
    let third = json(call(&app, &tokens.shell, "POST", "/demo/ensure", &renew).await).await;
    assert_eq!(third["state"], "ready");
    assert_eq!(third["ui"]["url"], url.as_str());
    // The shell's redacted row carries it (and still no port); so does the host's.
    let shell = list(tokens.shell.clone()).await;
    assert_eq!(row(&shell)["ui"]["url"], url.as_str());
    assert!(row(&shell).get("detail").is_none());
    assert_eq!(
        row(&list(tokens.host.clone()).await)["ui"]["url"],
        url.as_str()
    );
    // Whoever may not ensure does not get the address either: refused, or a row
    // without it.
    for (role, token) in &tokens.refused {
        let res = call(&app, token, "GET", "", "").await;
        if res.status() == StatusCode::OK {
            assert!(row(&json(res).await).get("ui").is_none(), "{role}");
        } else {
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role}");
        }
    }

    // Release gives the lease back and stops nothing.
    let release = format!(r#"{{"lease":"{lease}","release":true}}"#);
    let released = json(call(&app, &tokens.shell, "POST", "/demo/ensure", &release).await).await;
    assert_eq!(released["state"], "ready");
    assert!(released.get("lease").is_none());
    assert_eq!(demo.status().state, ComponentState::Ready);

    demo.stop().await.unwrap();
    let stopped = list(tokens.host.clone()).await;
    assert_eq!(row(&stopped)["state"], "stopped");
    assert!(row(&stopped).get("ui").is_none());
}

#[derive(Clone, Default)]
struct CapturedLog(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// J-12 ⑤, the daemon's part: a component whose lock declares `run.secret`, started
/// through `ensure`, listed for the host and the shell, then stopped. Every log line at
/// every level (one thread: the runtime is single-threaded, so the spawned start is
/// captured too), both component lists and the run record are free of the secret the
/// kernel holds for it.
#[tokio::test]
async fn the_launch_secret_stays_out_of_logs_component_lists_and_the_run_record() {
    let log = CapturedLog::default();
    let writer = log.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish(),
    );
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let registry = ResidentRegistry::new(
        vec![fixture_lock_run(&root, "demo", None, true, true)],
        &options(&root),
    );
    let (app, registry, tokens) = app(registry).await;
    let demo = registry.get("demo").unwrap().clone();

    let first = json(call(&app, &tokens.shell, "POST", "/demo/ensure", "").await).await;
    assert_eq!(first["state"], "starting");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while demo.status().state != ComponentState::Ready {
        assert!(std::time::Instant::now() < deadline, "{:?}", demo.status());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let secret = registry
        .endpoint("demo")
        .unwrap()
        .secret()
        .unwrap()
        .expose()
        .to_owned();
    let mut texts = vec![("ensure", first.to_string())];
    for (who, token) in [("shell", &tokens.shell), ("host", &tokens.host)] {
        let listed = json(call(&app, token, "GET", "", "").await).await;
        texts.push((who, listed.to_string()));
    }
    let renewed = format!(r#"{{"lease":"{}"}}"#, first["lease"].as_str().unwrap());
    let ready = json(call(&app, &tokens.shell, "POST", "/demo/ensure", &renewed).await).await;
    assert_eq!(ready["state"], "ready");
    texts.push(("ensure ready", ready.to_string()));
    let record = fs::read_to_string(root.join("components/demo/process.json")).unwrap();
    texts.push(("process.json", record));
    tracing::info!("capture check: the subscriber is receiving events");
    demo.stop().await.unwrap();

    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    texts.push(("log", logged));
    // Controls: the host list carries the port, the log the line above.
    let port = demo_port_in(&texts[2].1);
    assert!(port.is_some(), "{}", texts[2].1);
    assert!(texts.last().unwrap().1.contains("capture check"));
    for (what, text) in &texts {
        assert!(!text.contains(&secret), "{what} carries the secret: {text}");
    }
}

/// The `detail.port` of the `demo` row in a host component list.
fn demo_port_in(list: &str) -> Option<u64> {
    let list: serde_json::Value = serde_json::from_str(list).ok()?;
    row(&list)["detail"]["port"].as_u64()
}
