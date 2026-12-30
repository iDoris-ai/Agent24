//! What the generic lifecycle makes of a lock, and nothing else: a fixture lock goes
//! install -> start -> content download -> `ui.url` -> idle stop, and the real
//! `locks/ark.lock.json` is read as data and compared with what the removed private
//! adapter did (literals taken from its tests).
#![allow(clippy::unwrap_used)]

use super::*;
use crate::{ComponentLock, integrity::sha256_hex, lock::platform_key, sign::Unsigned};
use flate2::{Compression, write::GzEncoder};
use std::{fs, os::unix::fs::DirBuilderExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "../../tests/support/python.rs"]
pub(super) mod python;

const ID: &str = "demo";
const ASSET: &str = "pkg-1.0.0.tar.gz";
const FAST: UsageTiming = UsageTiming {
    idle_after: Duration::from_millis(600),
    lease_ttl: Duration::from_millis(1500),
};

/// `cargo test` builds the package's binaries before it runs any test and puts them
/// in the profile directory, which is some level above this test binary.
fn install_child() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("component-install-child"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "component-install-child is not built above {}: run `cargo test -p \
                 agent24-components` without `--lib`",
                exe.display()
            )
        })
}

/// Records its arguments, then serves HTTP on the port it was given.
fn server_script() -> Vec<u8> {
    python::script(
        r#"#!/bin/sh
printf '%s\n' "$@" > args
exec @HTTP_SERVER@ "${2#--port=}"
"#,
    )
}

