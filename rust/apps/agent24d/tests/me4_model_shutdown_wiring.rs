//! ME4-4.2.2b2, H1 (Opus review round on top of `bb6fb0e`). The authoritative
//! test for the literal line `spawn_cancel_root(shutdown.modules_cut_off())`
//! in `server.rs::serve()` is the structural test
//! `server::tests::the_model_callback_cancel_root_is_spawned_from_modules_cut_off`
//! (`include_str!`), NOT this file — see that test's own doc comment for why:
//! empirically, `Shutdown::request()` ALSO revokes the module's `Generation`
//! as part of stopping it (design §3.3's own "代次撤销" row, pre-existing
//! `os-proto` machinery), which independently cancels an in-flight model call
//! within tens of milliseconds of the SAME cut-off — a real daemon, measured
//! with a real subprocess module and a real hung TCP provider, cannot
//! reliably tell "the cancel root fired" apart from "the module's connection
//! died for the other, unrelated reason it always eventually does during a
//! shutdown" (overlapping ranges: ~630-670ms for correct code vs ~670-760ms
//! with the cancel root wired to a token that never fires, across three
//! trials each). That overlap is exactly why the design doc's own review
//! round accepted an `include_str!` structural test as the deterministic
//! fallback here.
//!
//! This file stays anyway as real end-to-end coverage the structural test
//! CANNOT give: that a `models`-granted out-of-process module making a real
//! `_a24/model/complete` call against a real (hung) provider, during a real
//! `POST /api/v1/shutdown`, does not wedge the daemon — the provider's
//! connection eventually closes, the module sees `cancelled` or its
//! connection close, and the daemon still exits within its bound. Harness
//! shape copied from `daemon_modules.rs`'s `Running`/`Daemon`/`start`/`call`
//! (same reason that file gives: the parts that matter live in `serve`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/kernel_consent_fixture.rs"]
mod kernel_consent_fixture;

#[path = "support/signature_command.rs"]
mod signature_command;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Requests `models` (default `model_access: local_only`), then makes ONE
/// `_a24/model/complete` call with no `request_id` over its callback
/// connection and records exactly what it got back — `cancelled`, or the
/// connection closing with no response at all (`readline()` returning empty).
const MODULE: &str = r#"import hashlib, json, os, socket, threading
name = "probe"
data_dir = os.environ["A24_DATA_DIR"]
with open(os.path.join(data_dir, "pid"), "w") as f:
    f.write(str(os.getpid()))
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
complete_req = {"jsonrpc": "2.0", "id": "2", "method": "_a24/model/complete",
                "params": {"messages": [{"role": "user", "content": "hi"}]}}
cb.sendall((json.dumps(complete_req) + "\n").encode())
line = f.readline()
with open(os.path.join(data_dir, "result.json"), "wb") as out:
    out.write(line if line else b'{"connection_closed": true}')
while f.readline():
    pass
"#;

fn install(home: &Path) {
    let dir = home.join(".agent24/packages/probe");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("domain-os.yml"),
        "name: probe\nversion: \"0.1.0\"\nroute_namespace: /api/v1/probe\n\
         event_module: probe\ndata_dir: ~/.agent24/os/probe/\n\
         kernel_capabilities: [models]\nimpl_kind: out_of_process_provider\n\
         spawn:\n  command: bin/launch\n",
    )
    .unwrap();
    std::fs::write(dir.join("mod.py"), MODULE).unwrap();
    agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
}

