//! End to end with the real Hyphae release, through the generic resident mechanism only.
//! Ignored by default; needs `HY0_LOCK` (the release's `hyphae.lock.json`), `HY0_ARCHIVE`
//! (the release asset) and `HY0_ROOT` (a new, empty scratch directory). `HY0_NET=1` adds a
//! real download from the lock's `url` and nothing else. Run the offline steps with
//! `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` pointing at a listener that counts connections
//! to see that nothing reaches for the network. Nothing here touches the user's Hyphae data or the
//! keychain: the fixture lock adds `run.env: {"HYPHAE_KEYCHAIN_DISABLE": "1"}` and every
//! directory is under `HY0_ROOT`. Processes are signalled by pid only.
#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used, clippy::print_stdout, clippy::print_stderr)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentOptions, ResidentRegistry, VerifiedLock,
    download::bundled_archive_name, sign::Codesign,
};
use reqwest::header::HeaderMap;
use rustix::process::{Pid, Signal, kill_process};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

const PLATFORM: &str = "darwin-arm64";
const ID: &str = "hyphae";

struct Inputs {
    lock_text: String,
    archive: PathBuf,
    root: PathBuf,
}

fn inputs() -> Option<Inputs> {
    let get = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let (Some(lock), Some(archive), Some(root)) =
        (get("HY0_LOCK"), get("HY0_ARCHIVE"), get("HY0_ROOT"))
    else {
        eprintln!("skipped: HY0_LOCK, HY0_ARCHIVE and HY0_ROOT are not all set");
        return None;
    };
    Some(Inputs {
        lock_text: fs::read_to_string(lock).unwrap(),
        archive,
        root,
    })
}

/// The release lock with `run.env` added, and an optional further change.
fn fixture_lock(text: &str, change: impl FnOnce(&mut serde_json::Value)) -> VerifiedLock {
    let mut value: serde_json::Value = serde_json::from_str(text).unwrap();
    value["run"]["env"] = serde_json::json!({ "HYPHAE_KEYCHAIN_DISABLE": "1" });
    change(&mut value);
    let json: &'static str = Box::leak(value.to_string().into_boxed_str());
    VerifiedLock::embedded(json).unwrap()
}

fn private_dir(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn registry(root: &Path, lock: VerifiedLock, bundled: Option<PathBuf>) -> ResidentRegistry {
    private_dir(root);
    let opts = ResidentOptions {
        root: root.join("components"),
        // `HY0_CHILD`: a copy of the install child, for a test binary run from elsewhere.
        child_program: std::env::var_os("HY0_CHILD").map_or_else(
            || env!("CARGO_BIN_EXE_component-install-child").into(),
            PathBuf::from,
        ),
        child_args: Vec::new(),
        platform: PLATFORM.into(),
        verifier: Arc::new(Codesign),
        ready_timeout: Duration::from_secs(60),
    };
    ResidentRegistry::with_bundled_dir(vec![lock], &opts, bundled)
}

fn bundled_dir(root: &Path, inputs: &Inputs, lock: &ComponentLock) -> PathBuf {
    let dir = root.join("bundled");
    private_dir(&dir);
    let name = bundled_archive_name(lock.asset_for(PLATFORM).unwrap());
    fs::copy(&inputs.archive, dir.join(&name)).unwrap();
    println!("bundled archive: {}", dir.join(&name).display());
    dir
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn get(url: &str, headers: Option<HeaderMap>) -> (u16, String) {
    let mut request = client().get(url);
    if let Some(h) = headers {
        request = request.headers(h);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    (status, body.chars().take(200).collect())
}

fn sha256_file(path: &Path) -> String {
    let mut h = Sha256::new();
    h.update(fs::read(path).unwrap());
    format!("{:x}", h.finalize())
}

/// Every file under `dir`: relative path → (mode, size, mtime, sha256).
fn tree(dir: &Path) -> BTreeMap<String, (u32, u64, i64, String)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let m = fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                stack.push(p.clone());
            }
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            let sha = if m.is_file() && m.len() < 64 << 20 {
                sha256_file(&p)
            } else {
                String::new()
            };
            out.insert(rel, (m.mode() & 0o7777, m.len(), m.mtime(), sha));
        }
    }
    out
}