/// A third-party style archive: a top directory, the program and one more file.
fn archive() -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, body) in [
        ("pkg-1.0.0/serve", server_script()),
        ("pkg-1.0.0/tool", b"tool".to_vec()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(path).unwrap();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append(&header, body.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// A lock in the generic format with every field a resident service can declare. The
/// asset is outside GitHub and unsigned, as a third-party program's is; its address is
/// never reached because the verified cache already holds the archive.
fn fixture_lock(
    platform: &str,
    archive: &[u8],
    sha256: &str,
    content: &[(&str, &[u8])],
) -> ComponentLock {
    let text = |v: &str| serde_json::json!({ "zh": v, "en": v, "th": v });
    let content: Vec<_> = content
        .iter()
        .enumerate()
        .map(|(index, (id, body))| {
            serde_json::json!({
                "id": id, "file": format!("{id}.bin"),
                "url": format!("https://content.invalid/{id}.bin"),
                "bytes": body.len(), "sha256": sha256_hex(body),
                "default": index == 0, "lang": "en",
                "name": text(id), "summary": text("summary"),
            })
        })
        .collect();
    let value = serde_json::json!({
        "schema": 2,
        "id": ID,
        "version": "v1.0.0",
        "source": { "repo": "https://github.com/example/demo", "commit": "0123456789abcdef0123456789abcdef01234567" },
        "signing": { "unsigned": "fixture third-party program" },
        "assets": { platform: {
            "name": ASSET,
            "url": format!("https://127.0.0.1:1/{ASSET}"),
            "bytes": archive.len(),
            "sha256": sha256,
            "files": ["pkg-1.0.0/serve", "pkg-1.0.0/tool"],
            "executables": ["pkg-1.0.0/serve"],
        } },
        "stop_grace_ms": 2000,
        "run": {
            "form": "resident",
            "args": ["--address=127.0.0.1", "--port={port}", "{content_files}"],
            "ready_http_path": "/",
        },
        "content_dir": "library",
        "content": content,
        "ui": { "path": "/reader/" },
        "provides": [],
        "requires": {},
    });
    ComponentLock::parse(&value.to_string()).unwrap()
}

fn options(root: &Path, platform: &str) -> ResidentOptions {
    ResidentOptions {
        root: root.into(),
        child_program: install_child(),
        child_args: Vec::new(),
        platform: platform.into(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(60),
    }
}

fn host_platform() -> String {
    platform_key(std::env::consts::OS, std::env::consts::ARCH).unwrap()
}

fn seed_cache(root: &Path, archive: &[u8]) {
    let cache = root.join(ID).join("cache");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&cache)
        .unwrap();
    fs::write(cache.join(format!("{ASSET}.verified")), archive).unwrap();
}

/// Serve `body` to every request on a loopback port, and return the address.
async fn serve(body: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/item.bin", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).await.unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
    });
    (url, task)
}

async fn answers(url: &str) -> bool {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

async fn wait_content(component: &ResidentComponent, id: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = component.content_status().unwrap();
        assert!(status.last_error.is_none(), "{:?}", status.last_error);
        if status
            .items
            .iter()
            .any(|item| item.id == id && item.installed)
            && status.download.is_none()
        {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "{status:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_generic_lock_installs_starts_downloads_content_shows_its_ui_and_idles_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = host_platform();
    let archive = archive();
    let (first, second) = (b"first content".to_vec(), b"second".to_vec());
    let mut lock = fixture_lock(
        &platform,
        &archive,
        &sha256_hex(&archive),
        &[("first", &first), ("second", &second)],
    );
    // A parsed lock only takes https content addresses; the fixture source is local.
    let (url, source) = serve(first.clone()).await;
    lock.content[0].url = url;
    seed_cache(&root, &archive);
    let mut registry = ResidentRegistry::new(
        vec![VerifiedLock::for_test(lock)],
        &options(&root, &platform),
    );
    registry.set_usage_timing(FAST);
    let demo = registry.get(ID).unwrap().clone();
    let base = root.join(ID);

    // Everything below comes from the lock: nothing was declared to the registry.
    assert_eq!(demo.status().state, ComponentState::Absent);
    assert_eq!(demo.start_mode(), Start::OnDemand);
    let listed = demo.content_status().unwrap();
    assert_eq!(listed.items.len(), 2);
    assert!(listed.items[0].default && !listed.items[1].default);
    assert!(listed.items.iter().all(|item| !item.installed));

    // Install: unpacked as the archive lays it out, under `releases/<version>/`.
    assert_eq!(
        demo.install().await.unwrap().state,
        ComponentState::Installed
    );
    assert_eq!(
        fs::read(base.join("releases/1.0.0/pkg-1.0.0/serve")).unwrap(),
        server_script()
    );
    assert_eq!(
        fs::read(base.join("releases/1.0.0/pkg-1.0.0/tool")).unwrap(),
        b"tool"
    );

    // `{content_files}` with nothing installed: refused, and nothing was spawned.
    assert!(matches!(demo.start().await, Err(ResidentError::NoContent)));
    let refused = demo.status();
    assert_eq!(refused.state, ComponentState::Installed);
    assert_eq!(refused.reason.as_deref(), Some(NO_CONTENT));
    assert!(!base.join("data/args").exists());

    // Content download into the lock's `content_dir`.
    demo.start_content_download("first").unwrap();
    wait_content(&demo, "first").await;
    let file = base.join("library/first.bin");
    assert_eq!(fs::read(&file).unwrap(), first);

    // Start: the lock's arguments, one per installed content file, and `ui.url`.
    let ready = demo.start().await.unwrap();
    assert_eq!(ready.state, ComponentState::Ready);
    let port = ready.port.unwrap();
    assert_eq!(
        fs::read_to_string(base.join("data/args")).unwrap(),
        format!("--address=127.0.0.1\n--port={port}\n{}\n", file.display())
    );
    let ui = ready.ui.unwrap().url;
    assert_eq!(ui, format!("http://127.0.0.1:{port}/reader/"));
    assert!(answers(&ui).await);

    // Nothing holds it: the idle pass stops it, and the address goes away.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while registry.stop_idle().await == 0 {
        assert!(std::time::Instant::now() < deadline, "{:?}", demo.status());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stopped = demo.status();
    assert_eq!(stopped.state, ComponentState::Stopped);
    assert_eq!(stopped.reason.as_deref(), Some(IDLE_STOPPED));
    assert_eq!((stopped.port, stopped.ui), (None, None));
    assert!(!answers(&ui).await);
    source.abort();
}

/// Reverse control for the install above: the same archive in the cache, one digit of
/// the lock's digest changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_asset_digest_in_the_lock_fails_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = host_platform();
    let archive = archive();
    let good = sha256_hex(&archive);
    let flipped = if good.starts_with('0') { "1" } else { "0" };
    let wrong = format!("{flipped}{}", &good[1..]);
    seed_cache(&root, &archive);
    let registry = ResidentRegistry::new(
        vec![VerifiedLock::for_test(fixture_lock(
            &platform,
            &archive,
            &wrong,
            &[("first", b"x")],
        ))],
        &options(&root, &platform),
    );
    let demo = registry.get(ID).unwrap();
    // The cached bytes do not match, and the lock's address answers nothing.
    assert!(matches!(
        demo.install().await,
        Err(ResidentError::Download(_))
    ));
    assert_eq!(demo.status().state, ComponentState::Failed);
    assert!(!root.join(ID).join("releases").exists());
    assert!(
        !root
            .join(ID)
            .join(format!("cache/{ASSET}.verified"))
            .exists()
    );
    assert!(matches!(
        demo.start().await,
        Err(ResidentError::Start(_) | ResidentError::Download(_) | ResidentError::NoContent)
    ));
    assert_ne!(demo.status().state, ComponentState::Ready);
}

/// COMPONENT-SPEC-v1 甲.7 J-4, with a fixture: a data directory left by an earlier
/// private layout (`runtime/` with a marker, content already in `library/`). The
/// program is installed once more by the lock; the content is used where it is.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_layout_keeps_its_content_and_installs_the_program_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("components");
    let platform = host_platform();
    let archive = archive();
    let first = b"first content".to_vec();
    let base = root.join(ID);
    let old_program = base.join("runtime/pkg-1.0.0/serve");
    // Created with the default mode, as the earlier code did.
    fs::create_dir_all(old_program.parent().unwrap()).unwrap();
    fs::write(&old_program, b"old").unwrap();
    fs::write(base.join("runtime/.installed.json"), br#"{"sha256":"x"}"#).unwrap();
    let file = base.join("library/first.bin");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &first).unwrap();
    let written = fs::metadata(&file).unwrap().modified().unwrap();
    seed_cache(&root, &archive);

    // The content address is never reachable: a second download would fail the test.
    let lock = fixture_lock(
        &platform,
        &archive,
        &sha256_hex(&archive),
        &[("first", &first)],
    );
    let registry = ResidentRegistry::new(
        vec![VerifiedLock::for_test(lock)],
        &options(&root, &platform),
    );
    let demo = registry.get(ID).unwrap();
    assert_eq!(demo.status().state, ComponentState::Absent);
    let content = demo.content_status().unwrap();
    assert!(content.items[0].installed);
    let again = demo.start_content_download("first").unwrap();
    assert!(again.download.is_none() && again.last_error.is_none());

    demo.install().await.unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&base).unwrap().permissions().mode() & 0o7777,
            0o700
        );
    }
    let ready = demo.start().await.unwrap();
    demo.stop().await.unwrap();
    assert_eq!(
        fs::read_to_string(base.join("data/args")).unwrap(),
        format!(
            "--address=127.0.0.1\n--port={}\n{}\n",
            ready.port.unwrap(),
            file.display()
        )
    );
    assert_eq!(fs::read(&file).unwrap(), first);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), written);
    assert!(!base.join(".dl").exists());
    // The earlier directory is not touched.
    assert_eq!(fs::read(&old_program).unwrap(), b"old");
}

