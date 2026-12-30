//! End to end with the real iDoris v0.8.1 release, through the generic resident mechanism
//! only. Ignored by default; needs `IDORIS0_LOCK` (the full lock, kept outside `locks/`),
//! `IDORIS0_ARCHIVE` (the release asset) and `IDORIS0_ROOT` (a new, empty scratch
//! directory). `HOME` and `TMPDIR` of the test process must lie under `IDORIS0_ROOT`: the
//! mechanism hands both to the component, and iDoris reads `$HOME` (legacy import from
//! `~/Library/Application Support/Agent24/idoris`, `~/.omlx/models`, `~/Applications`).
//! The test refuses to run otherwise. Run it with `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`
//! pointing at a listener that counts connections to see that the install does not reach
//! for the network. Processes are signalled by pid only.
#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used, clippy::print_stdout, clippy::print_stderr)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentOptions, ResidentRegistry, VerifiedLock,
    download::bundled_archive_name, sign::Codesign,
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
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
const ID: &str = "idoris";
const VERSION_DIR: &str = "0.8.1";

/// The release's files as published (path, bytes, mode, sha256).
const EXPECTED: &[(&str, u64, u32, &str)] = &[
    (
        "idoris",
        24_969_424,
        0o755,
        "eef6eebdfb3f51a6e7406cda9c6cf0e5c9e95ee31b63afc486d58c87e632dd73",
    ),
    (
        "config/components/omlx.yaml",
        452,
        0o644,
        "9da1a962c082f040abe4b11e186b96d6cbddb9f2fdc0cd0f454d7edb222458b3",
    ),
    (
        "config/components/subscription.yaml",
        1721,
        0o644,
        "f89ec3d2496f21d761e6614bebe2abedc815101c81716fa50c39a717527aaa3b",
    ),
    (
        "config/routing-policy.yaml",
        546,
        0o644,
        "f3c3537f62955ed1c9fc462c76a40f881a5426cee781e75813808ce6316f13be",
    ),
    (
        "config/catalog.yaml",
        13643,
        0o644,
        "6962407e0860a24229ab94c2dae6ff6a317abaa82d1b733ba05c582eea5f3fef",
    ),
];

struct Inputs {
    lock_text: String,
    archive: PathBuf,
    root: PathBuf,
}

fn inputs() -> Option<Inputs> {
    let get = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let (Some(lock), Some(archive), Some(root)) = (
        get("IDORIS0_LOCK"),
        get("IDORIS0_ARCHIVE"),
        get("IDORIS0_ROOT"),
    ) else {
        eprintln!("skipped: IDORIS0_LOCK, IDORIS0_ARCHIVE and IDORIS0_ROOT are not all set");
        return None;
    };
    // The component inherits these two: never the user's.
    for key in ["HOME", "TMPDIR"] {
        let value = get(key).unwrap_or_default();
        assert!(
            value.starts_with(&root),
            "{key}={} is not under IDORIS0_ROOT={}",
            value.display(),
            root.display()
        );
    }
    Some(Inputs {
        lock_text: fs::read_to_string(lock).unwrap(),
        archive,
        root,
    })
}

/// The ready breakdown (J-20) iDoris's `/health` supports; added by hand until the
/// published lock carries it (SW §12 Q1).
const READY_FLAG: &str = "ready";
const READY_REASONS: [&str; 2] = ["daily_unbound_reason", "phase"];

