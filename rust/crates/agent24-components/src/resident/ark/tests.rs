#![allow(clippy::unwrap_used)]

use super::*;
use crate::{
    ComponentState, ResidentComponent, ResidentOptions, integrity::sha256_hex,
    resident::ResidentLock, sign::Unsigned,
};
use flate2::{Compression, write::GzEncoder};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "../../../tests/support/python.rs"]
mod python;

fn server_script() -> Vec<u8> {
    python::script(
        r#"#!/bin/sh
printf '%s\n' "$@" > args
exec @HTTP_SERVER@ "${2#--port=}"
"#,
    )
}

fn fixture() -> Ark {
    let mut ark = Ark::embedded("darwin-arm64").unwrap().unwrap();
    ark.asset.url = "http://127.0.0.1:0/unused".into();
    ark
}

fn component(base: &Path, ark: Ark) -> Arc<ResidentComponent> {
    ResidentComponent::with_closing(
        ResidentLock::Ark(Box::new(ark)),
        ResidentOptions {
            root: base.into(),
            platform: "darwin-arm64".into(),
            verifier: Arc::new(Unsigned),
            // 保留 #2346 中为 macOS CI 的 u6 测试设置的就绪等待时间。
            ready_timeout: Duration::from_secs(60),
            child_program: "/usr/bin/false".into(),
            child_args: vec![],
        },
        Arc::default(),
    )
    .unwrap()
}

fn archive(path: &str) -> Vec<u8> {
    let script = server_script();
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for name in ["kiwix-tools", path] {
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o644);
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        if name == "link" {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_link_name("kiwix-tools").unwrap();
        }
        header.set_cksum();
        tar.append(&header, script.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

async fn serve(
    ark: &mut Ark,
    body: Vec<u8>,
    redirects: usize,
    case: &'static str,
) -> tokio::task::JoinHandle<()> {
    ark.asset.bytes = body.len() as u64;
    ark.asset.sha256 = sha256_hex(&body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    ark.asset.url = format!("http://{}/runtime", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut path = "/runtime".to_owned();
        for hop in 0..=redirects {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = format!("GET {path} ");
            let mut buf = [0u8; 2048];
            stream.read_exact(&mut buf[..request.len()]).await.unwrap();
            assert_eq!(&buf[..request.len()], request.as_bytes());
            let _ = stream.read(&mut buf).await.unwrap();
            if hop < redirects {
                path = format!("/mirror/{}", hop + 1);
                let header = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                continue;
            }
            let status = match case {
                "http" => "302 Found\r\nLocation: http://127.0.0.1:0/insecure",
                "sixth" => "302 Found\r\nLocation: /mirror/6",
                "status" => "404 Not Found",
                _ => "200 OK",
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        }
    })
}

#[tokio::test]
async fn fresh_install_serves_an_empty_library_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = archive(&ark.asset.serve_binary);
    let server = serve(&mut ark, body, 0, "ok").await;
    let c = component(dir.path(), ark);
    assert!(matches!(
        c.start().await,
        Err(ResidentError::InvalidState(ComponentState::Absent))
    ));
    assert_eq!(c.install().await.unwrap().state, ComponentState::Installed);
    server.await.unwrap();
    let ready = c.start().await.unwrap();
    assert_eq!(c.stop().await.unwrap().state, ComponentState::Stopped);
    assert_eq!(ready.state, ComponentState::Ready);
    let data = dir.path().join("ark/data");
    let args = fs::read_to_string(data.join("args")).unwrap();
    assert_eq!(
        args,
        format!(
            "--address=127.0.0.1\n--port={}\n--library\nempty.xml\n",
            ready.port.unwrap()
        )
    );
    assert!(
        fs::read_to_string(data.join("empty.xml"))
            .unwrap()
            .contains(r#"<feed xmlns="http://www.w3.org/2005/Atom""#)
    );
}

#[tokio::test]
async fn u6_adopts_desktop_runtime_and_only_complete_locked_zims() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let home = dir.path().join("ark");
    let binary = home.join("runtime").join(&ark.asset.serve_binary);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, server_script()).unwrap();
    set_unix_mode(&binary, 0o755).unwrap();
    let marker = home.join("runtime/.installed.json");
    fs::write(
        &marker,
        serde_json::json!({"sha256":ark.asset.sha256}).to_string(),
    )
    .unwrap();
    let library = home.join("library");
    fs::create_dir(&library).unwrap();
    let zim = library.join(&ark.content[0].file);
    fs::File::create(&zim)
        .unwrap()
        .set_len(ark.content[0].bytes)
        .unwrap();
    fs::write(library.join(&ark.content[1].file), b"partial").unwrap();
    fs::write(library.join("unknown.zim"), b"extra").unwrap();
    let c = component(dir.path(), ark);
    assert_eq!(c.status().state, ComponentState::Installed);
    c.install().await.unwrap();
    let ready = c.start().await.unwrap();
    c.stop().await.unwrap();
    let args = fs::read_to_string(home.join("data/args")).unwrap();
    assert_eq!(
        args,
        format!(
            "--address=127.0.0.1\n--port={}\n{}\n",
            ready.port.unwrap(),
            zim.display()
        )
    );
    fs::write(marker, br#"{"sha256":"stale"}"#).unwrap();
    let result = c.start().await;
    if result.is_ok() {
        c.stop().await.unwrap();
    }
    assert!(matches!(result, Err(ResidentError::Install(_))));
}

#[tokio::test]
async fn installs_after_five_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let binary = dir.path().join("ark/runtime").join(&ark.asset.serve_binary);
    let body = archive(&ark.asset.serve_binary);
    let server = serve(&mut ark, body, 5, "ok").await;
    let status = component(dir.path(), ark).install().await.unwrap();
    server.await.unwrap();
    assert_eq!(status.state, ComponentState::Installed);
    assert_eq!(fs::read(binary).unwrap(), server_script());
}

#[tokio::test]
async fn rejects_http_and_sixth_redirect_before_request() {
    for (case, hops) in [("http", 1), ("sixth", 5)] {
        let dir = tempfile::tempdir().unwrap();
        let mut ark = fixture();
        let body = archive(&ark.asset.serve_binary);
        let server = serve(&mut ark, body, hops, case).await;
        let result = component(dir.path(), ark).install().await;
        assert!(
            matches!(
                result,
                Err(ResidentError::Download(DownloadError::Redirect(_)))
            ),
            "{case}: {result:?}"
        );
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        assert!(!dir.path().join("ark/runtime").exists());
    }
}

#[tokio::test]
async fn rejects_wrong_hash_size_and_invalid_archive_before_publish() {
    for case in [
        "digest", "short", "over", "missing", "unsafe", "link", "status",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut ark = fixture();
        let body = archive(match case {
            "missing" => "other",
            "unsafe" => "../escape",
            "link" => "link",
            _ => &ark.asset.serve_binary,
        });
        let server = serve(&mut ark, body, 1, case).await;
        match case {
            "digest" => ark.asset.sha256 = "0".repeat(64),
            "short" => ark.asset.bytes += 1,
            "over" => ark.asset.bytes -= 1,
            _ => {}
        }
        let result = component(dir.path(), ark).install().await;
        assert!(
            match case {
                "digest" => matches!(
                    result,
                    Err(ResidentError::Download(DownloadError::HashMismatch))
                ),
                "short" => matches!(
                    result,
                    Err(ResidentError::Download(DownloadError::Network(
                        "wrong size"
                    )))
                ),
                "over" => matches!(
                    result,
                    Err(ResidentError::Download(DownloadError::TooLarge))
                ),
                "status" => matches!(
                    result,
                    Err(ResidentError::Download(DownloadError::Network(
                        "unsuccessful HTTP status"
                    )))
                ),
                "link" =>
                    matches!(&result, Err(ResidentError::Install(InstallError::ManifestViolation(s))) if s.contains("entry type")),
                "unsafe" =>
                    matches!(&result, Err(ResidentError::Install(InstallError::ManifestViolation(s))) if s.contains("unsafe")),
                _ => matches!(
                    result,
                    Err(ResidentError::Install(InstallError::ManifestViolation(_)))
                ),
            },
            "{case}: {result:?}"
        );
        server.await.unwrap();
        assert!(!dir.path().join("ark/runtime").exists());
    }
}

#[tokio::test]
async fn production_client_rejects_plain_http() {
    let err = https_client()
        .no_proxy()
        .build()
        .unwrap()
        .get("http://127.0.0.1:0/")
        .send()
        .await
        .unwrap_err();
    assert!(err.is_builder(), "{err}");
}

#[test]
fn desktop_marker_alone_does_not_install_a_reader() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let runtime = dir.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::write(
        runtime.join(".installed.json"),
        serde_json::json!({"sha256":ark.asset.sha256}).to_string(),
    )
    .unwrap();
    assert!(!ark.installed(dir.path()));
}