const ARK_LOCK: &str = include_str!("../../../../../locks/ark.lock.json");

/// `(id, file, bytes, sha256, default, lang)` as the private lock carried them.
const ARK_CONTENT: [(&str, &str, u64, &str, bool, &str); 8] = [
    (
        "zh-medicine",
        "wikipedia_zh_medicine_maxi_2026-12.zim",
        458_712_933,
        "49a6d61ce3ab500fd31de5b3ee158751e8c218f11a20d787db32227b49e77190",
        true,
        "zh",
    ),
    (
        "post-disaster",
        "zimgit-post-disaster_en_2024-05.zim",
        644_665_513,
        "0ba9bb358b768b94eb0d7920752fe356bf097de514ee61843f3a4da6cce174f8",
        true,
        "en",
    ),
    (
        "medicine",
        "zimgit-medicine_en_2024-08.zim",
        70_179_585,
        "a86c31b93e9800aae2cd812ef18cbf9c087a7537784c62fbc259db7f9f9d18c0",
        true,
        "en",
    ),
    (
        "water",
        "zimgit-water_en_2024-08.zim",
        20_924_451,
        "392c7bc970a44fddd61dd17f6eabf1f4e21936f2d5c27c83093e1dc475cb56b6",
        true,
        "en",
    ),
    (
        "survivors",
        "survivors_en_all_maxi_2026-12.zim",
        94_953_430,
        "9748180941e5fa65b336d1a4f0080dd405d64052d13e60ed998fc0e0a89442e6",
        true,
        "en",
    ),
    (
        "ready-gov",
        "ready.gov_en_all_2026-10.zim",
        2_063_895_408,
        "c88ce03db2a6dd855c1075d87abb6dceac678718e0dd3fa7912009469b9ca225",
        false,
        "en",
    ),
    (
        "trueprepper",
        "trueprepper.com_en_all_2026-05.zim",
        1_423_584_895,
        "64ddae8ca29ca24db23fae403f12af510f3f3119e09933974e91c899b41be940",
        false,
        "en",
    ),
    (
        "en-medicine",
        "wikipedia_en_medicine_nopic_2026-10.zim",
        1_047_708_415,
        "718fadad40b3491be3fa8f95181a948e4d726f97a79a14e0ef1b90c6b2b03625",
        false,
        "en",
    ),
];

