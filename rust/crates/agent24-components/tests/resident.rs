//! R-43 acceptance: a fake resident component goes `install -> start -> ready -> stop`
//! from a lock whose archive is already on this machine (the verified cache).
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentError, ResidentOptions, ResidentRegistry, VerifiedLock,
    install::InstallError,
    integrity::{EXEC_MODE, set_unix_mode},
    lock::platform_key,
    sign::Unsigned,
};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::DirBuilderExt, path::Path, sync::Arc, time::Duration};

#[path = "support/python.rs"]
mod python;

const ASSET: &str = "fake-v1.0.0.tar.gz";

// `exec` keeps the server as the group leader the kernel signals.
fn server() -> Vec<u8> {
    python::script("#!/bin/sh\nexec @HTTP_SERVER@ \"$2\"\n")
}

// The leader starts the server as a helper that ignores SIGTERM, then leaves at once
// on SIGTERM itself (or on its own after `$3` seconds, when given).
fn forking() -> Vec<u8> {
    python::script(
        r#"#!/bin/sh
trap '' TERM
@HTTP_SERVER@ "$2" &
echo $! > helper.pid
trap 'exit 0' TERM
if [ -n "$3" ]; then sleep "$3"; exit 0; fi
wait
"#,
    )
}

fn archive() -> Vec<u8> {
    archive_of(&server())
}