/// Installed and enabled, with no process yet. `GET /api/v1/os` does not start it.
fn assert_probe_cold(port: u16, token: &str) {
    let (status, body) = call(port, token, "GET", "/api/v1/os", "");
    assert_eq!(status, 200, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    let probe = list["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "probe")
        .unwrap_or_else(|| panic!("probe in the list: {body}"));
    assert_eq!(
        (
            probe["enabled"].as_bool(),
            probe["state"].as_str(),
            probe["detail"].as_str(),
        ),
        (Some(true), Some("degraded"), Some("stopped")),
        "probe must stay cold until a real request: {probe}"
    );
}

/// `GET /api/v1/probe/hi`. The module closes the socket once it is up; the
/// provider observation, not this status line, is the business signal.
fn wake_probe(port: u16, token: &str) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    write!(
        s,
        "GET /api/v1/probe/hi HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\
         authorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
}

/// `method path` with the daemon's token and a JSON `body`: `(status, body)`.
fn call(port: u16, token: &str, method: &str, path: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nauthorization: Bearer {token}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap();
    (status, body)
}

/// The daemon, killed if the test fails before it stops it — and the module
/// with it, once its pid is known — so a failing test leaves no process
/// behind (copied from `daemon_modules.rs`).
struct Running {
    daemon: std::process::Child,
    module: Option<i32>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(pid) = self.module {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

struct Daemon {
    run: Running,
    port: u16,
    token: String,
}

fn start(home: &Path, omlx_port: u16) -> Daemon {
    let daemon = signature_command::clear_command(env!("CARGO_BIN_EXE_agent24d"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env(
            "AGENT24_DEV_IDORIS_URL",
            format!("http://127.0.0.1:{omlx_port}/"),
        )
        .env("AGENT24_DEV_IDORIS_KEY", "idk_shutdown_wiring_fixture")
        .args(["serve", "--port", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut run = Running {
        daemon,
        module: None,
    };
    let stdout = run.daemon.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no ready line within 30s");
    // Drain stderr in the background so a full pipe never blocks the daemon.
    let stderr = run.daemon.stderr.take().unwrap();
    std::thread::spawn(
        move || {
            for _line in BufReader::new(stderr).lines().map_while(Result::ok) {}
        },
    );
    let ready: serde_json::Value = serde_json::from_str(&ready).expect("the ready line");
    Daemon {
        run,
        port: u16::try_from(ready["port"].as_u64().unwrap()).unwrap(),
        token: ready["token"].as_str().unwrap().to_owned(),
    }
}

fn alive(pid: i32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn tmp_home() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("a24")
        .tempdir_in("/tmp")
        .unwrap()
}

/// A provider stub: accepts ONE connection, signals `saw_request` once it
/// has read at least one byte of the request (proof the daemon's own HTTP
/// client really dialled it), then never answers — only reads, so it can
/// tell whether the peer later closes the connection (`closed`).
struct StubProvider {
    port: u16,
    saw_request: mpsc::Receiver<()>,
    closed: Arc<AtomicBool>,
}

fn start_hanging_provider() -> StubProvider {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let closed2 = closed.clone();
    std::thread::spawn(move || {
        // VR-4 probes POST /v1/embeddings on this origin after ready. Answer
        // that and keep accepting until the module's completion, which is the
        // connection this test hangs.
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&buf[..n]);
            let line = head.lines().next().unwrap_or("");
            if line.contains("GET /v1/models") {
                let body = r#"{"data":[{"id":"probe-model"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                continue;
            }
            if line.contains("GET /health") {
                let version = agent24_idoris::IdorisLock::embedded()
                    .tested_contract_version
                    .as_str();
                let body = format!(
                    r#"{{"service":"idoris","version":"0.5.0-fixture","contract_version":"{version}","instance_id":"shutdown","dev_no_key_enabled":false}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                continue;
            }
            if line.contains("/v1/embeddings") {
                let body = br#"{"error":{"message":"no embeddings","type":"not_found"}}"#;
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(body);
                continue;
            }
            let _ = tx.send(());
            let _ = stream.set_read_timeout(None);
            // Never write a response — just keep reading so a later close (the
            // peer's FIN) is observable as `Ok(0)`.
            let mut trailing = [0u8; 16];
            loop {
                match stream.read(&mut trailing) {
                    Ok(0) | Err(_) => {
                        closed2.store(true, Ordering::SeqCst);
                        return;
                    }
                    Ok(_) => {}
                }
            }
        }
    });
    StubProvider {
        port,
        saw_request: rx,
        closed,
    }
}

/// Real end-to-end coverage of "a `models`-granted module's in-flight call
/// does not wedge a real shutdown" — see the module doc comment above for
/// why this is NOT the authoritative test for H1's specific mutations.
///
/// Named with the `model_shutdown_wiring` prefix (review, H2) so the
/// judgement's own command, `cargo test -p agent24d model_shutdown_wiring`,
/// actually finds this file's test — before this rename, that filter only
/// matched two unrelated `model_callback.rs` unit tests and silently ran
/// zero tests from this file (`-- --list` showed 0 here).
#[test]
fn model_shutdown_wiring_lands_the_cancelled_call_in_the_store() {
    let home = tmp_home();
    install(home.path());
    kernel_consent_fixture::allow_kernel(home.path(), "probe", &["models"]);
    let provider = start_hanging_provider();
    let mut d = start(home.path(), provider.port);
    assert_probe_cold(d.port, &d.token);
    // The module calls `_a24/model/complete` from its own startup, after
    // handshake. A real request on its namespace is what starts it; the
    // accept thread closes that connection without a status line.
    wake_probe(d.port, &d.token);

    provider
        .saw_request
        .recv_timeout(Duration::from_secs(30))
        .expect(
            "the module's _a24/model/complete call never reached the provider \
         (the module may not have mounted/handshaken)",
        );

    // Now that the provider has the bytes, the module's pid file must exist
    // (it is written before the handshake even starts) — record it so a
    // failing assertion below still cleans the process up.
    let pid: i32 = std::fs::read_to_string(home.path().join(".agent24/os/probe/pid"))
        .unwrap()
        .parse()
        .unwrap();
    d.run.module = Some(pid);

    // The production path: `agent24 daemon stop` posts here too.
    let (status, _) = call(d.port, &d.token, "POST", "/api/v1/shutdown", "");
    assert_eq!(status, 202);

    let by = Instant::now() + Duration::from_secs(10);
    while !provider.closed.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < by,
            "the provider never observed the connection close — the in-flight \
             model call outlived the daemon's shutdown"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // The module's own record of what its call got back — "cancelled" OR
    // the connection closing are both correct (design §3.3: the revoke and
    // the cut-off race, and in practice the module's own idle drain usually
    // wins that race — see the module doc comment above). When the module is
    // torn down before it ever writes `result.json`, its process being
    // confirmed gone IS the "connection closed" outcome (its end of the
    // socket died with the process) — not a thing to keep waiting for.
    let result_path = home.path().join(".agent24/os/probe/result.json");
    loop {
        if let Ok(bytes) = std::fs::read(&result_path)
            && let Ok(result) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            let connection_closed = result
                .get("connection_closed")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let cancelled = result["error"]["data"]["kind"].as_str() == Some("cancelled");
            assert!(
                connection_closed || cancelled,
                "the module must see either `cancelled` or its connection close: {result}"
            );
            break;
        }
        if !alive(pid) {
            break;
        }
        assert!(
            Instant::now() < by,
            "the module neither recorded a result nor exited"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let exited = loop {
        if let Some(status) = d.run.daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < by,
            "the daemon did not exit within its bound — an in-flight model \
             call must not be able to wedge shutdown"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exited.success(), "{exited:?}");

    // ME4-4.2.3b (design §6.3/v3.1 M-2, J19's full daemon-level judgement):
    // the cut-off's cancellation is not just an HTTP-visible/socket-visible
    // event — it must have LANDED in the store before the process exited.
    // `stop_usage_writer` in `serve`'s shutdown sequence is exactly what
    // makes this true; mutating it to return immediately (not awaiting the
    // writer) is covered at the unit level by
    // `usage_recorder::tests::waiting_for_the_writer_is_what_lands_the_record`,
    // and this is the end-to-end proof that the real wiring does the same.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = home.path().join(".agent24/agent24.db");
        let store = agent24_store::Store::open(&db)
            .await
            .unwrap_or_else(|e| panic!("reopening {}: {e}", db.display()));
        let totals = store
            .module_model_usage_totals("probe")
            .await
            .expect("reading probe's usage totals");
        let none = totals
            .iter()
            .find(|r| r.served_by == "none")
            .unwrap_or_else(|| {
                panic!("no 'none' row for probe — got {totals:?}; the cancelled call never landed")
            });
        assert_eq!(
            none.calls_cancelled, 1,
            "the module's one cancelled call must be recorded exactly once, \
             surviving daemon exit and reopen — got {totals:?}"
        );
    });
}
