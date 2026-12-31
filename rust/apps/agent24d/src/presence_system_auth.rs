//! CORE-2 D7 / MCP-DECISIONS-2026-12-28 §⑤ — presence by system authentication.
//!
//! With no desktop app connected, a high-risk operation is confirmed with
//! Touch ID or the login password. The daemon itself starts the signed
//! `agent24-sysauth` helper (`helpers/sysauth/`), which shows the system box;
//! the requester (a CLI) never authenticates and never supplies a result.
//!
//! - the helper is the file next to this daemon's own binary, nothing else;
//! - nonce and summary go down a private pipe; only *this* child exiting 0
//!   with the same nonce counts as `Allowed`;
//! - one box at a time: a second request while one is up is `Unavailable`
//!   (refused, not queued — the simpler of the two);
//! - a summary longer than [`REASON_MAX_CHARS`] is refused, never clipped;
//! - on timeout or cancel the child is killed through its own handle (PID).
//!
//! [`DesktopOrSystemAuth`] is what service mode asks: the desktop while its
//! presence connection is attached, otherwise this.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::capabilities::presence::{
    PresenceChannel, PresenceOutcome, PresenceProvider, PresenceRequest,
};
use crate::capabilities::unix_now;
use crate::presence_service::ServicePresence;

/// The helper's file name, next to `agent24d`.
pub const HELPER: &str = "agent24-sysauth";

/// How long the box may stay up; the same 60 s as the grant TTL.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The longest summary handed to the system box, in characters. A first
/// value: what the box really shows before it clips is still to be measured
/// on a real Mac (T15).
pub(crate) const REASON_MAX_CHARS: usize = 200;

/// The helper answers one short line; more than this is not read.
const OUTPUT_MAX: u64 = 4096;

/// The helper's exit codes (`helpers/sysauth/main.swift`).
const EXIT_CANCELLED: i32 = 2;
const EXIT_FAILED: i32 = 3;

pub struct SystemAuthPresence {
    helper: Option<PathBuf>,
    timeout: Duration,
    busy: AtomicBool,
}

/// Clears `busy` however `confirm` ends.
struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SystemAuthPresence {
    /// The helper shipped beside this daemon, found the way the daemon finds
    /// its other sibling programs. No environment variable, no request field
    /// and no configuration can name another file.
    #[must_use]
    pub fn bundled() -> Self {
        let helper = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.canonicalize().ok())
            .and_then(|exe| exe.parent().map(|dir| dir.join(HELPER)))
            .filter(|path| path.is_file());
        Self {
            helper,
            timeout: TIMEOUT,
            busy: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn with_helper(helper: PathBuf, timeout: Duration) -> Self {
        Self {
            helper: Some(helper),
            timeout,
            busy: AtomicBool::new(false),
        }
    }

    /// Is there a helper to start? Without one (a dev build, a copy of the
    /// daemon outside the app) this provider only ever answers `Unavailable`.
    #[must_use]
    pub fn available(&self) -> bool {
        self.helper.is_some()
    }
}

fn random_nonce() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What one finished helper run means. Only exit 0 with `ok:true` and our
/// nonce is a yes; an explicit cancel or failed authentication is a no;
/// anything else (other exit codes, a signal, unreadable output, another
/// nonce) proves nothing and is `Unavailable`.
fn judge(status: std::process::ExitStatus, stdout: &[u8], nonce: &str) -> PresenceOutcome {
    match status.code() {
        Some(0) => {
            let line = stdout.split(|b| *b == b'\n').next().unwrap_or_default();
            let Ok(answer) = serde_json::from_slice::<serde_json::Value>(line) else {
                return PresenceOutcome::Unavailable;
            };
            if answer["ok"] == true && answer["nonce"].as_str() == Some(nonce) {
                PresenceOutcome::Allowed
            } else {
                PresenceOutcome::Unavailable
            }
        }
        Some(EXIT_CANCELLED | EXIT_FAILED) => PresenceOutcome::Denied,
        _ => PresenceOutcome::Unavailable,
    }
}

#[async_trait]
impl PresenceProvider for SystemAuthPresence {
    async fn confirm(&self, req: PresenceRequest, cancel: CancellationToken) -> PresenceOutcome {
        let Some(helper) = &self.helper else {
            return PresenceOutcome::Unavailable;
        };
        if req.summary.chars().count() > REASON_MAX_CHARS {
            tracing::warn!(
                event = "system_auth_summary_too_long",
                challenge_id = req.challenge_id
            );
            return PresenceOutcome::Unavailable;
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return PresenceOutcome::Unavailable;
        }
        let _busy = Busy(&self.busy);
        let nonce = random_nonce();
        let mut input = serde_json::json!({"nonce": nonce, "reason": req.summary}).to_string();
        input.push('\n');
        let mut child = match tokio::process::Command::new(helper)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                tracing::warn!(event = "system_auth_spawn_failed", error = %err);
                return PresenceOutcome::Unavailable;
            }
        };
        let pid = child.id();
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill().await;
            return PresenceOutcome::Unavailable;
        };
        let limit = self.timeout.min(Duration::from_secs(
            req.expires_at.saturating_sub(unix_now()),
        ));
        let finished = tokio::select! {
            run = async {
                // A helper that exits without reading leaves a broken pipe;
                // its exit status below says what happened.
                let _ = stdin.write_all(input.as_bytes()).await;
                drop(stdin);
                let mut out = Vec::new();
                let _ = stdout.take(OUTPUT_MAX).read_to_end(&mut out).await;
                child.wait().await.map(|status| judge(status, &out, &nonce))
            } => Ok(run.unwrap_or(PresenceOutcome::Unavailable)),
            () = cancel.cancelled() => Err(PresenceOutcome::Unavailable),
            () = tokio::time::sleep(limit) => Err(PresenceOutcome::TimedOut),
        };
        let outcome = match finished {
            Ok(outcome) => outcome,
            Err(outcome) => {
                // Still running: end this child, by its own handle, and reap it.
                let _ = child.kill().await;
                outcome
            }
        };
        tracing::info!(event = "system_auth_outcome", challenge_id = req.challenge_id, helper_pid = ?pid, outcome = ?outcome);
        outcome
    }

    fn channel(&self) -> PresenceChannel {
        PresenceChannel::SystemAuth
    }
}

