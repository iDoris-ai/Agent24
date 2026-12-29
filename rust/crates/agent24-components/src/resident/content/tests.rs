#![allow(clippy::unwrap_used)]

use super::*;
use crate::ResidentRegistry;
use crate::{ResidentOptions, integrity::sha256_hex, sign::Unsigned};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A component id and a content dir that belong to no real module.
const ID: &str = "demo";
const DIR: &str = "files";

fn text(value: &str) -> Localized {
    Localized {
        zh: format!("{value}-zh"),
        en: value.into(),
        th: format!("{value}-th"),
    }
}

fn fixture() -> ContentCatalog {
    let item = |id: &str, default: bool, lang: Option<&str>| ContentItem {
        id: id.into(),
        file: format!("{id}.bin"),
        lang: lang.map(Into::into),
        default,
        name: text(id),
        summary: text("summary"),
        bytes: 1000,
        url: "http://127.0.0.1:0/unused".into(),
        sha256: "0".repeat(64),
    };
    ContentCatalog {
        dir: DIR.into(),
        items: vec![
            item("first", true, Some("en")),
            item("second-2", true, None),
            item("third", false, Some("zh")),
        ],
    }
}

fn options(base: &Path) -> ResidentOptions {
    ResidentOptions {
        root: base.into(),
        platform: "darwin-arm64".into(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(60),
        child_program: "/usr/bin/false".into(),
        child_args: vec![],
    }
}

fn registry(base: &Path) -> ResidentRegistry {
    let mut value: serde_json::Value = serde_json::from_str(crate::lock::TEST_LOCK).unwrap();
    value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
    let lock = crate::ComponentLock::parse(&value.to_string()).unwrap();
    ResidentRegistry::new(vec![crate::VerifiedLock::for_test(lock)], &options(base))
}

fn component(base: &Path, catalog: ContentCatalog) -> Arc<ResidentComponent> {
    let mut registry = registry(base);
    registry.declare_content(ID, catalog).unwrap();
    registry.get(ID).unwrap().clone()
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
    pack: &mut ContentItem,
    body: Vec<u8>,
    case: &'static str,
) -> tokio::task::JoinHandle<()> {
    pack.bytes = body.len() as u64;
    pack.sha256 = sha256_hex(&body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    pack.url = format!("http://{}/item.bin", listener.local_addr().unwrap());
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
            "hold" => {
                // First half, then silence: the client must stay cancellable
                // while the body is stalled.
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body[..body.len() / 2]).await.unwrap();
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            _ => respond(&mut stream, "200 OK", &body).await,
        }
    })
}

/// Send the first half of `body`, wait until those bytes are in `part`, then
/// shut the write side down. The client is already blocked in its next read,
/// so the close is the interruption — not an idle timeout, and not a frame
/// that can arrive in the same read as the bytes.
async fn serve_half_then_cut(
    pack: &mut ContentItem,
    body: Vec<u8>,
    part: std::path::PathBuf,
) -> tokio::task::JoinHandle<()> {
    let half = body.len() / 2;
    pack.bytes = body.len() as u64;
    pack.sha256 = sha256_hex(&body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    pack.url = format!("http://{}/item.bin", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        let _head = read_head(&mut stream).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body[..half]).await.unwrap();
        stream.flush().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let committed = tokio::fs::read(&part)
                .await
                .is_ok_and(|got| got.len() >= half);
            if committed {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "partial bytes were never committed"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stream.shutdown().await.unwrap();
    })
}