fn archive_of(script: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let mut header = tar::Header::new_gnu();
    header.set_path("fake-server").unwrap();
    header.set_size(script.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append(&header, script).unwrap();
    tar.into_inner().unwrap().finish().unwrap()
}

fn lock_json(platform: &str, sha256: &str, run: bool) -> serde_json::Value {
    let mut value = serde_json::json!({
        "schema": 2,
        "id": "fake",
        "version": "v1.0.0",
        "source": { "repo": "https://github.com/example/fake", "commit": "0123456789abcdef0123456789abcdef01234567" },
        "contract": { "name": "fake-http", "major": 1, "min_minor": 0, "tested": "1.0" },
        "release_url_base": "https://github.com/example/fake/releases/download",
        "assets": { platform: {
            "name": ASSET, "sha256": sha256,
            "files": ["fake-server"], "executables": ["fake-server"]
        } },
        "signing": { "macos_team_id": "HYAP444FN9", "notarized": true },
        "stop_grace_ms": 2000,
        "provides": [],
        "requires": {},
    });
    if run {
        value["run"] = serde_json::json!({
            "form": "resident", "args": ["--port", "{port}"], "ready_http_path": "/"
        });
    }
    value
}

fn lock(platform: &str, sha256: &str, run: bool) -> ComponentLock {
    ComponentLock::parse(&lock_json(platform, sha256, run).to_string()).unwrap()
}

/// The registry takes embedded locks only; fixtures go through the test constructor.
fn verified(lock: ComponentLock) -> VerifiedLock {
    VerifiedLock::for_test(lock)
}

fn private_dir(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

async fn answers(port: u16) -> bool {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_component_installs_starts_is_ready_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let bytes = archive();
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    // The local file source: the archive is already in the component's verified cache,
    // so nothing is fetched from the lock's release URL.
    let cache = root.join("fake/cache");
    private_dir(&cache);
    fs::write(cache.join(format!("{ASSET}.verified")), &bytes).unwrap();

    let opts = ResidentOptions {
        root: root.clone(),
        child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
        child_args: Vec::new(),
        platform: platform.clone(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(30),
    };
    // A lock without `run` is not managed here at all.
    let plain = ResidentRegistry::new(vec![verified(lock(&platform, &sha256, false))], &opts);
    assert!(plain.get("fake").is_none());

    let registry = ResidentRegistry::new(vec![verified(lock(&platform, &sha256, true))], &opts);
    let fake = registry.get("fake").unwrap();
    assert_eq!(fake.status().state, ComponentState::Absent);
    assert!(matches!(
        fake.start().await,
        Err(ResidentError::InvalidState(ComponentState::Absent))
    ));

    assert_eq!(
        fake.install().await.unwrap().state,
        ComponentState::Installed
    );
    assert_eq!(
        fs::read(root.join("fake/releases/1.0.0/fake-server")).unwrap(),
        server()
    );
    assert!(matches!(
        fake.stop().await,
        Err(ResidentError::InvalidState(ComponentState::Installed))
    ));

    let started = fake.start().await.unwrap();
    assert_eq!(started.state, ComponentState::Ready);
    let port = started.port.unwrap();
    assert!(answers(port).await);

    let stopped = fake.stop().await.unwrap();
    assert_eq!(stopped.state, ComponentState::Stopped);
    assert_eq!(stopped.port, None);
    assert!(!answers(port).await);

    // Stopped is startable again. A shutdown stops it and refuses what comes after.
    let port = fake.start().await.unwrap().port.unwrap();
    registry
        .shutdown(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    assert_eq!(fake.status().state, ComponentState::Stopped);
    assert!(!answers(port).await);
    assert!(matches!(
        fake.start().await,
        Err(ResidentError::ShuttingDown)
    ));
    assert!(matches!(
        fake.install().await,
        Err(ResidentError::ShuttingDown)
    ));
    assert_eq!(fake.status().state, ComponentState::Stopped);
    // A restarted kernel finds the installation.
    let again = ResidentRegistry::new(vec![verified(lock(&platform, &sha256, true))], &opts);
    assert_eq!(
        again.get("fake").unwrap().status().state,
        ComponentState::Installed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_install_leaves_nothing_startable() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let bytes = archive();
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let cache = root.join("fake/cache");
    private_dir(&cache);
    fs::write(cache.join(format!("{ASSET}.verified")), &bytes).unwrap();
    let opts = ResidentOptions {
        root: root.clone(),
        child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
        child_args: Vec::new(),
        platform: platform.clone(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(5),
    };
    // The lock lists a file the archive does not contain.
    let mut lock = lock(&platform, &sha256, true);
    lock.assets
        .get_mut(&platform)
        .unwrap()
        .files
        .push("missing".into());
    let registry = ResidentRegistry::new(vec![verified(lock)], &opts);
    let fake = registry.get("fake").unwrap();
    assert!(matches!(
        fake.install().await,
        Err(ResidentError::Install(_))
    ));
    assert_eq!(fake.status().state, ComponentState::Failed);
    assert!(!root.join("fake/releases/1.0.0").exists());
}

/// A fixture already in the verified cache, installed. `extra` goes after `--port {port}`.
async fn installed(script: &[u8], extra: &[&str]) -> (tempfile::TempDir, ResidentRegistry) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let bytes = archive_of(script);
    let cache = root.join("fake/cache");
    private_dir(&cache);
    fs::write(cache.join(format!("{ASSET}.verified")), &bytes).unwrap();
    let mut lock = lock(&platform, &format!("{:x}", Sha256::digest(&bytes)), true);
    lock.run
        .as_mut()
        .unwrap()
        .args
        .extend(extra.iter().map(|a| (*a).to_owned()));
    let registry = ResidentRegistry::new(
        vec![verified(lock)],
        &ResidentOptions {
            root,
            child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
            child_args: Vec::new(),
            platform,
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(30),
        },
    );
    registry.get("fake").unwrap().install().await.unwrap();
    (dir, registry)
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_rejects_a_modified_executable() {
    let (dir, registry) = installed(&server(), &[]).await;
    let fake = registry.get("fake").unwrap();
    fake.start().await.unwrap();
    fake.stop().await.unwrap();

    // A tab instead of a space preserves both the size and the script's behavior.
    let binary = dir
        .path()
        .join("components/fake/releases/1.0.0/fake-server");
    let changed = fs::read_to_string(&binary)
        .unwrap()
        .replace("exec ", "exec\t");
    set_unix_mode(&binary, 0o700).unwrap();
    fs::write(&binary, changed).unwrap();
    set_unix_mode(&binary, EXEC_MODE).unwrap();

    let restart = fake.start().await;
    if restart.is_ok() {
        fake.stop().await.unwrap();
    }
    assert!(
        matches!(&restart, Err(ResidentError::Install(InstallError::HashMismatch(name))) if name == "fake-server"),
        "{restart:?}"
    );
    assert_eq!(fake.status().state, ComponentState::Failed);
    assert_eq!(fake.status().port, None);
}

#[tokio::test]
async fn start_clears_parent_environment() {
    // Give just this test a sentinel without mutating the parallel test runner's environment.
    if std::env::var_os("AGENT24_TEST_PARENT_ONLY").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "start_clears_parent_environment"])
            .env("AGENT24_TEST_PARENT_ONLY", "sentinel")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let script = python::script(
        r#"#!/bin/sh
echo "${AGENT24_TEST_PARENT_ONLY+inherited}" > env-check
exec @HTTP_SERVER@ "$2"
"#,
    );
    let (dir, registry) = installed(&script, &[]).await;
    let fake = registry.get("fake").unwrap();
    fake.start().await.unwrap();
    fake.stop().await.unwrap();
    let observed = fs::read_to_string(dir.path().join("components/fake/data/env-check")).unwrap();
    assert_eq!(observed.trim(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_starts_reject_the_second_start_while_ready() {
    let (_dir, registry) = installed(&server(), &[]).await;
    let fake = registry.get("fake").unwrap();
    let (a, b) = tokio::join!(fake.start(), fake.start());
    let current = fake.status();
    fake.stop().await.unwrap();

    let (started, rejected) = if a.is_ok() { (a, b) } else { (b, a) };
    assert!(
        matches!(
            rejected,
            Err(ResidentError::InvalidState(ComponentState::Ready))
        ),
        "{rejected:?}"
    );
    assert_eq!(current.state, ComponentState::Ready);
    assert_eq!(current, started.unwrap());
}

fn helper_alive(dir: &Path) -> bool {
    let pid = fs::read_to_string(dir.join("components/fake/data/helper.pid")).unwrap();
    let pid = rustix::process::Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    rustix::process::test_kill_process(pid).is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_takes_the_helper_the_leader_left_behind() {
    let (dir, registry) = installed(&forking(), &[]).await;
    let fake = registry.get("fake").unwrap();
    let port = fake.start().await.unwrap().port.unwrap();
    assert!(helper_alive(dir.path()));
    // The leader exits on SIGTERM at once; the helper ignores it.
    assert_eq!(fake.stop().await.unwrap().state, ComponentState::Stopped);
    assert!(!helper_alive(dir.path()));
    assert!(!answers(port).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_that_exits_on_its_own_takes_its_helper_with_it() {
    let (dir, registry) = installed(&forking(), &["2"]).await;
    let fake = registry.get("fake").unwrap();
    let port = fake.start().await.unwrap().port.unwrap();
    assert!(helper_alive(dir.path()));
    for _ in 0..100 {
        if fake.status().state == ComponentState::Failed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(fake.status().state, ComponentState::Failed);
    assert!(!helper_alive(dir.path()));
    assert!(!answers(port).await);
}

/// 甲.3: an embedded lock may declare a third-party program unsigned; it is then
/// installed on its sha256 alone and the signature verifier is never asked. The same
/// archive under a signing team is refused by the same verifier (reverse control).
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn unsigned_embedded_lock_installs_without_asking_the_signature_verifier() {
    struct NeverSigned;
    impl agent24_components::SignatureVerifier for NeverSigned {
        fn verify(
            &self,
            _: &Path,
            _: &agent24_components::SigningRequirement,
        ) -> Result<(), InstallError> {
            Err(InstallError::SignatureMismatch)
        }
    }
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let bytes = archive();
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    for (unsigned, installs) in [(true, true), (false, false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("components");
        let cache = root.join("fake/cache");
        private_dir(&cache);
        fs::write(cache.join(format!("{ASSET}.verified")), &bytes).unwrap();
        let mut value = lock_json(&platform, &sha256, true);
        if unsigned {
            value["signing"] = serde_json::json!({ "unsigned": "third-party fixture" });
            value["assets"][&platform]["bytes"] = bytes.len().into();
        }
        let lock = ComponentLock::parse(&value.to_string()).unwrap();
        let registry = ResidentRegistry::new(
            vec![verified(lock)],
            &ResidentOptions {
                root: root.clone(),
                child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
                child_args: Vec::new(),
                platform: platform.clone(),
                verifier: Arc::new(NeverSigned),
                ready_timeout: Duration::from_secs(5),
            },
        );
        let fake = registry.get("fake").unwrap();
        let result = fake.install().await;
        if installs {
            assert_eq!(result.unwrap().state, ComponentState::Installed);
            assert!(root.join("fake/releases/1.0.0/fake-server").is_file());
        } else {
            assert!(matches!(
                result,
                Err(ResidentError::Install(InstallError::SignatureMismatch))
            ));
            assert!(!root.join("fake/releases/1.0.0").exists());
        }
    }
}
