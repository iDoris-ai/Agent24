#![allow(clippy::unwrap_used)]

use super::*;
use crate::{ResidentOptions, integrity::sha256_hex, sign::Unsigned};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
            ready_timeout: Duration::from_secs(60),
            child_program: "/usr/bin/false".into(),
            child_args: vec![],
        },
        Arc::default(),
    )
    .unwrap()
}

/// Read one HTTP request head (through the blank line) from the stand-in.
async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let count = stream.read(&mut byte).await.unwrap();
        if count == 0 {
            break;
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        assert!(buf.len() < 16 * 1024, "request head too large");
    }
    String::from_utf8(buf).unwrap()
}

async fn respond(stream: &mut tokio::net::TcpStream, status: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

/// A stand-in that answers one request with the whole body (200), with
/// 206 + the tail when the request carries a Range header ("range"), with the
/// whole body even when a Range was asked ("ignore-range"), or with the first
/// half and then silence ("hold").
async fn serve_once(
    pack: &mut Pack,
    body: Vec<u8>,
    case: &'static str,
) -> tokio::task::JoinHandle<()> {
    pack.bytes = body.len() as u64;
    pack.sha256 = sha256_hex(&body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    pack.url = format!("http://{}/pack.zim", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let head = read_head(&mut stream).await.to_ascii_lowercase();
        match case {
            "range" => {
                assert!(head.contains("range: bytes="), "{head}");
                let start: usize = head
                    .split("range: bytes=")
                    .nth(1)
                    .and_then(|rest| rest.split('-').next())
                    .and_then(|n| n.trim().parse().ok())
                    .unwrap();
                respond(&mut stream, "206 Partial Content", &body[start..]).await;
            }
            "ignore-range" => {
                assert!(head.contains("range: bytes="), "{head}");
                respond(&mut stream, "200 OK", &body).await;
            }
            "redirect" => {
                respond(
                    &mut stream,
                    "302 Found\r\nLocation: http://127.0.0.1:0/insecure",
                    &[],
                )
                .await;
            }
            "unavailable" => respond(&mut stream, "503 Service Unavailable", &[]).await,
            "hold" | "disconnect" => {
                // First half, then silence: the client must stay cancellable
                // while the body is stalled.
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body[..body.len() / 2]).await.unwrap();
                if case == "hold" {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
            _ => respond(&mut stream, "200 OK", &body).await,
        }
    })
}

async fn settled(component: &Arc<ResidentComponent>) -> PacksStatus {
    for _ in 0..200 {
        let status = component.ark_packs_status().unwrap();
        if status.download.is_none() {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "download never finished: {:?}",
        component.ark_packs_status()
    );
}

async fn wait_for_bytes(component: &Arc<ResidentComponent>) {
    for _ in 0..200 {
        if component
            .ark_packs_status()
            .unwrap()
            .download
            .as_ref()
            .is_some_and(|d| d.received_bytes > 0)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no progress reported: {:?}", component.ark_packs_status());
}

#[tokio::test]
async fn list_shows_lock_packs_and_installed_flags() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let library = dir.path().join("ark/library");
    fs::create_dir_all(&library).unwrap();
    fs::File::create(library.join(&ark.content[0].file))
        .unwrap()
        .set_len(ark.content[0].bytes)
        .unwrap();
    fs::write(library.join(&ark.content[1].file), b"partial").unwrap();
    let c = component(dir.path(), ark);
    let status = c.ark_packs_status().unwrap();
    assert_eq!(status.packs.len(), 8);
    assert_eq!(status.packs.iter().filter(|p| p.default).count(), 5);
    assert!(status.packs[0].installed);
    assert!(!status.packs[1].installed);
    assert!(status.packs[0].file.ends_with(".zim"));
    assert!(status.packs[0].bytes > 0);
    assert!(status.download.is_none());
    assert!(status.last_error.is_none());
}

#[tokio::test]
async fn download_fetches_verifies_and_publishes() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = vec![7u8; 100_000];
    let server = serve_once(&mut ark.content[0], body.clone(), "ok").await;
    let c = component(dir.path(), ark);
    let pack = c.ark_packs_status().unwrap().packs[0].clone();
    c.ark_start_pack_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert!(done.packs[0].installed);
    assert!(done.needs_restart);
    let file = dir.path().join("ark/library").join(&pack.file);
    assert_eq!(fs::read(&file).unwrap(), body);
    assert!(
        !dir.path()
            .join("ark/.dl")
            .join(format!("{}.part", pack.file))
            .exists()
    );
    // Already installed: a no-op that starts no task.
    let again = c.ark_start_pack_download(&pack.id).unwrap();
    assert!(again.download.is_none());
    assert!(again.packs[0].installed);
}

#[tokio::test]
async fn resume_appends_with_a_range_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = vec![3u8; 50_000];
    let server = serve_once(&mut ark.content[0], body.clone(), "range").await;
    let c = component(dir.path(), ark);
    let pack = c.ark_packs_status().unwrap().packs[0].clone();
    let dl = dir.path().join("ark/.dl");
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), &body[..20_000]).unwrap();
    c.ark_start_pack_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join("ark/library").join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn a_server_that_ignores_the_range_restarts_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = vec![5u8; 50_000];
    let server = serve_once(&mut ark.content[0], body.clone(), "ignore-range").await;
    let c = component(dir.path(), ark);
    let pack = c.ark_packs_status().unwrap().packs[0].clone();
    let dl = dir.path().join("ark/.dl");
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), b"stale".repeat(100)).unwrap();
    c.ark_start_pack_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join("ark/library").join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn cancel_keeps_the_part_and_the_next_run_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = vec![9u8; 200_000];
    let server = serve_once(&mut ark.content[0], body.clone(), "hold").await;
    let c = component(dir.path(), ark);
    let pack = c.ark_packs_status().unwrap().packs[0].clone();
    c.ark_start_pack_download(&pack.id).unwrap();
    wait_for_bytes(&c).await;
    c.ark_cancel_pack_download(&pack.id).unwrap();
    let cancelled = settled(&c).await;
    assert!(cancelled.last_error.is_none(), "{:?}", cancelled.last_error);
    assert!(!cancelled.packs[0].installed);
    let part = dir
        .path()
        .join("ark/.dl")
        .join(format!("{}.part", pack.file));
    let partial = fs::metadata(&part).unwrap().len();
    assert!(partial > 0 && partial < body.len() as u64);
    server.abort();

    // A fresh stand-in for the resume: the Range request asks for the tail.
    let mut ark2 = fixture();
    ark2.content[0].id = pack.id.clone();
    ark2.content[0].file = pack.file.clone();
    let server2 = serve_once(&mut ark2.content[0], body.clone(), "range").await;
    let c2 = component(dir.path(), ark2);
    c2.ark_start_pack_download(&pack.id).unwrap();
    let done = settled(&c2).await;
    server2.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join("ark/library").join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn size_and_hash_mismatch_delete_the_part() {
    for case in ["short", "over", "digest"] {
        let dir = tempfile::tempdir().unwrap();
        let mut ark = fixture();
        let body = vec![1u8; 10_000];
        let server = serve_once(&mut ark.content[0], body, "ok").await;
        match case {
            "short" => ark.content[0].bytes += 1,
            "over" => ark.content[0].bytes /= 2,
            "digest" => ark.content[0].sha256 = "0".repeat(64),
            _ => {}
        }
        let c = component(dir.path(), ark);
        let pack = c.ark_packs_status().unwrap().packs[0].clone();
        c.ark_start_pack_download(&pack.id).unwrap();
        let done = settled(&c).await;
        server.await.unwrap();
        let Some(failure) = done.last_error else {
            panic!("{case}: expected verification to fail");
        };
        assert_eq!(failure.pack, pack.id);
        match case {
            "digest" => assert!(
                failure.message.contains("SHA-256"),
                "{case}: {}",
                failure.message
            ),
            _ => assert!(
                failure.message.contains("size"),
                "{case}: {}",
                failure.message
            ),
        }
        assert!(!done.packs[0].installed);
        assert!(
            !dir.path()
                .join("ark/.dl")
                .join(format!("{}.part", pack.file))
                .exists(),
            "{case}: the .part must be deleted"
        );
    }
}