/// `(platform, url, bytes, sha256, program)` as the private lock carried them.
const ARK_ASSETS: [(&str, &str, u64, &str, &str); 2] = [
    (
        "darwin-arm64",
        "https://download.kiwix.org/release/kiwix-tools/kiwix-tools_macos-arm64-4.0.0.tar.gz",
        9_962_585,
        "05517a349f61a4166e8311ed2c7dff067e9055d6c91016c8e10918e4be1f4af9",
        "kiwix-tools_macos-arm64-4.0.0/kiwix-serve",
    ),
    (
        "darwin-x64",
        "https://download.kiwix.org/release/kiwix-tools/kiwix-tools_macos-x86_64-4.0.0.tar.gz",
        10_650_561,
        "ee5cc55bbfc19e53de363f7522d766327e2ffe7ce1c51a5dfa780dd7268c0fa4",
        "kiwix-tools_macos-x86_64-4.0.0/kiwix-serve",
    ),
];

fn ark(root: &Path, platform: &str) -> ResidentRegistry {
    ResidentRegistry::new(
        vec![VerifiedLock::embedded(ARK_LOCK).unwrap()],
        &ResidentOptions {
            child_program: "/usr/bin/false".into(),
            ..options_without_child(root, platform)
        },
    )
}

fn options_without_child(root: &Path, platform: &str) -> ResidentOptions {
    ResidentOptions {
        root: root.into(),
        child_program: PathBuf::new(),
        child_args: Vec::new(),
        platform: platform.into(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(1),
    }
}

#[test]
fn the_ark_lock_gives_the_generic_lifecycle_what_the_private_adapter_did() {
    let dir = tempfile::tempdir().unwrap();
    let lock = VerifiedLock::embedded(ARK_LOCK).unwrap();
    assert_eq!((lock.id.as_str(), lock.version.as_str()), ("ark", "v4.0.0"));

    // Download address, file name, size and digest; the program that is run.
    for (platform, url, bytes, sha256, program) in ARK_ASSETS {
        let pinned = crate::PinnedAsset::from_verified(&lock, platform).unwrap();
        assert_eq!(pinned.url, url);
        assert_eq!(pinned.name, url.rsplit('/').next().unwrap());
        assert_eq!(pinned.sha256, sha256);
        assert_eq!(pinned.external_bytes, Some(bytes));
        let asset = lock.asset_for(platform).unwrap();
        assert_eq!(asset.executables[0], program);
        // The archive's own top directory is kept when it is unpacked.
        let top = program.split('/').next().unwrap();
        assert!(asset.files.iter().all(|f| f.split('/').next() == Some(top)));
        assert!(ark(dir.path(), platform).get("ark").is_some());
    }
    // A third-party program: no team, accepted on digest and size.
    let signing = lock.signing.as_ref().unwrap();
    assert!(signing.unsigned.is_some() && signing.macos_team_id.is_empty());

    // Start, readiness, the reader and when it runs.
    let run = lock.run.as_ref().unwrap();
    assert_eq!(
        run.args,
        ["--address=127.0.0.1", "--port={port}", "{content_files}"]
    );
    assert_eq!(run.ready_http_path, "/");
    assert_eq!(lock.ui.as_ref().unwrap().path, "/");
    assert_eq!(lock.start, Start::OnDemand);
    assert_eq!(lock.stop_grace_ms, None);

    // The content list: 8 items, 5 by default, in `library/`.
    assert_eq!(lock.content_dir(), "library");
    let registry = ark(dir.path(), "darwin-arm64");
    let status = registry.get("ark").unwrap().content_status().unwrap();
    assert_eq!(status.items.len(), 8);
    assert_eq!(status.items.iter().filter(|item| item.default).count(), 5);
    for ((id, file, bytes, sha256, default, lang), (view, item)) in ARK_CONTENT
        .into_iter()
        .zip(status.items.iter().zip(&lock.content))
    {
        assert_eq!(
            (
                view.id.as_str(),
                view.file.as_str(),
                view.bytes,
                view.default
            ),
            (id, file, bytes, default)
        );
        assert_eq!(view.lang.as_deref(), Some(lang));
        assert_eq!(item.sha256, sha256);
        assert!(item.url.starts_with("https://download.kiwix.org/zim/"));
        assert!(item.url.ends_with(file));
        assert!(!view.installed);
    }
    assert_eq!(status.items[0].name.zh, "中文医学百科");
    assert_eq!(status.items[0].name.en, "Chinese Medical Encyclopedia");

    // No asset for this platform: listed as unsupported, not registered.
    let linux = ark(dir.path(), "linux-x64");
    assert!(linux.get("ark").is_none());
    assert_eq!(linux.unsupported().collect::<Vec<_>>(), ["ark"]);
}

/// The arguments the removed adapter's `u6` test expected, as literals: only complete
/// files the lock names are passed, in the lock's order.
#[test]
fn the_ark_lock_expands_to_the_same_arguments_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let registry = ark(dir.path(), "darwin-arm64");
    let ark = registry.get("ark").unwrap();
    let library = dir.path().join("ark/library");
    fs::create_dir_all(&library).unwrap();
    let sized = |file: &str, bytes: u64| {
        fs::File::create(library.join(file))
            .unwrap()
            .set_len(bytes)
            .unwrap();
    };
    sized("zimgit-water_en_2024-08.zim", 20_924_451);
    sized("wikipedia_zh_medicine_maxi_2026-12.zim", 458_712_933);
    fs::write(library.join("zimgit-medicine_en_2024-08.zim"), b"partial").unwrap();
    fs::write(library.join("unknown.zim"), b"extra").unwrap();

    let data = dir.path().join("ark/data");
    let args: Vec<String> = ark
        .launch_args(4242, &data)
        .into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect();
    assert_eq!(
        args,
        [
            "--address=127.0.0.1".to_owned(),
            "--port=4242".to_owned(),
            format!(
                "{}/ark/library/wikipedia_zh_medicine_maxi_2026-12.zim",
                dir.path().display()
            ),
            format!(
                "{}/ark/library/zimgit-water_en_2024-08.zim",
                dir.path().display()
            ),
        ]
    );
}

