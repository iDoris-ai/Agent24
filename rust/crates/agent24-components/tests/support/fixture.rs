//! Fixture resident components for the start-timing and usage tests: each is a shell
//! script that records its pid and serves HTTP, installed from the verified cache.
#![allow(dead_code)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentComponent, ResidentOptions, ResidentRegistry,
    VerifiedLock, lock::platform_key, resident::UsageTiming, sign::Unsigned,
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

use super::python;

pub struct Spec {
    pub id: &'static str,
    pub script: Vec<u8>,
    /// The lock's `start`; `None` leaves the field out.
    pub start: Option<&'static str>,
    /// The lock's `ui.path`.
    pub ui: Option<&'static str>,
    pub install: bool,
}

impl Spec {
    pub fn new(id: &'static str, script: Vec<u8>) -> Self {
        Self {
            id,
            script,
            start: None,
            ui: None,
            install: true,
        }
    }
}

/// Ready as soon as the server listens. `$$` stays the group leader through `exec`.
pub fn server() -> Vec<u8> {
    python::script("#!/bin/sh\necho $$ >> pids\nexec @HTTP_SERVER@ \"$2\"\n")
}

/// Ready only after `seconds`.
pub fn slow(seconds: u32) -> Vec<u8> {
    python::script(&format!(
        "#!/bin/sh\necho $$ >> pids\nsleep {seconds}\nexec @HTTP_SERVER@ \"$2\"\n"
    ))
}

/// Ignores SIGTERM (so does the server it runs): a stop takes the lock's whole
/// `stop_grace_ms`, two seconds, before SIGKILL ends it.
pub fn stubborn() -> Vec<u8> {
    python::script("#!/bin/sh\necho $$ >> pids\ntrap '' TERM\n@HTTP_SERVER@ \"$2\"\n")
}

/// Ready (its server child answers), then the leader exits after `seconds`: a crash
/// every time it runs.
pub fn crash_after(seconds: u32) -> Vec<u8> {
    python::script(&format!(
        "#!/bin/sh\necho $$ >> pids\n@HTTP_SERVER@ \"$2\" &\nsleep {seconds}\nexit 1\n"
    ))
}

/// Exits before it is ready.
pub fn failing() -> Vec<u8> {
    b"#!/bin/sh\necho $$ >> pids\nexit 1\n".to_vec()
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

fn lock(spec: &Spec, platform: &str, sha256: &str) -> VerifiedLock {
    let asset = format!("{}-v1.0.0.tar.gz", spec.id);
    let mut value = serde_json::json!({
        "schema": 2,
        "id": spec.id,
        "version": "v1.0.0",
        "source": { "repo": "https://github.com/example/fake", "commit": "0123456789abcdef0123456789abcdef01234567" },
        "contract": { "name": "fake-http", "major": 1, "min_minor": 0, "tested": "1.0" },
        "release_url_base": "https://github.com/example/fake/releases/download",
        "assets": { platform: {
            "name": asset, "sha256": sha256,
            "files": ["fake-server"], "executables": ["fake-server"]
        } },
        "signing": { "macos_team_id": "HYAP444FN9", "notarized": true },
        "stop_grace_ms": 2000,
        "provides": [],
        "requires": {},
        "run": { "form": "resident", "args": ["--port", "{port}"], "ready_http_path": "/" },
    });
    if let Some(start) = spec.start {
        value["start"] = start.into();
    }
    if let Some(path) = spec.ui {
        value["ui"] = serde_json::json!({ "path": path });
    }
    VerifiedLock::for_test(ComponentLock::parse(&value.to_string()).unwrap())
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub registry: Arc<ResidentRegistry>,
}

impl Fixture {
    pub fn get(&self, id: &str) -> Arc<ResidentComponent> {
        self.registry.get(id).unwrap().clone()
    }

    /// Every pid the fixture `id` ever ran as, oldest first.
    pub fn pids(&self, id: &str) -> Vec<i32> {
        fs::read_to_string(self.root.join(id).join("data/pids"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().parse().unwrap())
            .collect()
    }

    pub fn alive(&self, id: &str) -> Vec<i32> {
        self.pids(id)
            .into_iter()
            .filter(|pid| alive(*pid))
            .collect()
    }
}

pub fn alive(pid: i32) -> bool {
    rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
}

/// The registry with `specs`, the installable ones installed from the verified cache.
/// `mutate` runs while the registry can still be changed.
pub async fn fixture_with(
    specs: &[Spec],
    timing: Option<UsageTiming>,
    mutate: impl FnOnce(&mut ResidentRegistry),
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let mut registry = registry_at(&root, specs);
    if let Some(timing) = timing {
        registry.set_usage_timing(timing);
    }
    mutate(&mut registry);
    for spec in specs.iter().filter(|spec| spec.install) {
        registry.get(spec.id).unwrap().install().await.unwrap();
    }
    Fixture {
        dir,
        root,
        registry: Arc::new(registry),
    }
}

/// A registry over `root` for `specs`, installing nothing: what a new kernel sees.
pub fn registry_at(root: &Path, specs: &[Spec]) -> ResidentRegistry {
    let root = root.to_path_buf();
    let platform = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let mut locks = Vec::new();
    for spec in specs {
        let bytes = archive_of(&spec.script);
        let cache = root.join(spec.id).join("cache");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&cache)
            .unwrap();
        fs::write(
            cache.join(format!("{}-v1.0.0.tar.gz.verified", spec.id)),
            &bytes,
        )
        .unwrap();
        locks.push(lock(
            spec,
            &platform,
            &format!("{:x}", Sha256::digest(&bytes)),
        ));
    }
    ResidentRegistry::new(
        locks,
        &ResidentOptions {
            root,
            child_program: env!("CARGO_BIN_EXE_component-install-child").into(),
            child_args: Vec::new(),
            platform,
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(60),
        },
    )
}

pub async fn fixture(specs: &[Spec], timing: Option<UsageTiming>) -> Fixture {
    fixture_with(specs, timing, |_| {}).await
}

/// Poll until the component shows `state`, for at most 30 seconds.
pub async fn wait_state(component: &ResidentComponent, state: ComponentState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while component.status().state != state {
        assert!(
            std::time::Instant::now() < deadline,
            "still {:?}, wanted {state:?}",
            component.status()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn answers(port: u16) -> bool {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

pub fn exists(path: &Path) -> bool {
    path.exists()
}