#[tokio::test]
async fn a_second_download_is_refused_while_one_is_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let body = vec![2u8; 200_000];
    let server = serve_once(&mut ark.content[0], body, "hold").await;
    let c = component(dir.path(), ark);
    let packs = c.ark_packs_status().unwrap().packs;
    c.ark_start_pack_download(&packs[0].id).unwrap();
    wait_for_bytes(&c).await;
    assert!(matches!(
        c.ark_start_pack_download(&packs[1].id),
        Err(PackError::Busy)
    ));
    assert!(matches!(
        c.ark_remove_pack(&packs[0].id),
        Err(PackError::Busy)
    ));
    c.ark_cancel_pack_download(&packs[0].id).unwrap();
    settled(&c).await;
    server.abort();
}

#[tokio::test]
async fn remove_deletes_the_library_file_and_the_part() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let c = component(dir.path(), ark);
    let pack = c.ark_packs_status().unwrap().packs[0].clone();
    let library = dir.path().join("ark/library");
    let dl = dir.path().join("ark/.dl");
    fs::create_dir_all(&library).unwrap();
    fs::create_dir_all(&dl).unwrap();
    fs::File::create(library.join(&pack.file))
        .unwrap()
        .set_len(pack.bytes)
        .unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), b"partial").unwrap();
    let status = c.ark_remove_pack(&pack.id).unwrap();
    assert!(!status.packs[0].installed);
    assert!(!library.join(&pack.file).exists());
    assert!(!dl.join(format!("{}.part", pack.file)).exists());
    // Removing what is not there is still a success.
    c.ark_remove_pack(&pack.id).unwrap();
}

