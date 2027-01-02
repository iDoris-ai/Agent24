//! CORE-2e — the enrolment endpoint `<data_dir>/enroll.sock`
//! (`docs/agent/CORE-2-ENROLL-DESIGN.md` D5, D8).
//!
//! Frames follow the server-first challenge/hello order of the slice §3.1
//! (amended by design R8: the daemon speaks first and `hello` echoes its nonce).

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

pub const SOCKET_NAME: &str = "enroll.sock";
/// One JSON line per frame, at most this many bytes (D5).
const MAX_FRAME: u64 = 16 * 1024;
const IDLE_DEADLINE: Duration = Duration::from_secs(10 * 60);
const FRAME_DEADLINE: Duration = Duration::from_secs(5);
/// A presence connection has no idle limit; the daemon pings it this often
/// and closes it when no matching pong arrives within [`PONG_DEADLINE`]
/// (#1715 §5).
#[cfg(not(test))]
const PING_EVERY: Duration = Duration::from_secs(60);
#[cfg(test)]
const PING_EVERY: Duration = Duration::from_millis(400);
#[cfg(not(test))]
const PONG_DEADLINE: Duration = Duration::from_secs(10);
#[cfg(test)]
const PONG_DEADLINE: Duration = Duration::from_millis(400);
/// Handshakes, ordinary CLI and desktop connections share the original cap.
const MAX_CONCURRENT: usize = 8;
const MAX_BRIDGES: usize = 32;
// Frozen code-signing allowlist from design D5; filenames are not identities.
const TEAM_ID: &str = agent24_os_proc::DEVELOPER_ID_TEAM_ID;
const IDENTIFIERS: &[&str] = &["ai.idoris.agent24", "agent24", "agent24d"];

use crate::enroll_api::*;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub(crate) trait IdentityVerifier: Send + Sync {
    fn start_time(&self, pid: i32) -> io::Result<ProcStart>;
    fn verify(
        &self,
        pid: i32,
        audit_token: Option<agent24_os_proc::AuditToken>,
    ) -> Result<VerifiedIdentity, EnrollErrorCode>;
}

pub(crate) struct SystemIdentityVerifier;
impl IdentityVerifier for SystemIdentityVerifier {
    fn start_time(&self, pid: i32) -> io::Result<ProcStart> {
        agent24_os_proc::start_time(pid).map(|s| ProcStart {
            sec: s.sec,
            usec: s.usec,
        })
    }
    fn verify(
        &self,
        _pid: i32,
        audit_token: Option<agent24_os_proc::AuditToken>,
    ) -> Result<VerifiedIdentity, EnrollErrorCode> {
        let identity = agent24_os_proc::verify_code_identity(
            audit_token.ok_or(EnrollErrorCode::IdentityRejected)?,
            TEAM_ID,
            IDENTIFIERS,
        )
        .map_err(|_| EnrollErrorCode::IdentityRejected)?;
        Ok(VerifiedIdentity {
            kind: IdentityKind::MacosSecCode,
            identifier: identity.identifier,
            team_id: identity.team_id,
            executable: identity.executable,
            audit_token,
        })
    }
}

/// A bound endpoint. Dropping it unlinks the socket node this instance
/// created, and only that node (device + inode must still match).
#[cfg(unix)]
pub struct EnrollEndpoint {
    path: PathBuf,
    identity: (u64, u64),
    listener: Option<tokio::net::UnixListener>,
    /// The daemon's HTTP port, echoed in every `enrolled` frame so the CLI can
    /// refuse a `daemon.json` whose port is not this daemon's (#1446 F1).
    http_port: u16,
}

#[cfg(unix)]
impl EnrollEndpoint {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Start accepting. The task ends when `stop` fires. `http_port` is the
    /// port this daemon's HTTP API actually listens on.
    pub fn serve(
        &mut self,
        stop: CancellationToken,
        generation: String,
        http_port: u16,
        authority: Arc<dyn EnrollAuthority>,
    ) {
        self.http_port = http_port;
        #[cfg(feature = "test-enrollment")]
        if crate::enroll_test_support::enabled() {
            self.serve_with_identity(
                stop,
                generation,
                authority,
                Arc::new(crate::enroll_test_support::UnsignedIdentity),
            );
            return;
        }
        self.serve_with_identity(
            stop,
            generation,
            authority,
            Arc::new(SystemIdentityVerifier),
        );
    }

    fn serve_with_identity(
        &mut self,
        stop: CancellationToken,
        generation: String,
        authority: Arc<dyn EnrollAuthority>,
        verifier: Arc<dyn IdentityVerifier>,
    ) {
        let Some(listener) = self.listener.take() else {
            return;
        };
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT));
        let bridges = Arc::new(tokio::sync::Semaphore::new(MAX_BRIDGES));
        let http_port = self.http_port;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            #[cfg(target_os = "macos")]
                            let audit_token = match agent24_os_proc::peer_audit_token(&stream) {
                                Ok(token) => Some(token),
                                Err(_) => continue,
                            };
                            #[cfg(not(target_os = "macos"))]
                            let audit_token = None;
                            let Ok(permit) = permits.clone().try_acquire_owned() else {
                                continue; // over the cap: drop = close
                            };
                            let stop = stop.clone();
                            let generation = generation.clone();
                            let authority = authority.clone();
                            let verifier = verifier.clone();
                            let bridges = bridges.clone();
                            tokio::spawn(async move {
                                let permit = Arc::new(permit);
                                tokio::select! {
                                    () = stop.cancelled() => {}
                                    () = serve_connection(stream, audit_token, generation, http_port, authority, verifier, stop.clone(), permit, bridges) => {}
                                }
                            });
                        }
                        Err(err) => {
                            // e.g. EMFILE: back off instead of spinning.
                            tracing::warn!("enroll endpoint accept failed: {err}");
                            tokio::select! {
                                () = stop.cancelled() => break,
                                () = tokio::time::sleep(Duration::from_millis(200)) => {}
                            }
                        }
                    },
                }
            }
        });
    }
}

#[cfg(unix)]
impl Drop for EnrollEndpoint {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && (meta.dev(), meta.ino()) == self.identity
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(serde::Deserialize)]
struct Frame {
    v: u32,
    op: String,
    generation: Option<String>,
    nonce: Option<String>,
    method: Option<String>,
    path: Option<String>,
    body_sha256: Option<String>,
    summary: Option<String>,
    /// Only hello selects a role. Renewal reuses the original peer.
    role: Option<String>,
    challenge_id: Option<String>,
    decision: Option<String>,
}

async fn read_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Frame>, EnrollErrorCode> {
    let mut bytes = Vec::new();
    let count = tokio::time::timeout(
        FRAME_DEADLINE,
        reader.take(MAX_FRAME + 1).read_until(b'\n', &mut bytes),
    )
    .await
    .map_err(|_| EnrollErrorCode::Timeout)?
    .map_err(|_| EnrollErrorCode::BadFrame)?;
    if count == 0 {
        return Ok(None);
    }
    if count as u64 > MAX_FRAME || !bytes.ends_with(b"\n") {
        return Err(EnrollErrorCode::BadFrame);
    }
    // Version precedes shape validation, including malformed unknown-version frames.
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| EnrollErrorCode::BadFrame)?;
    if value
        .get("v")
        .and_then(|v| v.as_u64())
        .is_some_and(|v| v != 1)
    {
        return Err(EnrollErrorCode::UnsupportedVersion);
    }
    let frame: Frame = serde_json::from_value(value).map_err(|_| EnrollErrorCode::BadFrame)?;
    if frame.v != 1 {
        return Err(EnrollErrorCode::UnsupportedVersion);
    }
    Ok(Some(frame))
}

