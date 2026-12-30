//! Archives shipped with the app (COMPONENT-SPEC-v1 甲.7 J-18) and the lock's
//! `run.env` (J-19). The lock's asset address is mapped to a local counting server, so
//! "no request" is a count of 0; processes are stopped by the lifecycle only.
#![allow(clippy::unwrap_used)]

use super::install_tests::{
    archive, archive_with, follow, install_child, lock_value, platform, serve, sha256_hex,
};
use super::lock_tests::python;
use super::*;
use crate::{ComponentLock, lock::platform_key};
use std::{fs, sync::atomic::Ordering as AtomicOrdering};

const ASSET: &str = "pkg-1.0.0.tar.gz";

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    bundle: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let bundle = base.join("Resources/components");
    fs::create_dir_all(&bundle).unwrap();
    Setup {
        root: base.join("components"),
        bundle,
        _dir: dir,
    }
}

fn parse(value: &serde_json::Value) -> VerifiedLock {
    VerifiedLock::for_test(ComponentLock::parse(&value.to_string()).unwrap())
}

/// The registry over `root`, looking for bundled archives in `bundle`.
fn bundled_registry(root: &Path, lock: VerifiedLock, bundle: Option<&Path>) -> ResidentRegistry {
    ResidentRegistry::with_bundled_dir(
        vec![lock],
        &ResidentOptions {
            root: root.into(),
            child_program: install_child(),
            child_args: Vec::new(),
            platform: platform(),
            verifier: Arc::new(crate::sign::Unsigned),
            ready_timeout: Duration::from_secs(30),
        },
        bundle.map(Path::to_path_buf),
    )
}

/// Put `bytes` where the packaging step puts the archive of the asset pinned to `sha256`.
fn ship(bundle: &Path, sha256: &str, bytes: &[u8]) -> PathBuf {
    let path = bundle.join(format!("{sha256}-{ASSET}"));
    fs::write(&path, bytes).unwrap();
    path
}

fn phases(seen: &[ResidentStatus]) -> Vec<InstallPhase> {
    let mut phases: Vec<InstallPhase> = Vec::new();
    for phase in seen.iter().filter_map(|s| s.progress.map(|p| p.phase)) {
        if phases.last() != Some(&phase) {
            phases.push(phase);
        }
    }
    phases
}

fn log_of(root: &Path) -> String {
    fs::read_to_string(root.join("demo/component.log")).unwrap_or_default()
}

/// ① A matching bundled archive installs and starts with no request at all, and a start
/// after the verified cache was lost takes the archive from the bundle again.
#[tokio::test(flavor = "multi_thread")]
async fn a_matching_bundled_archive_installs_and_starts_without_a_request() {
    let s = setup();
    let bytes = archive(256 * 1024);
    let sha = sha256_hex(&bytes);
    let url = "https://127.0.0.1:1/bundled-ok/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &bytes);
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(url, &bytes, &sha)),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();

    let first = demo.begin_install().unwrap();
    assert_eq!(
        first.progress,
        Some(InstallProgress {
            phase: InstallPhase::Verifying,
            received_bytes: None,
            total_bytes: None,
        })
    );
    let seen = follow(demo).await;
    let last = seen.last().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (ComponentState::Installed, None),
        "{}",
        log_of(&s.root)
    );
    let phases = phases(&seen);
    assert!(!phases.contains(&InstallPhase::Downloading), "{phases:?}");
    assert_eq!(phases.first(), Some(&InstallPhase::Verifying), "{phases:?}");
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    println!("bundled install: phases {phases:?}, requests 0");

    demo.start().await.unwrap();
    demo.stop().await.unwrap();
    fs::remove_dir_all(s.root.join("demo/cache")).unwrap();
    demo.start().await.unwrap();
    demo.stop().await.unwrap();
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    assert!(
        s.root
            .join(format!("demo/cache/{ASSET}.verified"))
            .is_file()
    );
}