#[tokio::test]
async fn unknown_pack_ids_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ark = fixture();
    let c = component(dir.path(), ark);
    assert!(matches!(
        c.ark_start_pack_download("nope"),
        Err(PackError::UnknownPack(_))
    ));
    assert!(matches!(
        c.ark_cancel_pack_download("nope"),
        Err(PackError::UnknownPack(_))
    ));
    assert!(matches!(
        c.ark_remove_pack("nope"),
        Err(PackError::UnknownPack(_))
    ));
}

#[tokio::test]
async fn a_release_locked_component_has_no_packs() {
    let dir = tempfile::tempdir().unwrap();
    let mut value: serde_json::Value = serde_json::from_str(crate::lock::TEST_LOCK).unwrap();
    value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
    let lock = crate::ComponentLock::parse(&value.to_string()).unwrap();
    let component = ResidentComponent::new(
        crate::VerifiedLock::for_test(lock),
        ResidentOptions {
            root: dir.path().into(),
            platform: "darwin-arm64".into(),
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(1),
            child_program: "/usr/bin/false".into(),
            child_args: vec![],
        },
    )
    .unwrap();
    assert!(component.ark_packs_status().is_none());
    assert!(matches!(
        component.ark_start_pack_download("water"),
        Err(PackError::UnknownPack(_))
    ));
}

#[tokio::test]
async fn cancellation_before_verification_never_publishes_a_complete_part() {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = fixture().content.remove(0);
    pack.bytes = 3;
    pack.sha256 = sha256_hex(b"zim");
    let dl = dir.path().join(".dl");
    fs::create_dir(&dl).unwrap();
    let part = dl.join(format!("{}.part", pack.file));
    fs::write(&part, b"zim").unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let received = AtomicU64::default();
    assert!(matches!(
        download_pack(dir.path(), &pack, &received, &cancel).await,
        Err(PackError::Cancelled)
    ));
    assert!(part.exists());
    assert!(!dir.path().join("library").join(&pack.file).exists());
}

#[tokio::test]
async fn only_pinned_kiwix_urls_and_no_insecure_redirects() {
    let dir = tempfile::tempdir().unwrap();
    for pack in fixture().content {
        assert!(pack.url.starts_with("https://download.kiwix.org/zim/"));
        assert!(pack.url.ends_with(&pack.file));
    }
    for case in ["redirect", "unavailable"] {
        let mut ark = fixture();
        let pack = &mut ark.content[0];
        let server = serve_once(pack, vec![1; 4], case).await;
        let received = AtomicU64::default();
        let cancel = CancellationToken::new();
        let result = download_pack(dir.path(), pack, &received, &cancel).await;
        server.await.unwrap();
        if case == "redirect" {
            assert!(matches!(result, Err(PackError::Redirect)));
        } else {
            assert!(matches!(result, Err(PackError::Network(_))));
        }
        assert!(!pack.part(dir.path()).exists());
    }
}

#[tokio::test]
async fn network_interruption_keeps_partial_bytes_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut ark = fixture();
    let pack = &mut ark.content[0];
    let server = serve_once(pack, vec![9; 1000], "disconnect").await;
    let received = AtomicU64::default();
    let cancel = CancellationToken::new();
    let result = download_pack(dir.path(), pack, &received, &cancel).await;
    server.await.unwrap();
    assert!(matches!(result, Err(PackError::Network(_))));
    assert_eq!(fs::read(pack.part(dir.path())).unwrap(), vec![9; 500]);
    assert!(!pack.installed(dir.path()));
}