/// Service mode's elevation provider: the desktop's dialog while the desktop
/// is connected, otherwise the system authentication box.
pub struct DesktopOrSystemAuth {
    desktop: Arc<ServicePresence>,
    system: Arc<SystemAuthPresence>,
}

impl DesktopOrSystemAuth {
    #[must_use]
    pub fn new(desktop: Arc<ServicePresence>, system: Arc<SystemAuthPresence>) -> Self {
        Self { desktop, system }
    }
}

#[async_trait]
impl PresenceProvider for DesktopOrSystemAuth {
    async fn confirm(&self, req: PresenceRequest, cancel: CancellationToken) -> PresenceOutcome {
        match self.channel() {
            PresenceChannel::Desktop => self.desktop.confirm(req, cancel).await,
            PresenceChannel::SystemAuth => self.system.confirm(req, cancel).await,
        }
    }

    /// With no helper to start, everything stays as it was before this
    /// provider existed: the desktop channel, `Unavailable` when it is away.
    fn channel(&self) -> PresenceChannel {
        if self.desktop.connected() || !self.system.available() {
            PresenceChannel::Desktop
        } else {
            PresenceChannel::SystemAuth
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::capabilities::Operation;
    use crate::capabilities::presence::{RequesterIdentity, RequesterKind};
    use crate::presence_service::{Decision, Event};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn request(summary: &str) -> PresenceRequest {
        PresenceRequest {
            challenge_id: "c1".into(),
            operation: Operation::ModuleAdmin,
            method: "POST".into(),
            path: "/api/v1/attached".into(),
            summary: summary.into(),
            requester: RequesterIdentity {
                identifier: "ai.auraai.agent24".into(),
                pid: 42,
                kind: RequesterKind::CommandLine,
            },
            expires_at: unix_now() + 60,
        }
    }

    /// A stand-in helper: a shell script with the real helper's protocol.
    /// `$nonce` is the nonce it was sent; `$dir` is where it may leave notes.
    /// The PID file is written first, before anything can block, so tests can
    /// wait for that startup mark instead of guessing a duration.
    fn fake_helper(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join(HELPER);
        let script = format!(
            "#!/bin/sh\ndir='{}'\necho $$ > \"$dir/pid\"\nread -r line\nprintf '%s\\n' \"$line\" > \"$dir/input\"\n\
             nonce=$(printf '%s' \"$line\" | sed 's/.*\"nonce\":\"\\([0-9a-f]*\\)\".*/\\1/')\n{body}\n",
            dir.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    const ALLOW: &str = r#"printf '{"nonce":"%s","ok":true}\n' "$nonce"; exit 0"#;
    /// Becomes `sleep` (same PID) so nothing answers. The PID file is already
    /// written by the script preamble, before the `read` below can block.
    const HANG: &str = r#"exec sleep 30"#;

    /// Box timeout for the hang tests: far beyond the fake helper's startup
    /// (a fresh script pays an XProtect scan on first exec — measured ~0.4 s
    /// on a loaded host, seconds under a load spike) so the startup mark
    /// never races the production timer. The verdict is the outcome, never
    /// the elapsed time.
    const HANG_BOX_TIMEOUT: Duration = Duration::from_secs(10);

    fn provider(dir: &Path, body: &str) -> SystemAuthPresence {
        SystemAuthPresence::with_helper(fake_helper(dir, body), Duration::from_secs(10))
    }

    async fn confirm(presence: &SystemAuthPresence, summary: &str) -> PresenceOutcome {
        tokio::time::timeout(
            Duration::from_secs(20),
            presence.confirm(request(summary), CancellationToken::new()),
        )
        .await
        .expect("an outcome within 20s")
    }

    fn alive(pid: i32) -> bool {
        // Signal 0 only asks whether the process exists.
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    /// Waits for the helper's own startup mark — the PID file its script
    /// writes before anything else — not for a fixed time: on a loaded host a
    /// fresh script can take seconds to be scheduled. The deadline only
    /// guards against a helper that never starts at all; no verdict depends
    /// on how long the wait took.
    async fn hung_pid(dir: &Path) -> i32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            if let Ok(text) = std::fs::read_to_string(dir.join("pid"))
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the fake helper never started"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn exit_zero_with_our_nonce_is_allowed_and_the_helper_got_nonce_and_summary() {
        let dir = tempfile::tempdir().unwrap();
        let presence = provider(dir.path(), ALLOW);
        assert_eq!(
            confirm(&presence, "stop the service").await,
            PresenceOutcome::Allowed
        );
        let input: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("input")).unwrap())
                .unwrap();
        assert_eq!(input["reason"], "stop the service");
        assert_eq!(input["nonce"].as_str().unwrap().len(), 32);
    }

    #[tokio::test]
    async fn cancel_and_failed_authentication_are_denied() {
        for code in [2, 3] {
            let dir = tempfile::tempdir().unwrap();
            let body = format!(r#"printf '{{"ok":false,"code":-2}}\n'; exit {code}"#);
            assert_eq!(
                confirm(&provider(dir.path(), &body), "x").await,
                PresenceOutcome::Denied,
                "exit {code}"
            );
        }
    }

    /// The reverse control for "allowed": the same well-formed yes on stdout,
    /// but a non-zero exit, is not a yes.
    #[tokio::test]
    async fn a_non_zero_exit_is_never_allowed_even_with_a_yes_on_stdout() {
        for code in [1, 4, 64] {
            let dir = tempfile::tempdir().unwrap();
            let body = format!(r#"printf '{{"nonce":"%s","ok":true}}\n' "$nonce"; exit {code}"#);
            assert_eq!(
                confirm(&provider(dir.path(), &body), "x").await,
                PresenceOutcome::Unavailable,
                "exit {code}"
            );
        }
    }

    #[tokio::test]
    async fn exit_zero_with_another_nonce_no_nonce_or_no_json_is_not_allowed() {
        for body in [
            r#"printf '{"nonce":"00000000000000000000000000000000","ok":true}\n'; exit 0"#,
            r#"printf '{"ok":true}\n'; exit 0"#,
            r#"printf '{"nonce":"%s","ok":false}\n' "$nonce"; exit 0"#,
            r#"printf '{"nonce":"%s","ok":"true"}\n' "$nonce"; exit 0"#,
            "echo authenticated; exit 0",
            "exit 0",
        ] {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(
                confirm(&provider(dir.path(), body), "x").await,
                PresenceOutcome::Unavailable,
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn a_helper_that_never_answers_times_out_and_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(SystemAuthPresence::with_helper(
            fake_helper(dir.path(), HANG),
            HANG_BOX_TIMEOUT,
        ));
        let task = tokio::spawn({
            let presence = presence.clone();
            async move {
                presence
                    .confirm(request("x"), CancellationToken::new())
                    .await
            }
        });
        // Explicit startup signal first: the helper's own PID file, awaited
        // before any verdict so the production timer never races it.
        let pid = hung_pid(dir.path()).await;
        assert!(alive(pid), "helper {pid} should be running while it hangs");
        let outcome = tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .expect("an outcome within 60s")
            .unwrap();
        assert_eq!(outcome, PresenceOutcome::TimedOut);
        assert!(!alive(pid), "helper {pid} outlived the timeout");
    }

    #[tokio::test]
    async fn cancelling_kills_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        // The cancel below must beat the box's own timeout, so that timeout
        // has to outlast the helper's startup by a wide margin.
        let presence = Arc::new(SystemAuthPresence::with_helper(
            fake_helper(dir.path(), HANG),
            HANG_BOX_TIMEOUT,
        ));
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let (presence, cancel) = (presence.clone(), cancel.clone());
            async move { presence.confirm(request("x"), cancel).await }
        });
        let pid = hung_pid(dir.path()).await;
        // Positive control: the check below can tell a living helper.
        assert!(alive(pid), "helper {pid} should be running before cancel");
        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .expect("an outcome within 60s of the cancel")
            .unwrap();
        assert_eq!(outcome, PresenceOutcome::Unavailable);
        assert!(!alive(pid), "helper {pid} outlived the cancel");
    }

    #[tokio::test]
    async fn only_one_box_at_a_time_and_the_next_request_works_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(provider(dir.path(), HANG));
        let cancel = CancellationToken::new();
        let first = tokio::spawn({
            let (presence, cancel) = (presence.clone(), cancel.clone());
            async move { presence.confirm(request("x"), cancel).await }
        });
        let pid = hung_pid(dir.path()).await;
        std::fs::remove_file(dir.path().join("pid")).unwrap();
        // The second is refused at once and starts no helper.
        let second = tokio::time::timeout(
            Duration::from_millis(500),
            presence.confirm(request("x"), CancellationToken::new()),
        )
        .await
        .expect("refused at once");
        assert_eq!(second, PresenceOutcome::Unavailable);
        assert!(!dir.path().join("pid").exists(), "a second helper started");
        cancel.cancel();
        first.await.unwrap();
        assert!(!alive(pid));
        // Free again: a new request starts a helper.
        let third = tokio::spawn({
            let presence = presence.clone();
            async move {
                presence
                    .confirm(request("x"), CancellationToken::new())
                    .await
            }
        });
        let next = hung_pid(dir.path()).await;
        assert!(alive(next));
        third.abort();
        let _ = third.await;
        for _ in 0..200 {
            if !alive(next) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("helper {next} outlived its dropped request");
    }

    #[tokio::test]
    async fn a_summary_over_the_limit_is_refused_without_starting_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let presence = provider(dir.path(), ALLOW);
        let long = "字".repeat(REASON_MAX_CHARS + 1);
        assert_eq!(
            confirm(&presence, &long).await,
            PresenceOutcome::Unavailable
        );
        assert!(!dir.path().join("input").exists(), "the helper was started");
        // Reverse control: exactly at the limit it is shown whole.
        let fits = "字".repeat(REASON_MAX_CHARS);
        assert_eq!(confirm(&presence, &fits).await, PresenceOutcome::Allowed);
        let input: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("input")).unwrap())
                .unwrap();
        assert_eq!(input["reason"], fits);
    }

