#![allow(clippy::unwrap_used)]

use super::*;
use crate::{ComponentState, SignatureVerifier, SigningRequirement, sign::Unsigned};
use flate2::{Compression, write::GzEncoder};
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FAKE: &str = r#"#!/usr/bin/env python3
import http.server,json,os,sys
assert sys.argv[1] == os.path.join(os.getcwd(),'app/prebundled/agent24-headless.cjs')
assert sys.argv[2] == '--config'
c=json.load(open(sys.argv[3]))
assert c['protocol']==2 and c['resourceSafeBase']==os.getcwd()
assert c['resourceRoot']==os.path.join(os.getcwd(),'open-design')
assert os.path.samefile(sys.argv[0],c['runtimeExecutable'])
assert os.path.isdir(c['dataRoot']) and os.path.isdir(c['runtimeRoot'])
with open(os.path.join(c['runtimeRoot'],'observed-group'),'w') as f:
 f.write(str(os.getpgrp()))
assert os.environ['ELECTRON_RUN_AS_NODE']=='1'
assert os.environ['AGENT24_BIN'].endswith('/backend/agent24')
assert not any(k.upper().startswith('A24_') for k in os.environ)
class Ready(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  self.send_response(204 if self.path=='/api/ready' else 404)
  self.end_headers()
s=http.server.HTTPServer(('127.0.0.1',0),Ready)
origin='http://127.0.0.1:'+str(s.server_port)
print(json.dumps(dict(type='ready',protocol=2,instanceId='a',pinVersion=c['pinVersion'],
 webOrigin=origin,daemonOrigin=origin,ownership=dict(ownerPid=os.getpid(),kind='process-tree'))),flush=True)
s.serve_forever()
"#;

fn fixture(root: &Path) -> (OpenDesign, ResidentOptions) {
    let resources = root.join("Agent24.app/Contents/Resources");
    fs::create_dir_all(resources.join("backend")).unwrap();
    let opts = ResidentOptions {
        root: root.join("components"),
        platform: "darwin-arm64".into(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(4),
        child_program: resources.join("backend/agent24d"),
        child_args: vec![],
    };

    let runtime = resources
        .parent()
        .unwrap()
        .join("Frameworks/Agent24 Helper.app/Contents/MacOS/Agent24 Helper");
    fs::create_dir_all(runtime.parent().unwrap()).unwrap();
    fs::write(&runtime, FAKE).unwrap();
    set_unix_mode(&runtime, 0o755).unwrap();
    fs::write(resources.join("backend/agent24"), "").unwrap();
    let digest = sha256_hex(b"test");
    let manifest = json!({"version":"0.26.1","odSha":"f5beffcb43f473db26e0127db901127a5db7256d",
        "platform":"darwin","arch":"arm64","size":4,"sha256":digest,
        "url":format!("https://github.com/iDoris-ai/Agent24/releases/download/v1.0.0/open-design-0.26.1-f5beffc-darwin-arm64-{}.tar.gz",&digest[..12])});
    fs::write(
        resources.join("open-design-component.json"),
        manifest.to_string(),
    )
    .unwrap();
    let mut loaded = OpenDesign::embedded(&opts).unwrap();
    loaded.state = root.join("creative/open-design");
    (loaded, opts)
}

fn component(od: OpenDesign, opts: ResidentOptions) -> Arc<crate::ResidentComponent> {
    crate::ResidentComponent::with_closing(
        super::super::ResidentLock::OpenDesign(Box::new(od)),
        opts,
        Arc::default(),
    )
    .unwrap()
}

fn tree(root: &Path) {
    for dir in TREES {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for path in REQUIRED {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), br#"{"version":"0.26.1"}"#).unwrap();
    }
}

#[tokio::test]
async fn adopts_desktop_tree_without_download_and_runs_headless() {
    let dir = tempfile::tempdir().unwrap();
    let (mut od, opts) = fixture(dir.path());
    let install = opts.root.join("open-design/f5beffc-darwin-arm64");
    tree(&install);
    let mut hashes = json!({});
    for path in ENTRIES {
        hashes[path] = json!(sha256_hex(br#"{"version":"0.26.1"}"#));
    }
    fs::write(
        install.join(".agent24-component.json"),
        json!({"sha256":sha256_hex(b"test"),"entrySha256":hashes}).to_string(),
    )
    .unwrap();
    od.asset.as_mut().unwrap().url = "http://127.0.0.1:0/never".into();
    let config = od.state.join("agent24-headless.json");
    let pgid = od.state.join("runtime/open-design.pgid");
    let c = component(od, opts);
    assert_eq!(c.status().state, ComponentState::Installed);
    assert!(!config.exists());
    c.install().await.unwrap();
    fs::create_dir_all(pgid.parent().unwrap()).unwrap();
    fs::write(
        &pgid,
        rustix::process::getpgrp().as_raw_nonzero().to_string(),
    )
    .unwrap();
    let busy = c.start().await;
    if busy.is_ok() {
        c.stop().await.unwrap();
    }
    assert!(matches!(
        busy,
        Err(ResidentError::Install(InstallError::Busy))
    ));
    fs::remove_file(&pgid).unwrap();
    let ready = c.start().await.unwrap();
    let record = fs::read_to_string(&pgid);
    let mode = fs::metadata(&pgid);
    let duplicate = c.start().await;
    let stopped = c.stop().await.unwrap();
    assert_eq!(
        record.unwrap(),
        fs::read_to_string(pgid.with_file_name("observed-group")).unwrap()
    );
    assert_eq!(mode.unwrap().mode() & 0o777, 0o600);
    assert!(!pgid.exists());
    assert!(matches!(
        duplicate,
        Err(ResidentError::InvalidState(ComponentState::Ready))
    ));
    assert!(ready.port.is_some());
    assert_eq!(stopped.state, ComponentState::Stopped);
    assert_eq!(stopped.port, None);
    assert_eq!(fs::metadata(config).unwrap().mode() & 0o777, 0o600);
    fs::write(install.join(ENTRIES[1]), "changed").unwrap();
    assert!(matches!(
        c.start().await,
        Err(ResidentError::Install(InstallError::HashMismatch(_)))
    ));
}

#[test]
fn rejects_wrong_release() {
    let dir = tempfile::tempdir().unwrap();
    let (od, opts) = fixture(dir.path());
    let m = od.asset.as_ref().unwrap();
    let path = od.resources.join("open-design-component.json");
    let mut outside = opts.clone();
    outside.child_program = od.resources.join("bin/agent24d");
    assert!(OpenDesign::embedded(&outside).unwrap().asset.is_none());
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (field, value) in [
        ("version", json!("0.0.0")),
        ("odSha", json!("0".repeat(40))),
        ("arch", json!("x64")),
        ("platform", json!("linux")),
        (
            "sha256",
            json!(format!("{}! {}", &m.sha256[..12], "0".repeat(49))),
        ),
        ("size", json!(0)),
        ("url", json!(m.url.replace("iDoris-ai", "other"))),
        ("url", json!(m.url.replace("f5beffc", "abcdefg"))),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        fs::write(&path, changed.to_string()).unwrap();
        assert!(
            OpenDesign::embedded(&opts).unwrap().asset.is_none(),
            "{field}"
        );
    }
}

#[test]
fn rejects_unowned_ready_line() {
    let ready = json!({"type":"ready","protocol":2,"instanceId":"a","pinVersion":"0.26.1",
        "webOrigin":"http://127.0.0.1:3000","daemonOrigin":"http://127.0.0.1:4000",
        "ownership":{"ownerPid":12,"kind":"process-tree"}});
    let parse = |v: Value| parse_ready(&v.to_string(), "0.26.1", 12);
    assert_eq!(parse(ready.clone()).unwrap(), 3000);
    for (key, value) in [
        ("protocol", json!(1)),
        ("type", json!("other")),
        ("extra", json!(1)),
        ("instanceId", json!("")),
        ("instanceId", json!("a b")),
        ("pinVersion", json!("old")),
        ("ownership", json!({"kind":"process-tree","ownerPid":13})),
        ("ownership", json!({"kind":"other","ownerPid":12})),
        (
            "ownership",
            json!({"kind":"process-tree","ownerPid":12,"x":1}),
        ),
        ("webOrigin", json!("http://127.0.0.1:123/path")),
        ("daemonOrigin", json!("https://127.0.0.1:3000")),
        ("webOrigin", json!("http://other:3000")),
        ("webOrigin", json!("http://127.0.0.1:0")),
    ] {
        let mut changed = ready.clone();
        changed[key] = value;
        assert!(parse(changed).is_err(), "{key}");
    }
}

struct Reject;
impl SignatureVerifier for Reject {
    fn verify(&self, path: &Path, required: &SigningRequirement) -> Result<(), InstallError> {
        assert!(path.ends_with("Agent24.app"));
        assert_eq!(required.team_id, "HYAP444FN9");
        Err(InstallError::SignatureMismatch)
    }
}

#[tokio::test]
async fn requires_signed_bundle_for_install_and_start() {
    let dir = tempfile::tempdir().unwrap();
    let (mut od, mut opts) = fixture(dir.path());
    od.asset.as_mut().unwrap().url = "http://127.0.0.1:0/never".into();
    opts.verifier = Arc::new(Reject);
    let c = component(od, opts);
    assert!(matches!(
        c.install().await,
        Err(ResidentError::Install(InstallError::SignatureMismatch))
    ));
    assert!(matches!(
        c.start().await,
        Err(ResidentError::Install(InstallError::SignatureMismatch))
    ));
}

#[test]
fn filters_host_environment() {
    assert!(!pass_env("A24_HOST"));
    assert!(!pass_env("a24_HOST"));
    assert!(pass_env("PATH"));
}

#[test]
fn requires_safe_ancestry() {
    assert!(safe_ancestor(0, 0o1777));
    assert!(!safe_ancestor(u32::MAX, 0o700));
    assert!(!safe_ancestor(0, 0o775));
    assert!(!safe_ancestor(0, 0o702));
}

#[tokio::test]
async fn bounds_first_line() {
    let msg = json!({"type":"ready","protocol":2,"instanceId":"a","pinVersion":"0.26.1",
        "webOrigin":"http://127.0.0.1:3000","daemonOrigin":"http://127.0.0.1:4000",
        "ownership":{"ownerPid":12,"kind":"process-tree"}})
    .to_string();
    let oversized = format!("{msg:16384}\n");
    for data in [oversized, msg] {
        assert!(
            read_ready(&mut data.as_bytes(), "0.26.1", 12)
                .await
                .is_err()
        );
    }
}

fn archive(root: &Path, case: &str) -> Vec<u8> {
    let source = tempfile::tempdir_in(root).unwrap();
    tree(source.path());
    let app = source.path().join("app");
    set_unix_mode(&app.join("package.json"), 0o755).unwrap();
    match case {
        "version" => fs::write(app.join("package.json"), r#"{"version":"other"}"#).unwrap(),
        "missing" => fs::remove_file(source.path().join(REQUIRED[1])).unwrap(),
        "tree" => fs::remove_dir(source.path().join(TREES[1])).unwrap(),
        "absolute" => symlink("/app/package.json", app.join("link")).unwrap(),
        "outside" => symlink("../../outside", app.join("link")).unwrap(),
        "nested" => {
            symlink("package.json", app.join("link")).unwrap();
            symlink("link", app.join("other")).unwrap();
        }
        _ => symlink("package.json", app.join("link")).unwrap(),
    }
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    tar.follow_symlinks(false);
    for name in TREES {
        let path = source.path().join(name);
        if path.exists() {
            tar.append_dir_all(name, path).unwrap();
        }
    }
    if matches!(case, "hardlink" | "fifo" | "escape" | "unknown") {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(0);
        let path = match case {
            "hardlink" => {
                header.set_entry_type(tar::EntryType::Link);
                header.set_link_name("app/package.json").unwrap();
                "app/bad"
            }
            "fifo" => {
                header.set_entry_type(tar::EntryType::Fifo);
                "app/bad"
            }
            "unknown" => "unexpected",
            _ => "app/../bad",
        };
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        tar.append(&header, io::empty()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn valid_archive(dir: &Path) -> fs::File {
    let mut file = tempfile::tempfile_in(dir).unwrap();
    file.write_all(&archive(dir, "ok")).unwrap();
    io::Seek::rewind(&mut file).unwrap();
    file
}

#[test]
fn renames_writable_stage_before_making_install_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let asset = fixture(dir.path()).0.asset.unwrap();
    let mut writable = false;
    asset
        .unpack_with_rename(dir.path(), valid_archive(dir.path()), |from, to| {
            writable = from.metadata()?.mode() & 0o200 != 0;
            fs::rename(from, to)
        })
        .unwrap();
    let dest = asset.directory(dir.path());
    let mode = dest.metadata().unwrap().mode();
    tree_modes(&dest, false).unwrap();
    assert!(writable, "macOS 15 requires a writable source at rename");
    assert_eq!(mode & 0o222, 0);
}

#[test]
fn failed_rename_cleans_read_only_stage() {
    let dir = tempfile::tempdir().unwrap();
    let asset = fixture(dir.path()).0.asset.unwrap();
    let base = tempfile::tempdir_in(dir.path()).unwrap();
    let result = asset.unpack_with_rename(base.path(), valid_archive(dir.path()), |from, _| {
        tree_modes(from, true)?;
        Err(io::ErrorKind::PermissionDenied.into())
    });
    let empty = fs::read_dir(base.path()).unwrap().next().is_none();
    tree_modes(base.path(), false).unwrap();
    assert!(
        matches!(result, Err(InstallError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied)
    );
    assert!(empty, "failed publication left staging files behind");
}

#[test]
fn refuses_unsafe_archives_before_publish() {
    let dir = tempfile::tempdir().unwrap();
    let (od, _) = fixture(dir.path());
    let asset = od.asset.unwrap();
    for case in [
        "absolute", "outside", "nested", "hardlink", "fifo", "escape", "unknown", "tree",
        "missing", "version",
    ] {
        let mut file = tempfile::tempfile_in(dir.path()).unwrap();
        file.write_all(&archive(dir.path(), case)).unwrap();
        io::Seek::rewind(&mut file).unwrap();
        let error = asset.unpack(dir.path(), file).unwrap_err();
        if case == "absolute" {
            assert!(error.to_string().contains("absolute link"));
        }
        if case == "outside" {
            assert!(error.to_string().contains("unsafe resource link"));
        }
        assert!(!asset.directory(dir.path()).exists());
    }
}

async fn serve(asset: &mut Asset, body: Vec<u8>, hops: usize, status: &'static str) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    asset.url = format!("http://{}/start", server.local_addr().unwrap());
    asset.size = body.len() as u64;
    asset.sha256 = sha256_hex(&body);
    tokio::spawn(async move {
        for i in 0..=hops {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await.unwrap();
            let response = if i < hops {
                "302 Found\r\nLocation: /next"
            } else {
                status
            };
            let headers = format!(
                "HTTP/1.1 {response}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            if i == hops {
                let _ = stream.write_all(&body).await;
            }
        }
    });
}

#[tokio::test]
async fn downloads_after_five_hops_and_publishes_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let (mut od, opts) = fixture(dir.path());
    let asset = od.asset.as_mut().unwrap();
    serve(asset, archive(dir.path(), "ok"), 5, "200 OK").await;
    let root = asset.directory(&opts.root.join("open-design"));
    let pgid = od.state.join("runtime/open-design.pgid");
    let c = component(od, opts);
    assert!(matches!(
        c.start().await,
        Err(ResidentError::InvalidState(ComponentState::Absent))
    ));
    assert_eq!(c.install().await.unwrap().state, ComponentState::Installed);
    assert_eq!(root.metadata().unwrap().mode() & 0o222, 0);
    assert_eq!(
        root.join("app/link").metadata().unwrap().mode() & 0o777,
        0o555
    );
    let ready = c.start().await.unwrap();
    let desktop = rustix::process::getpgrp().as_raw_nonzero().to_string();
    fs::write(&pgid, &desktop).unwrap();
    c.stop().await.unwrap();
    assert_eq!(fs::read_to_string(pgid).unwrap(), desktop);
    assert!(ready.port.is_some());
    tree_modes(&root, false).unwrap();
}

#[tokio::test]
async fn rejects_bad_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let (od, _) = fixture(dir.path());
    for case in ["over", "short", "hash", "sixth", "redirect", "status"] {
        let mut asset = od.asset.clone().unwrap();
        let status = match case {
            "status" => "404 Not Found",
            "redirect" => "302 Found\r\nLocation: http://127.0.0.1:0/no",
            _ => "200 OK",
        };
        serve(
            &mut asset,
            b"test".to_vec(),
            if case == "sixth" { 6 } else { 0 },
            status,
        )
        .await;
        match case {
            "over" => asset.size -= 1,
            "short" => asset.size += 1,
            "hash" => asset.sha256 = sha256_hex(b"other"),
            _ => (),
        }
        let error = asset.download(dir.path()).await.unwrap_err();
        assert!(
            matches!(
                (case, error),
                ("over", DownloadError::TooLarge)
                    | ("short", DownloadError::Network("wrong size"))
                    | ("hash", DownloadError::HashMismatch)
                    | ("sixth", DownloadError::Network("redirect limit exceeded"))
                    | ("redirect", DownloadError::Redirect(_))
                    | ("status", DownloadError::Network("unsuccessful HTTP status"))
            ),
            "{case}"
        );
    }
}

#[test]
fn rejects_stale_marker_and_incomplete_tree() {
    let dir = tempfile::tempdir().unwrap();
    let (od, opts) = fixture(dir.path());
    let base = opts.root.join("open-design");
    let root = od.asset.as_ref().unwrap().directory(&base);
    tree(&root);
    let hashes = entry_hashes(&root).unwrap();
    for (digest, expected) in [(sha256_hex(b"old"), false), (sha256_hex(b"test"), true)] {
        fs::write(
            root.join(MARKER),
            json!({"sha256":digest,"entrySha256":hashes}).to_string(),
        )
        .unwrap();
        assert_eq!(od.installed(&base), expected);
    }
    fs::remove_file(root.join(REQUIRED[1])).unwrap();
    assert!(!od.installed(&base));
}

#[tokio::test]
async fn ready_probe_never_follows_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let (mut od, mut opts) = fixture(dir.path());
    opts.ready_timeout = Duration::from_secs(1);
    let runtime = od
        .resources
        .parent()
        .unwrap()
        .join("Frameworks/Agent24 Helper.app/Contents/MacOS/Agent24 Helper");
    fs::write(runtime,FAKE.replace("self.send_response(204 if self.path=='/api/ready' else 404)",
        "self.send_response(302 if self.path=='/api/ready' else 200)\n  self.send_header('Location','/other')")).unwrap();
    let asset = od.asset.as_mut().unwrap();
    serve(asset, archive(dir.path(), "ok"), 0, "200 OK").await;
    let root = asset.directory(&opts.root.join("open-design"));
    let c = component(od, opts);
    c.install().await.unwrap();
    let result = c.start().await;
    if result.is_ok() {
        c.stop().await.unwrap();
    }
    tree_modes(&root, false).unwrap();
    assert!(
        matches!(result,Err(ResidentError::Start(msg)) if msg.contains("did not become ready"))
    );
    assert_eq!(c.status().port, None);
}

#[tokio::test]
async fn refuses_missing_manifest_and_relative_state_root() {
    let dir = tempfile::tempdir().unwrap();
    let (mut od, opts) = fixture(dir.path());
    let base = opts.root.join("open-design");
    let root = od.asset.as_ref().unwrap().directory(&base);
    tree(&root);
    fs::write(
        root.join(MARKER),
        json!({"sha256":sha256_hex(b"test"),"entrySha256":entry_hashes(&root).unwrap()})
            .to_string(),
    )
    .unwrap();
    od.state = PathBuf::from("Cargo.toml");
    assert!(
        matches!(od.command(base,&opts).await,Err(InstallError::ManifestViolation(msg)) if msg.contains("state root"))
    );
    fs::remove_file(od.resources.join("open-design-component.json")).unwrap();
    let missing = OpenDesign::embedded(&opts).unwrap();
    assert!(matches!(
        missing.verified_asset(&opts).await,
        Err(InstallError::ManifestViolation(_))
    ));
}
