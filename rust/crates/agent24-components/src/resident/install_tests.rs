//! Install started in the background (J-14), what is left after an interrupted one
//! (J-15), and the `PATH` a component sees (J-16). The archive is served over local HTTP
//! slowly enough for the progress to be watched.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::{ComponentLock, download::TEST_HTTP_SOURCES, lock::platform_key, sign::Unsigned};
use flate2::{Compression, write::GzEncoder};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::lock_tests::python;

const ID: &str = "demo";

/// Component directories whose next install panics (once), for the panic test.
pub(super) static PANIC_ON_INSTALL: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
const CHUNK: usize = 32 * 1024;

pub(super) fn install_child() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("component-install-child"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!("component-install-child is built by `cargo test -p agent24-components`")
        })
}

/// Writes the `PATH` it was given to `path` in its data directory, then serves HTTP.
fn server_script() -> Vec<u8> {
    python::script(
        r#"#!/bin/sh
printf '%s' "$PATH" > path
exec @HTTP_SERVER@ "${1#--port=}"
"#,
    )
}

/// The server and `blob_bytes` of data that does not compress.
pub(super) fn archive(blob_bytes: usize) -> Vec<u8> {
    archive_with(server_script(), blob_bytes)
}

/// [`archive`] with another `pkg/serve`.
pub(super) fn archive_with(serve: Vec<u8>, blob_bytes: usize) -> Vec<u8> {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let blob: Vec<u8> = (0..blob_bytes)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, body) in [("pkg/serve", serve), ("pkg/blob", blob)] {
        let mut header = tar::Header::new_gnu();
        header.set_path(path).unwrap();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append(&header, body.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

pub(super) fn platform() -> String {
    platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap()
}

/// An unsigned third-party style lock whose asset address `url` is answered by
/// [`TEST_HTTP_SOURCES`]. `sha256` is what the lock pins.
fn lock(url: &str, archive: &[u8], sha256: &str) -> VerifiedLock {
    VerifiedLock::for_test(
        ComponentLock::parse(&lock_value(url, archive, sha256).to_string()).unwrap(),
    )
}

/// The JSON of [`lock`], for a test that changes a field first.
pub(super) fn lock_value(url: &str, archive: &[u8], sha256: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": 2,
        "id": ID,
        "version": "v1.0.0",
        "source": { "repo": "https://github.com/example/demo", "commit": "0123456789abcdef0123456789abcdef01234567" },
        "signing": { "unsigned": "fixture third-party program" },
        "assets": { platform(): {
            "name": "pkg-1.0.0.tar.gz",
            "url": url,
            "bytes": archive.len(),
            "sha256": sha256,
            "files": ["pkg/serve", "pkg/blob"],
            "executables": ["pkg/serve"],
        } },
        "stop_grace_ms": 2000,
        "run": { "form": "resident", "args": ["--port={port}"], "ready_http_path": "/" },
        "provides": [],
        "requires": {},
    })
}

pub(super) fn registry_of(root: &Path, lock: VerifiedLock) -> ResidentRegistry {
    ResidentRegistry::new(
        vec![lock],
        &ResidentOptions {
            root: root.into(),
            child_program: install_child(),
            child_args: Vec::new(),
            platform: platform(),
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(30),
        },
    )
}

/// Serves `body` to each request, `CHUNK` bytes per `pause`, cutting the connection
/// after `cut` bytes if given. Counts requests. The asset address `url` is mapped to it.
pub(super) async fn serve(
    url: &str,
    body: Vec<u8>,
    pause: Duration,
    cut: Option<usize>,
) -> (Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = format!("http://{}/pkg.tar.gz", listener.local_addr().unwrap());
    TEST_HTTP_SOURCES
        .lock()
        .unwrap()
        .insert(url.to_owned(), url::Url::parse(&local).unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            count.fetch_add(1, AtomicOrdering::SeqCst);
            let body = body.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).await.unwrap_or(0) == 1
                {
                    head.push(byte[0]);
                }
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let end = cut.unwrap_or(body.len()).min(body.len());
                for part in body[..end].chunks(CHUNK) {
                    if stream.write_all(part).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(pause).await;
                }
            });
        }
    });
    (requests, task)
}