fn print_tree(label: &str, dir: &Path) {
    println!("{label} ({}):", dir.display());
    for (rel, (mode, len, _, sha)) in tree(dir) {
        let short = sha.get(..12).unwrap_or("");
        println!("  {mode:04o} {len:>10} {short} {rel}");
    }
}

fn restore_modes(dir: &Path, before: &BTreeMap<String, (u32, u64, i64, String)>) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    for (rel, (mode, ..)) in before {
        fs::set_permissions(dir.join(rel), fs::Permissions::from_mode(*mode)).unwrap();
    }
}

fn component_log(base: &Path) -> String {
    fs::read_to_string(base.join("component.log")).unwrap_or_default()
}

fn record_pid(base: &Path) -> i32 {
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(base.join("process.json")).unwrap()).unwrap();
    i32::try_from(v["pid"].as_i64().unwrap()).unwrap()
}

fn alive(pid: i32) -> bool {
    rustix::process::test_kill_process(Pid::from_raw(pid).unwrap()).is_ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real Hyphae release; needs HY0_LOCK, HY0_ARCHIVE, HY0_ROOT"]
async fn hyphae_release_through_the_generic_resident_mechanism() {
    let Some(inputs) = inputs() else { return };

    // 0. The release lock as it is.
    println!("== 0 parse");
    match ComponentLock::parse(&inputs.lock_text) {
        Ok(lock) => println!(
            "ComponentLock::parse: Ok id={} version={} run.env={:?}",
            lock.id,
            lock.version,
            lock.run.as_ref().map(|r| &r.env)
        ),
        Err(e) => panic!("ComponentLock::parse refused the release lock: {e}"),
    }

    // 2. Optional: a real download from the lock's url.
    if std::env::var_os("HY0_NET").is_some() {
        println!("== 2 network install");
        let root = inputs.root.join("net");
        let reg = registry(&root, fixture_lock(&inputs.lock_text, |_| {}), None);
        let c = reg.get(ID).unwrap();
        let t = Instant::now();
        let status = c.install().await.unwrap();
        println!("install: {:?} in {:?}", status.state, t.elapsed());
        let cache = root.join("components/hyphae/cache");
        for e in fs::read_dir(&cache).unwrap().flatten() {
            let p = e.path();
            if p.is_file() {
                println!(
                    "cache file {} bytes={} sha256={}",
                    p.file_name().unwrap().to_string_lossy(),
                    fs::metadata(&p).unwrap().len(),
                    sha256_file(&p)
                );
            }
        }
        // The offline steps run in their own invocation (with the proxy counter set).
        return;
    }

    // 1. Offline install from the bundled archive.
    println!("== 1 bundled install");
    let root = inputs.root.join("a");
    let lock = fixture_lock(&inputs.lock_text, |_| {});
    let bundled = bundled_dir(&root, &inputs, &lock);
    let files: Vec<String> = lock.asset_for(PLATFORM).unwrap().files.clone();
    let executables: Vec<String> = lock.asset_for(PLATFORM).unwrap().executables.clone();
    let reg = registry(&root, lock, Some(bundled));
    let c = reg.get(ID).unwrap().clone();
    let base = root.join("components/hyphae");
    println!("initial: {:?}", c.status());
    let sampler = {
        let c = c.clone();
        tokio::spawn(async move {
            let mut phases: Vec<String> = Vec::new();
            loop {
                let s = c.status();
                let tag = match s.progress {
                    Some(p) => format!("{:?}", p.phase),
                    None => format!("state:{:?}", s.state),
                };
                if phases.last() != Some(&tag) {
                    phases.push(tag);
                }
                if !matches!(s.state, ComponentState::Installing | ComponentState::Absent) {
                    return phases;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    let t = Instant::now();
    let installed = c.install().await;
    println!(
        "install(): {:?} in {:?}",
        installed.as_ref().map(|s| s.state),
        t.elapsed()
    );
    println!("phases sampled: {:?}", sampler.await.unwrap());
    print!("component.log after install:\n{}", component_log(&base));
    installed.unwrap();
    let release = base.join("releases/0.34.0");
    print_tree("installed tree", &release);
    println!("lock files={files:?} executables={executables:?}");
    for f in &files {
        let m = fs::metadata(release.join(f)).unwrap();
        println!("  {f}: mode {:04o}", m.mode() & 0o7777);
    }
    let release_before = tree(&release);

    // 3. Start.
    println!("== 3 start");
    let data = base.join("data");
    println!(
        "data dir: {} (exists before start: {})",
        data.display(),
        data.exists()
    );
    let t = Instant::now();
    let started = c.start().await;
    let start_ms = t.elapsed();
    println!(
        "start(): {:?} in {start_ms:?}",
        started.as_ref().map(|s| (s.state, s.port))
    );
    if started.is_err() {
        print!("component.log:\n{}", component_log(&base));
    }
    started.unwrap();
    let ep = reg.endpoint(ID).unwrap();
    let (code, body) = get(&format!("{}/health", ep.base_url()), None).await;
    println!("GET /health -> {code} {body}");
    assert_eq!(code, 200);
    assert!(body.contains(r#""locked":true"#), "{body}");

    // 4. Secret.
    println!("== 4 bearer");
    let mut auth = HeaderMap::new();
    ep.authorize(&mut auth);
    println!("secret present: {}", ep.secret().is_some());
    let (code, body) = get(&format!("{}/v1/identities", ep.base_url()), None).await;
    println!("GET /v1/identities without bearer -> {code} {body}");
    assert_eq!(code, 401);
    for path in [
        "/v1/identities",
        "/v1/contacts",
        "/v1/relays",
        "/v1/contract",
    ] {
        let (code, body) = get(&format!("{}{path}", ep.base_url()), Some(auth.clone())).await;
        println!("GET {path} with bearer -> {code} {body}");
        assert_eq!(code, 200, "{path}");
    }

    // 6. Stop.
    println!("== 6 stop");
    let pid = record_pid(&base);
    let t = Instant::now();
    let stopped = c.stop().await.unwrap();
    let stop_ms = t.elapsed();
    println!(
        "stop(): {:?} in {stop_ms:?}; pid {pid} alive after: {}",
        stopped.state,
        alive(pid)
    );

    // 5. Read-only install tree.
    println!("== 5 read-only install tree");
    let release_after = tree(&release);
    println!(
        "install tree unchanged after a run: {}",
        release_before == release_after
    );
    assert_eq!(release_before, release_after);
    print_tree("data dir after first run", &data);
    let t = Instant::now();
    let again = c.start().await;
    println!(
        "restart (re-verified): {:?} in {:?}",
        again.as_ref().map(|s| s.state),
        t.elapsed()
    );
    again.unwrap();
    c.stop().await.unwrap();
    let chmod = |mode: &str| {
        let out = Command::new("/bin/chmod")
            .args(["-R", mode])
            .arg(&release)
            .output()
            .unwrap();
        assert!(out.status.success());
    };
    chmod("a-w");
    print_tree("install tree after chmod -R a-w", &release);
    let t = Instant::now();
    let ro = c.start().await;
    println!(
        "start on a read-only tree: {:?} in {:?}",
        ro.as_ref().map(|s| s.state),
        t.elapsed()
    );
    if ro.is_err() {
        print!("component.log:\n{}", component_log(&base));
    }
    // Back to the modes the install gave, entry by entry.
    restore_modes(&release, &release_before);
    if ro.is_err() {
        println!("status after the refused start: {:?}", c.status());
        let t = Instant::now();
        let back = c.start().await;
        println!(
            "start after restoring the modes: {:?} in {:?}",
            back.as_ref().map(|s| s.state),
            t.elapsed()
        );
        back.unwrap();
    }

    // 7. Crash and restart.
    {
        println!("== 7 crash");
        let pid = record_pid(&base);
        let port_before = c.status().port;
        kill_process(Pid::from_raw(pid).unwrap(), Signal::KILL).unwrap();
        let t = Instant::now();
        let mut seen = Vec::new();
        let mut ready_at = None;
        while t.elapsed() < Duration::from_secs(60) {
            let s = c.status();
            let tag = format!("{:?}/{}", s.state, s.reason.clone().unwrap_or_default());
            if seen.last() != Some(&tag) {
                seen.push(tag);
            }
            if s.state == ComponentState::Ready && s.port != port_before {
                ready_at = Some(t.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let new_pid = record_pid(&base);
        println!(
            "kill -9 {pid}: states {seen:?}; ready again after {ready_at:?}; new pid {new_pid}"
        );
        let ep = reg.endpoint(ID).unwrap();
        let (code, body) = get(&format!("{}/health", ep.base_url()), None).await;
        println!("GET /health after restart -> {code} {body}");
        c.stop().await.unwrap();
        println!("stopped; pid {new_pid} alive: {}", alive(new_pid));
    }
    print_tree("install tree at the end", &release);
    print_tree("data dir at the end", &data);
    let log_a = component_log(&base);
    println!(
        "component.log mentions migration: {}",
        log_a.to_lowercase().contains("migrat")
    );
    print!("component.log (scenario a):\n{log_a}");

    // 8. Unlocked: a plaintext keystore made with the same binary as a CLI.
    println!("== 8 unlocked");
    let root_b = inputs.root.join("b");
    let lock_b = fixture_lock(&inputs.lock_text, |_| {});
    let bundled_b = bundled_dir(&root_b, &inputs, &lock_b);
    let reg_b = registry(&root_b, lock_b, Some(bundled_b));
    let cb = reg_b.get(ID).unwrap().clone();
    cb.install_bundled().await.unwrap();
    let base_b = root_b.join("components/hyphae");
    let data_b = base_b.join("data");
    private_dir(&data_b);
    let home_b = root_b.join("home");
    private_dir(&home_b);
    let out = Command::new(base_b.join("releases/0.34.0/hyphae"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home_b)
        .env("HYPHAE_KEYCHAIN_DISABLE", "1")
        .arg("--data-dir")
        .arg(&data_b)
        .args(["identity", "create", "--nickname", "hy0-e2e", "--default"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    println!(
        "identity create -> {} stdout={} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    print_tree("data dir b after identity create", &data_b);
    if out.status.success() {
        let t = Instant::now();
        let s = cb.start().await;
        println!(
            "start(): {:?} in {:?}",
            s.as_ref().map(|s| s.state),
            t.elapsed()
        );
        if s.is_ok() {
            let ep = reg_b.endpoint(ID).unwrap();
            let (code, body) = get(&format!("{}/health", ep.base_url()), None).await;
            println!("GET /health -> {code} {body}");
            let mut auth = HeaderMap::new();
            ep.authorize(&mut auth);
            let (code, body) = get(&format!("{}/v1/identities", ep.base_url()), Some(auth)).await;
            println!("GET /v1/identities with bearer -> {code} {body}");
            assert!(body.contains("hy0-e2e"), "{body}");
            cb.stop().await.unwrap();
        } else {
            print!("component.log:\n{}", component_log(&base_b));
        }
    }

    // 9. Contract that does not match.
    println!("== 9 contract mismatch");
    for (label, change) in [
        (
            "major=3",
            Box::new(|v: &mut serde_json::Value| {
                v["contract"]["major"] = 3.into();
                v["contract"]["tested"] = "3.0".into();
            }) as Box<dyn FnOnce(&mut serde_json::Value)>,
        ),
        (
            "contract.name=other",
            Box::new(|v: &mut serde_json::Value| {
                v["contract"]["name"] = "other".into();
            }),
        ),
    ] {
        let root_c = inputs
            .root
            .join(format!("c-{}", label.replace(['=', '.'], "_")));
        let lock_c = fixture_lock(&inputs.lock_text, change);
        let bundled_c = bundled_dir(&root_c, &inputs, &lock_c);
        let reg_c = registry(&root_c, lock_c, Some(bundled_c));
        let cc = reg_c.get(ID).unwrap().clone();
        cc.install_bundled().await.unwrap();
        let s = cc.start().await;
        println!(
            "[{label}] start(): {:?}",
            s.as_ref().map(|s| s.state).map_err(ToString::to_string)
        );
        println!("[{label}] status: {:?}", cc.status());
        tokio::time::sleep(Duration::from_secs(5)).await;
        let base_c = root_c.join("components/hyphae");
        println!("[{label}] status after 5 s: {:?}", cc.status());
        if label == "major=3" {
            assert_eq!(cc.status().state, ComponentState::Failed);
            assert_eq!(cc.status().reason.as_deref(), Some("contract_mismatch"));
        }
        println!(
            "[{label}] process.json present: {}",
            base_c.join("process.json").exists()
        );
        print!("[{label}] component.log:\n{}", component_log(&base_c));
        if s.is_ok() {
            cc.stop().await.unwrap();
        }
    }

    // 10. Migration source.
    println!("== 10 migration source");
    for r in [&root, &root_b] {
        for p in [r.join("comm"), r.join("components/comm")] {
            println!("{} exists: {}", p.display(), p.exists());
        }
    }
}