async fn settled(component: &Arc<ResidentComponent>) -> ContentStatus {
    for _ in 0..200 {
        let status = component.content_status().unwrap();
        if status.download.is_none() {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("download never finished: {:?}", component.content_status());
}

async fn wait_for_bytes(component: &Arc<ResidentComponent>) {
    for _ in 0..200 {
        if component
            .content_status()
            .unwrap()
            .download
            .as_ref()
            .is_some_and(|d| d.received_bytes > 0)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no progress reported: {:?}", component.content_status());
}

#[tokio::test]
async fn list_shows_lock_packs_and_installed_flags() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = fixture();
    let library = dir.path().join(format!("{ID}/{DIR}"));
    fs::create_dir_all(&library).unwrap();
    fs::File::create(library.join(&catalog.items[0].file))
        .unwrap()
        .set_len(catalog.items[0].bytes)
        .unwrap();
    fs::write(library.join(&catalog.items[1].file), b"partial").unwrap();
    let c = component(dir.path(), catalog);
    let status = c.content_status().unwrap();
    assert_eq!(status.items.len(), 3);
    assert_eq!(status.items.iter().filter(|p| p.default).count(), 2);
    assert!(status.items[0].installed);
    assert!(!status.items[1].installed);
    assert_eq!(status.items[0].file, "first.bin");
    assert!(status.items[0].bytes > 0);
    assert!(status.download.is_none());
    assert!(status.last_error.is_none());
}

#[tokio::test]
async fn download_fetches_verifies_and_publishes() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let body = vec![7u8; 100_000];
    let server = serve_once(&mut catalog.items[0], body.clone(), "ok").await;
    let c = component(dir.path(), catalog);
    let pack = c.content_status().unwrap().items[0].clone();
    c.start_content_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert!(done.items[0].installed);
    assert!(done.needs_restart);
    let file = dir.path().join(format!("{ID}/{DIR}")).join(&pack.file);
    assert_eq!(fs::read(&file).unwrap(), body);
    assert!(
        !dir.path()
            .join(format!("{ID}/.dl"))
            .join(format!("{}.part", pack.file))
            .exists()
    );
    // Already installed: a no-op that starts no task.
    let again = c.start_content_download(&pack.id).unwrap();
    assert!(again.download.is_none());
    assert!(again.items[0].installed);
}

#[tokio::test]
async fn resume_appends_with_a_range_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let body = vec![3u8; 50_000];
    let server = serve_once(&mut catalog.items[0], body.clone(), "range").await;
    let c = component(dir.path(), catalog);
    let pack = c.content_status().unwrap().items[0].clone();
    let dl = dir.path().join(format!("{ID}/.dl"));
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), &body[..20_000]).unwrap();
    c.start_content_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join(format!("{ID}/{DIR}")).join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn a_server_that_ignores_the_range_restarts_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let body = vec![5u8; 50_000];
    let server = serve_once(&mut catalog.items[0], body.clone(), "ignore-range").await;
    let c = component(dir.path(), catalog);
    let pack = c.content_status().unwrap().items[0].clone();
    let dl = dir.path().join(format!("{ID}/.dl"));
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), b"stale".repeat(100)).unwrap();
    c.start_content_download(&pack.id).unwrap();
    let done = settled(&c).await;
    server.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join(format!("{ID}/{DIR}")).join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn cancel_keeps_the_part_and_the_next_run_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let body = vec![9u8; 200_000];
    let server = serve_once(&mut catalog.items[0], body.clone(), "hold").await;
    let c = component(dir.path(), catalog);
    let pack = c.content_status().unwrap().items[0].clone();
    c.start_content_download(&pack.id).unwrap();
    wait_for_bytes(&c).await;
    c.cancel_content_download(&pack.id).unwrap();
    let cancelled = settled(&c).await;
    assert!(cancelled.last_error.is_none(), "{:?}", cancelled.last_error);
    assert!(!cancelled.items[0].installed);
    let part = dir
        .path()
        .join(format!("{ID}/.dl"))
        .join(format!("{}.part", pack.file));
    let partial = fs::metadata(&part).unwrap().len();
    assert!(partial > 0 && partial < body.len() as u64);
    server.abort();

    // A fresh stand-in for the resume: the Range request asks for the tail.
    let mut catalog2 = fixture();
    catalog2.items[0].id = pack.id.clone();
    catalog2.items[0].file = pack.file.clone();
    let server2 = serve_once(&mut catalog2.items[0], body.clone(), "range").await;
    let c2 = component(dir.path(), catalog2);
    c2.start_content_download(&pack.id).unwrap();
    let done = settled(&c2).await;
    server2.await.unwrap();
    assert!(done.last_error.is_none(), "{:?}", done.last_error);
    assert_eq!(
        fs::read(dir.path().join(format!("{ID}/{DIR}")).join(&pack.file)).unwrap(),
        body
    );
}

