//! COMPONENT-SPEC-v1 甲.7 J-20: the `ready`/`degraded` breakdown a lock declares with
//! `run.ready_flag`, with fixture components only. Processes are signalled by pid only.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{ComponentState, ResidentComponent, resident::NOT_READY};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::Path,
    time::{Duration, Instant},
};

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/python.rs"]
mod python;

use fixture::{Spec, fixture_with};

/// Serves `health.json` from its working directory (the data directory) as it is at
/// each request, or `{}` while there is none. Status comes from `status.txt` when that
/// file is a number, otherwise 200. The process itself is the group leader.
fn serving_its_file() -> Vec<u8> {
    const STUB: &str = r#"import http.server, socketserver, sys

class Server(socketserver.TCPServer):
    allow_reuse_address = True

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        try:
            body = open("health.json", "rb").read()
        except OSError:
            body = b"{}"
        try:
            code = int(open("status.txt").read())
        except (OSError, ValueError):
            code = 200
        self.send_response(code)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass

with Server(("127.0.0.1", int(sys.argv[1])), Handler) as server:
    server.serve_forever()
"#;
    python::script(&format!(
        "#!/bin/sh\necho $$ >> pids\nexec @PYTHON@ -c '{}' \"$2\"\n",
        STUB.replace('\'', "'\\''")
    ))
}

const POLL: Duration = Duration::from_millis(200);

/// What the component answers from now on: the fixture contract plus `extra`.
fn answer(data: &Path, id: &str, extra: &str) {
    let body = format!(r#"{{"service":"{id}","contract_version":"1.2.0"{extra}}}"#);
    let staged = data.join("health.json.new");
    fs::write(&staged, body).unwrap();
    fs::rename(staged, data.join("health.json")).unwrap();
}

/// HTTP status of later answers. Missing file means 200. Written aside, then renamed,
/// so a request never sees a half-written code.
fn http_status(data: &Path, code: u16) {
    let staged = data.join("status.txt.new");
    fs::write(&staged, code.to_string()).unwrap();
    fs::rename(staged, data.join("status.txt")).unwrap();
}

fn data_dir(root: &Path, id: &str) -> std::path::PathBuf {
    let data = root.join(id).join("data");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&data)
        .unwrap();
    data
}

/// Poll until the component shows `state` with `reason`, for at most 10 seconds.
async fn wait_for(component: &ResidentComponent, state: ComponentState, reason: Option<&str>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = component.status();
        if status.state == state && status.reason.as_deref() == reason {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "still {status:?}, wanted {state:?} {reason:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ready_answer_moves_a_running_component_between_ready_and_degraded() {
    let fixture = fixture_with(
        &[Spec {
            ready: Some(("ready", &["first", "second"])),
            ..Spec::new("flagged", serving_its_file())
        }],
        None,
        |registry| registry.set_health_poll(POLL),
    )
    .await;
    let data = data_dir(&fixture.root, "flagged");
    let component = fixture.get("flagged");

    // The first 2xx answer already counts.
    answer(
        &data,
        "flagged",
        r#","ready":false,"second":"engine_not_installed""#,
    );
    let started = component.start().await.unwrap();
    assert_eq!(started.state, ComponentState::Degraded);
    assert_eq!(started.reason.as_deref(), Some("engine_not_installed"));
    // Degraded is still running: callers still get the address.
    assert!(fixture.registry.endpoint("flagged").is_some());

    answer(&data, "flagged", r#","ready":true,"first":"ignored""#);
    wait_for(&component, ComponentState::Ready, None).await;

    // No usable reason: `not_ready`.
    answer(&data, "flagged", r#","ready":false,"first":"Not A Code""#);
    wait_for(&component, ComponentState::Degraded, Some(NOT_READY)).await;

    // An answer without the flag, or no JSON at all, changes nothing.
    fs::write(data.join("health.json"), "not json").unwrap();
    tokio::time::sleep(POLL * 4).await;
    assert_eq!(component.status().state, ComponentState::Degraded);
    assert_eq!(component.status().reason.as_deref(), Some(NOT_READY));
    answer(&data, "flagged", "");
    tokio::time::sleep(POLL * 4).await;
    assert_eq!(component.status().state, ComponentState::Degraded);

    answer(&data, "flagged", r#","ready":true"#);
    wait_for(&component, ComponentState::Ready, None).await;
    assert_eq!(fixture.pids("flagged").len(), 1, "never restarted");

    let stopped = component.stop().await.unwrap();
    assert_eq!(stopped.state, ComponentState::Stopped);
    assert!(fixture.alive("flagged").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_flag_in_the_lock_the_answer_is_not_read() {
    let fixture = fixture_with(
        &[Spec::new("plain", serving_its_file())],
        None,
        |registry| registry.set_health_poll(POLL),
    )
    .await;
    let data = data_dir(&fixture.root, "plain");
    let component = fixture.get("plain");
    answer(&data, "plain", r#","ready":false,"first":"x""#);
    assert_eq!(
        component.start().await.unwrap().state,
        ComponentState::Ready
    );
    tokio::time::sleep(POLL * 4).await;
    assert_eq!(component.status().state, ComponentState::Ready);
    assert_eq!(component.status().reason, None);
    component.stop().await.unwrap();
    assert!(fixture.alive("plain").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_success_status_does_not_move_degraded_back_to_ready() {
    let fixture = fixture_with(
        &[Spec {
            ready: Some(("ready", &["why"])),
            ..Spec::new("coded", serving_its_file())
        }],
        None,
        |registry| registry.set_health_poll(POLL),
    )
    .await;
    let data = data_dir(&fixture.root, "coded");
    let component = fixture.get("coded");

    answer(
        &data,
        "coded",
        r#","ready":false,"why":"engine_not_installed""#,
    );
    let started = component.start().await.unwrap();
    assert_eq!(started.state, ComponentState::Degraded);
    assert_eq!(started.reason.as_deref(), Some("engine_not_installed"));

    // 503 while the body still says false, then a true flag under that same 503.
    // The other order would leave a window of 200 + true.
    http_status(&data, 503);
    answer(&data, "coded", r#","ready":true"#);
    tokio::time::sleep(POLL * 4).await;
    assert_eq!(component.status().state, ComponentState::Degraded);
    assert_eq!(
        component.status().reason.as_deref(),
        Some("engine_not_installed")
    );

    http_status(&data, 200);
    wait_for(&component, ComponentState::Ready, None).await;
    component.stop().await.unwrap();
    assert!(fixture.alive("coded").is_empty());
}
