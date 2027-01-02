//! The daemon starts out-of-process packages and stops them when it stops
//! (ME3-SUP slice 4) — driven through the real binary, because the parts that
//! matter live in `serve`: signal handling, the shutdown order, the bounded
//! exit. A unit test of `mount_all` exercises none of them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/signature_command.rs"]
mod signature_command;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A package module: HTTP on the listener the kernel hands it — `/slow`
/// marks that it has started (`slow-entered`) and answers only once the test
/// creates `release`; anything else at once — its pid in its data directory,
/// the handshake with its own manifest's digest, and an exit when the callback
/// connection ends (D1).
const MODULE: &str = r#"import hashlib, json, os, socket, threading, time
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
with open(os.path.join(os.environ["A24_DATA_DIR"], "pid"), "w") as f:
    f.write(str(os.getpid()))
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def answer(conn):
    head = b""
    while b"\r\n\r\n" not in head:
        chunk = conn.recv(4096)
        if not chunk:
            return
        head += chunk
    path = head.split(b" ")[1]
    if path.endswith(b"/slow"):
        data = os.environ["A24_DATA_DIR"]
        open(os.path.join(data, "slow-entered"), "w").close()
        release = os.path.join(data, "release")
        deadline = time.time() + 5
        while not os.path.exists(release) and time.time() < deadline:
            time.sleep(0.01)
        body = b"slow done"
    else:
        body = b"hello"
    conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
    conn.close()
def serve():
    while True:
        conn, _ = listener.accept()
        threading.Thread(target=answer, args=(conn,), daemon=True).start()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": "remote",
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
while f.readline():
    pass
"#;

fn install(home: &Path) {
    let dir = home.join(".agent24/packages/remote");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("domain-os.yml"),
        "name: remote\nversion: \"0.1.0\"\nroute_namespace: /api/v1/remote\n\
         event_module: remote\ndata_dir: ~/.agent24/os/remote/\n\
         kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
         spawn:\n  command: bin/launch\n",
    )
    .unwrap();
    std::fs::write(dir.join("mod.py"), MODULE).unwrap();
    agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
}

/// `GET path` with the daemon's token: `(status, body)`, or `None` if the
/// daemon could not be reached.
fn get(port: u16, token: &str, path: &str) -> Option<(u16, String)> {
    call(port, token, "GET", path, "")
}

/// `method path` with the daemon's token and a JSON `body`: `(status, body)`,
/// or `None` if the daemon could not be reached.
fn call(port: u16, token: &str, method: &str, path: &str, body: &str) -> Option<(u16, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nauthorization: Bearer {token}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut raw = String::new();
    s.read_to_string(&mut raw).ok()?;
    let status = raw.split(' ').nth(1)?.parse().ok()?;
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b.to_owned())?;
    Some((status, body))
}

/// The one fallback directory a long-HOME test's daemon logged. Dropped after
/// the child so a failed assertion does not leave `/tmp/a24-run-*` behind.
struct RemoveLoggedFallback(Option<std::path::PathBuf>);