async fn send<W: tokio::io::AsyncWrite + Unpin>(
    write: &mut W,
    value: impl serde::Serialize,
) -> io::Result<()> {
    let mut bytes = zeroize::Zeroizing::new(serde_json::to_vec(&value)?);
    bytes.push(b'\n');
    tokio::time::timeout(FRAME_DEADLINE, write.write_all(&bytes)).await??;
    Ok(())
}
async fn send_error<W: tokio::io::AsyncWrite + Unpin>(write: &mut W, code: EnrollErrorCode) {
    tracing::info!(event = "enroll_rejected", code = code.as_code());
    let message = match code {
        EnrollErrorCode::BridgePoolFull => "ACP/MCP bridge connection limit reached",
        EnrollErrorCode::NotElevatedOperation => {
            "elevation for this operation is not available yet"
        }
        _ => "Enrollment rejected",
    };
    let _ = send(
        write,
        serde_json::json!({"v":1,"op":"error","code":code.as_code(),"message":message}),
    )
    .await;
}
async fn enrolled<W: tokio::io::AsyncWrite + Unpin>(
    write: &mut W,
    token: &IssuedToken,
    peer: &EnrolledPeer,
    http_port: u16,
) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct Identity<'a> {
        kind: &'a str,
        identifier: &'a str,
    }
    #[derive(serde::Serialize)]
    struct Enrolled<'a> {
        v: u32,
        op: &'a str,
        token: &'a str,
        expires_in: u64,
        tier: &'a str,
        identity: Identity<'a>,
        http_port: u16,
    }
    send(
        write,
        Enrolled {
            v: 1,
            op: "enrolled",
            token: &token.secret,
            expires_in: token.expires_in,
            tier: "daily",
            identity: Identity {
                kind: "macos_seccode",
                identifier: &peer.identity.identifier,
            },
            http_port,
        },
    )
    .await
}
fn peer_allowed(uid: u32, pid: Option<i32>) -> Option<i32> {
    (uid == rustix::process::geteuid().as_raw())
        .then_some(pid)
        .flatten()
        .filter(|p| *p > 0)
}

/// Keep the connection permit in the blocking job too. If Security.framework
/// outlives its deadline, it cannot accumulate work beyond the connection cap.
#[cfg(unix)]
async fn inspect<T: Send + 'static>(
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    read: impl FnOnce() -> Result<T, EnrollErrorCode> + Send + 'static,
) -> Result<T, EnrollErrorCode> {
    tokio::time::timeout(
        FRAME_DEADLINE,
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read()
        }),
    )
    .await
    .map_err(|_| EnrollErrorCode::Timeout)?
    .map_err(|_| EnrollErrorCode::Internal)?
}

#[cfg(unix)]
async fn recheck(
    verifier: Arc<dyn IdentityVerifier>,
    pid: i32,
    start: ProcStart,
    identity: VerifiedIdentity,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<(), EnrollErrorCode> {
    inspect(permit, move || {
        if verifier.start_time(pid).ok() != Some(start)
            || verify_peer(&*verifier, pid, identity.audit_token)
                .ok()
                .as_ref()
                != Some(&identity)
        {
            return Err(EnrollErrorCode::IdentityRejected);
        }
        Ok(())
    })
    .await
}

fn verify_peer(
    verifier: &dyn IdentityVerifier,
    pid: i32,
    audit_token: Option<agent24_os_proc::AuditToken>,
) -> Result<VerifiedIdentity, EnrollErrorCode> {
    if audit_token
        .is_some_and(|token| token.pid() != pid || !agent24_os_proc::audit_token_is_live(token))
    {
        return Err(EnrollErrorCode::IdentityRejected);
    }
    verifier.verify(pid, audit_token)
}

/// LOCAL_PEERTOKEN is evaluated when it is read, not when the peer connected:
/// it reports whoever wrote last. A forked holder of the socket takes over the
/// reported identity as soon as it writes, so the token read at accept time
/// proves nothing about who sends later frames; every received frame is
/// re-tested against it (design R7). This only covers bytes written after
/// accept; bytes already queued are refused before the challenge (R8).
///
/// Fails closed without an expected token: there is then nothing to compare
/// with (always the case off macOS, where no peer token exists).
#[cfg(unix)]
fn peer_unchanged(
    stream: &tokio::net::UnixStream,
    expected: Option<agent24_os_proc::AuditToken>,
) -> bool {
    expected.is_some_and(|token| {
        agent24_os_proc::peer_audit_token(stream).is_ok_and(|now| now == token)
    })
}

/// Read the next frame, then confirm the writer is still the accepted peer.
/// The comparison covers malformed and unfinished (timed-out) frames too, so
/// a holder cannot hide behind a parse error or a stall; a mismatch always
/// wins over any other outcome. Only a clean EOF with no bytes is exempt.
#[cfg(unix)]
async fn next_frame(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    expected: Option<agent24_os_proc::AuditToken>,
) -> Result<Option<Frame>, EnrollErrorCode> {
    let frame = read_frame(reader).await;
    if !matches!(frame, Ok(None)) && !peer_unchanged(reader.get_ref().as_ref(), expected) {
        return Err(EnrollErrorCode::IdentityRejected);
    }
    frame
}

/// Test entry point with no HTTP port to advertise (the `enrolled` frame then
/// carries `http_port: 0`, which no CLI accepts).
#[cfg(all(test, unix))]
async fn answer(
    stream: tokio::net::UnixStream,
    audit_token: Option<agent24_os_proc::AuditToken>,
    generation: String,
    authority: Arc<dyn EnrollAuthority>,
    verifier: Arc<dyn IdentityVerifier>,
    cancel: CancellationToken,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) {
    serve_connection(
        stream,
        audit_token,
        generation,
        0,
        authority,
        verifier,
        cancel,
        permit,
        Arc::new(tokio::sync::Semaphore::new(MAX_BRIDGES)),
    )
    .await;
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn serve_connection(
    stream: tokio::net::UnixStream,
    audit_token: Option<agent24_os_proc::AuditToken>,
    generation: String,
    http_port: u16,
    authority: Arc<dyn EnrollAuthority>,
    verifier: Arc<dyn IdentityVerifier>,
    cancel: CancellationToken,
    mut permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    bridges: Arc<tokio::sync::Semaphore>,
) {
    let Ok(cred) = stream.peer_cred() else {
        return;
    };
    let Some(pid) = peer_allowed(cred.uid(), cred.pid()) else {
        return;
    };
    if audit_token.is_some_and(|token| token.pid() != pid || token.euid() != cred.uid()) {
        return;
    }
    let initial = verifier.clone();
    let Ok(start) = inspect(permit.clone(), move || {
        initial
            .start_time(pid)
            .map_err(|_| EnrollErrorCode::IdentityRejected)
    })
    .await
    else {
        return;
    };
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    // Server first (design R8). The per-frame token check attributes a frame
    // to whoever wrote last, so it cannot vouch for bytes queued before this
    // point: a process may write `hello`, fork a holder and exec into a signed
    // program before accept. Refuse any connection that already has input,
    // and only accept a `hello` that echoes a nonce sent after this check.
    if !matches!(rustix::io::ioctl_fionread(reader.get_ref().as_ref()), Ok(0)) {
        send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
        return;
    }
    let conn_id = random_hex(8);
    let nonce = random_hex(16);
    if send(
        &mut write,
        serde_json::json!({"v":1,"op":"challenge","conn_id":conn_id,"nonce":nonce}),
    )
    .await
    .is_err()
    {
        return;
    }
    let hello = match next_frame(&mut reader, audit_token).await {
        Ok(Some(frame)) => frame,
        Ok(None) => return,
        Err(code) => {
            send_error(&mut write, code).await;
            return;
        }
    };
    if hello.op != "hello" {
        send_error(&mut write, EnrollErrorCode::BadFrame).await;
        return;
    }
    if hello.nonce.as_deref() != Some(nonce.as_str()) {
        send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
        return;
    }
    if hello.generation.as_deref() != Some(&generation) {
        send_error(&mut write, EnrollErrorCode::GenerationMismatch).await;
        return;
    }
    let bridge = match hello.role.as_deref() {
        // FU: older bridges omit the role and retain shell permissions.
        None | Some("presence") => None,
        Some("acp-bridge") => Some(BridgeRole::Acp),
        Some("mcp-bridge") => Some(BridgeRole::Mcp),
        Some(_) => {
            send_error(&mut write, EnrollErrorCode::BadFrame).await;
            return;
        }
    };
    if bridge.is_some() {
        let Ok(slot) = bridges.try_acquire_owned() else {
            send_error(&mut write, EnrollErrorCode::BridgePoolFull).await;
            return;
        };
        permit = Arc::new(slot);
    }
    let first = verifier.clone();
    let identity = match inspect(permit.clone(), move || {
        verify_peer(&*first, pid, audit_token)
    })
    .await
    {
        Ok(identity) => identity,
        Err(code) => {
            send_error(&mut write, code).await;
            return;
        }
    };
    // Recheck the same audit token: exec changes pidversion, not birth time.
    if let Err(code) = recheck(
        verifier.clone(),
        pid,
        start,
        identity.clone(),
        permit.clone(),
    )
    .await
    {
        send_error(&mut write, code).await;
        return;
    }
    if hello.role.as_deref() == Some("presence") {
        serve_presence(
            reader,
            write,
            audit_token,
            PresencePeer {
                pid,
                start,
                identity,
            },
            verifier,
            authority.presence_connection(),
            permit,
        )
        .await;
        return;
    }
    let peer = EnrolledPeer {
        bridge,
        conn_id,
        uid: cred.uid(),
        pid,
        start,
        identity,
        generation,
    };
    let token = match authority.issue(&peer) {
        Ok(token) => token,
        Err(code) => {
            send_error(&mut write, code).await;
            return;
        }
    };
    // The connection may have changed hands while the token was being issued.
    if !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
        authority.revoke(&peer, &token.token_id);
        send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
        return;
    }
    if enrolled(&mut write, &token, &peer, http_port)
        .await
        .is_err()
    {
        return;
    }
    let mut token_id = token.token_id;
    drop(token.secret);
    // Keep the original socket available throughout the renewal window.
    let idle = if peer.bridge.is_some() {
        Duration::from_secs(token.expires_in) + crate::capabilities::first_party::BRIDGE_RENEW_GRACE
    } else {
        IDLE_DEADLINE
    };
    loop {
        // Presence confirmation runs outside this idle wait. Disconnecting
        // releases capacity but does not revoke the token (D5).
        match tokio::time::timeout(idle, reader.fill_buf()).await {
            Ok(Ok([])) | Ok(Err(_)) | Err(_) => return,
            _ => {}
        }
        let frame = match next_frame(&mut reader, audit_token).await {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(code) => {
                // A frame left unfinished on an enrolled connection cannot be
                // attributed; revoke as for a foreign writer.
                if matches!(
                    code,
                    EnrollErrorCode::IdentityRejected | EnrollErrorCode::Timeout
                ) {
                    authority.revoke(&peer, &token_id);
                }
                send_error(&mut write, code).await;
                return;
            }
        };
        let result = match frame.op.as_str() {
            "renew" => {
                match recheck(
                    verifier.clone(),
                    pid,
                    start,
                    peer.identity.clone(),
                    permit.clone(),
                )
                .await
                {
                    Ok(()) => authority.renew(&peer, &token_id),
                    Err(code) => {
                        authority.revoke(&peer, &token_id);
                        Err(code)
                    }
                }
            }
            "elevate" => {
                if let Err(code) = recheck(
                    verifier.clone(),
                    pid,
                    start,
                    peer.identity.clone(),
                    permit.clone(),
                )
                .await
                {
                    authority.revoke(&peer, &token_id);
                    send_error(&mut write, code).await;
                    return;
                }
                let (Some(method), Some(path), Some(body_sha256)) =
                    (frame.method, frame.path, frame.body_sha256)
                else {
                    send_error(&mut write, EnrollErrorCode::BadFrame).await;
                    return;
                };
                let summary = frame.summary.unwrap_or_default();
                if summary.chars().count() > 200
                    || body_sha256.len() != 64
                    || !body_sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    send_error(&mut write, EnrollErrorCode::BadFrame).await;
                    return;
                }
                let (pending, receive) = tokio::sync::oneshot::channel();
                let connection_cancel = cancel.child_token();
                let future = authority.elevate(
                    &peer,
                    &token_id,
                    ElevateRequest {
                        method,
                        path,
                        body_sha256,
                        client_summary: summary,
                    },
                    pending,
                    connection_cancel.clone(),
                );
                tokio::pin!(future);
                // Poll both: elevate sends pending before awaiting the provider.
                let result = tokio::select! {
                    biased;
                    notice = receive => {
                        if let Ok(notice) = notice
                            && send(&mut write, serde_json::json!({"v":1,"op":"elevation_pending","challenge_id":notice.challenge_id,"channel":notice.channel.as_str()})).await.is_err() { connection_cancel.cancel(); return; }
                        tokio::select! {
                            result = &mut future => result,
                            filled = reader.fill_buf() => {
                                connection_cancel.cancel();
                                // Input during the wait: if a holder wrote it,
                                // the daily token goes too. A bare EOF does not
                                // revoke (D5).
                                let wrote = !matches!(filled, Ok([]));
                                if wrote && !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
                                    authority.revoke(&peer, &token_id);
                                    send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
                                }
                                return;
                            }
                        }
                    }
                    result = &mut future => result,
                };
                // The peer may have exec'd while the user was confirming.
                if let Err(code) = recheck(
                    verifier.clone(),
                    pid,
                    start,
                    peer.identity.clone(),
                    permit.clone(),
                )
                .await
                {
                    authority.revoke(&peer, &token_id);
                    send_error(&mut write, code).await;
                    return;
                }
                if !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
                    authority.revoke(&peer, &token_id);
                    send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
                    return;
                }
                match result {
                    Ok(grant) => {
                        #[derive(serde::Serialize)]
                        struct Elevated<'a> {
                            v: u32,
                            op: &'a str,
                            challenge_id: &'a str,
                            grant: &'a str,
                            expires_in: u64,
                        }
                        if send(
                            &mut write,
                            Elevated {
                                v: 1,
                                op: "elevated",
                                challenge_id: &grant.challenge_id,
                                grant: &grant.secret,
                                expires_in: grant.expires_in,
                            },
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                    Err(code) => send_error(&mut write, code).await,
                }
                continue;
            }
            "presence_answer" | "presence_pong" => Err(EnrollErrorCode::WrongRole),
            _ => Err(EnrollErrorCode::BadFrame),
        };
        match result {
            Ok(new) => {
                if !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
                    authority.revoke(&peer, &new.token_id);
                    authority.revoke(&peer, &token_id);
                    send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
                    return;
                }
                if enrolled(&mut write, &new, &peer, http_port).await.is_err() {
                    return;
                }
                token_id = new.token_id;
            }
            Err(code) => {
                send_error(&mut write, code).await;
                return;
            }
        }
    }
}

