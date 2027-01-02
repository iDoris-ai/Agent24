//! Isolated run of the real `agent24 components install` against this crate's router
//! (J-14). Not run by default: it needs `target/<profile>/agent24` and
//! `target/<profile>/component-install-child` built
//! (`cargo build -p agent24-cli -p agent24-components --bins`), and `python3`.
//!
//! The archive (~8 MB, does not compress) is served by a `socketserver.TCPServer`
//! stand-in at about 1.3 MB/s, so the progress can be seen. The lock's https address
//! is mapped to it by `agent24_components::download::TEST_HTTP_SOURCES` (test builds
//! only). HOME, TMPDIR and AGENT24_DATA_DIR of the CLI are a new directory under
//! `TMPDIR`; nothing reaches a real daemon.
#![allow(clippy::unwrap_used)]

use super::*;
use std::io::{BufRead, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SERVER: &str = r#"import socketserver, sys, time
data = open(sys.argv[1], "rb").read()

class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        while self.rfile.readline() not in (b"\r\n", b"\n", b""):
            pass
        self.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(data))
        for i in range(0, len(data), 65536):
            self.wfile.write(data[i:i + 65536])
            time.sleep(0.05)

class Server(socketserver.TCPServer):
    allow_reuse_address = True

with Server(("127.0.0.1", 0), Handler) as server:
    print(server.server_address[1], flush=True)
    server.serve_forever()
"#;

fn built(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is not built above {}", exe.display()))
}

fn archive() -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let blob: Vec<u8> = (0..8 * 1024 * 1024)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, body) in [("pkg/serve", b"#!/bin/sh\n".to_vec()), ("pkg/blob", blob)] {
        let mut header = tar::Header::new_gnu();
        header.set_path(path).unwrap();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append(&header, body.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "isolated run of the real CLI; see the module comment"]
async fn the_cli_follows_a_background_install_to_the_end() {
    use sha2::Digest;
    let scratch = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    let bytes = archive();
    let sha256 = format!("{:x}", sha2::Sha256::digest(&bytes));
    let served = root.join("pkg.tar.gz");
    std::fs::write(&served, &bytes).unwrap();
    let script = root.join("server.py");
    std::fs::write(&script, SERVER).unwrap();
    let mut server = Command::new("python3")
        .arg("-I")
        .arg(&script)
        .arg(&served)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    std::io::BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let url = "https://127.0.0.1:1/cli-run/pkg.tar.gz";
    agent24_components::download::TEST_HTTP_SOURCES
        .lock()
        .unwrap()
        .insert(
            url.to_owned(),
            format!("http://127.0.0.1:{}/pkg.tar.gz", port.trim())
                .parse()
                .unwrap(),
        );

    let platform = crate::component_lifecycle::current_platform();
    // `demo` is installed without a terminal, `demo-tty` under `script` (a terminal).
    let lock = |id: &str| {
        serde_json::json!({
            "schema": 2, "id": id, "version": "v1.0.0",
            "source": { "repo": "https://github.com/example/demo", "commit": "0123456789abcdef0123456789abcdef01234567" },
            "signing": { "unsigned": "fixture third-party program" },
            "assets": { platform.clone(): {
                "name": "pkg-1.0.0.tar.gz", "url": url, "bytes": bytes.len(), "sha256": sha256,
                "files": ["pkg/serve", "pkg/blob"], "executables": ["pkg/serve"],
            } },
            "run": { "form": "resident", "args": ["--port={port}"], "ready_http_path": "/" },
            "provides": [], "requires": {},
        })
    };
    let mut state = crate::server::tests::state().await;
    state.resident_components = Arc::new(ResidentRegistry::new(
        ["demo", "demo-tty"]
            .map(|id| {
                VerifiedLock::for_test(
                    agent24_components::ComponentLock::parse(&lock(id).to_string()).unwrap(),
                )
            })
            .into(),
        &ResidentOptions {
            root: root.join("components"),
            child_program: built("component-install-child"),
            child_args: Vec::new(),
            platform,
            verifier: Arc::new(agent24_components::sign::Unsigned),
            ready_timeout: Duration::from_secs(5),
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_port = listener.local_addr().unwrap().port();
    let app = crate::server::build_router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let data = root.join("data");
    let record = agent24_protocol::state_file::DaemonState::new_legacy(
        daemon_port,
        state.token.as_str(),
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
        "",
    )
    .unwrap();
    agent24_protocol::state_file::write_in(&data, &record).unwrap();
    let home = root.join("home");
    let tmp = root.join("tmp");
    for dir in [&home, &tmp] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let cli = built("agent24");
    let run = |args: Vec<String>| {
        let (home, tmp, data) = (home.clone(), tmp.clone(), data.clone());
        tokio::task::spawn_blocking(move || {
            Command::new(&args[0])
                .args(&args[1..])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home)
                .env("TMPDIR", tmp)
                .env("AGENT24_DATA_DIR", data)
                .output()
                .unwrap()
        })
    };
    let argv = |args: &[&str]| {
        std::iter::once(cli.to_string_lossy().into_owned())
            .chain(args.iter().map(|a| (*a).to_owned()))
            .collect::<Vec<_>>()
    };
    let first = run(argv(&["components", "install", "demo"])).await.unwrap();
    let second = run(argv(&["components", "install", "demo", "--json"]))
        .await
        .unwrap();
    let typescript = root.join("tty.txt");
    let mut tty = vec![
        "/usr/bin/script".to_owned(),
        "-q".to_owned(),
        typescript.to_string_lossy().into_owned(),
    ];
    tty.extend(argv(&["components", "install", "demo-tty"]));
    let third = run(tty).await.unwrap();
    // Each redraw of the progress line as its own line.
    let screen = String::from_utf8_lossy(&std::fs::read(&typescript).unwrap())
        .replace("\x1b[2K", "")
        .replace('\r', "\n");
    let _ = server.kill();
    let _ = server.wait();
    let mut out = std::io::stderr().lock();
    for (label, output) in [("install", &first), ("install --json", &second)] {
        writeln!(
            out,
            "$ agent24 components {label} (exit {:?})",
            output.status.code()
        )
        .unwrap();
        writeln!(
            out,
            "-- stderr --\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
        writeln!(
            out,
            "-- stdout --\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
        .unwrap();
    }
    assert!(first.status.success());
    let progress = String::from_utf8_lossy(&first.stderr);
    assert!(progress.contains("downloading"), "{progress}");
    assert_eq!(
        String::from_utf8_lossy(&first.stdout).trim(),
        "demo installed v1.0.0"
    );
    writeln!(
        out,
        "$ script -q tty.txt agent24 components install demo-tty (exit {:?})",
        third.status.code()
    )
    .unwrap();
    for line in screen.lines().filter(|l| !l.trim().is_empty()) {
        writeln!(out, "  | {line}").unwrap();
    }
    assert!(third.status.success());
    assert!(screen.contains("demo-tty installed v1.0.0"), "{screen}");
    assert!(second.status.success());
    let row: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(row["state"], "installed", "{row}");
}