#[tokio::test]
async fn http_204_does_not_mean_ready() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let runtime = dir.path().join("ark/runtime");
    let binary = runtime.join(&ark.asset.serve_binary);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(
        &binary,
        python::script(
            r#"#!/bin/sh
exec @PYTHON@ - "$@" <<'PY'
import http.server, socketserver, sys
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(204)
        self.end_headers()
socketserver.TCPServer(("127.0.0.1", int(sys.argv[2].split("=")[1])), Handler).handle_request()
PY
"#,
        ),
    )
    .unwrap();
    set_unix_mode(&binary, 0o755).unwrap();
    fs::write(
        runtime.join(".installed.json"),
        serde_json::json!({"sha256":ark.asset.sha256}).to_string(),
    )
    .unwrap();
    let c = component(dir.path(), ark);
    let result = c.start().await;
    if result.is_ok() {
        let _ = c.stop().await;
    }
    assert!(matches!(result, Err(ResidentError::Start(_))));
}

#[tokio::test]
async fn the_private_lock_feeds_the_generic_content_catalog() {
    let catalog = fixture().catalog();
    assert_eq!(catalog.dir, "library");
    for item in &catalog.items {
        assert!(item.url.starts_with("https://download.kiwix.org/zim/"));
        assert!(item.url.ends_with(&item.file));
    }
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("ark/library");
    fs::create_dir_all(&library).unwrap();
    fs::File::create(library.join(&catalog.items[0].file))
        .unwrap()
        .set_len(catalog.items[0].bytes)
        .unwrap();
    fs::write(library.join(&catalog.items[1].file), b"partial").unwrap();
    let mut registry = crate::ResidentRegistry::default();
    registry
        .register_ark(&ResidentOptions {
            root: dir.path().into(),
            platform: "darwin-arm64".into(),
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(1),
            child_program: "/usr/bin/false".into(),
            child_args: vec![],
        })
        .unwrap();
    let status = registry.get("ark").unwrap().content_status().unwrap();
    assert_eq!(status.items.len(), 8);
    assert_eq!(status.items.iter().filter(|p| p.default).count(), 5);
    assert!(status.items[0].installed);
    assert!(!status.items[1].installed);
    assert!(status.items[0].file.ends_with(".zim"));
    assert!(status.items.iter().all(|p| p.lang.is_some()));
}
