//! K1-6a-G §2.1, through the real binary: a module tool's card is made from
//! what `serve` assembled for it, and carries the identity of the package
//! that would run. Opening the card starts a registered module on this
//! protocol. One that exits immediately (`idle`) still has no identity.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/signature_command.rs"]
mod signature_command;
use std::process::Command;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// A package module that shakes hands with its own manifest's digest and
/// stays up until the callback connection ends.
const MODULE: &str = r#"import hashlib, json, os, socket
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": "noted",
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
while f.readline():
    pass
"#;

fn install(home: &Path) {
    let dir = home.join(".agent24/packages/noted");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("domain-os.yml"),
        "name: noted\nversion: \"0.1.0\"\nroute_namespace: /api/v1/noted\n\
         event_module: noted\ndata_dir: ~/.agent24/os/noted/\n\
         kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
         min_daemon_protocol: 4\n\
         spawn:\n  command: bin/launch\n\
         tools:\n  - operation: list-notes\n    description: lists notes\n    \
         input_schema: {type: object, properties: {}}\n    risk: read\n    \
         output_privacy: local_only\n    resource_kinds: [note]\n    \
         timeout_ms: 5000\n    inline_wait_ms: 1000\n\
         \x20 - operation: get-note\n    description: reads a note\n    \
         input_schema: {type: object, properties: {}}\n    risk: read\n    \
         output_privacy: local_only\n    resource_kinds: [note]\n    \
         timeout_ms: 5000\n    inline_wait_ms: 1000\n",
    )
    .unwrap();
    std::fs::write(dir.join("mod.py"), MODULE).unwrap();
    agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
    // On the grants protocol but never running: no identity, so no card.
    // Exit 1, the same status `false` used to return.
    seal_idle(home, "idle", true);
    // A tool module on an older protocol (§2.6): never a card.
    seal_idle(home, "plain", false);
}

fn seal_idle(home: &Path, name: &str, grants_protocol: bool) {
    let dir = home.join(".agent24/packages").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let protocol = if grants_protocol {
        "min_daemon_protocol: 4\n"
    } else {
        ""
    };
    std::fs::write(
        dir.join("domain-os.yml"),
        format!(
            "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
             {protocol}\
             spawn:\n  command: bin/mod\n\
             tools:\n  - operation: list-notes\n    description: lists notes\n    \
             input_schema: {{type: object, properties: {{}}}}\n    risk: read\n    \
             output_privacy: local_only\n    timeout_ms: 5000\n    inline_wait_ms: 1000\n"
        ),
    )
    .unwrap();
    agent24_os_packages::test_support::seal_exit_stub(&dir, "bin/mod").unwrap();
}