    #[tokio::test]
    async fn without_a_helper_it_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let presence =
            SystemAuthPresence::with_helper(dir.path().join("missing"), Duration::from_secs(1));
        assert_eq!(confirm(&presence, "x").await, PresenceOutcome::Unavailable);
        // The test binary has no helper beside it, so `bundled()` finds none.
        assert!(!SystemAuthPresence::bundled().available());
    }

    #[tokio::test]
    async fn with_the_desktop_connected_the_desktop_is_asked_and_no_helper_starts() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = Arc::new(ServicePresence::new());
        let both = Arc::new(DesktopOrSystemAuth::new(
            desktop.clone(),
            Arc::new(provider(dir.path(), ALLOW)),
        ));
        let attachment = desktop.attach(|| true).unwrap();
        assert_eq!(both.channel(), PresenceChannel::Desktop);
        let task = tokio::spawn({
            let both = both.clone();
            async move { both.confirm(request("x"), CancellationToken::new()).await }
        });
        let event = tokio::time::timeout(Duration::from_secs(3), attachment.next_event())
            .await
            .unwrap();
        let Event::Challenge { req, nonce } = event else {
            panic!("expected a challenge, got {event:?}");
        };
        assert!(attachment.answer(&req.challenge_id, &nonce, Decision::Deny));
        assert_eq!(task.await.unwrap(), PresenceOutcome::Denied);
        assert!(!dir.path().join("input").exists(), "the helper was started");
    }

    #[tokio::test]
    async fn with_no_desktop_the_system_box_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = Arc::new(ServicePresence::new());
        let both = DesktopOrSystemAuth::new(desktop.clone(), Arc::new(provider(dir.path(), ALLOW)));
        assert_eq!(both.channel(), PresenceChannel::SystemAuth);
        let outcome = both.confirm(request("x"), CancellationToken::new()).await;
        assert_eq!(outcome, PresenceOutcome::Allowed);
        assert!(dir.path().join("input").exists());
        // The desktop comes: back to the desktop; it leaves: system again.
        let attachment = desktop.attach(|| true).unwrap();
        assert_eq!(both.channel(), PresenceChannel::Desktop);
        drop(attachment);
        assert_eq!(both.channel(), PresenceChannel::SystemAuth);
    }

    #[tokio::test]
    async fn with_no_desktop_and_no_helper_it_stays_the_desktop_channel_and_unavailable() {
        let desktop = Arc::new(ServicePresence::new());
        let both = DesktopOrSystemAuth::new(desktop, Arc::new(SystemAuthPresence::bundled()));
        assert_eq!(both.channel(), PresenceChannel::Desktop);
        let outcome = both.confirm(request("x"), CancellationToken::new()).await;
        assert_eq!(outcome, PresenceOutcome::Unavailable);
    }
}