/// Who a presence connection belongs to, as verified at `hello`.
#[cfg(unix)]
struct PresencePeer {
    pid: i32,
    start: ProcStart,
    identity: VerifiedIdentity,
}

/// The presence connection (K-B3 #1715): no token is issued; the daemon
/// writes challenges and cancels, the desktop answers them, and a ping keeps
/// the line honest in place of the idle limit. Ending this function (EOF,
/// error, missed pong, replaced) drops the attachment, which settles every
/// challenge as `Unavailable`.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn serve_presence(
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut write: tokio::net::unix::OwnedWriteHalf,
    audit_token: Option<agent24_os_proc::AuditToken>,
    peer: PresencePeer,
    verifier: Arc<dyn IdentityVerifier>,
    presence: Option<Arc<crate::presence_service::ServicePresence>>,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) {
    use crate::presence_service::{Decision, Event};
    // Only the desktop app vouches for presence; `role` is a request, the
    // identity is the daemon's own check (#1715 §1).
    if peer.identity.identifier != crate::knowledge_routes::DESKTOP_SHELL_IDENTIFIER {
        send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
        return;
    }
    let Some(presence) = presence else {
        // Not service mode: the desktop is this daemon's parent and confirms
        // over HTTP (`presence_desktop`).
        send_error(&mut write, EnrollErrorCode::WrongRole).await;
        return;
    };
    let attachment = match presence
        .attach(move || audit_token.is_some_and(agent24_os_proc::audit_token_is_live))
    {
        Ok(attachment) => attachment,
        Err(crate::presence_service::Conflict) => {
            send_error(&mut write, EnrollErrorCode::PresenceConflict).await;
            return;
        }
    };
    if !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
        send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
        return;
    }
    if send(
        &mut write,
        serde_json::json!({"v":1,"op":"presence_ready","identity":{"kind":"macos_seccode","identifier":peer.identity.identifier}}),
    )
    .await
    .is_err()
    {
        return;
    }
    let mut next_ping = tokio::time::Instant::now() + PING_EVERY;
    // The nonce of the ping awaiting its pong, and the pong's deadline.
    let mut ping: Option<(String, tokio::time::Instant)> = None;
    loop {
        let wake_at = ping.as_ref().map_or(next_ping, |(_, deadline)| *deadline);
        tokio::select! {
            event = attachment.next_event() => {
                let frame = match event {
                    Event::Challenge { req, nonce } => serde_json::json!({
                        "v": 1,
                        "op": "presence_challenge",
                        "challenge_id": req.challenge_id,
                        "nonce": nonce,
                        "operation": req.operation.action(),
                        "method": req.method,
                        "path": req.path,
                        "summary": req.summary,
                        "requester": {"identifier": req.requester.identifier, "pid": req.requester.pid, "kind": req.requester.kind.as_str()},
                        "expires_at": req.expires_at,
                    }),
                    Event::Cancel { challenge_id } => serde_json::json!({
                        "v": 1, "op": "presence_cancel", "challenge_id": challenge_id,
                    }),
                    Event::Replaced => return,
                };
                if send(&mut write, frame).await.is_err() {
                    return;
                }
            }
            () = tokio::time::sleep_until(wake_at) => {
                if ping.is_some() {
                    return; // no pong in time
                }
                let nonce = random_hex(16);
                if send(&mut write, serde_json::json!({"v":1,"op":"presence_ping","nonce":nonce})).await.is_err() {
                    return;
                }
                ping = Some((nonce, tokio::time::Instant::now() + PONG_DEADLINE));
            }
            filled = reader.fill_buf() => {
                if matches!(filled, Ok([]) | Err(_)) {
                    return;
                }
                let frame = match next_frame(&mut reader, audit_token).await {
                    Ok(Some(frame)) => frame,
                    Ok(None) => return,
                    Err(code) => {
                        send_error(&mut write, code).await;
                        return;
                    }
                };
                match frame.op.as_str() {
                    "presence_answer" => {
                        let (Some(challenge_id), Some(nonce), Some(decision)) =
                            (frame.challenge_id, frame.nonce, frame.decision)
                        else {
                            send_error(&mut write, EnrollErrorCode::BadFrame).await;
                            return;
                        };
                        let decision = match decision.as_str() {
                            "allow" => Decision::Allow,
                            "deny" => Decision::Deny,
                            _ => {
                                send_error(&mut write, EnrollErrorCode::BadFrame).await;
                                return;
                            }
                        };
                        // The peer may have exec'd since `hello`: an answer
                        // counts only from the process that was verified.
                        if let Err(code) = recheck(
                            verifier.clone(),
                            peer.pid,
                            peer.start,
                            peer.identity.clone(),
                            permit.clone(),
                        )
                        .await
                        {
                            send_error(&mut write, code).await;
                            return;
                        }
                        if !peer_unchanged(reader.get_ref().as_ref(), audit_token) {
                            send_error(&mut write, EnrollErrorCode::IdentityRejected).await;
                            return;
                        }
                        let accepted = attachment.answer(&challenge_id, &nonce, decision);
                        if send(
                            &mut write,
                            serde_json::json!({"v":1,"op":"presence_answered","challenge_id":challenge_id,"accepted":accepted}),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                    "presence_pong" => match (&ping, frame.nonce) {
                        // On time too: a pong that began before the deadline
                        // and finished after it does not count.
                        (Some((expected, deadline)), Some(nonce))
                            if *expected == nonce && tokio::time::Instant::now() <= *deadline =>
                        {
                            ping = None;
                            next_ping = tokio::time::Instant::now() + PING_EVERY;
                        }
                        // Unsolicited or wrong nonce: the line is not honest.
                        _ => return,
                    },
                    "hello" | "renew" | "elevate" => {
                        send_error(&mut write, EnrollErrorCode::WrongRole).await;
                        return;
                    }
                    _ => {
                        send_error(&mut write, EnrollErrorCode::BadFrame).await;
                        return;
                    }
                }
            }
        }
    }
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut value = vec![0; bytes];
    rand::rng().fill_bytes(&mut value);
    value.iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify `dir` is a real directory of ours and make it 0700. Refuses a
/// symlink or a directory owned by someone else. The directory is opened once
/// (`O_NOFOLLOW | O_DIRECTORY`) and checked and chmod-ed through that fd, so
/// nothing can be swapped in between the check and the chmod.
#[cfg(unix)]
fn private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)
        .map_err(|err| {
            io::Error::other(format!(
                "{} is not a plain directory (or is a symlink): {err}",
                dir.display()
            ))
        })?;
    let meta = handle.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other(format!(
            "{} is not owned by this user",
            dir.display()
        )));
    }
    handle.set_permissions(std::fs::Permissions::from_mode(0o700))
}