/// ② A bundled file whose bytes are not the pinned ones is not used: with the network
/// the download installs; without it the install fails as a download, not as a hash.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundled_archive_with_another_hash_is_not_used_and_the_download_takes_over() {
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let mut other = bytes.clone();
    *other.last_mut().unwrap() ^= 1;

    let s = setup();
    let url = "https://127.0.0.1:1/bundled-bad/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &other);
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(url, &bytes, &sha)),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let seen = follow(demo).await;
    let last = seen.last().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (ComponentState::Installed, None)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    let phases = phases(&seen);
    assert!(phases.contains(&InstallPhase::Downloading), "{phases:?}");
    let log = log_of(&s.root);
    assert!(log.contains("bundled archive not used"), "{log}");
    println!("hash mismatch, network up: {}", log.lines().next().unwrap());

    let s = setup();
    // Nothing answers this address.
    let url = "https://127.0.0.1:1/bundled-bad-offline/pkg.tar.gz";
    ship(&s.bundle, &sha, &other);
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(url, &bytes, &sha)),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(
        (last.state, last.reason.as_deref()),
        (ComponentState::Failed, Some("download_failed"))
    );
    let log = log_of(&s.root);
    assert!(log.contains("bundled archive not used"), "{log}");
    println!("hash mismatch, offline: reason download_failed; log:\n{log}");
}

/// ③ A bundled directory without the file is the same as none: the install downloads
/// and its progress starts at `downloading` with the lock's size.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_bundled_directory_downloads_as_before() {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let url = "https://127.0.0.1:1/bundled-none/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(url, &bytes, &sha)),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();
    let first = demo.begin_install().unwrap();
    assert_eq!(
        first.progress,
        Some(InstallProgress {
            phase: InstallPhase::Downloading,
            received_bytes: None,
            total_bytes: Some(bytes.len() as u64),
        })
    );
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(last.state, ComponentState::Installed);
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    assert!(!log_of(&s.root).contains("bundled"));
}

/// ④ A bundled archive is held to the same limits as a downloaded one: larger than the
/// size the lock allows, it is refused before it is read; one whose contents break the
/// lock's file list fails the install exactly as the same bytes downloaded do.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundled_archive_is_held_to_the_download_limits() {
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);

    // Over the cap: the downloader's own refusal, nothing kept in the cache.
    let s = setup();
    let lock = parse(&lock_value(
        "https://127.0.0.1:1/x/pkg.tar.gz",
        &bytes,
        &sha,
    ));
    ship(&s.bundle, &sha, &bytes);
    let cache = s.root.join("demo/cache");
    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
        .create(&cache)
        .unwrap();
    let small = DownloadOptions {
        max_bytes: 4,
        ..DownloadOptions::default()
    };
    let refused = crate::copy_bundled_asset(
        &lock,
        &platform(),
        &s.bundle,
        &cache,
        &small,
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(refused, Err(DownloadError::TooLarge)),
        "{refused:?}"
    );
    assert!(!cache.join(format!("{ASSET}.verified")).exists());
    println!("over the cap: {refused:?}");

    // Larger than the exact size the lock pins: not used, and offline that is a failure.
    let s = setup();
    let mut longer = bytes.clone();
    longer.extend_from_slice(b"tail");
    ship(&s.bundle, &sha, &longer);
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(
            "https://127.0.0.1:1/long/pkg.tar.gz",
            &bytes,
            &sha,
        )),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let last = follow(demo).await.pop().unwrap();
    assert_eq!(last.reason.as_deref(), Some("download_failed"));
    let log = log_of(&s.root);
    assert!(log.contains("the lock pins"), "{log}");
    println!(
        "longer than the lock's size: {}",
        log.lines().next().unwrap()
    );

    // Contents that break the file list: bundled and downloaded fail the same way.
    let mut broken = lock_value("https://127.0.0.1:1/files-b/pkg.tar.gz", &bytes, &sha);
    broken["assets"][platform()]["files"] =
        serde_json::json!(["pkg/serve", "pkg/blob", "pkg/missing"]);
    let s = setup();
    ship(&s.bundle, &sha, &bytes);
    let registry = bundled_registry(&s.root, parse(&broken), Some(&s.bundle));
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let bundled = follow(demo).await.pop().unwrap();

    let url = "https://127.0.0.1:1/files-d/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    broken["assets"][platform()]["url"] = url.into();
    let s2 = setup();
    let registry = bundled_registry(&s2.root, parse(&broken), None);
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let downloaded = follow(demo).await.pop().unwrap();
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
        (bundled.state, bundled.reason.as_deref()),
        (ComponentState::Failed, Some("install_failed"))
    );
    assert_eq!(
        (bundled.state, bundled.reason.as_deref()),
        (downloaded.state, downloaded.reason.as_deref())
    );
    assert!(!s.root.join("demo/releases/1.0.0").exists());
    println!(
        "file list broken: bundled {:?}, downloaded {:?}",
        bundled.reason, downloaded.reason
    );
}

