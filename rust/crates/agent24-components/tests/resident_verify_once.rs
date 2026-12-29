//! Pre-start file check: one full pass per installed release inside a registry.
//! A new registry is what a restarted kernel looks like. The stand-in service is
//! `socketserver.TCPServer` (see `support/python.rs`).
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentComponent, ResidentError, ResidentOptions,
    ResidentRegistry, VerifiedLock,
    install::InstallError,
    integrity::{DATA_MODE, EXEC_MODE, set_unix_mode},
    lock::platform_key,
    resident::full_launch_verifications,
    sign::Unsigned,
};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[path = "support/python.rs"]
mod python;

const ASSET: &str = "fake-v1.0.0.tar.gz";
const NOTES: &[u8] = b"notes-v1\n";
const HELPER: &[u8] = b"#!/bin/sh\nexit 0\n";

fn server() -> Vec<u8> {
    python::script("#!/bin/sh\necho $$ >> pids\nexec @HTTP_SERVER@ \"$2\"\n")
}

fn archive() -> Vec<u8> {
    let server = server();
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, bytes, mode) in [
        ("fake-server", server.as_slice(), 0o755),
        ("helper", HELPER, 0o755),
        ("notes.txt", NOTES, 0o644),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        tar.append(&header, bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn lock_json(platform: &str, sha256: &str) -> String {
    serde_json::json!({
        "schema": 2,
        "id": "fake",
        "version": "v1.0.0",
        "source": { "repo": "https://github.com/example/fake", "commit": "0123456789abcdef0123456789abcdef01234567" },
        "contract": { "name": "fake-http", "major": 1, "min_minor": 0, "tested": "1.0" },
        "release_url_base": "https://github.com/example/fake/releases/download",
        "assets": { platform: {
            "name": ASSET, "sha256": sha256,
            "files": ["fake-server", "helper", "notes.txt"],
            "executables": ["fake-server", "helper"]
        } },
        "signing": { "macos_team_id": "HYAP444FN9", "notarized": true },
        "stop_grace_ms": 2000,
        "provides": [],
        "requires": {},
        "run": { "form": "resident", "args": ["--port", "{port}"], "ready_http_path": "/" },
    })
    .to_string()
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    opts: ResidentOptions,
    lock_json: String,
    registry: ResidentRegistry,
    version_dir: PathBuf,
}

impl World {
    fn component(&self) -> Arc<ResidentComponent> {
        self.registry.get("fake").unwrap().clone()
    }

    fn again(&self) -> ResidentRegistry {
        ResidentRegistry::new(
            vec![VerifiedLock::for_test(
                ComponentLock::parse(&self.lock_json).unwrap(),
            )],
            &self.opts,
        )
    }
}

fn full_checks(dir: &Path) -> u64 {
    full_launch_verifications(dir)
}

fn rewrite(path: &Path, mode: u32, bytes: &[u8]) {
    set_unix_mode(path, 0o600).unwrap();
    fs::write(path, bytes).unwrap();
    set_unix_mode(path, mode).unwrap();
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let bytes = archive();
    let cache = root.join("fake/cache");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&cache)
        .unwrap();
    fs::write(cache.join(format!("{ASSET}.verified")), &bytes).unwrap();
    let lock_json = lock_json(&platform, &format!("{:x}", Sha256::digest(&bytes)));
    let opts = ResidentOptions {
        root: root.clone(),
        child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
        child_args: Vec::new(),
        platform,
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(30),
    };
    let registry = ResidentRegistry::new(
        vec![VerifiedLock::for_test(
            ComponentLock::parse(&lock_json).unwrap(),
        )],
        &opts,
    );
    registry.get("fake").unwrap().install().await.unwrap();
    let version_dir = root.join("fake/releases/1.0.0");
    World {
        _dir: dir,
        root,
        opts,
        lock_json,
        registry,
        version_dir,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn first_start_checks_every_file_and_the_next_start_does_not() {
    let world = world().await;
    let fake = world.component();
    let before = full_checks(&world.version_dir);

    fake.start().await.unwrap();
    assert_eq!(
        full_checks(&world.version_dir),
        before + 1,
        "the first start must hash the whole installed tree"
    );
    fake.stop().await.unwrap();

    fake.start().await.unwrap();
    assert_eq!(
        full_checks(&world.version_dir),
        before + 1,
        "a second start of the same release in this registry must skip the full check"
    );
    fake.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_ordinary_file_is_ignored_until_the_registry_is_new() {
    let world = world().await;
    let fake = world.component();
    fake.start().await.unwrap();
    fake.stop().await.unwrap();
    let checked = full_checks(&world.version_dir);

    // Accepted tradeoff: notes.txt is not an executable. Changing it after a successful
    // check does not stop the next start in this same registry. A new registry (the
    // kernel process came back) runs the full check and refuses with the same
    // HashMismatch that check already returns for a damaged file.
    rewrite(
        &world.version_dir.join("notes.txt"),
        DATA_MODE,
        b"notes-v2\n",
    );

    let again = fake.start().await;
    assert!(
        again.is_ok(),
        "ordinary file changed in-process must still start (accepted tradeoff): {again:?}"
    );
    assert_eq!(
        full_checks(&world.version_dir),
        checked,
        "that start must not have hashed the whole tree"
    );
    fake.stop().await.unwrap();

    let restarted = world.again();
    let fresh = restarted.get("fake").unwrap();
    assert_eq!(fresh.status().state, ComponentState::Installed);
    let refused = fresh.start().await;
    assert!(
        matches!(&refused, Err(ResidentError::Install(InstallError::HashMismatch(name))) if name == "notes.txt"),
        "a new registry must refuse with the full check's hash error, got {refused:?}"
    );
    assert_eq!(full_checks(&world.version_dir), checked + 1);
    assert_eq!(fresh.status().state, ComponentState::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_executable_is_refused_in_the_same_registry() {
    let world = world().await;
    let fake = world.component();
    fake.start().await.unwrap();
    fake.stop().await.unwrap();
    let checked = full_checks(&world.version_dir);

    // `helper` is in the lock's `executables` and is not the process that gets exec'd.
    rewrite(
        &world.version_dir.join("helper"),
        EXEC_MODE,
        b"#!/bin/sh\nexit 9\n",
    );

    let refused = fake.start().await;
    assert!(
        matches!(&refused, Err(ResidentError::Install(InstallError::HashMismatch(name))) if name == "helper"),
        "a changed executable must be refused in-process, got {refused:?}"
    );
    assert_eq!(
        full_checks(&world.version_dir),
        checked + 1,
        "a failed cheap check must fall through to the full check"
    );
    assert_eq!(fake.status().state, ComponentState::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn reinstall_forgets_the_check_so_the_next_start_is_full() {
    let world = world().await;
    let fake = world.component();
    let before = full_checks(&world.version_dir);
    fake.start().await.unwrap();
    let checked = full_checks(&world.version_dir);
    assert_eq!(checked, before + 1);

    let pid = fs::read_to_string(world.root.join("fake/data/pids")).unwrap();
    let pid = rustix::process::Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while fake.status().state != ComponentState::Failed {
        assert!(
            std::time::Instant::now() < deadline,
            "process did not settle to failed: {:?}",
            fake.status()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // `install` from `failed` is a reinstall. `stopped` cannot install; the state
    // machine only allows that edge from installed, failed, absent or incompatible.
    fake.install().await.unwrap();
    assert_eq!(
        full_checks(&world.version_dir),
        checked,
        "reinstall itself is not a pre-start check"
    );
    fake.start().await.unwrap();
    assert_eq!(
        full_checks(&world.version_dir),
        checked + 1,
        "the start after reinstall must hash the whole tree again"
    );
    fake.stop().await.unwrap();
}