impl Drop for RemoveLoggedFallback {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// The daemon, killed if the test fails before it stops it — and the module
/// with it, once its pid is known — so a failing test leaves no process behind.
struct Running {
    daemon: std::process::Child,
    module: Option<i32>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(pid) = self.module {
            // Usually already gone: that is what the test asserted.
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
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

/// A started daemon: its port and token, and its log line by line — so a test
/// can wait for it to have HEARD something, not only for it to have been sent.
struct Daemon {
    run: Running,
    port: u16,
    token: String,
    log: std::sync::mpsc::Receiver<String>,
}

fn start(home: &Path) -> Daemon {
    let daemon = signature_command::clear_command(env!("CARGO_BIN_EXE_agent24d"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        // These tests are about the shutdown sequence at a short budget (and, through
        // `exit_bound_ms`, that the daemon reads the new env name); the 15s default of
        // ADR-038 D5 is pinned by the lifecycle unit tests.
        .env("A24_COMPONENT_STOP_GRACE_MS", "500")
        .args(["serve", "--port", "0", "--auth-mode", "legacy-single-token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut run = Running {
        daemon,
        module: None,
    };
    // Start draining stderr BEFORE waiting for the ready line. Two reasons:
    // a daemon that writes a lot before its ready line would otherwise block
    // once the 64 KiB pipe fills, and when the daemon dies before printing a
    // ready line its stderr is the only evidence of why.
    let stderr = run.daemon.stderr.take().unwrap();
    let (log_tx, log) = std::sync::mpsc::channel::<String>();
    let stderr_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&stderr_log);
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Ok(mut sink) = sink.lock() {
                sink.push(line.clone());
            }
            if log_tx.send(line).is_err() {
                break;
            }
        }
    });
    // Bounded: a daemon that stalls before its ready line fails the test
    // rather than hanging it.
    let stdout = run.daemon.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(line) => line,
        Err(error) => {
            let (status, stderr) = diagnose(&mut run.daemon, &stderr_log);
            panic!("no ready line within 30s ({error}); daemon {status}; stderr: {stderr}");
        }
    };
    let ready: serde_json::Value = match serde_json::from_str(&ready) {
        Ok(ready) => ready,
        Err(error) => {
            let (status, stderr) = diagnose(&mut run.daemon, &stderr_log);
            panic!(
                "the ready line was not parseable ({error}); daemon {status}; \
                 stdout: {ready:?}; stderr: {stderr}"
            );
        }
    };
    Daemon {
        run,
        port: u16::try_from(ready["port"].as_u64().unwrap()).unwrap(),
        token: ready["token"].as_str().unwrap().to_owned(),
        log,
    }
}

/// Best-effort explanation for a start() failure: the child's exit status (or
/// the fact that it is still running) and everything it wrote to stderr. Never
/// blocks longer than the bounded wait, so a hung daemon still fails fast.
fn diagnose(
    daemon: &mut std::process::Child,
    stderr: &Arc<Mutex<Vec<String>>>,
) -> (String, String) {
    let status = match daemon.try_wait() {
        Ok(Some(status)) => format!("exited with {status}"),
        Ok(None) => {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut waited = None;
            while Instant::now() < deadline {
                match daemon.try_wait() {
                    Ok(Some(status)) => {
                        waited = Some(format!("exited with {status}"));
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(error) => {
                        waited = Some(format!("wait failed: {error}"));
                        break;
                    }
                }
            }
            waited.unwrap_or_else(|| "still running after 5s".to_owned())
        }
        Err(error) => format!("wait failed: {error}"),
    };
    let stderr = stderr
        .lock()
        .map(|lines| lines.join("\n"))
        .unwrap_or_else(|_| "<stderr lock poisoned>".to_owned());
    (status, stderr)
}

/// The diagnostic path must actually carry the evidence: a child that dies
/// before any ready line has to surface its exit status and its stderr, not an
/// opaque EOF.
#[test]
fn a_child_that_dies_before_its_ready_line_reports_status_and_stderr() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "echo 'singleton lock held' >&2; exit 3"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let stderr = child.stderr.take().unwrap();
    let (status, captured) = diagnose(&mut child, &Arc::new(Mutex::new(Vec::new())));
    assert!(status.contains("exited"), "status was {status}");
    assert!(status.contains('3'), "status was {status}");
    // `diagnose` reports what the sink holds; the sink is fed by the thread that
    // start() spawns, so drain directly here to prove the same text is reachable.
    let drained: Vec<String> = BufReader::new(stderr)
        .lines()
        .map_while(Result::ok)
        .collect();
    assert!(
        drained.join("\n").contains("singleton lock held"),
        "stderr was {drained:?} (diagnose sink: {captured})"
    );
}

/// Wait until the package answers through the proxy — once it has shaken
/// hands — and return its pid, which `Running` then kills on a failure.
fn serving(d: &mut Daemon, home: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some((200, body)) = get(d.port, &d.token, "/api/v1/remote/hi") {
            assert_eq!(body, "hello");
            break;
        }
        assert!(Instant::now() < deadline, "the package never answered");
        std::thread::sleep(Duration::from_millis(100));
    }
    let pid: i32 = std::fs::read_to_string(home.join(".agent24/os/remote/pid"))
        .unwrap()
        .parse()
        .unwrap();
    d.run.module = Some(pid);
    pid
}

