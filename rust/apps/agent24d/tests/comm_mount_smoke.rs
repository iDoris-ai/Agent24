//! The kernel stays reachable when no messaging service is installed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/signature_command.rs"]
mod signature_command;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Stdio};
use std::time::Duration;

/// Kills and reaps the wrapped `agent24d` child on drop, including when a
/// test `panic!`s/`assert!`-fails partway through — a bare `daemon.kill()`
/// placed after the assertions never runs in that case, which is exactly how
/// a previous version of this test leaked an orphaned `agent24d` that ran
/// for nearly two hours. The `$HOME` tempdir is held alongside the child so
/// it outlives the daemon using it and is cleaned up only once the daemon is
/// actually dead (field drop order: `child` first via our own `kill`/`wait`,
/// then `_home` via its own `Drop`).
struct DaemonGuard {
    child: Child,
    _home: tempfile::TempDir,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn get(port: u16, token: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// Like [`get`] but with the caller's own header lines (so a test can send a
/// foreign `Host` or a browser `Origin`).
fn raw_get(port: u16, token: &str, path: &str, headers: &[&str]) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let extra = headers.join("\r\n");
    write!(
        s,
        "GET {path} HTTP/1.1\r\n{extra}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// Spawns `agent24d serve --port 0` with a fresh `$HOME` and `env_clear`'d
/// otherwise, plus whatever `extra_env` adds on top. Returns the guard (kill
/// it by dropping it), the bound port, the bearer token, and a background
/// handle that accumulates every stderr line so a test can assert on log
/// output without racing the daemon for it.
fn spawn_daemon(
    extra_env: &[(&str, &str)],
) -> (
    DaemonGuard,
    u16,
    String,
    std::sync::Arc<std::sync::Mutex<String>>,
) {
    let home = tempfile::Builder::new()
        .prefix("a24-comm-smoke")
        .tempdir_in("/tmp")
        .unwrap();
    let mut cmd = signature_command::clear_command(env!("CARGO_BIN_EXE_agent24d"));
    cmd.env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut daemon = cmd
        .args(["serve", "--port", "0", "--auth-mode", "legacy-single-token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = daemon.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });

    let stderr = daemon.stderr.take().unwrap();
    let stderr_log = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stderr_log_writer = stderr_log.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(mut buf) = stderr_log_writer.lock() {
                buf.push_str(&line);
                buf.push('\n');
            }
        }
    });

    let ready = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no ready line within 30s");
    let ready: serde_json::Value = serde_json::from_str(&ready).expect("the ready line is json");
    let port = u16::try_from(ready["port"].as_u64().unwrap()).unwrap();
    let token = ready["token"].as_str().unwrap().to_owned();

    (
        DaemonGuard {
            child: daemon,
            _home: home,
        },
        port,
        token,
        stderr_log,
    )
}

#[test]
fn comm_routes_are_mounted_and_report_not_configured_without_a_binary() {
    let (_daemon, port, token, _stderr) = spawn_daemon(&[]);

    // The daemon itself must be healthy — comm being unconfigured must not
    // take the rest of the daemon down with it.
    let (status, _) = get(port, &token, "/api/v1/health");
    assert_eq!(status, 200, "the daemon must be healthy regardless of comm");

    let (status, body) = get(port, &token, "/api/v1/comm/identity");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("not_configured"), "{body}");

    // COMM-G1: the groupchat routes sit under the same Host/Origin guard and
    // are reachable through it (a good Host reaches the handler; a foreign
    // Host or a browser Origin is refused before it).
    let (status, body) = get(port, &token, "/api/v1/comm/groupchat");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("not_configured"), "{body}");
    let (status, body) = raw_get(
        port,
        &token,
        "/api/v1/comm/groupchat",
        &["host: evil.example:80"],
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("bad_host"), "{body}");
    let (status, body) = raw_get(
        port,
        &token,
        "/api/v1/comm/groupchat",
        &[
            &format!("host: 127.0.0.1:{port}"),
            "origin: http://evil.example",
        ],
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("forbidden_origin"), "{body}");
}