/// J-4 with the real lock: a 0.7.15 data directory (`runtime/` with its marker and a
/// downloaded pack). The pack is installed content and is not fetched again; the
/// program is not adopted, so the component is `absent` until it is installed by lock.
#[tokio::test]
async fn an_installed_0_7_15_directory_keeps_its_packs_under_the_ark_lock() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ark");
    let (_, _, _, sha256, program) = ARK_ASSETS[0];
    let binary = home.join("runtime").join(program);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, b"#!/bin/sh\n").unwrap();
    fs::write(
        home.join("runtime/.installed.json"),
        serde_json::json!({ "sha256": sha256 }).to_string(),
    )
    .unwrap();
    let (id, file, bytes, ..) = ARK_CONTENT[0];
    let zim = home.join("library").join(file);
    fs::create_dir_all(zim.parent().unwrap()).unwrap();
    fs::File::create(&zim).unwrap().set_len(bytes).unwrap();
    let written = fs::metadata(&zim).unwrap().modified().unwrap();

    let registry = ark(dir.path(), "darwin-arm64");
    let ark = registry.get("ark").unwrap();
    assert_eq!(ark.status().state, ComponentState::Absent);
    let content = ark.content_status().unwrap();
    assert!(content.items[0].installed);
    assert_eq!(
        content.items.iter().filter(|item| item.installed).count(),
        1
    );
    // Asking for an installed pack starts no transfer.
    let again = ark.start_content_download(id).unwrap();
    assert!(again.download.is_none() && again.last_error.is_none());
    assert!(!home.join(".dl").exists());
    assert_eq!(fs::metadata(&zim).unwrap().modified().unwrap(), written);
    assert_eq!(fs::metadata(&zim).unwrap().len(), bytes);
    assert!(binary.is_file());
}