/// Bind `<dir>/enroll.sock`. The caller must hold the singleton lock: a node
/// already there is then either a corpse (connect refused: unlinked) or a live
/// foreign listener / non-socket (refused, never overwritten).
#[cfg(unix)]
pub fn bind(dir: &Path) -> io::Result<EnrollEndpoint> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    private_dir(dir)?;
    let path = dir.join(SOCKET_NAME);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::other(
                "existing enroll socket has a foreign owner",
            ));
        }
        if !meta.file_type().is_socket() {
            return Err(io::Error::other(format!(
                "{} exists and is not a socket",
                path.display()
            )));
        }
        // Only a definite "nobody is listening" proves a corpse. Any other
        // outcome (accepted, would-block, permission...) leaves it alone.
        match std::os::unix::net::UnixStream::connect(&path) {
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(&path)?;
            }
            Err(err) => {
                return Err(io::Error::other(format!(
                    "{} cannot be proven stale ({err}); not removing it",
                    path.display()
                )));
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} is already accepting connections",
                    path.display()
                )));
            }
        }
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    // From here Drop owns the node, so a failure below still cleans up.
    let identity = std::fs::symlink_metadata(&path).map(|m| (m.dev(), m.ino()))?;
    let endpoint = EnrollEndpoint {
        path: path.clone(),
        identity,
        listener: Some(listener),
        http_port: 0,
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(endpoint)
}

#[cfg(not(unix))]
pub struct EnrollEndpoint;

#[cfg(not(unix))]
impl EnrollEndpoint {
    pub fn path(&self) -> &Path {
        Path::new("")
    }
    pub fn serve(
        &mut self,
        _stop: CancellationToken,
        _generation: String,
        _http_port: u16,
        _authority: Arc<dyn EnrollAuthority>,
    ) {
    }
}

#[cfg(not(unix))]
pub fn bind(_dir: &Path) -> io::Result<EnrollEndpoint> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the enrolment endpoint requires Unix sockets",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// S1-2 (Q2 = a): the production verifier has no bypass. A peer without an
    /// audit token, or one whose code is not Developer ID signed (this unsigned
    /// test binary), is rejected; this holds with or without `test-enrollment`
    /// because that feature swaps the verifier in `serve`, it never loosens this one.
    #[test]
    fn system_verifier_rejects_missing_token_and_unsigned_peer() {
        assert_eq!(
            SystemIdentityVerifier.verify(0, None).unwrap_err(),
            EnrollErrorCode::IdentityRejected
        );
        #[cfg(target_os = "macos")]
        {
            let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
            let token = agent24_os_proc::peer_audit_token(&a).unwrap();
            assert_eq!(
                SystemIdentityVerifier
                    .verify(token.pid(), Some(token))
                    .unwrap_err(),
                EnrollErrorCode::IdentityRejected
            );
        }
    }

    /// The only way past the signature check is the `test-enrollment` feature:
    /// the substitute verifier is compiled in solely behind that cfg (and the
    /// feature is a compile error in release, see `main.rs`).
    #[test]
    fn the_unsigned_bypass_is_only_reachable_behind_the_feature_cfg() {
        let full = include_str!("enroll_endpoint.rs");
        let src = &full[..full.find("mod tests {").unwrap()];
        let main = include_str!("main.rs");
        let bypass = "crate::enroll_test_support::";
        assert_eq!(
            src.matches(bypass).count(),
            2,
            "enabled() + UnsignedIdentity only"
        );
        let at = src.find(bypass).unwrap();
        let gate = src[..at]
            .rfind("#[cfg(feature = \"test-enrollment\")]")
            .unwrap();
        // The gate, `if enabled()` and the substitute sit in one statement.
        assert!(
            src[gate..]
                .lines()
                .take(12)
                .any(|l| l.contains("UnsignedIdentity"))
        );
        assert!(main.contains(
            "#[cfg(feature = \"test-enrollment\")]\n#[path = \"../tests/support/enroll.rs\"]\nmod enroll_test_support;"
        ));
        assert!(main.contains(
            "#[cfg(all(feature = \"test-enrollment\", not(debug_assertions)))]\ncompile_error!"
        ));
    }

    /// K-B3b (PM 11-09): the test switches are read only by
    /// `tests/support/enroll.rs`, which `main.rs` mounts behind the
    /// `test-enrollment` cfg (a compile error in release, asserted above). So
    /// no file under `src/`, which is what a release build compiles, names
    /// any of them; and the one use in `server.rs` sits behind the same cfg.
    #[test]
    fn the_test_switches_are_read_nowhere_a_release_build_compiles() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        // Split so this file does not name them either.
        let names =
            ["UNSIGNED", "PRESENCE", "ENROLL_IDENTIFIER"].map(|n| ["AGENT24_TEST_", n].concat());
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        walk(&root.join("src"), &mut files);
        assert!(files.len() > 50, "walked {} files", files.len());
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            for name in &names {
                assert!(
                    !text.contains(name.as_str()),
                    "{} names {name}",
                    file.display()
                );
            }
        }
        let support = std::fs::read_to_string(root.join("tests/support/enroll.rs")).unwrap();
        assert!(names.iter().all(|n| support.contains(n.as_str())));
        // S2-1 moved serve() into serve_steps.rs: the switches are read there.
        let server = include_str!("serve_steps.rs");
        let server = &server[..server.find("mod tests {").unwrap()];
        let uses: Vec<usize> = server
            .match_indices("crate::enroll_test_support::")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(uses.len(), 2, "fixed_presence() + TestPresence only");
        for at in uses {
            let gate = server[..at]
                .rfind("#[cfg(feature = \"test-enrollment\")]")
                .unwrap();
            assert!(
                server[gate..at].lines().count() <= 3,
                "the cfg gate is right above"
            );
        }
    }

    #[test]
    fn a_loose_directory_of_ours_is_tightened_to_0700() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700);
    }

    #[test]
    fn a_symlinked_directory_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(private_dir(&link).is_err());
    }
}