/// The lock as it is, with the ready breakdown and an optional change.
fn fixture_lock(text: &str, change: impl FnOnce(&mut serde_json::Value)) -> VerifiedLock {
    let mut value: serde_json::Value = serde_json::from_str(text).unwrap();
    value["run"]["ready_flag"] = READY_FLAG.into();
    value["run"]["ready_reasons"] = READY_REASONS.as_slice().into();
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
        // `IDORIS0_CHILD`: a copy of the install child, for a test binary run from elsewhere.
        child_program: std::env::var_os("IDORIS0_CHILD").map_or_else(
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
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn get(url: &str, headers: Option<HeaderMap>, max: usize) -> (u16, String) {
    let mut request = client().get(url);
    if let Some(h) = headers {
        request = request.headers(h);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            (status, body.chars().take(max).collect())
        }
        Err(e) => (0, format!("request error: {e}")),
    }
}

fn sha256_file(path: &Path) -> String {
    let mut h = Sha256::new();
    h.update(fs::read(path).unwrap());
    format!("{:x}", h.finalize())
}

type Tree = BTreeMap<String, (u32, u64, i64, String)>;

/// Every entry under `dir`: relative path → (mode, size, mtime, sha256 of small files).
fn tree(dir: &Path) -> Tree {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            if m.is_dir() {
                stack.push(p.clone());
            }
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            let sha = if m.is_file() && m.len() < 64 << 20 {
                fs::read(&p)
                    .map(|b| format!("{:x}", Sha256::digest(&b)))
                    .unwrap_or_default()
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

fn diff(label: &str, before: &Tree, after: &Tree) {
    let mut lines = Vec::new();
    for (rel, (mode, len, _, _)) in after {
        match before.get(rel) {
            None => lines.push(format!("  + {mode:04o} {len:>10} {rel}")),
            Some(old) if old != &after[rel] => {
                lines.push(format!("  ~ {mode:04o} {len:>10} {rel}"));
            }
            Some(_) => {}
        }
    }
    for rel in before.keys() {
        if !after.contains_key(rel) {
            lines.push(format!("  - {rel}"));
        }
    }
    println!("{label}: {} change(s)", lines.len());
    for l in lines {
        println!("{l}");
    }
}

fn component_log(base: &Path) -> String {
    fs::read_to_string(base.join("component.log")).unwrap_or_default()
}

fn record_pid(base: &Path) -> Option<i32> {
    let bytes = fs::read(base.join("process.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    i32::try_from(v["pid"].as_i64()?).ok()
}

fn alive(pid: i32) -> bool {
    rustix::process::test_kill_process(Pid::from_raw(pid).unwrap()).is_ok()
}

fn codesign_report(binary: &Path) {
    let verify = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--verbose=2"])
        .arg(binary)
        .output()
        .unwrap();
    println!(
        "codesign --verify --strict -> {} {}",
        verify.status,
        String::from_utf8_lossy(&verify.stderr).trim()
    );
    let describe = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(binary)
        .output()
        .unwrap();
    for line in String::from_utf8_lossy(&describe.stderr).lines() {
        if line.starts_with("TeamIdentifier")
            || line.starts_with("Authority")
            || line.starts_with("Identifier")
            || line.starts_with("Runtime")
            || line.contains("flags=")
        {
            println!("  codesign -d: {line}");
        }
    }
}

/// Lines iDoris itself writes once per process start.
fn starts_in_log(log: &str) -> usize {
    log.lines().filter(|l| l.contains("已注册组件")).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real iDoris release; needs IDORIS0_LOCK, IDORIS0_ARCHIVE, IDORIS0_ROOT"]
async fn idoris_release_through_the_generic_resident_mechanism() {
    let Some(inputs) = inputs() else { return };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let tmp = PathBuf::from(std::env::var_os("TMPDIR").unwrap());
    println!("HOME={} TMPDIR={}", home.display(), tmp.display());

    // 1. The lock as it is.
    println!("== 1 parse");
    let lock = match ComponentLock::parse(&inputs.lock_text) {
        Ok(lock) => lock,
        Err(e) => panic!("ComponentLock::parse refused the lock: {e}"),
    };
    println!(
        "ComponentLock::parse: Ok id={} version={} contract={:?} stop_grace_ms={:?} start={:?} run={:?}",
        lock.id, lock.version, lock.contract, lock.stop_grace_ms, lock.start, lock.run
    );
    println!(
        "accepts_contract(1.6.0)={} (1.5.0)={} (2.0)={}",
        lock.accepts_contract("1.6.0"),
        lock.accepts_contract("1.5.0"),
        lock.accepts_contract("2.0")
    );

    // 2. Offline install from the bundled archive.
    println!("== 2 bundled install");
    let root = inputs.root.join("a");
    let lock = fixture_lock(&inputs.lock_text, |_| {});
    let bundled = bundled_dir(&root, &inputs, &lock);
    let files: Vec<String> = lock.asset_for(PLATFORM).unwrap().files.clone();
    let reg = registry(&root, lock, Some(bundled));
    let c = reg.get(ID).unwrap().clone();
    let base = root.join("components").join(ID);
    println!("initial: {:?}", c.status());
    let t = Instant::now();
    let installed = c.install_bundled().await;
    println!(
        "install_bundled(): {:?} in {:?}",
        installed.as_ref().map(|s| s.state),
        t.elapsed()
    );
    print!("component.log after install:\n{}", component_log(&base));
    installed.unwrap();
    let release = base.join("releases").join(VERSION_DIR);
    print_tree("installed tree", &release);
    let mut manifest_ok = true;
    for (path, bytes, mode, sha) in EXPECTED {
        let p = release.join(path);
        let m = fs::metadata(&p).unwrap();
        let got = (m.len(), m.mode() & 0o7777, sha256_file(&p));
        let ok = got.0 == *bytes && got.2 == *sha;
        // The installer makes the tree read-only: the expected mode with write bits off.
        println!(
            "  {path}: bytes {} sha {} mode {:04o} (published {mode:04o}) -> {}",
            got.0,
            &got.2[..12],
            got.1,
            if ok { "match" } else { "MISMATCH" }
        );
        manifest_ok &= ok;
    }
    println!(
        "lock files {files:?}; every published file matches: {manifest_ok}; installed entries: {}",
        tree(&release).len()
    );
    assert!(manifest_ok);
    codesign_report(&release.join("idoris"));
    let release_before = tree(&release);

    // 3. Start.
    println!("== 3 start");
    let home_before = tree(&home);
    let tmp_before = tree(&tmp);
    let data = base.join("data");
    let t = Instant::now();
    let started = c.start().await;
    let start_time = t.elapsed();
    println!(
        "start(): {:?} in {start_time:?}",
        started.as_ref().map(|s| (s.state, s.port))
    );
    if started.is_err() {
        print!("component.log:\n{}", component_log(&base));
    }
    let started = started.unwrap();
    // No oMLX in the sandbox: running, but degraded with iDoris's own reason (J-20).
    assert_eq!(started.state, ComponentState::Degraded);
    assert_eq!(started.reason.as_deref(), Some("engine_not_installed"));
    // Degraded is still callable.
    let ep = reg.endpoint(ID).unwrap();
    let pid = record_pid(&base).unwrap();
    println!("pid {pid} port {}", ep.port);
    let (code, body) = get(&format!("{}/health", ep.base_url()), None, 8000).await;
    println!("GET /health -> {code}\n{body}");
    assert_eq!(code, 200);

    // 4. Bearer.
    println!("== 4 bearer");
    let mut auth = HeaderMap::new();
    ep.authorize(&mut auth);
    let mut wrong = HeaderMap::new();
    wrong.insert(
        AUTHORIZATION,
        HeaderValue::from_static(
            "Bearer 0000000000000000000000000000000000000000000000000000000000000000",
        ),
    );
    println!("secret present: {}", ep.secret().is_some());
    for path in [
        "/admin/api/v1/status",
        "/admin/api/v1/roles",
        "/admin/api/v1/upstreams",
        "/admin/api/v1/backends",
        "/admin/api/v1/runtimes",
        "/admin/api/v1/models",
        "/v1/models",
        "/capabilities",
        "/v1/recommendation",
        "/v1/models/local",
    ] {
        let url = format!("{}{path}", ep.base_url());
        let (none, none_body) = get(&url, None, 300).await;
        let (bad, _) = get(&url, Some(wrong.clone()), 300).await;
        let (good, good_body) = get(&url, Some(auth.clone()), 1500).await;
        println!("GET {path}: no bearer {none} | wrong bearer {bad} | bearer {good}");
        println!("    no bearer body: {none_body}");
        println!("    bearer body: {good_body}");
    }

    // 8. Without oMLX: /health once more after a few seconds.
    println!("== 8 no oMLX");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let (code, body) = get(&format!("{}/health", ep.base_url()), None, 8000).await;
    println!("GET /health after 5 s -> {code}\n{body}");
    println!("status: {:?}", c.status());
    // Sampled again every 5 s; still degraded for the same reason.
    assert_eq!(c.status().state, ComponentState::Degraded);
    assert_eq!(c.status().reason.as_deref(), Some("engine_not_installed"));

    // 6a. Stop.
    println!("== 6 stop");
    let t = Instant::now();
    let stopped = c.stop().await.unwrap();
    println!(
        "stop(): {:?} in {:?}; pid {pid} alive after: {}",
        stopped.state,
        t.elapsed(),
        alive(pid)
    );

    // 5. Where it wrote.
    println!("== 5 writes");
    diff("fake HOME", &home_before, &tree(&home));
    diff("fake TMPDIR", &tmp_before, &tree(&tmp));
    let release_after = tree(&release);
    diff("install tree", &release_before, &release_after);
    assert_eq!(release_before, release_after);
    print_tree("data dir after the first run", &data);
    print!("component.log (first run):\n{}", component_log(&base));

    // 6b. Crash and restart.
    println!("== 6 crash");
    let t = Instant::now();
    c.start().await.unwrap();
    println!("start again: {:?}", t.elapsed());
    let pid = record_pid(&base).unwrap();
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
        if matches!(s.state, ComponentState::Ready | ComponentState::Degraded)
            && s.port.is_some()
            && s.port != port_before
        {
            ready_at = Some(t.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let new_pid = record_pid(&base);
    println!("kill -9 {pid}: states {seen:?}; ready again after {ready_at:?}; new pid {new_pid:?}");
    if let Some(ep) = reg.endpoint(ID) {
        let (code, body) = get(&format!("{}/health", ep.base_url()), None, 400).await;
        println!("GET /health after restart -> {code} {body}");
    }
    let t = Instant::now();
    c.stop().await.unwrap();
    println!(
        "stopped in {:?}; pid {new_pid:?} alive: {:?}",
        t.elapsed(),
        new_pid.map(alive)
    );
    diff(
        "fake HOME at the end of scenario a",
        &home_before,
        &tree(&home),
    );
    print_tree("data dir at the end", &data);
    print!("component.log (scenario a):\n{}", component_log(&base));
    assert!(ready_at.is_some(), "no restart after kill -9");

    // 7. Contract that does not match.
    println!("== 7 contract mismatch");
    for (label, change) in [
        (
            "major=2",
            Box::new(|v: &mut serde_json::Value| {
                v["contract"]["major"] = 2.into();
                v["contract"]["min_minor"] = 0.into();
                v["contract"]["tested"] = "2.0.0".into();
            }) as Box<dyn FnOnce(&mut serde_json::Value)>,
        ),
        (
            "min_minor=7",
            Box::new(|v: &mut serde_json::Value| {
                v["contract"]["min_minor"] = 7.into();
                v["contract"]["tested"] = "1.7.0".into();
            }),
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
        let base_c = root_c.join("components").join(ID);
        let t = Instant::now();
        let s = cc.start().await;
        println!(
            "[{label}] start(): {:?} in {:?}",
            s.as_ref().map(|s| s.state).map_err(ToString::to_string),
            t.elapsed()
        );
        println!("[{label}] status: {:?}", cc.status());
        let pid_c = record_pid(&base_c);
        tokio::time::sleep(Duration::from_secs(10)).await;
        println!("[{label}] status after 10 s: {:?}", cc.status());
        let log_c = component_log(&base_c);
        println!(
            "[{label}] process starts in component.log: {}; process.json present: {}; pid {pid_c:?} alive: {:?}",
            starts_in_log(&log_c),
            base_c.join("process.json").exists(),
            pid_c.map(alive)
        );
        print!("[{label}] component.log:\n{log_c}");
        if label != "contract.name=other" {
            assert_eq!(cc.status().state, ComponentState::Failed);
            assert_eq!(cc.status().reason.as_deref(), Some("contract_mismatch"));
            assert_eq!(starts_in_log(&log_c), 1);
        }
        if s.is_ok() {
            cc.stop().await.unwrap();
        }
    }
    diff("fake HOME at the very end", &home_before, &tree(&home));
}