/// The component directory can exist before the installation (content first), made
/// with the default mode. One that is ours and closed to other writers is tightened to
/// 0700 and the install goes on; one that others can write to is refused as it is.
#[tokio::test(flavor = "multi_thread")]
async fn install_closes_an_owned_directory_and_refuses_one_others_can_write() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let platform = host_platform();
    let archive = archive();
    let sha256 = sha256_hex(&archive);
    for (before, accepted) in [(0o755, true), (0o750, true), (0o775, false), (0o757, false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("components");
        let base = root.join(ID);
        // Content first: the directory and a content file, then the cache.
        fs::create_dir_all(base.join("library")).unwrap();
        fs::write(base.join("library/first.bin"), b"x").unwrap();
        seed_cache(&root, &archive);
        fs::set_permissions(&base, fs::Permissions::from_mode(before)).unwrap();
        let registry = ResidentRegistry::new(
            vec![VerifiedLock::for_test(fixture_lock(
                &platform,
                &archive,
                &sha256,
                &[("first", b"x")],
            ))],
            &options(&root, &platform),
        );
        let demo = registry.get(ID).unwrap();
        let result = demo.install().await;
        if accepted {
            assert_eq!(
                result.unwrap().state,
                ComponentState::Installed,
                "{before:o}"
            );
            assert_eq!(mode(&base), 0o700, "{before:o}");
            assert!(base.join("releases/1.0.0/pkg-1.0.0/serve").is_file());
        } else {
            assert!(
                matches!(result, Err(ResidentError::Download(DownloadError::Io(_)))),
                "{before:o}: {result:?}"
            );
            assert_eq!(mode(&base), before, "{before:o}");
            assert_eq!(demo.status().state, ComponentState::Failed);
            assert!(!base.join("releases").exists());
        }
    }
}

/// A resident fixture lock called `id` that provides `capabilities`.
fn providing(id: &str, capabilities: &[&str]) -> VerifiedLock {
    let archive = archive();
    let mut lock = fixture_lock(&host_platform(), &archive, &sha256_hex(&archive), &[]);
    lock.id = id.to_owned();
    lock.provides = capabilities
        .iter()
        .map(|c| serde_json::from_value(serde_json::json!({ "id": c })).unwrap())
        .collect();
    VerifiedLock::for_test(lock)
}

#[test]
fn a_provider_is_found_by_capability_not_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let registry = ResidentRegistry::new(
        vec![
            providing("zeta", &["chat-in", "shared"]),
            providing("alpha", &["shared"]),
            providing("mid", &[]),
        ],
        &options_without_child(dir.path(), &host_platform()),
    );
    let id = |cap: &str| registry.provider(cap).map(|c| c.lock().id.clone());
    assert_eq!(id("chat-in").as_deref(), Some("zeta"));
    // Declared by two: the first by id.
    assert_eq!(id("shared").as_deref(), Some("alpha"));
    // Declared by none, and a component's own id is not a capability.
    assert_eq!(id("nothing"), None);
    assert_eq!(id("mid"), None);
}

/// A loopback server that records the head of one request and answers `answer`.
async fn record_one(answer: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).await.unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let _ = stream.write_all(answer.as_bytes()).await;
        String::from_utf8_lossy(&head).into_owned()
    });
    (port, task)
}

#[tokio::test]
async fn an_endpoint_call_carries_the_secret_and_a_loopback_host() {
    let (port, head) =
        record_one("HTTP/1.1 418 I'm a teapot\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno")
            .await;
    let endpoint = Endpoint::for_test(port, Some("s3cret"));
    let answer = endpoint
        .call("GET", "/v1/x?a=1", None, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (418, b"no".as_slice())
    );
    let head = head.await.unwrap().to_ascii_lowercase();
    assert!(head.starts_with("get /v1/x?a=1 http/1.1\r\n"), "{head}");
    assert!(
        head.contains(&format!("host: 127.0.0.1:{port}\r\n")),
        "{head}"
    );
    assert!(head.contains("authorization: bearer s3cret\r\n"), "{head}");
}

#[tokio::test]
async fn an_endpoint_call_tells_unreachable_from_timeout() {
    // A port nothing listens on.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let err = Endpoint::for_test(port, None)
        .call("GET", "/", None, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Unreachable(_)), "{err:?}");

    // Accepts but never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let _hold = tokio::spawn(async move {
        let _conn = listener.accept().await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let err = Endpoint::for_test(port, None)
        .call(
            "POST",
            "/",
            Some(b"{}".to_vec()),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CallError::Timeout);
}