/// ⑤ `start: background` and not installed: the kernel installs it from the bundled
/// archive and starts it with nobody asking, without a request. Without such an archive
/// it stays `absent` and nothing is downloaded. A bundled archive that does not pass
/// is not used; with no verified cache either the install fails with that archive's own
/// reason, without falling back to the network, and the kernel's call returned at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_background_service_is_installed_from_the_bundle_at_start_and_never_downloaded() {
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let background = |url: &str| {
        let mut value = lock_value(url, &bytes, &sha);
        value["start"] = "background".into();
        parse(&value)
    };

    let s = setup();
    let url = "https://127.0.0.1:1/auto-ok/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &bytes);
    let registry = Arc::new(bundled_registry(&s.root, background(url), Some(&s.bundle)));
    let called = std::time::Instant::now();
    let tasks = registry.start_background();
    assert!(called.elapsed() < Duration::from_millis(200));
    assert_eq!(tasks.len(), 1);
    for task in tasks {
        task.await.unwrap();
    }
    let demo = registry.get("demo").unwrap();
    assert_eq!(
        demo.status().state,
        ComponentState::Ready,
        "{}",
        log_of(&s.root)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    demo.stop().await.unwrap();
    println!("auto install from the bundle: ready, requests 0");

    let s = setup();
    let url = "https://127.0.0.1:1/auto-none/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = Arc::new(bundled_registry(&s.root, background(url), Some(&s.bundle)));
    assert!(registry.start_background().is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let demo = registry.get("demo").unwrap();
    assert_eq!(demo.status().state, ComponentState::Absent);
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    assert!(!s.root.join("demo/cache").exists());

    let s = setup();
    let url = "https://127.0.0.1:1/auto-bad/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let mut other = bytes.clone();
    *other.last_mut().unwrap() ^= 1;
    ship(&s.bundle, &sha, &other);
    let registry = Arc::new(bundled_registry(&s.root, background(url), Some(&s.bundle)));
    let called = std::time::Instant::now();
    let tasks = registry.start_background();
    assert!(called.elapsed() < Duration::from_millis(200));
    for task in tasks {
        task.await.unwrap();
    }
    let status = registry.get("demo").unwrap().status();
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Failed, Some("hash_mismatch"))
    );
    assert!(
        log_of(&s.root).contains("bundled archive not used"),
        "{}",
        log_of(&s.root)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    println!(
        "auto install, bad bundle: {:?} {:?}, requests 0",
        status.state, status.reason
    );
    // The explicit install may still go to the network.
    let demo = registry.get("demo").unwrap();
    demo.begin_install().unwrap();
    let after = follow(demo).await.pop().unwrap().state;
    assert!(
        matches!(
            after,
            ComponentState::Installed | ComponentState::Starting | ComponentState::Ready
        ),
        "{after:?}"
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
    // A `background` component runs once installed (review of #2408, item 4).
    wait_for(demo, ComponentState::Ready).await;
    demo.stop().await.unwrap();
}

/// Writes its environment as JSON to `env.json` in its data directory, then serves.
fn env_script() -> Vec<u8> {
    python::script(
        r#"#!/bin/sh
@PYTHON@ -c 'import json, os; json.dump(dict(os.environ), open("env.json", "w"))'
exec @HTTP_SERVER@ "${1#--port=}"
"#,
    )
}

async fn environment_of(
    env: Option<serde_json::Value>,
) -> (BTreeMap<String, String>, u16, PathBuf) {
    let s = setup();
    let bytes = archive_with(env_script(), 1024);
    let sha = sha256_hex(&bytes);
    let url = format!("https://127.0.0.1:1/env-{}/pkg.tar.gz", env.is_some());
    let (_, _server) = serve(&url, bytes.clone(), Duration::ZERO, None).await;
    let mut value = lock_value(&url, &bytes, &sha);
    if let Some(env) = env {
        value["run"]["env"] = env;
    }
    let registry = bundled_registry(&s.root, parse(&value), None);
    let demo = registry.get("demo").unwrap();
    demo.install().await.unwrap();
    let port = demo.start().await.unwrap().port.unwrap();
    let data = s.root.join("demo/data");
    let seen: BTreeMap<String, String> =
        serde_json::from_str(&fs::read_to_string(data.join("env.json")).unwrap()).unwrap();
    demo.stop().await.unwrap();
    (seen, port, data)
}

/// What `/bin/sh` and the macOS runtime of the dumping process add by themselves.
const SHELL_ADDS: &[&str] = &["PWD", "SHLVL", "_", "OLDPWD", "__CF_USER_TEXT_ENCODING"];

/// ⑦ `run.env` reaches the process with `{port}` and `{data_dir}` filled in; without it
/// the process sees exactly what it saw before: `PATH` (kernel directory first), and
/// `HOME`, `TMPDIR`, `LANG` where the kernel has them.
#[tokio::test(flavor = "multi_thread")]
async fn run_env_reaches_the_process_and_without_it_nothing_changes() {
    let (plain, _, data) = environment_of(None).await;
    let mut expected: BTreeMap<String, String> = ["HOME", "TMPDIR", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
        .collect();
    let path = path_env::module_path(&install_child(), std::env::var_os("PATH")).unwrap();
    expected.insert("PATH".into(), path.to_string_lossy().into_owned());
    let without_shell = |env: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        env.iter()
            .filter(|(k, _)| !SHELL_ADDS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    assert_eq!(without_shell(&plain), expected);
    assert_eq!(plain.get("PWD").map(PathBuf::from), Some(data));
    println!(
        "no run.env: {:?}",
        without_shell(&plain).keys().collect::<Vec<_>>()
    );

    let (seen, port, data) = environment_of(Some(serde_json::json!({
        "A24_TEST_PORT": "http://127.0.0.1:{port}/",
        "A24_TEST_DATA": "{data_dir}/cache",
        "PLAIN": "value with spaces",
    })))
    .await;
    let mut with = expected.clone();
    with.insert("A24_TEST_PORT".into(), format!("http://127.0.0.1:{port}/"));
    with.insert(
        "A24_TEST_DATA".into(),
        format!("{}/cache", data.to_string_lossy()),
    );
    with.insert("PLAIN".into(), "value with spaces".into());
    assert_eq!(without_shell(&seen), with);
    println!(
        "run.env: A24_TEST_PORT={} A24_TEST_DATA={} PLAIN={}",
        seen["A24_TEST_PORT"], seen["A24_TEST_DATA"], seen["PLAIN"]
    );
}

#[test]
fn bundled_name_is_the_pinned_sha_and_asset_name() {
    let value = lock_value("https://127.0.0.1:1/n/pkg.tar.gz", b"abc", &"a".repeat(64));
    let lock = parse(&value);
    let key = platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let asset = lock.asset_for(&key).unwrap();
    assert_eq!(
        crate::bundled_archive_name(asset),
        format!("{}-{ASSET}", "a".repeat(64))
    );
}

fn background_lock(url: &str, bytes: &[u8], sha: &str) -> VerifiedLock {
    let mut value = lock_value(url, bytes, sha);
    value["start"] = "background".into();
    parse(&value)
}

async fn wait_for(component: &ResidentComponent, state: ComponentState) -> ResidentStatus {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = component.status();
        if status.state == state {
            return status;
        }
        assert!(std::time::Instant::now() < deadline, "{status:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// Review of #2408, item 1: a start the kernel makes by itself never downloads. An
/// installed `background` component whose verified archive is gone, with no bundled
/// archive or a bad one, fails at kernel start as `download_failed` without a
/// request; an explicit start may download and recovers.
#[tokio::test(flavor = "multi_thread")]
async fn a_kernel_start_without_its_archive_does_not_download() {
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let mut other = bytes.clone();
    *other.last_mut().unwrap() ^= 1;
    for bad_bundle in [false, true] {
        let s = setup();
        let url = format!("https://127.0.0.1:1/kernel-start-{bad_bundle}/pkg.tar.gz");
        let (requests, _server) = serve(&url, bytes.clone(), Duration::ZERO, None).await;
        // Installed earlier (one request), then the verified cache was lost.
        let first = bundled_registry(&s.root, background_lock(&url, &bytes, &sha), None);
        first.get("demo").unwrap().install().await.unwrap();
        assert_eq!(requests.load(AtomicOrdering::SeqCst), 1);
        fs::remove_dir_all(s.root.join("demo/cache")).unwrap();
        if bad_bundle {
            ship(&s.bundle, &sha, &other);
        }

        let registry = Arc::new(bundled_registry(
            &s.root,
            background_lock(&url, &bytes, &sha),
            Some(&s.bundle),
        ));
        for task in registry.start_background() {
            task.await.unwrap();
        }
        let demo = registry.get("demo").unwrap();
        let status = demo.status();
        assert_eq!(
            (status.state, status.reason.as_deref()),
            (ComponentState::Failed, Some("download_failed")),
            "{}",
            log_of(&s.root)
        );
        assert_eq!(
            requests.load(AtomicOrdering::SeqCst),
            1,
            "the kernel downloaded"
        );
        let log = log_of(&s.root);
        assert!(log.contains("not downloaded: nobody asked"), "{log}");
        println!(
            "kernel start, cache gone, bad bundle {bad_bundle}: {:?} {:?}, requests still 1",
            status.state, status.reason
        );

        // An explicit start may use the network.
        demo.start().await.unwrap();
        assert_eq!(requests.load(AtomicOrdering::SeqCst), 2);
        demo.stop().await.unwrap();
    }
}

/// Review of #2408, item 3: the bundled file must have the lock's `bytes` exactly, also
/// for a GitHub release asset (no `url`, so no external size): shorter and longer are
/// refused before they are read, nothing reaches the cache.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundled_github_asset_is_held_to_the_locks_exact_size() {
    let bytes = archive(16 * 1024);
    let sha = sha256_hex(&bytes);
    let mut value = lock_value("https://127.0.0.1:1/unused", &bytes, &sha);
    let asset = value["assets"][platform()].as_object_mut().unwrap();
    asset.remove("url");
    value["release_url_base"] = "https://github.com/example/demo/releases/download".into();
    value["contract"] =
        serde_json::json!({ "name": "demo-http", "major": 1, "min_minor": 0, "tested": "1.0" });
    let lock = parse(&value);
    assert!(
        crate::download::PinnedAsset::from_verified(&lock, &platform())
            .unwrap()
            .external_bytes
            .is_none(),
        "the fixture must be a GitHub-shaped asset"
    );
    let mut longer = bytes.clone();
    longer.extend_from_slice(b"tail");
    let shorter = bytes[..bytes.len() - 1].to_vec();
    for (case, shipped) in [("longer", longer), ("shorter", shorter)] {
        let s = setup();
        ship(&s.bundle, &sha, &shipped);
        let cache = s.root.join("demo/cache");
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(&cache)
            .unwrap();
        let refused = crate::copy_bundled_asset(
            &lock,
            &platform(),
            &s.bundle,
            &cache,
            &DownloadOptions::default(),
            &CancellationToken::new(),
        )
        .await;
        match &refused {
            Err(DownloadError::BundledSize { found, pinned }) => {
                assert_eq!(
                    (*found, *pinned),
                    (shipped.len() as u64, bytes.len() as u64)
                );
            }
            other => panic!("{case}: {other:?}"),
        }
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0, "{case}");
        println!("{case}: {}", refused.unwrap_err());
    }
}

/// Review of #2408, item 4: an explicit install that is under way when the kernel starts
/// its `background` components no longer leaves the component installed and not running.
/// The kernel's start reaches the lifecycle first and is refused (`installing`); the
/// install, when it ends, starts it.
#[tokio::test(flavor = "multi_thread")]
async fn an_install_that_meets_the_kernel_start_still_ends_running() {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let url = "https://127.0.0.1:1/race/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    let registry = Arc::new(bundled_registry(
        &s.root,
        background_lock(url, &bytes, &sha),
        None,
    ));
    let demo = registry.get("demo").unwrap().clone();
    demo.install().await.unwrap();

    // Hold the lifecycle so the order is fixed: the kernel's start queues first, then an
    // explicit install claims `installing` and queues behind it.
    let hold = demo.op.lock().await;
    let tasks = registry.start_background();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let installer = demo.clone();
    let install = tokio::spawn(async move { installer.install().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(demo.status().state, ComponentState::Installing);
    drop(hold);
    for task in tasks {
        task.await.unwrap();
    }
    install.await.unwrap().unwrap();
    let status = wait_for(&demo, ComponentState::Ready).await;
    println!("install met the kernel start: {:?}", status.state);
    demo.stop().await.unwrap();
}

/// Review of #2408, F1: the kernel brings a component up once per run. Up to `ready`,
/// then stopped by the user: a later kernel start (another `start_background`, the start
/// after an install) leaves it `stopped`.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_the_kernel_brought_it_up_is_kept() {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let url = "https://127.0.0.1:1/kept-stop/pkg.tar.gz";
    let (_, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &bytes);
    let registry = Arc::new(bundled_registry(
        &s.root,
        background_lock(url, &bytes, &sha),
        Some(&s.bundle),
    ));
    for task in registry.start_background() {
        task.await.unwrap();
    }
    let demo = registry.get("demo").unwrap().clone();
    assert_eq!(demo.status().state, ComponentState::Ready);
    demo.stop().await.unwrap();
    assert_eq!(demo.status().state, ComponentState::Stopped);

    for task in registry.start_background() {
        task.await.unwrap();
    }
    let again = demo.start_by_kernel().await;
    assert!(
        matches!(
            again,
            Err(ResidentError::InvalidState(ComponentState::Stopped))
        ),
        "{again:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = demo.status();
    assert_eq!(status.state, ComponentState::Stopped, "{status:?}");
    println!("after the user's stop, kernel starts: {:?}", status.state);
    // An explicit start still runs it.
    assert_eq!(demo.start().await.unwrap().state, ComponentState::Ready);
    demo.stop().await.unwrap();
}

fn spoil_with_symlink(path: &Path) {
    fs::remove_file(path).unwrap();
    std::os::unix::fs::symlink("/dev/null", path).unwrap();
}

fn spoil_unreadable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
}

/// Install from a good bundled archive (so the verified cache exists), start, stop,
/// then spoil the shipped file. A kernel start must reach ready from the cache.
async fn kernel_start_after_the_bundle_is_spoiled(label: &str, spoil: fn(&Path)) {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let url = format!("https://127.0.0.1:1/bundle-unopenable-{label}/pkg.tar.gz");
    let (requests, _server) = serve(&url, bytes.clone(), Duration::ZERO, None).await;
    let shipped = ship(&s.bundle, &sha, &bytes);
    let registry = bundled_registry(
        &s.root,
        parse(&lock_value(&url, &bytes, &sha)),
        Some(&s.bundle),
    );
    let demo = registry.get("demo").unwrap();
    demo.install().await.unwrap();
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0, "{label}");
    demo.start().await.unwrap();
    demo.stop().await.unwrap();
    let before = requests.load(AtomicOrdering::SeqCst);
    spoil(&shipped);
    let started = demo.start_by_kernel().await.unwrap();
    assert_eq!(
        started.state,
        ComponentState::Ready,
        "{label}\n{}",
        log_of(&s.root)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), before, "{label}");
    assert!(
        log_of(&s.root).contains("bundled archive not used"),
        "{label}\n{}",
        log_of(&s.root)
    );
    demo.stop().await.unwrap();
    println!("{label}: kernel start reached ready from the cache, requests {before}");
}