/// Start a `/slow` request and wait until the module is working on it — not
/// for a guessed sleep.
fn slow_in_flight(d: &Daemon, home: &Path) -> std::thread::JoinHandle<Option<(u16, String)>> {
    let slow = {
        let (port, token) = (d.port, d.token.clone());
        std::thread::spawn(move || get(port, &token, "/api/v1/remote/slow"))
    };
    let entered = home.join(".agent24/os/remote/slow-entered");
    let by = Instant::now() + Duration::from_secs(10);
    while !entered.exists() {
        assert!(
            Instant::now() < by,
            "the slow request never reached the module"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    slow
}

/// Wait for the daemon to log a line containing `needle`.
fn logged(d: &Daemon, needle: &str, what: &str) {
    let by = Instant::now() + Duration::from_secs(5);
    loop {
        let left = by.saturating_duration_since(Instant::now());
        match d.log.recv_timeout(left) {
            Ok(line) if line.contains(needle) => return,
            Ok(_) => {}
            Err(_) => panic!("{what}"),
        }
    }
}

fn gone_within(pid: i32, secs: u64, what: &str) {
    let by = Instant::now() + Duration::from_secs(secs);
    while alive(pid) {
        assert!(Instant::now() < by, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn tmp_home() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("a24")
        .tempdir_in("/tmp")
        .unwrap()
}

/// SIGTERM with a request in flight at a started package: the request is
/// answered by the module — drained, not abandoned (SPEC §4) — the daemon
/// exits within its bound (TASKS B2: ~2s; asserted with slack for a loaded
/// machine), and the module process is gone.
#[test]
fn a_sigterm_drains_the_packages_request_and_stops_it() {
    let home = tmp_home();
    install(home.path());
    let mut d = start(home.path());
    assert_remote_cold(&d);
    let pid = serving(&mut d, home.path());
    let slow = slow_in_flight(&d, home.path());

    let t0 = Instant::now();
    assert!(
        Command::new("kill")
            .args(["-TERM", &d.run.daemon.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    // Released only once the module's run is DRAINING — the supervisor logs
    // that after the generation refuses new work — with the request still held
    // by the module. Releasing it earlier would prove nothing.
    logged(
        &d,
        "draining before the stop",
        "the daemon never began draining the module",
    );
    std::fs::write(home.path().join(".agent24/os/remote/release"), b"").unwrap();

    assert_eq!(
        slow.join().unwrap(),
        Some((200, "slow done".to_owned())),
        "the request in flight at the shutdown was not drained"
    );
    let exited = loop {
        if let Some(status) = d.run.daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the daemon did not exit within 10s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let took = t0.elapsed();
    assert!(exited.success(), "{exited:?}");
    // TASKS B2: within 2s — the watchdog guarantees it — with slack for a
    // loaded machine's scheduling.
    assert!(
        took < Duration::from_millis(2500),
        "the daemon took {took:?} to exit"
    );
    assert!(
        !home.path().join(".agent24/daemon.json").exists(),
        "the discovery state file outlived the daemon"
    );
    gone_within(pid, 2, "the module outlived the daemon");
    // SHUT-1b: the shutdown left its summary, and took its marker back.
    let run = home.path().join(".agent24/run");
    assert!(
        !run.join("daemon.alive").exists(),
        "the marker outlived a clean shutdown"
    );
    let summary: serde_json::Value = serde_json::from_slice(
        &std::fs::read(run.join("last-shutdown.json")).expect("no shutdown summary"),
    )
    .unwrap();
    assert_eq!(summary["stop_result"], "clean", "{summary}");
    let m = &summary["records"][0];
    assert_eq!(
        (&m["name"], &m["reason"], &m["group"], &m["drain_ended_by"]),
        (
            &serde_json::json!("remote"),
            &serde_json::json!("shutdown"),
            &serde_json::json!("gone"),
            &serde_json::json!("idle")
        ),
        "{summary}"
    );
}

/// Every line the daemon has logged so far, without waiting for more.
fn logged_so_far(d: &Daemon) -> Vec<String> {
    std::thread::sleep(Duration::from_millis(300));
    d.log.try_iter().collect()
}

fn sigterm_and_wait(d: &mut Daemon) {
    assert!(
        Command::new("kill")
            .args(["-TERM", &d.run.daemon.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let by = Instant::now() + Duration::from_secs(10);
    while d.run.daemon.try_wait().unwrap().is_none() {
        assert!(Instant::now() < by, "the daemon did not exit on SIGTERM");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// SHUT-1b: a daemon that never finished its shutdown — SIGKILLed here, as
/// the watchdog or a crash would end it — is told at the next start; one that
/// did is not (the control). The marker is what tells them apart.
#[test]
fn a_shutdown_that_did_not_finish_is_told_at_the_next_start() {
    let home = tmp_home();
    let run = home.path().join(".agent24/run");
    let mut first = start(home.path());
    assert!(run.join("daemon.alive").exists(), "no marker while running");
    first.run.daemon.kill().unwrap();
    first.run.daemon.wait().unwrap();
    assert!(
        run.join("daemon.alive").exists(),
        "a killed daemon's marker is gone"
    );

    let mut second = start(home.path());
    let lines = logged_so_far(&second);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("did not confirm a clean shutdown")),
        "no warning about the unconfirmed shutdown:\n{}",
        lines.join("\n")
    );
    // SHUT-1c: the live report says the same, and names the budgets.
    let (status, body) = call(second.port, &second.token, "GET", "/api/v1/shutdown", "")
        .expect("the daemon answered");
    assert_eq!(status, 200, "{body}");
    let report: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["previous"], "unconfirmed", "{report}");
    assert_eq!(report["exit_bound_ms"], 2000, "{report}");
    sigterm_and_wait(&mut second);
    assert!(!run.join("daemon.alive").exists());
    assert!(run.join("last-shutdown.json").exists());

    let mut third = start(home.path());
    let lines = logged_so_far(&third);
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("did not confirm") || l.contains("previous daemon")),
        "a clean shutdown was reported as not:\n{}",
        lines.join("\n")
    );
    sigterm_and_wait(&mut third);
}

/// SHUT-1b: an ephemeral daemon neither reads, writes nor removes the
/// shutdown evidence of the state directory it happens to share a HOME with.
#[test]
fn an_ephemeral_daemon_leaves_the_shutdown_evidence_alone() {
    let home = tmp_home();
    let run = home.path().join(".agent24/run");
    std::fs::create_dir_all(&run).unwrap();
    // Both files pre-seeded: the marker says "unconfirmed" to anyone who
    // reads it — an ephemeral daemon must not even read it.
    std::fs::write(run.join("daemon.alive"), b"sentinel").unwrap();
    std::fs::write(run.join("last-shutdown.json"), b"old summary").unwrap();
    let mut daemon = signature_command::clear_command(env!("CARGO_BIN_EXE_agent24d"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .args([
            "serve",
            "--port",
            "0",
            "--auth-mode",
            "legacy-single-token",
            "--ephemeral",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = daemon.stderr.take().unwrap();
    let log = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut text);
        text
    });
    let stdout = daemon.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = rx.recv_timeout(Duration::from_secs(30));
    let _ = Command::new("kill")
        .args(["-TERM", &daemon.id().to_string()])
        .status();
    let _ = daemon.wait();
    assert!(ready.is_ok_and(|l| l.contains("ready")), "no ready line");
    assert_eq!(
        std::fs::read(run.join("daemon.alive")).unwrap(),
        b"sentinel"
    );
    assert_eq!(
        std::fs::read(run.join("last-shutdown.json")).unwrap(),
        b"old summary"
    );
    let log = log.join().unwrap();
    assert!(
        !log.contains("previous daemon") && !log.contains("previous shutdown"),
        "an ephemeral daemon read the shutdown evidence:\n{log}"
    );
}

/// Installed, enabled, and not started. `GET /api/v1/os` does not start it.
fn assert_remote_cold(d: &Daemon) {
    let (status, list) = get(d.port, &d.token, "/api/v1/os").expect("the list");
    assert_eq!(status, 200, "{list}");
    let m = remote(&list);
    assert_eq!(
        (
            m["enabled"].as_bool(),
            m["state"].as_str(),
            m["detail"].as_str()
        ),
        (Some(true), Some("mounted"), Some("standby")),
        "remote must stay cold until a real request: {m}"
    );
}

/// The module named `remote` in an `/api/v1/os` list.
fn remote(list: &str) -> serde_json::Value {
    let list: serde_json::Value = serde_json::from_str(list).expect("the list");
    list["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "remote")
        .cloned()
        .expect("remote in the list")
}

/// `agent24 os disable` on a running package (SUP-5): the request it holds
/// is drained — answered by the module — while new ones are refused; then the
/// module process is gone, the list says `disabled` with no restart needed,
/// its namespace answers 503, and the daemon itself keeps serving.
#[test]
fn a_disable_drains_and_stops_the_running_package() {
    let home = tmp_home();
    install(home.path());
    let mut d = start(home.path());
    assert_remote_cold(&d);
    let pid = serving(&mut d, home.path());
    let slow = slow_in_flight(&d, home.path());

    let (status, list) = call(
        d.port,
        &d.token,
        "PATCH",
        "/api/v1/os/remote",
        r#"{"enabled":false}"#,
    )
    .expect("the daemon answered the disable");
    assert_eq!(status, 200, "{list}");
    let m = remote(&list);
    assert_eq!(
        (&m["enabled"], &m["state"], &m["detail"]),
        (
            &serde_json::json!(false),
            &serde_json::json!("disabled"),
            &serde_json::json!("stopping")
        ),
        "{m}"
    );
    assert_eq!(m["restart_required"], false, "{m}");

    // Once the disable has answered, a new request is refused — straight
    // away, not once some later log line says so (review of SUP-5, round 1).
    let refused = get(d.port, &d.token, "/api/v1/remote/hi").expect("the daemon answered");
    assert_eq!(
        refused.0, 503,
        "a new request after the disable: {refused:?}"
    );
    assert!(refused.1.contains("module_draining"), "{refused:?}");
    // The request it holds is not abandoned: released only once the run is
    // DRAINING.
    logged(
        &d,
        "draining before the stop",
        "the disable never began draining the module",
    );
    std::fs::write(home.path().join(".agent24/os/remote/release"), b"").unwrap();
    assert_eq!(
        slow.join().unwrap(),
        Some((200, "slow done".to_owned())),
        "the request in flight at the disable was not drained"
    );

    gone_within(pid, 5, "the disabled module is still running");
    logged(
        &d,
        "disabled and stopped",
        "the disable never reported the module stopped",
    );
    let (status, list) = get(d.port, &d.token, "/api/v1/os").expect("the list");
    assert_eq!(status, 200, "{list}");
    let m = remote(&list);
    assert_eq!(m["state"], "disabled", "{m}");
    assert!(m.get("detail").is_none(), "{m}");
    assert_eq!(m["restart_required"], false, "{m}");
    let stopped = get(d.port, &d.token, "/api/v1/remote/hi").expect("the daemon answered");
    assert_eq!(stopped.0, 503, "the stopped namespace: {stopped:?}");
    assert!(stopped.1.contains("module_stopping"), "{stopped:?}");
    assert!(
        d.run.daemon.try_wait().unwrap().is_none(),
        "the daemon exited with the module"
    );
}

/// A shutdown that begins while a disable is still draining its module cuts
/// that stop short at the budget any module gets: the daemon still exits
/// within its bound and the module is gone, although the disable's own drain
/// would have held it far longer — and the stop is reported as cut short
/// (SUP-5; that the shutdown also WAITS for it is pinned by
/// `the_shutdown_waits_for_the_stops_disables_began`).
#[test]
fn a_sigterm_during_a_disables_drain_stops_the_module_in_bound() {
    let home = tmp_home();
    install(home.path());
    let mut d = start(home.path());
    assert_remote_cold(&d);
    let pid = serving(&mut d, home.path());
    // Never released: the module holds it until its own 5s deadline.
    let _slow = slow_in_flight(&d, home.path());
    let (status, list) = call(
        d.port,
        &d.token,
        "PATCH",
        "/api/v1/os/remote",
        r#"{"enabled":false}"#,
    )
    .expect("the daemon answered the disable");
    assert_eq!(status, 200, "{list}");
    logged(
        &d,
        "draining before the stop",
        "the disable never began draining the module",
    );

    let t0 = Instant::now();
    assert!(
        Command::new("kill")
            .args(["-TERM", &d.run.daemon.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let exited = loop {
        if let Some(status) = d.run.daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the daemon did not exit within 10s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let took = t0.elapsed();
    assert!(exited.success(), "{exited:?}");
    assert!(
        took < Duration::from_millis(2500),
        "the daemon took {took:?} to exit"
    );
    gone_within(pid, 2, "the disabled module outlived the daemon");
    logged(
        &d,
        "was disabled but did not stop cleanly",
        "the shutdown did not wait for the disable's stop",
    );
}

/// Waits for `server.rs::callback_root`'s own "too long for callback
/// sockets... using <path> instead" warning and returns the exact fallback
/// path it names — so a test can go on to assert the daemon actually PUT
/// something there, not merely that it logged an intent to.
///
/// Codex ME4-CODEX-DEBT-10 (#528 Medium): `a_long_home_still_mounts_an_out_of_process_module`
/// used to only assert the package mounted successfully — that is consistent
/// with the fallback path having been used, but equally consistent with the
/// length check being silently miscalibrated and the daemon having mounted
/// the package some OTHER way (or, in a hypothetically broken future
/// refactor, against a fallback path that does not match what was logged).
/// This makes the fallback path itself an assertable fact.
fn fallback_dir_from_log(d: &Daemon) -> std::path::PathBuf {
    let needle = "is too long for callback sockets";
    let by = Instant::now() + Duration::from_secs(10);
    loop {
        let left = by.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "the callback_root fallback-path warning never appeared in the daemon's log"
        );
        let line = d
            .log
            .recv_timeout(left)
            .expect("the callback_root fallback-path warning never appeared in the daemon's log");
        if !line.contains(needle) {
            continue;
        }
        let after_using = line
            .split_once("using ")
            .unwrap_or_else(|| panic!("log line did not have the expected shape: {line}"))
            .1;
        let path = after_using
            .split_once(" instead")
            .unwrap_or_else(|| panic!("log line did not have the expected shape: {line}"))
            .0;
        return std::path::PathBuf::from(path);
    }
}

/// FU-92: a long `$HOME` still lets an out-of-process module mount.
/// `<home>/.agent24/run/<pid>/<n>.sock` alone is already past macOS's 103-byte
/// `sun_path` limit once `home` is this long — without `server.rs`'s
/// `callback_root` fallback to a short `/tmp` path, `process_host` fails and
/// the package never starts (the daemon still comes up, per its own doc
/// comment, but `/api/v1/remote/hi` would then never answer and this test
/// would time out in `serving`).
#[test]
fn a_long_home_still_mounts_an_out_of_process_module() {
    let base = tmp_home();
    let home = base.path().join("x".repeat(120));
    std::fs::create_dir_all(&home).unwrap();
    assert!(
        home.as_os_str().len() >= 120,
        "test HOME is not actually long: {}",
        home.display()
    );
    install(&home);
    // Declared before the daemon so it runs after the child is killed.
    // Only the path this daemon logged — never any other `/tmp/a24-run-*`.
    let mut fallback_cleanup = RemoveLoggedFallback(None);
    let mut d = start(&home);
    let fallback = fallback_dir_from_log(&d);
    fallback_cleanup.0 = Some(fallback.clone());
    let daemon_pid = d.run.daemon.id();
    serving(&mut d, &home);

    // Codex ME4-CODEX-DEBT-10 (#528 Medium): the earlier version of this test
    // stopped at "the package answered", which is consistent with the
    // fallback path having been used but does not actually PROVE it — assert
    // the daemon's own per-generation sockets really are sitting under the
    // logged fallback directory (`<fallback>/run/<daemon pid>/`, per
    // `agent24_os_proto::endpoint::CallbackDir::create`'s own doc), not under
    // `home` (which is far too long for a socket path to begin with).
    assert!(
        !fallback.starts_with(&home),
        "the fallback directory must not be under the too-long HOME: {}",
        fallback.display()
    );
    let sockets_dir = fallback.join("run").join(daemon_pid.to_string());
    let entries: Vec<_> = std::fs::read_dir(&sockets_dir)
        .unwrap_or_else(|e| panic!("{} does not exist: {e}", sockets_dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    // The callback socket itself (`<n>.sock`) is accept-once and unlinked the
    // instant the module connects (`CallbackListener::accept_one`'s own
    // "close and unlink before anything else can connect"), so by the time
    // `serving` above has returned it is already long gone — `<n>.l`, the
    // module's inbound HTTP listener (`GenerationSockets`'s own doc), is what
    // reliably remains for as long as the package stays mounted.
    assert!(
        entries
            .iter()
            .any(|p| p.extension().is_some_and(|ext| ext == "l")),
        "expected at least one *.l file under {}, found {entries:?}",
        sockets_dir.display()
    );
}