struct Daemon {
    child: Child,
    port: u16,
    token: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Command {
    let mut command = signature_command::clear_command(env!("CARGO_BIN_EXE_agent24d"));
    command
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .envs(env.iter().copied())
        .args(["serve", "--port", "0", "--auth-mode", "legacy-single-token"])
        .args(args);
    command
}

fn start(home: &Path) -> Daemon {
    start_with(home, &[], &[])
}

fn start_with(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Daemon {
    let mut child = daemon(home, env, args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let mut daemon = Daemon {
        child,
        port: 0,
        token: String::new(),
    };
    let ready = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no ready line within 30s");
    let ready: serde_json::Value = serde_json::from_str(&ready).expect("the ready line");
    daemon.port = u16::try_from(ready["port"].as_u64().unwrap()).unwrap();
    daemon.token = ready["token"].as_str().unwrap().to_owned();
    daemon
}

fn get(d: &Daemon, path: &str) -> (u16, serde_json::Value) {
    send(d, "GET", path, "")
}

fn send(d: &Daemon, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    // The first card read starts the module and stays on this socket until
    // it is running, so this has to cover that start, not just a fast 409.
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1:{}\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        d.port,
        d.token,
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (status, serde_json::from_str(body).unwrap_or_default())
}

const CARD: &str = "/api/v1/module-consents/modules/noted/tools/list-notes/card";
const DECIDE: &str = "/api/v1/module-consents/modules/noted/tools/list-notes";

/// The card of a registered module. The first read starts it; until that
/// package has an identity the answer is 409.
fn running_card(d: &Daemon) -> serde_json::Value {
    let by = Instant::now() + Duration::from_secs(30);
    loop {
        let (status, body) = get(d, CARD);
        if status == 200 {
            return body;
        }
        assert_eq!(status, 409, "{body}");
        assert!(Instant::now() < by, "the module never ran: {body}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_card_carries_the_running_package_identity() {
    let home = tempfile::tempdir().unwrap();
    install(home.path());
    let d = start(home.path());
    let card = running_card(&d);
    let package = home.path().join(".agent24/packages/noted");
    assert_eq!(
        card["artifact"],
        agent24_os_proto::artifact::identity(&package).unwrap()
    );
    assert_eq!(card["module_version"], "0.1.0");
    assert_eq!(card["resource_kinds"], serde_json::json!(["note"]));
    assert_eq!(card["host_risk"], "high");
    assert!(card["fingerprint"].as_str().is_some_and(|f| !f.is_empty()));
    let (status, _) = get(&d, "/api/v1/module-consents/modules/noted/tools/other/card");
    assert_eq!(status, 404);
    let (status, body) = get(
        &d,
        "/api/v1/module-consents/modules/plain/tools/list-notes/card",
    );
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &serde_json::json!("protocol_too_old"))
    );
    let (status, body) = get(
        &d,
        "/api/v1/module-consents/modules/idle/tools/list-notes/card",
    );
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &serde_json::json!("no_package_identity"))
    );
}

/// K1-6a-G §2.1 through the real binary: with the host switch on, a
/// decision made on the card is written, and one on a card that is no
/// longer current is not.
#[test]
fn a_decision_on_the_running_card_is_written() {
    let home = tempfile::tempdir().unwrap();
    install(home.path());
    let d = start_with(home.path(), &[("A24_MODULE_TOOL_GRANTS", "1")], &[]);
    let card = running_card(&d);
    let decision = |fingerprint: &serde_json::Value| {
        serde_json::json!({
            "decision": "granted",
            "fingerprint": fingerprint,
            "module_version": card["module_version"],
            "artifact": card["artifact"],
            "resources": ["note:n1"],
            "expires_at": (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339(),
        })
        .to_string()
    };
    // A field the request does not define is refused, not ignored.
    let mut extra: serde_json::Value =
        serde_json::from_str(&decision(&card["fingerprint"])).unwrap();
    extra["scope"] = "everything".into();
    let (status, body) = send(&d, "POST", DECIDE, &extra.to_string());
    assert_eq!(
        (status, &body["error"]["code"]),
        (422, &"invalid_request".into())
    );
    let (status, body) = send(&d, "POST", DECIDE, &decision(&"sha256:other".into()));
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &"card_changed".into())
    );
    let (_, list) = get(&d, "/api/v1/module-consents");
    assert_eq!(list["authorizations"], serde_json::json!([]));
    let (status, body) = send(&d, "POST", DECIDE, &decision(&card["fingerprint"]));
    assert_eq!(
        (status, &body["status"]),
        (200, &"granted".into()),
        "{body}"
    );
    let (_, list) = get(&d, "/api/v1/module-consents");
    let written = &list["authorizations"][0];
    assert_eq!(written["status"], "granted", "{list}");
    let expires_at = chrono::DateTime::parse_from_rfc3339(written["expires_at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&chrono::Utc);
    let from_now = expires_at - chrono::Utc::now();
    assert!(
        from_now > chrono::Duration::days(6) && from_now <= chrono::Duration::days(7),
        "{written}"
    );
}

/// A1 (Loop 4) through the real binary: several tools of one module granted
/// in one request (one confirmation in service mode). Every tool is checked
/// before any is written; one that is not current, not of this module, or
/// named twice refuses the whole batch.
#[test]
fn several_tools_of_one_module_are_granted_at_once_or_not_at_all() {
    let home = tempfile::tempdir().unwrap();
    install(home.path());
    let d = start_with(home.path(), &[("A24_MODULE_TOOL_GRANTS", "1")], &[]);
    let card = running_card(&d);
    let (status, other) = get(
        &d,
        "/api/v1/module-consents/modules/noted/tools/get-note/card",
    );
    assert_eq!(status, 200, "{other}");
    const BATCH: &str = "/api/v1/module-consents/modules/noted/tools";
    let one = |tool: &str, c: &serde_json::Value| {
        serde_json::json!({ "tool": tool, "fingerprint": c["fingerprint"],
                            "module_version": c["module_version"], "artifact": c["artifact"] })
    };
    let batch = |tools: Vec<serde_json::Value>| {
        serde_json::json!({
            "tools": tools,
            "resources": ["note:n1"],
            "expires_at": (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339(),
        })
        .to_string()
    };
    let mut stale = one("get-note", &other);
    stale["fingerprint"] = "sha256:other".into();
    for (tools, code) in [
        (vec![one("list-notes", &card), stale], (409, "card_changed")),
        (
            vec![one("list-notes", &card), one("nope", &card)],
            (404, "not_found"),
        ),
        (
            vec![one("list-notes", &card), one("list-notes", &card)],
            (422, "invalid_decision"),
        ),
        (vec![], (422, "invalid_decision")),
    ] {
        let (status, body) = send(&d, "POST", BATCH, &batch(tools));
        assert_eq!(
            (status, body["error"]["code"].as_str().unwrap_or("")),
            code,
            "{body}"
        );
    }
    // Another module's tools are not reached through this module's path.
    let (status, _) = send(
        &d,
        "POST",
        "/api/v1/module-consents/modules/idle/tools",
        &batch(vec![one("list-notes", &card)]),
    );
    // idle's own list-notes: no note resources, no running identity either.
    assert!((400..500).contains(&status), "{status}");
    let (_, list) = get(&d, "/api/v1/module-consents");
    assert_eq!(
        list["authorizations"],
        serde_json::json!([]),
        "nothing written"
    );
    let (status, body) = send(
        &d,
        "POST",
        BATCH,
        &batch(vec![one("list-notes", &card), one("get-note", &other)]),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["authorizations"].as_array().unwrap().len(), 2);
    let (_, list) = get(&d, "/api/v1/module-consents");
    let mut tools: Vec<&str> = list["authorizations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["status"] == "granted" && a["module"] == "noted")
        .map(|a| a["tool"].as_str().unwrap())
        .collect();
    tools.sort_unstable();
    assert_eq!(tools, ["get-note", "list-notes"], "{list}");
}

/// F6: an ephemeral daemon, whose store does not outlive it, takes no
/// decision even with the switch on.
#[test]
fn an_ephemeral_daemon_takes_no_decision() {
    let home = tempfile::tempdir().unwrap();
    let d = start_with(
        home.path(),
        &[("A24_MODULE_TOOL_GRANTS", "1")],
        &["--ephemeral"],
    );
    let (status, body) = send(&d, "POST", DECIDE, "{}");
    assert_eq!(
        (status, &body["error"]["code"]),
        (403, &"grants_closed".into())
    );
}

/// Criterion 14: a host bound past 90 days stops the start.
#[test]
fn a_bound_past_ninety_days_stops_the_start() {
    let home = tempfile::tempdir().unwrap();
    let mut child = daemon(home.path(), &[("A24_MODULE_GRANT_MAX_DAYS", "91")], &[])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A daemon that took the bound would serve until killed: wait for its
    // exit only so long, not for ever.
    let by = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > by {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the daemon started with a 91-day bound");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    // SPEC-002 §4: no ready line, and one `failed` line in its place that
    // names the variable, for a launcher that does not keep stderr.
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    let failed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(failed["type"], "failed", "{failed}");
    assert_eq!(failed["code"], "start_failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.starts_with("A24_MODULE_GRANT_MAX_DAYS"), "{error}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("A24_MODULE_GRANT_MAX_DAYS"), "{stderr}");
}

#[cfg(target_os = "macos")]
#[test]
fn discovery_signature_opt_in_is_explicit_in_the_real_daemon() {
    let home = tempfile::tempdir().unwrap();
    install(home.path());
    let refused = start_with(
        home.path(),
        &[("A24_TEST_ACCEPT_ADHOC_SIGNATURES", "0")],
        &[],
    );
    let (status, body) = get(&refused, CARD);
    assert_ne!(status, 200, "{body}");
    // Refused at discovery: the package is not mounted at all. (The typed
    // refusal reason on /api/v1/components arrives with S1-9 PR-3c.)
    let (_, modules) = get(&refused, "/api/v1/os");
    // PR-3c lists an integrity refusal on /os instead of omitting the row.
    // The detail is the reason code plus the public message; both are
    // `signature_rejected` for an ad-hoc fixture when the opt-in is off.
    let rows = modules["modules"].as_array().expect("modules");
    assert_eq!(rows.len(), 3, "{modules}");
    for row in rows {
        assert_eq!(row["state"], "refused", "{row}");
        let detail = row["detail"].as_str().unwrap_or("");
        assert!(detail.starts_with("signature_rejected"), "{detail}");
        assert!(!detail.contains("codesign"), "{detail}");
    }
    drop(refused);
    let accepted = start(home.path());
    running_card(&accepted);
}