/// A bundled archive that is present but is a symlink is not opened. The kernel's
/// start still uses the verified cache and makes no request.
#[tokio::test(flavor = "multi_thread")]
async fn a_kernel_start_uses_the_cache_when_the_bundled_archive_is_a_symlink() {
    kernel_start_after_the_bundle_is_spoiled("symlink", spoil_with_symlink).await;
}

/// A bundled archive this process cannot read (mode 0000) is not opened. The kernel's
/// start still uses the verified cache and makes no request.
#[tokio::test(flavor = "multi_thread")]
async fn a_kernel_start_uses_the_cache_when_the_bundled_archive_is_unreadable() {
    kernel_start_after_the_bundle_is_spoiled("unreadable", spoil_unreadable).await;
}

/// Short enough that a test sees the retry; production waits are the kernel constants.
const FAST_BRING_UP: BringUpPolicy = BringUpPolicy {
    after_first: Duration::from_millis(200),
    after_second: Duration::from_millis(200),
    after_third: Duration::from_millis(200),
    thereafter: Duration::from_millis(200),
};

fn fast_background(root: &Path, lock: VerifiedLock, bundle: &Path) -> Arc<ResidentRegistry> {
    let mut registry = bundled_registry(root, lock, Some(bundle));
    registry.set_bring_up_policy(FAST_BRING_UP);
    Arc::new(registry)
}