#[cfg(all(test, unix))]
pub(crate) mod handshake_tests {
    #![allow(clippy::unwrap_used)]
    // Off macOS there is no peer token, so every frame fails closed and the
    // tests that need a successful handshake are macOS-only.
    #![cfg_attr(not(target_os = "macos"), allow(dead_code))]
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Verifier {
        reject: bool,
        changed_start: bool,
        changed_identity: bool,
        starts: AtomicUsize,
        identities: AtomicUsize,
    }
    impl IdentityVerifier for Verifier {
        fn start_time(&self, _pid: i32) -> io::Result<ProcStart> {
            let second = self.starts.fetch_add(1, Ordering::SeqCst) > 0;
            Ok(ProcStart {
                sec: if second && self.changed_start { 2 } else { 1 },
                usec: 0,
            })
        }
        fn verify(
            &self,
            _pid: i32,
            audit_token: Option<agent24_os_proc::AuditToken>,
        ) -> Result<VerifiedIdentity, EnrollErrorCode> {
            if self.reject {
                return Err(EnrollErrorCode::IdentityRejected);
            }
            let second = self.identities.fetch_add(1, Ordering::SeqCst) > 0;
            Ok(VerifiedIdentity {
                kind: IdentityKind::MacosSecCode,
                identifier: if second && self.changed_identity {
                    "other"
                } else {
                    "agent24"
                }
                .into(),
                team_id: TEAM_ID.into(),
                executable: "/agent24".into(),
                audit_token,
            })
        }
    }
    #[derive(Default)]
    struct Authority(AtomicUsize);
    #[async_trait]
    impl EnrollAuthority for Authority {
        fn issue(&self, peer: &EnrolledPeer) -> Result<IssuedToken, EnrollErrorCode> {
            assert_eq!(peer.pid, std::process::id() as i32);
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(IssuedToken {
                token_id: "id".into(),
                secret: zeroize::Zeroizing::new("test-token".into()),
                expires_in: 3600,
            })
        }
        fn revoke(&self, _peer: &EnrolledPeer, _id: &str) {}
        fn renew(&self, peer: &EnrolledPeer, _id: &str) -> Result<IssuedToken, EnrollErrorCode> {
            self.issue(peer)
        }
        async fn elevate(
            &self,
            _peer: &EnrolledPeer,
            _id: &str,
            _request: ElevateRequest,
            _pending: tokio::sync::oneshot::Sender<crate::enroll_api::PendingElevation>,
            _cancel: CancellationToken,
        ) -> Result<ElevationGrant, EnrollErrorCode> {
            Err(EnrollErrorCode::PresenceUnavailable)
        }
    }
    async fn line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> serde_json::Value {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    /// Server first: read the challenge, then send `hello` echoing its nonce.
    async fn hello(client: &mut BufReader<tokio::net::UnixStream>, generation: &str) {
        let challenge = line(client).await;
        assert_eq!(challenge["op"], "challenge");
        send(
            client.get_mut(),
            serde_json::json!({"v":1,"op":"hello","generation":generation,"nonce":challenge["nonce"]}),
        )
        .await
        .unwrap();
    }
    /// `python3 -c <script> <args>`, or `None` (test skipped) without python3.
    fn python(script: &str, args: &[&std::ffi::OsStr]) -> Option<tokio::process::Child> {
        match tokio::process::Command::new("python3")
            .args(["-c", script])
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => Some(child),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "SKIP: python3 is not on PATH ({err}); this test needs a real peer process"
                );
                None
            }
            Err(err) => panic!("spawning python3: {err}"),
        }
    }
    const TEST_HTTP_PORT: u16 = 47_123;
    async fn connect(
        reject: bool,
        changed_start: bool,
        changed_identity: bool,
    ) -> (
        tempfile::TempDir,
        EnrollEndpoint,
        CancellationToken,
        Arc<Authority>,
        BufReader<tokio::net::UnixStream>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut endpoint = bind(dir.path()).unwrap();
        endpoint.http_port = TEST_HTTP_PORT;
        let stop = CancellationToken::new();
        let authority = Arc::new(Authority::default());
        endpoint.serve_with_identity(
            stop.clone(),
            "generation".into(),
            authority.clone(),
            Arc::new(Verifier {
                reject,
                changed_start,
                changed_identity,
                starts: AtomicUsize::new(0),
                identities: AtomicUsize::new(0),
            }),
        );
        let stream = tokio::net::UnixStream::connect(endpoint.path())
            .await
            .unwrap();
        (dir, endpoint, stop, authority, BufReader::new(stream))
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn hello_challenge_enrolled_and_renew_use_original_connection() {
        let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
        hello(&mut client, "generation").await;
        let enrolled = line(&mut client).await;
        assert_eq!(enrolled["token"], "test-token");
        // The CLI refuses to send the token unless this is daemon.json's port.
        assert_eq!(enrolled["http_port"], TEST_HTTP_PORT);
        client
            .get_mut()
            .write_all(b"{\"v\":1,\"op\":\"renew\"}\n")
            .await
            .unwrap();
        let renewed = line(&mut client).await;
        assert_eq!(renewed["op"], "enrolled");
        assert_eq!(renewed["http_port"], TEST_HTTP_PORT);
        assert_eq!(authority.0.load(Ordering::SeqCst), 2);
        stop.cancel();
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn post_enroll_idle_timeout_closes_connection_and_releases_capacity() {
        let (_dir, endpoint, stop, _, mut client) = connect(false, false, false).await;
        hello(&mut client, "generation").await;
        assert_eq!(line(&mut client).await["op"], "enrolled");
        let mut clients = vec![client];
        for _ in 1..MAX_CONCURRENT {
            let mut next = BufReader::new(
                tokio::net::UnixStream::connect(endpoint.path())
                    .await
                    .unwrap(),
            );
            hello(&mut next, "generation").await;
            assert_eq!(line(&mut next).await["op"], "enrolled");
            clients.push(next);
        }
        tokio::time::pause();
        for client in &mut clients {
            let mut bytes = Vec::new();
            let result = tokio::time::timeout(
                Duration::from_secs(601),
                client.read_until(b'\n', &mut bytes),
            )
            .await;
            assert_eq!(result.unwrap().unwrap(), 0);
        }
        tokio::time::resume();
        let mut next = BufReader::new(
            tokio::net::UnixStream::connect(endpoint.path())
                .await
                .unwrap(),
        );
        hello(&mut next, "generation").await;
        assert_eq!(line(&mut next).await["op"], "enrolled");
        stop.cancel();
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn full_bridge_pool_still_allows_cli_enrollment() {
        let (_dir, endpoint, stop, _, mut client) = connect(false, false, false).await;
        let mut bridges = Vec::new();
        for i in 0..=32 {
            let role = ["acp-bridge", "mcp-bridge"][i % 2];
            let challenge = line(&mut client).await;
            send(
                client.get_mut(),
                serde_json::json!({"v":1,"op":"hello","generation":"generation",
                                   "role":role,"nonce":challenge["nonce"]}),
            )
            .await
            .unwrap();
            let reply = line(&mut client).await;
            if i == 32 {
                assert_eq!(reply["op"], "error");
                assert_eq!(reply["code"], "bridge_pool_full");
            } else {
                assert_eq!(reply["op"], "enrolled");
                bridges.push(client);
            }
            client = BufReader::new(
                tokio::net::UnixStream::connect(endpoint.path())
                    .await
                    .unwrap(),
            );
        }
        hello(&mut client, "generation").await;
        assert_eq!(line(&mut client).await["op"], "enrolled");
        stop.cancel();
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn bridge_enrollment_outlives_the_shell_idle_deadline() {
        for role in ["acp-bridge", "mcp-bridge"] {
            let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
            let challenge = line(&mut client).await;
            let hello = serde_json::json!({
                "v":1, "op":"hello", "generation":"generation",
                "nonce":challenge["nonce"], "role":role
            });
            send(client.get_mut(), hello).await.unwrap();
            assert_eq!(line(&mut client).await["op"], "enrolled");
            tokio::time::pause();
            let mut bytes = Vec::new();
            let idle = tokio::time::timeout(
                Duration::from_secs(3600 + 300),
                client.read_until(b'\n', &mut bytes),
            )
            .await;
            assert!(idle.is_err(), "bridge socket closed before renewal");
            tokio::time::resume();
            send(client.get_mut(), serde_json::json!({"v":1,"op":"renew"}))
                .await
                .unwrap();
            assert_eq!(line(&mut client).await["op"], "enrolled");
            assert_eq!(authority.0.load(Ordering::SeqCst), 2);
            stop.cancel();
        }
    }
    #[tokio::test]
    async fn rejected_identity_or_changed_process_never_issues() {
        for (reject, changed_start, changed_identity) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (_dir, _endpoint, stop, authority, mut client) =
                connect(reject, changed_start, changed_identity).await;
            hello(&mut client, "generation").await;
            assert_eq!(line(&mut client).await["code"], "identity_rejected");
            assert_eq!(authority.0.load(Ordering::SeqCst), 0);
            stop.cancel();
        }
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn wrong_generation_version_and_oversize_never_issue() {
        for (frame, code) in [
            (None, "generation_mismatch"),
            (Some(b"{\"v\":2}\n".to_vec()), "unsupported_version"),
            (Some(vec![b'x'; MAX_FRAME as usize + 1]), "bad_frame"),
        ] {
            let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
            match frame {
                None => hello(&mut client, "old").await,
                Some(frame) => {
                    assert_eq!(line(&mut client).await["op"], "challenge");
                    client.get_mut().write_all(&frame).await.unwrap();
                }
            }
            assert_eq!(line(&mut client).await["code"], code);
            assert_eq!(authority.0.load(Ordering::SeqCst), 0);
            stop.cancel();
        }
    }
    /// The nonce proves `hello` was written after the challenge, i.e. after
    /// the queued-input check. A frame without it, or with another, never
    /// enrolls, even from the accepted peer itself.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn hello_must_echo_the_challenge_nonce() {
        for nonce in [
            Some(serde_json::json!("00000000000000000000000000000000")),
            None,
        ] {
            let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
            assert_eq!(line(&mut client).await["op"], "challenge");
            let mut frame = serde_json::json!({"v":1,"op":"hello","generation":"generation"});
            if let Some(nonce) = nonce {
                frame["nonce"] = nonce;
            }
            send(client.get_mut(), frame).await.unwrap();
            assert_eq!(line(&mut client).await["code"], "identity_rejected");
            assert_eq!(authority.0.load(Ordering::SeqCst), 0);
            stop.cancel();
        }
    }
    /// Bytes queued before accept are refused before any challenge, so the
    /// nonce never reaches such a connection (design R8). Driven by hand so
    /// the write is certain to precede accept.
    #[tokio::test]
    async fn prequeued_bytes_are_refused_before_any_challenge() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let mut client = BufReader::new(tokio::net::UnixStream::connect(&socket).await.unwrap());
        client
            .get_mut()
            .write_all(b"{\"v\":1,\"op\":\"hello\",\"generation\":\"g\"}\n")
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        #[cfg(target_os = "macos")]
        let audit_token = Some(agent24_os_proc::peer_audit_token(&stream).unwrap());
        #[cfg(not(target_os = "macos"))]
        let audit_token = None;
        let authority = Arc::new(Authority::default());
        let permit = Arc::new(
            Arc::new(tokio::sync::Semaphore::new(1))
                .acquire_owned()
                .await
                .unwrap(),
        );
        // Bounded: a regressed daemon would enroll and then idle for minutes.
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            answer(
                stream,
                audit_token,
                "g".into(),
                authority.clone(),
                Arc::new(KernelStartVerifier),
                CancellationToken::new(),
                permit,
            ),
        )
        .await;
        // Read one line, not to EOF: Linux resets a Unix socket closed with
        // unread input (our queued hello), so a later read can fail with
        // ECONNRESET after the reply has already arrived.
        let mut output = String::new();
        client.read_line(&mut output).await.unwrap();
        assert_eq!(authority.0.load(Ordering::SeqCst), 0, "{output}");
        let reply: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
        assert_eq!(reply["code"], "identity_rejected", "{output}");
    }
    /// Off macOS there is no peer token to compare frames with: fail closed.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn without_a_peer_token_every_frame_is_refused() {
        let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
        hello(&mut client, "generation").await;
        assert_eq!(line(&mut client).await["code"], "identity_rejected");
        assert_eq!(authority.0.load(Ordering::SeqCst), 0);
        stop.cancel();
    }
    struct KernelStartVerifier;
    impl IdentityVerifier for KernelStartVerifier {
        fn start_time(&self, pid: i32) -> io::Result<ProcStart> {
            SystemIdentityVerifier.start_time(pid)
        }
        fn verify(
            &self,
            _pid: i32,
            audit_token: Option<agent24_os_proc::AuditToken>,
        ) -> Result<VerifiedIdentity, EnrollErrorCode> {
            Ok(VerifiedIdentity {
                kind: IdentityKind::MacosSecCode,
                identifier: "agent24".into(),
                team_id: TEAM_ID.into(),
                executable: std::env::current_exe().unwrap(),
                audit_token,
            })
        }
    }
    /// Exercise the real handshake without binding a listening socket.
    pub(crate) async fn desktop_enrollment(
        authority: Arc<dyn EnrollAuthority>,
    ) -> (BufReader<tokio::net::UnixStream>, CancellationToken) {
        let (server, client) = tokio::net::UnixStream::pair().unwrap();
        #[cfg(target_os = "macos")]
        let audit_token = Some(agent24_os_proc::peer_audit_token(&server).unwrap());
        #[cfg(not(target_os = "macos"))]
        let audit_token = None;
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let permit = Arc::new(
            Arc::new(tokio::sync::Semaphore::new(1))
                .acquire_owned()
                .await
                .unwrap(),
        );
        tokio::spawn(answer(
            server,
            audit_token,
            "daemon-test".into(),
            authority,
            Arc::new(KernelStartVerifier),
            cancel,
            permit,
        ));
        let mut client = BufReader::new(client);
        // Server first (design §10 R8): read the challenge, echo its nonce.
        hello(&mut client, "daemon-test").await;
        (client, stop)
    }

    #[cfg(target_os = "macos")]
    struct HeldPeer {
        child: tokio::process::Child,
        output: BufReader<tokio::process::ChildStdout>,
    }
    #[cfg(target_os = "macos")]
    impl HeldPeer {
        /// `None` when python3 is missing: the caller skips the test.
        async fn connect(socket: &Path, operation: &str) -> Option<Self> {
            let mut child = python(
                include_str!("tests/fixtures/held_peer.py"),
                &[socket.as_os_str(), operation.as_ref()],
            )?;
            let output = BufReader::new(child.stdout.take().unwrap());
            let mut peer = Self { child, output };
            assert_eq!(peer.line().await["stage"], "connected");
            Some(peer)
        }
        async fn line(&mut self) -> serde_json::Value {
            tokio::time::timeout(Duration::from_secs(10), line(&mut self.output))
                .await
                .unwrap()
        }
        async fn command(&mut self, command: u8) {
            self.child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&[command])
                .await
                .unwrap();
        }
        async fn fork(&mut self) {
            self.command(b'e').await;
            assert_eq!(self.line().await["stage"], "holder_ready");
        }
        async fn finish(mut self) -> String {
            self.command(b'q').await;
            let mut output = String::new();
            tokio::time::timeout(
                Duration::from_secs(10),
                self.output.read_to_string(&mut output),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(self.child.wait().await.unwrap().success());
            output
        }
    }
    #[cfg(target_os = "macos")]
    #[derive(Default)]
    struct PeerAuthority {
        issued: AtomicUsize,
        revoked: AtomicUsize,
        /// Elevation stays pending until the connection cancels it.
        hold: bool,
    }
    #[cfg(target_os = "macos")]
    #[async_trait]
    impl EnrollAuthority for PeerAuthority {
        fn issue(&self, _peer: &EnrolledPeer) -> Result<IssuedToken, EnrollErrorCode> {
            self.issued.fetch_add(1, Ordering::SeqCst);
            Ok(IssuedToken {
                token_id: "held-id".into(),
                secret: zeroize::Zeroizing::new("held-secret".into()),
                expires_in: 3600,
            })
        }
        fn revoke(&self, _peer: &EnrolledPeer, id: &str) {
            assert_eq!(id, "held-id");
            self.revoked.fetch_add(1, Ordering::SeqCst);
        }
        fn renew(&self, peer: &EnrolledPeer, _id: &str) -> Result<IssuedToken, EnrollErrorCode> {
            self.issue(peer)
        }
        async fn elevate(
            &self,
            _peer: &EnrolledPeer,
            _id: &str,
            _request: ElevateRequest,
            pending: tokio::sync::oneshot::Sender<crate::enroll_api::PendingElevation>,
            cancel: CancellationToken,
        ) -> Result<ElevationGrant, EnrollErrorCode> {
            if self.hold {
                let _ = pending.send("held-challenge".into());
                cancel.cancelled().await;
            }
            Err(EnrollErrorCode::PresenceUnavailable)
        }
    }
    /// Flags once `answer` has passed its peer_cred checks (start_time is the
    /// first verifier call). LOCAL_PEERPID is also evaluated at call time, so
    /// the holder must not write before that point or the connection would be
    /// dropped silently instead of exercising the per-frame token check.
    #[cfg(target_os = "macos")]
    struct ReadyVerifier(Arc<std::sync::atomic::AtomicBool>);
    #[cfg(target_os = "macos")]
    impl IdentityVerifier for ReadyVerifier {
        fn start_time(&self, pid: i32) -> io::Result<ProcStart> {
            let start = KernelStartVerifier.start_time(pid);
            self.0.store(true, Ordering::SeqCst);
            start
        }
        fn verify(
            &self,
            pid: i32,
            audit_token: Option<agent24_os_proc::AuditToken>,
        ) -> Result<VerifiedIdentity, EnrollErrorCode> {
            KernelStartVerifier.verify(pid, audit_token)
        }
    }
    #[cfg(target_os = "macos")]
    async fn reject_exec_holder(exec_before_accept: bool) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let Some(mut child) = HeldPeer::connect(&socket, "hello").await else {
            return;
        };
        if exec_before_accept {
            child.fork().await;
        }
        let (stream, _) = listener.accept().await.unwrap();
        let audit_token = agent24_os_proc::peer_audit_token(&stream).unwrap();
        assert_eq!(audit_token.pid(), child.child.id().unwrap() as i32);
        let start = SystemIdentityVerifier
            .start_time(audit_token.pid())
            .unwrap();
        if !exec_before_accept {
            child.fork().await;
        }
        assert_eq!(
            SystemIdentityVerifier
                .start_time(audit_token.pid())
                .unwrap(),
            start
        );
        assert_eq!(
            agent24_os_proc::audit_token_is_live(audit_token),
            exec_before_accept
        );
        let authority = Arc::new(PeerAuthority::default());
        let permit = Arc::new(
            Arc::new(tokio::sync::Semaphore::new(1))
                .acquire_owned()
                .await
                .unwrap(),
        );
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task = tokio::spawn(answer(
            stream,
            Some(audit_token),
            "g".into(),
            authority.clone(),
            Arc::new(ReadyVerifier(ready.clone())),
            CancellationToken::new(),
            permit,
        ));
        tokio::time::timeout(Duration::from_secs(10), async {
            while !ready.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        child.command(b'h').await;
        let output = child.finish().await;
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(authority.issued.load(Ordering::SeqCst), 0, "{output}");
        assert!(output.contains("identity_rejected"), "{output}");
        assert!(!output.contains("enrolled"), "{output}");
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn forked_child_cannot_enroll_after_connecting_parent_execs() {
        reject_exec_holder(false).await;
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn forked_child_cannot_enroll_when_parent_execs_before_accept() {
        reject_exec_holder(true).await;
    }
    /// #1448 M1′-b. A writes `hello` before accept, forks a holder B, execs
    /// into a live image A′; only then does the daemon accept. LOCAL_PEERTOKEN
    /// attributes the queued frame to its last writer's current image, A′, so
    /// the per-frame check alone would pass it, and B, which never writes,
    /// would passively read `enrolled`. The queued-input check must refuse it
    /// before the challenge is ever sent.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn prequeue_hello_then_exec_before_accept_never_enrolls_holder() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let Some(mut child) = HeldPeer::connect(&socket, "prequeue").await else {
            return;
        };
        child.fork().await;
        let (stream, _) = listener.accept().await.unwrap();
        let audit_token = agent24_os_proc::peer_audit_token(&stream).unwrap();
        assert_eq!(audit_token.pid(), child.child.id().unwrap() as i32);
        // The attack's precondition: the accepted token is the live, exec'd image.
        assert!(agent24_os_proc::audit_token_is_live(audit_token));
        let authority = Arc::new(PeerAuthority::default());
        let permit = Arc::new(
            Arc::new(tokio::sync::Semaphore::new(1))
                .acquire_owned()
                .await
                .unwrap(),
        );
        let task = tokio::spawn(answer(
            stream,
            Some(audit_token),
            "g".into(),
            authority.clone(),
            Arc::new(KernelStartVerifier),
            CancellationToken::new(),
            permit,
        ));
        // The holder only listens, and only once the daemon is done with the
        // queued bytes: a blocking recv by the holder would itself make it the
        // reported peer and mask the attack (a timing artifact, not a defence).
        tokio::time::timeout(Duration::from_secs(10), async {
            while !task.is_finished() && authority.issued.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        child.command(b'h').await;
        let output = child.finish().await;
        // A regressed daemon idles after enrolling; do not wait it out.
        let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        assert_eq!(authority.issued.load(Ordering::SeqCst), 0, "{output}");
        assert!(output.contains("identity_rejected"), "{output}");
        assert!(!output.contains("challenge"), "{output}");
        assert!(!output.contains("enrolled"), "{output}");
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn verify_peer_rejects_exec_even_when_start_time_is_unchanged() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let Some(mut child) = HeldPeer::connect(&socket, "hello").await else {
            return;
        };
        let (stream, _) = listener.accept().await.unwrap();
        let token = agent24_os_proc::peer_audit_token(&stream).unwrap();
        let start = SystemIdentityVerifier.start_time(token.pid()).unwrap();
        assert!(verify_peer(&KernelStartVerifier, token.pid(), Some(token)).is_ok());
        child.fork().await;
        let result = verify_peer(&KernelStartVerifier, token.pid(), Some(token));
        assert_eq!(
            SystemIdentityVerifier.start_time(token.pid()).unwrap(),
            start
        );
        child.finish().await;
        assert_eq!(result, Err(EnrollErrorCode::IdentityRejected));
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn inherited_holder_frames_revoke_even_while_original_peer_is_live() {
        for op in ["renew", "elevate", "unknown", "malformed", "partial"] {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            let mut endpoint = bind(dir.path()).unwrap();
            let stop = CancellationToken::new();
            let authority = Arc::new(PeerAuthority::default());
            endpoint.serve_with_identity(
                stop.clone(),
                "g".into(),
                authority.clone(),
                Arc::new(KernelStartVerifier),
            );
            let Some(mut child) = HeldPeer::connect(endpoint.path(), op).await else {
                return;
            };
            assert_eq!(child.line().await["op"], "challenge");
            assert_eq!(child.line().await["op"], "enrolled");
            let pid = child.child.id().unwrap() as i32;
            child.fork().await;
            assert!(agent24_os_proc::is_alive(pid));
            child.command(b'h').await;
            let output = child.finish().await;
            stop.cancel();
            assert_eq!(authority.issued.load(Ordering::SeqCst), 1, "{op}: {output}");
            assert_eq!(
                authority.revoked.load(Ordering::SeqCst),
                1,
                "{op}: {output}"
            );
            assert!(output.contains("identity_rejected"), "{op}: {output}");
        }
    }
    /// A holder writing while an elevation is pending ends the wait; the
    /// daily token must be revoked before returning, not just the wait.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn holder_input_during_pending_elevation_revokes() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let mut endpoint = bind(dir.path()).unwrap();
        let stop = CancellationToken::new();
        let authority = Arc::new(PeerAuthority {
            hold: true,
            ..PeerAuthority::default()
        });
        endpoint.serve_with_identity(
            stop.clone(),
            "g".into(),
            authority.clone(),
            Arc::new(KernelStartVerifier),
        );
        let Some(mut child) = HeldPeer::connect(endpoint.path(), "elevate_wait").await else {
            return;
        };
        assert_eq!(child.line().await["op"], "challenge");
        assert_eq!(child.line().await["op"], "enrolled");
        assert_eq!(child.line().await["op"], "elevation_pending");
        child.fork().await;
        child.command(b'h').await;
        let output = child.finish().await;
        stop.cancel();
        assert_eq!(authority.issued.load(Ordering::SeqCst), 1, "{output}");
        assert_eq!(authority.revoked.load(Ordering::SeqCst), 1, "{output}");
        assert!(output.contains("identity_rejected"), "{output}");
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn renew_and_elevate_reject_exec_and_remove_bound_token() {
        for op in ["renew", "elevate"] {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            let mut endpoint = bind(dir.path()).unwrap();
            let stop = CancellationToken::new();
            let store = crate::capabilities::CapabilityStore::new("g");
            let authority = Arc::new(crate::capabilities::first_party::FirstPartyAuthority::new(
                store.clone(),
            ));
            endpoint.serve_with_identity(
                stop.clone(),
                "g".into(),
                authority,
                Arc::new(KernelStartVerifier),
            );
            let Some(mut child) = python(
                include_str!("tests/fixtures/exec_peer.py"),
                &[endpoint.path().as_os_str(), op.as_ref()],
            ) else {
                return;
            };
            let mut output = BufReader::new(child.stdout.take().unwrap());
            assert_eq!(line(&mut output).await["op"], "challenge");
            let enrolled = line(&mut output).await;
            assert_eq!(enrolled["op"], "enrolled");
            let token = enrolled["token"].as_str().unwrap();
            assert!(
                store
                    .require_live_bearer(token, crate::capabilities::unix_now())
                    .is_ok()
            );
            child.stdin.take().unwrap().write_all(b"e").await.unwrap();
            assert_eq!(line(&mut output).await["code"], "identity_rejected");
            assert!(store.shared.state.lock().unwrap().records.is_empty());
            stop.cancel();
        }
    }
    struct AllowPresence;
    #[async_trait]
    impl crate::capabilities::presence::PresenceProvider for AllowPresence {
        async fn confirm(
            &self,
            _req: crate::capabilities::presence::PresenceRequest,
            _cancel: CancellationToken,
        ) -> crate::capabilities::presence::PresenceOutcome {
            crate::capabilities::presence::PresenceOutcome::Allowed
        }
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn real_authority_pending_precedes_result_and_disconnect_does_not_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let mut endpoint = bind(dir.path()).unwrap();
        let store = crate::capabilities::CapabilityStore::new("g");
        let authority = Arc::new(crate::capabilities::first_party::FirstPartyAuthority::new(
            store.clone(),
        ));
        let stop = CancellationToken::new();
        endpoint.serve_with_identity(
            stop.clone(),
            "g".into(),
            authority.clone(),
            Arc::new(KernelStartVerifier),
        );
        let mut client = BufReader::new(
            tokio::net::UnixStream::connect(endpoint.path())
                .await
                .unwrap(),
        );
        hello(&mut client, "g").await;
        let old = line(&mut client).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        // No rejected HTTP body has been cached yet: fail before pending/provider.
        let body = serde_json::to_vec(&serde_json::json!({"manifest":"name: agentear\nversion: '1'\nroute_namespace: /api/v1/agentear\nevent_module: agentear\ndata_dir: ~/.agent24/os/agentear/\nimpl_kind: attached_process\n"})).unwrap();
        let frame = serde_json::json!({"v":1,"op":"elevate","method":"POST","path":"/api/v1/attached","body_sha256":crate::capabilities::first_party::body_digest(&body),"summary":"ignored"});
        send(client.get_mut(), frame.clone()).await.unwrap();
        let rejected = line(&mut client).await;
        assert_eq!(rejected["code"], "not_elevated_operation");
        assert_eq!(
            rejected["message"],
            "elevation for this operation is not available yet"
        );
        let authorization = store
            .validate_bearer(
                &old,
                crate::capabilities::Operation::ModelsRead,
                &crate::capabilities::Resource::global(),
                crate::capabilities::unix_now(),
            )
            .unwrap();
        authority.remember_attached_request(
            &authorization.claims.capability_id,
            &body,
            &[],
            |_| Ok(None),
        );
        send(client.get_mut(), frame.clone()).await.unwrap();
        assert_eq!(line(&mut client).await["op"], "elevation_pending");
        assert_eq!(line(&mut client).await["code"], "presence_unavailable");
        // The frame names the channel the provider reports.
        struct DenyOnSystemBox;
        #[async_trait]
        impl crate::capabilities::presence::PresenceProvider for DenyOnSystemBox {
            async fn confirm(
                &self,
                _req: crate::capabilities::presence::PresenceRequest,
                _cancel: CancellationToken,
            ) -> crate::capabilities::presence::PresenceOutcome {
                crate::capabilities::presence::PresenceOutcome::Denied
            }
            fn channel(&self) -> crate::capabilities::presence::PresenceChannel {
                crate::capabilities::presence::PresenceChannel::SystemAuth
            }
        }
        authority.set_provider(Some(Arc::new(DenyOnSystemBox)));
        send(client.get_mut(), frame.clone()).await.unwrap();
        let pending = line(&mut client).await;
        assert_eq!(pending["op"], "elevation_pending");
        assert_eq!(pending["channel"], "system_auth");
        assert_eq!(line(&mut client).await["code"], "presence_denied");
        authority.set_provider(Some(Arc::new(AllowPresence)));
        send(client.get_mut(), frame).await.unwrap();
        let pending = line(&mut client).await;
        let elevated = line(&mut client).await;
        assert_eq!(pending["op"], "elevation_pending");
        assert_eq!(pending["channel"], "desktop");
        assert_eq!(elevated["op"], "elevated");
        assert_eq!(pending["challenge_id"], elevated["challenge_id"]);
        client
            .get_mut()
            .write_all(b"{\"v\":1,\"op\":\"renew\"}\n")
            .await
            .unwrap();
        let renewed = line(&mut client).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            store
                .require_live_bearer(&old, crate::capabilities::unix_now())
                .is_err()
        );
        drop(client);
        tokio::task::yield_now().await;
        assert!(
            store
                .require_live_bearer(&renewed, crate::capabilities::unix_now())
                .is_ok()
        );
        stop.cancel();
    }

    struct SlowVerifier;
    impl IdentityVerifier for SlowVerifier {
        fn start_time(&self, pid: i32) -> io::Result<ProcStart> {
            SystemIdentityVerifier.start_time(pid)
        }
        fn verify(
            &self,
            _pid: i32,
            _audit_token: Option<agent24_os_proc::AuditToken>,
        ) -> Result<VerifiedIdentity, EnrollErrorCode> {
            std::thread::sleep(FRAME_DEADLINE + Duration::from_millis(100));
            Err(EnrollErrorCode::IdentityRejected)
        }
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn identity_verification_deadline_never_issues() {
        let dir = tempfile::tempdir().unwrap();
        let mut endpoint = bind(dir.path()).unwrap();
        let stop = CancellationToken::new();
        let authority = Arc::new(Authority::default());
        endpoint.serve_with_identity(
            stop.clone(),
            "g".into(),
            authority.clone(),
            Arc::new(SlowVerifier),
        );
        let mut client = BufReader::new(
            tokio::net::UnixStream::connect(endpoint.path())
                .await
                .unwrap(),
        );
        hello(&mut client, "g").await;
        assert_eq!(line(&mut client).await["code"], "timeout");
        assert_eq!(authority.0.load(Ordering::SeqCst), 0);
        stop.cancel();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn handshake_timeout_never_issues() {
        let (_dir, _endpoint, stop, authority, mut client) = connect(false, false, false).await;
        assert_eq!(line(&mut client).await["op"], "challenge");
        assert_eq!(line(&mut client).await["code"], "timeout");
        assert_eq!(authority.0.load(Ordering::SeqCst), 0);
        stop.cancel();
    }
    #[tokio::test]
    async fn no_expected_token_never_counts_as_unchanged() {
        let (a, _b) = tokio::net::UnixStream::pair().unwrap();
        assert!(!peer_unchanged(&a, None));
    }
    #[test]
    fn missing_pid_and_foreign_uid_are_refused() {
        let uid = rustix::process::geteuid().as_raw();
        assert_eq!(peer_allowed(uid, None), None);
        assert_eq!(peer_allowed(uid.wrapping_add(1), Some(1)), None);
        assert_eq!(peer_allowed(uid, Some(-1)), None);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "enroll_presence_tests.rs"]
mod presence_tests;