/// Polls until the component is no longer `installing`; returns every status seen.
pub(super) async fn follow(component: &ResidentComponent) -> Vec<ResidentStatus> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut seen = Vec::new();
    loop {
        let status = component.status();
        let done = status.state != ComponentState::Installing;
        seen.push(status);
        if done {
            return seen;
        }
        assert!(std::time::Instant::now() < deadline, "{:?}", seen.last());
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn install_returns_at_once_shows_progress_and_runs_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let bytes = archive(1024 * 1024);
    let url = "https://127.0.0.1:1/progress/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::from_millis(40), None).await;
    let registry = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = registry.get(ID).unwrap();

    let started = std::time::Instant::now();
    let first = demo.begin_install().unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(first.state, ComponentState::Installing);
    // `begin_install` returns the snapshot after the download task has started,
    // so a few body bytes may already be in. Phase and total are fixed; received
    // is either still unknown or a prefix of the archive.
    let progress = first.progress.unwrap();
    assert_eq!(progress.phase, InstallPhase::Downloading);
    assert_eq!(progress.total_bytes, Some(bytes.len() as u64));
    assert!(
        match progress.received_bytes {
            None => true,
            Some(n) => n <= bytes.len() as u64,
        },
        "{progress:?}"
    );
    // Asked again while it runs: the same install, nothing new started; the awaited
    // form is refused rather than run alongside.
    assert_eq!(
        demo.begin_install().unwrap().state,
        ComponentState::Installing
    );
    assert!(matches!(
        demo.install().await,
        Err(ResidentError::InvalidState(ComponentState::Installing))
    ));

    let seen = follow(demo).await;
    let received: Vec<u64> = seen
        .iter()
        .filter_map(|s| s.progress.and_then(|p| p.received_bytes))
        .collect();
    assert!(
        received.windows(2).all(|w| w[0] <= w[1]),
        "progress went back: {received:?}"
    );
    let distinct: BTreeSet<u64> = received
        .iter()
        .copied()
        .filter(|&b| b > 0 && b < bytes.len() as u64)
        .collect();
    assert!(distinct.len() >= 2, "no progress seen: {received:?}");
    let last = seen.last().unwrap();
    assert_eq!(
        (last.state, last.progress, last.reason.as_deref()),
        (ComponentState::Installed, None, None)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    assert!(root.join("demo/releases/1.0.0/pkg/blob").is_file());
    // Installed: asking again starts nothing and answers the state.
    assert_eq!(
        demo.begin_install().unwrap().state,
        ComponentState::Installed
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    let json = serde_json::to_value(&first).unwrap();
    let mut expected_progress = serde_json::json!({
        "phase": "downloading",
        "total_bytes": bytes.len(),
    });
    // `received_bytes` is omitted only while it is still unknown.
    if let Some(n) = progress.received_bytes {
        expected_progress["received_bytes"] = serde_json::json!(n);
    }
    assert_eq!(json["progress"], expected_progress);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_hash_or_a_cut_download_fails_with_a_reason_and_can_be_retried() {
    let bytes = archive(256 * 1024);
    // The lock pins other bytes than the server sends.
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let url = "https://127.0.0.1:1/bad-hash/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = registry_of(&root, lock(url, &bytes, &"0".repeat(64)));
    let demo = registry.get(ID).unwrap();
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (ComponentState::Failed, Some("hash_mismatch"))
    );
    assert!(!root.join("demo/releases/1.0.0").exists());
    let log = fs::read_to_string(root.join("demo/component.log")).unwrap();
    assert!(log.contains("install failed (hash_mismatch)"), "{log}");

    // The connection drops halfway; then the same install asked again succeeds.
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let url = "https://127.0.0.1:1/cut/pkg.tar.gz";
    let (_, cut) = serve(url, bytes.clone(), Duration::ZERO, Some(bytes.len() / 2)).await;
    let registry = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = registry.get(ID).unwrap();
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (ComponentState::Failed, Some("download_failed"))
    );
    assert!(!root.join("demo/releases/1.0.0").exists());
    cut.abort();
    let (_, _whole) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    assert_eq!(
        demo.begin_install().unwrap().state,
        ComponentState::Installing
    );
    let last = follow(demo).await.pop().unwrap();
    assert_eq!((last.state, last.reason), (ComponentState::Installed, None));
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_cancels_an_install_and_the_next_kernel_installs_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let bytes = archive(1024 * 1024);
    let url = "https://127.0.0.1:1/shutdown/pkg.tar.gz";
    // About 1.3 s per 32 KiB: the download is still running when the kernel stops.
    let (_, slow) = serve(url, bytes.clone(), Duration::from_millis(1300), None).await;
    let first = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = first.get(ID).unwrap();
    demo.begin_install().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while demo
        .status()
        .progress
        .and_then(|p| p.received_bytes)
        .unwrap_or(0)
        == 0
    {
        assert!(std::time::Instant::now() < deadline, "{:?}", demo.status());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stopping = std::time::Instant::now();
    first
        .shutdown(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    assert!(
        stopping.elapsed() < Duration::from_secs(5),
        "{:?}",
        stopping.elapsed()
    );
    let status = demo.status();
    assert_eq!(
        (status.state, status.reason.as_deref(), status.progress),
        (ComponentState::Absent, Some(INSTALL_CANCELLED), None)
    );
    assert!(!root.join("demo/releases/1.0.0").exists());
    assert!(!root.join("demo/cache/pkg-1.0.0.tar.gz.part").exists());
    slow.abort();

    let (_, _fast) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let second = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = second.get(ID).unwrap();
    assert_eq!(demo.status().state, ComponentState::Absent);
    demo.begin_install().unwrap();
    assert_eq!(
        follow(demo).await.pop().unwrap().state,
        ComponentState::Installed
    );
}

/// A kernel killed while it was writing leaves only a staging directory. The next
/// kernel does not take it for a release, and the next install clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_written_staging_directory_is_not_an_installation() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let bytes = archive(64 * 1024);
    let url = "https://127.0.0.1:1/staging/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let stale = root.join("demo/releases/.staging-killed");
    // As the installer leaves them: every directory 0700.
    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
        .create(stale.join("pkg"))
        .unwrap();
    fs::write(stale.join("pkg/serve"), b"#!/bin/sh\n").unwrap();
    let registry = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = registry.get(ID).unwrap();
    assert_eq!(demo.status().state, ComponentState::Absent);
    assert!(matches!(
        demo.start().await,
        Err(ResidentError::InvalidState(ComponentState::Absent))
    ));
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    let log = fs::read_to_string(root.join("demo/component.log")).unwrap_or_default();
    assert_eq!(last.state, ComponentState::Installed, "{log}");
    assert!(
        !stale.exists(),
        "the stale staging directory is still there"
    );
}

/// The component's `PATH` starts with the kernel executable's directory, and the rest
/// is the kernel's own `PATH` without that directory.
#[tokio::test(flavor = "multi_thread")]
async fn the_component_path_starts_with_the_kernel_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let bytes = archive(1024);
    let url = "https://127.0.0.1:1/path/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = registry.get(ID).unwrap();
    demo.install().await.unwrap();
    demo.start().await.unwrap();
    let seen = fs::read_to_string(root.join("demo/data/path")).unwrap();
    demo.stop().await.unwrap();
    let kernel_dir = install_child().parent().unwrap().to_owned();
    let mut entries: Vec<PathBuf> = std::env::split_paths(&seen).collect();
    assert_eq!(entries.remove(0), kernel_dir, "{seen}");
    let rest: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| *p != kernel_dir)
        .collect();
    assert_eq!(entries, rest, "{seen}");
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    crate::integrity::sha256_hex(bytes)
}

use std::collections::BTreeSet;

/// An install task that panics leaves `failed` / `install_failed`, not `installing`, and
/// the install can be started again.
#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_install_task_fails_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let bytes = archive(64 * 1024);
    let url = "https://127.0.0.1:1/panic/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = registry_of(&root, lock(url, &bytes, &sha256_hex(&bytes)));
    let demo = registry.get(ID).unwrap();
    PANIC_ON_INSTALL.lock().unwrap().insert(root.join(ID));
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref(), last.progress),
        (ComponentState::Failed, Some("install_failed"), None)
    );
    assert_eq!(
        demo.begin_install().unwrap().state,
        ComponentState::Installing
    );
    let last = follow(demo).await.pop().unwrap();
    assert_eq!((last.state, last.reason), (ComponentState::Installed, None));
}