#[tokio::test]
async fn size_and_hash_mismatch_delete_the_part() {
    for case in ["short", "over", "digest"] {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = fixture();
        let body = vec![1u8; 10_000];
        let server = serve_once(&mut catalog.items[0], body, "ok").await;
        match case {
            "short" => catalog.items[0].bytes += 1,
            "over" => catalog.items[0].bytes /= 2,
            "digest" => catalog.items[0].sha256 = "0".repeat(64),
            _ => {}
        }
        let c = component(dir.path(), catalog);
        let pack = c.content_status().unwrap().items[0].clone();
        c.start_content_download(&pack.id).unwrap();
        let done = settled(&c).await;
        server.await.unwrap();
        let Some(failure) = done.last_error else {
            panic!("{case}: expected verification to fail");
        };
        assert_eq!(failure.item, pack.id);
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
        assert!(!done.items[0].installed);
        assert!(
            !dir.path()
                .join(format!("{ID}/.dl"))
                .join(format!("{}.part", pack.file))
                .exists(),
            "{case}: the .part must be deleted"
        );
    }
}

#[tokio::test]
async fn a_second_download_is_refused_while_one_is_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let body = vec![2u8; 200_000];
    let server = serve_once(&mut catalog.items[0], body, "hold").await;
    let c = component(dir.path(), catalog);
    let packs = c.content_status().unwrap().items;
    c.start_content_download(&packs[0].id).unwrap();
    wait_for_bytes(&c).await;
    assert!(matches!(
        c.start_content_download(&packs[1].id),
        Err(ContentError::Busy)
    ));
    assert!(matches!(
        c.remove_content(&packs[0].id),
        Err(ContentError::Busy)
    ));
    c.cancel_content_download(&packs[0].id).unwrap();
    settled(&c).await;
    server.abort();
}

#[tokio::test]
async fn remove_deletes_the_library_file_and_the_part() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = fixture();
    let c = component(dir.path(), catalog);
    let pack = c.content_status().unwrap().items[0].clone();
    let library = dir.path().join(format!("{ID}/{DIR}"));
    let dl = dir.path().join(format!("{ID}/.dl"));
    fs::create_dir_all(&library).unwrap();
    fs::create_dir_all(&dl).unwrap();
    fs::File::create(library.join(&pack.file))
        .unwrap()
        .set_len(pack.bytes)
        .unwrap();
    fs::write(dl.join(format!("{}.part", pack.file)), b"partial").unwrap();
    let status = c.remove_content(&pack.id).unwrap();
    assert!(!status.items[0].installed);
    assert!(!library.join(&pack.file).exists());
    assert!(!dl.join(format!("{}.part", pack.file)).exists());
    // Removing what is not there is still a success.
    c.remove_content(&pack.id).unwrap();
}

#[tokio::test]
async fn unknown_pack_ids_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = fixture();
    let c = component(dir.path(), catalog);
    assert!(matches!(
        c.start_content_download("nope"),
        Err(ContentError::UnknownItem(_))
    ));
    assert!(matches!(
        c.cancel_content_download("nope"),
        Err(ContentError::UnknownItem(_))
    ));
    assert!(matches!(
        c.remove_content("nope"),
        Err(ContentError::UnknownItem(_))
    ));
}

#[tokio::test]
async fn a_component_without_a_catalog_has_no_content() {
    let dir = tempfile::tempdir().unwrap();
    let component = registry(dir.path()).get(ID).unwrap().clone();
    assert!(component.content_status().is_none());
    assert!(matches!(
        component.start_content_download("first"),
        Err(ContentError::NotDeclared)
    ));
    assert!(matches!(
        component.remove_content("first"),
        Err(ContentError::NotDeclared)
    ));
}