/// The kernel installs a `background` component from a bundled archive that does not
/// pass, then from the same path once the bytes are the pinned ones. The second
/// attempt reaches `ready`. No request either time.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_background_install_is_retried_until_ready() {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let mut bad = bytes.clone();
    *bad.last_mut().unwrap() ^= 1;
    let url = "https://127.0.0.1:1/bring-up-retry/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &bad);
    let registry = fast_background(&s.root, background_lock(url, &bytes, &sha), &s.bundle);
    for task in registry.start_background() {
        task.await.unwrap();
    }
    let demo = registry.get("demo").unwrap().clone();
    let failed = demo.status();
    assert_eq!(
        (failed.state, failed.reason.as_deref()),
        (ComponentState::Failed, Some("hash_mismatch")),
        "{}",
        log_of(&s.root)
    );
    ship(&s.bundle, &sha, &bytes);
    let ready = wait_for(&demo, ComponentState::Ready).await;
    assert_eq!(ready.reason, None, "{ready:?}\n{}", log_of(&s.root));
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    println!("background install retried from the bundle: ready, requests 0");
    demo.stop().await.unwrap();
}

/// The same failure, then a stop: the retry is called off, and a good archive put
/// in place afterwards is not installed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_calls_off_the_background_install_retry() {
    let s = setup();
    let bytes = archive(64 * 1024);
    let sha = sha256_hex(&bytes);
    let mut bad = bytes.clone();
    *bad.last_mut().unwrap() ^= 1;
    let url = "https://127.0.0.1:1/bring-up-stop/pkg.tar.gz";
    let (requests, _server) = serve(url, bytes.clone(), Duration::ZERO, None).await;
    ship(&s.bundle, &sha, &bad);
    let registry = fast_background(&s.root, background_lock(url, &bytes, &sha), &s.bundle);
    for task in registry.start_background() {
        task.await.unwrap();
    }
    let demo = registry.get("demo").unwrap().clone();
    assert_eq!(demo.status().state, ComponentState::Failed);
    // Nothing is on disk yet, so the stop lands on `absent`: an install is still accepted.
    assert_eq!(demo.stop().await.unwrap().state, ComponentState::Absent);
    ship(&s.bundle, &sha, &bytes);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let status = demo.status();
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Absent, None),
        "{status:?}\n{}",
        log_of(&s.root)
    );
    assert_eq!(requests.load(AtomicOrdering::SeqCst), 0);
    assert!(!s.root.join("demo/releases/1.0.0").exists());
    println!("after stop, background install retry: {:?}", status.state);

    // The user can install after that stop.
    let installed = demo.install().await.unwrap();
    assert!(
        s.root.join("demo/releases/1.0.0").exists(),
        "{installed:?}\n{}",
        log_of(&s.root)
    );
    assert_ne!(installed.state, ComponentState::Failed, "{installed:?}");
    let _ = demo.stop().await;
}