#[test]
fn status_json_has_the_generic_shape_and_no_url() {
    let dir = tempfile::tempdir().unwrap();
    let status = component(dir.path(), fixture()).content_status().unwrap();
    let json = serde_json::to_string(&status).unwrap();
    assert!(json.starts_with(
        r#"{"items":[{"id":"first","file":"first.bin","lang":"en","default":true,"name":{"zh":"first-zh","en":"first","th":"first-th"},"summary":{"zh":"summary-zh","en":"summary","th":"summary-th"},"bytes":1000,"installed":false},{"id":"second-2","file":"second-2.bin","default":true,"#
    ), "{json}");
    assert!(json.ends_with(r#""needs_restart":false}"#), "{json}");
    assert!(!json.contains("url") && !json.contains("sha256"), "{json}");
}

#[test]
fn a_catalog_that_could_leave_its_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let bad = |change: fn(&mut ContentCatalog)| {
        let mut catalog = fixture();
        change(&mut catalog);
        registry(dir.path()).declare_content(ID, catalog).is_err()
    };
    assert!(bad(|c| c.dir = "../other".into()));
    assert!(bad(|c| c.dir = ".dl".into()));
    assert!(bad(|c| c.items[0].file = "a/b.bin".into()));
    assert!(bad(|c| c.items[0].file = "..".into()));
    assert!(bad(|c| c.items[0].id = "Upper".into()));
    assert!(bad(|c| c.items[1].id = "first".into()));
    // The positive control, and an id nobody registered.
    assert!(!bad(|_| {}));
    assert!(
        registry(dir.path())
            .declare_content("absent", fixture())
            .is_err()
    );
}

#[tokio::test]
async fn cancellation_before_verification_never_publishes_a_complete_part() {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = fixture().items.remove(0);
    pack.bytes = 3;
    pack.sha256 = sha256_hex(b"abc");
    let dl = dir.path().join(".dl");
    fs::create_dir(&dl).unwrap();
    let part = dl.join(format!("{}.part", pack.file));
    fs::write(&part, b"abc").unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let received = AtomicU64::default();
    assert!(matches!(
        download_item(dir.path(), DIR, &pack, &received, &cancel).await,
        Err(ContentError::Cancelled)
    ));
    assert!(part.exists());
    assert!(!dir.path().join(DIR).join(&pack.file).exists());
}

#[tokio::test]
async fn no_insecure_redirects_and_no_part_after_a_refused_response() {
    let dir = tempfile::tempdir().unwrap();
    for case in ["redirect", "unavailable"] {
        let mut catalog = fixture();
        let pack = &mut catalog.items[0];
        let server = serve_once(pack, vec![1; 4], case).await;
        let received = AtomicU64::default();
        let cancel = CancellationToken::new();
        let result = download_item(dir.path(), DIR, pack, &received, &cancel).await;
        server.await.unwrap();
        if case == "redirect" {
            assert!(matches!(result, Err(ContentError::Redirect)));
        } else {
            assert!(matches!(result, Err(ContentError::Network(_))));
        }
        assert!(!pack.part(dir.path()).exists());
    }
}

#[tokio::test]
async fn network_interruption_keeps_partial_bytes_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut catalog = fixture();
    let pack = &mut catalog.items[0];
    let part = pack.part(dir.path());
    let server = serve_half_then_cut(pack, vec![9; 1000], part).await;
    let received = AtomicU64::default();
    let cancel = CancellationToken::new();
    let result = download_item(dir.path(), DIR, pack, &received, &cancel).await;
    server.await.unwrap();
    assert!(matches!(result, Err(ContentError::Network(_))));
    assert_eq!(fs::read(pack.part(dir.path())).unwrap(), vec![9; 500]);
    assert!(!pack.installed(dir.path(), DIR));
}
