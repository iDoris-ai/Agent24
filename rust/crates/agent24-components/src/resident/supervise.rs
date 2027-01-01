//! What the kernel does for every resident component, whatever its lock says
//! (COMPONENT-SPEC-v1 甲.1 形态 2, 甲.7 J-10). The numbers are kernel constants; no lock
//! can change them.
//!
//! **Retry a background bring-up the kernel itself failed.** `start_background`
//! installs (from the bundled archive only) and starts. When that attempt fails, the
//! same task is tried again after [`BRING_UP_AFTER_FIRST`], then [`BRING_UP_AFTER_SECOND`],
//! then [`BRING_UP_AFTER_THIRD`], and from then on every [`BRING_UP_THEREAFTER`]. It does
//! not give up on its own. It stops when the attempt reaches `ready`, when the user
//! installs, starts or stops (that action wins; a stop is not followed by another
//! attempt), or when the kernel shuts down. Not this loop: a crash after `ready`
//! (`restart_loop`), and a start or install the user asked for.
//!
//! **Restart after a crash.** A process that was `ready` and exits without the kernel
//! asking is started again after [`RESTART_BACKOFF_FIRST`], doubling up to
//! [`RESTART_BACKOFF_MAX`]. A start that fails counts as another failure. After
//! [`RESTART_MAX_FAILURES`] failures in a row the component stays `failed` (reason
//! [`RESTART_GAVE_UP`]) until the next explicit `start` or `ensure`. A process that ran
//! for [`RESTART_STABLE_AFTER`] starts the count again. While a restart is due the
//! component is `failed` with reason [`RESTARTING`]. Not restarted: a stop the kernel
//! asked for (by hand, idle, or at shutdown: the state is `stopping` then, not `ready`),
//! anything once the kernel is shutting down, and an `on_demand` component nothing holds
//! a lease on or forwards a call to (the next `ensure` starts it), and a start whose ready
//! answer does not match the lock's `contract` (reason `service_mismatch` or
//! `contract_mismatch`, see [`super::secret`]). A stop (by hand or at
//! shutdown) while a restart is still due calls that restart off and leaves the component
//! `stopped`; nothing is running then, so there is nothing to signal.
//!
//! **The process a previous kernel left behind.** Each started process is written to
//! `<base>/process.json` (pid, process group, start time, executable) and the record is
//! removed once the group is gone. When the component is created, a record that is still
//! there means the kernel that wrote it did not stop its process. Its process group is
//! ended (SIGTERM, the lock's grace, SIGKILL) only when the recorded leader is still
//! alive, has the recorded start time and process group, and runs the recorded executable,
//! which lies in this component's `releases/`. Anything else, a leader that is already
//! gone included, only loses the record: helpers a dead leader left in the group are not
//! reached. Processes are found by pid alone, never by name.

use std::{
    fs,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use rustix::process::{Pid, Signal, getpgid, kill_process_group};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::{GONE_WAIT, ResidentComponent};
use crate::{ComponentState, lock::Start};

/// Wait before the first restart; each further failure doubles it.
pub const RESTART_BACKOFF_FIRST: Duration = Duration::from_secs(1);
/// The longest wait between restarts.
pub const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Failures in a row (crashes and failed restarts) after which the kernel gives up.
pub const RESTART_MAX_FAILURES: u32 = 5;
/// A process that stayed up this long before it crashed starts the count again.
pub const RESTART_STABLE_AFTER: Duration = Duration::from_secs(300);
/// `reason` of a `failed` component whose restart is due.
pub const RESTARTING: &str = "restarting";
/// `reason` of a `failed` component the kernel stopped restarting.
pub const RESTART_GAVE_UP: &str = "crashed_repeatedly";
/// `reason` of a crashed component that is not restarted.
pub(super) const EXITED: &str = "the process exited";
/// Wait after the kernel's own background install or start fails, before the first retry.
pub const BRING_UP_AFTER_FIRST: Duration = Duration::from_secs(30);
/// Wait after that retry fails too.
pub const BRING_UP_AFTER_SECOND: Duration = Duration::from_secs(2 * 60);
/// Wait after the third failure.
pub const BRING_UP_AFTER_THIRD: Duration = Duration::from_secs(10 * 60);
/// Wait after every later failure.
pub const BRING_UP_THEREAFTER: Duration = Duration::from_secs(30 * 60);
const RECORD: &str = "process.json";

/// The restart numbers. Production uses [`RestartPolicy::default`], the constants above;
/// tests pass shorter ones through [`super::ResidentRegistry::set_restart_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    pub backoff_first: Duration,
    pub backoff_max: Duration,
    pub max_failures: u32,
    pub stable_after: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            backoff_first: RESTART_BACKOFF_FIRST,
            backoff_max: RESTART_BACKOFF_MAX,
            max_failures: RESTART_MAX_FAILURES,
            stable_after: RESTART_STABLE_AFTER,
        }
    }
}

impl RestartPolicy {
    /// The wait before the restart that follows failure number `failures` (from 1).
    fn backoff(&self, failures: u32) -> Duration {
        let doubling = 1u32 << failures.saturating_sub(1).min(16);
        self.backoff_first
            .saturating_mul(doubling)
            .min(self.backoff_max)
    }
}

/// The waits for a background install or start the kernel itself failed.
/// Production uses [`BringUpPolicy::default`]; tests pass shorter ones through
/// [`super::ResidentRegistry::set_bring_up_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BringUpPolicy {
    pub after_first: Duration,
    pub after_second: Duration,
    pub after_third: Duration,
    pub thereafter: Duration,
}

impl Default for BringUpPolicy {
    fn default() -> Self {
        Self {
            after_first: BRING_UP_AFTER_FIRST,
            after_second: BRING_UP_AFTER_SECOND,
            after_third: BRING_UP_AFTER_THIRD,
            thereafter: BRING_UP_THEREAFTER,
        }
    }
}

impl BringUpPolicy {
    /// The wait that follows failure number `failures` (from 1).
    fn delay(&self, failures: u32) -> Duration {
        match failures {
            0 | 1 => self.after_first,
            2 => self.after_second,
            3 => self.after_third,
            _ => self.thereafter,
        }
    }
}

/// Kept with the component state, under the same lock as [`Restarts`].
#[derive(Default)]
pub(super) struct BringUp {
    /// Moved when the user installs, starts or stops: a retry still asleep is dropped.
    epoch: u64,
    /// The kernel's attempt failed and its retry loop has not settled yet.
    pending: bool,
}

/// Kept with the component state, under the same lock.
#[derive(Default)]
pub(super) struct Restarts {
    /// Moved by every explicit start: a restart that was due when it changed is dropped.
    epoch: u64,
    generation: u64,
    failures: u32,
    ready_since: Option<Instant>,
    /// A crash was seen and its restart loop has not settled yet: a stop now calls the
    /// restart off instead of being refused.
    pending: bool,
}

impl Restarts {
    /// An explicit `start` or `ensure`: the count starts over and a due restart is off.
    pub(super) fn explicit_start(&mut self) {
        self.epoch += 1;
        self.failures = 0;
        self.pending = false;
    }

    pub(super) fn ready(&mut self) {
        self.generation += 1;
        self.ready_since = Some(Instant::now());
        self.pending = false;
    }

    /// The watcher saw the process of a `ready` component exit on its own.
    pub(super) fn crashed(&mut self) {
        self.pending = true;
    }
}

impl ResidentComponent {
    pub fn restart_counts(&self) -> (u64, u32) {
        let shared = self.shared();
        (shared.restarts.generation, shared.restarts.failures)
    }

    /// Whether a crashed process should be started again now.
    fn wants_restart(&self) -> bool {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        match self.start {
            Start::Background => true,
            Start::OnDemand => self.in_use_by_holder(),
        }
    }

    /// Set `reason` while the component is still the `failed` one this restart is for.
    fn restart_reason(&self, epoch: u64, reason: &str) -> bool {
        let mut shared = self.shared();
        if shared.restarts.epoch != epoch || shared.state != ComponentState::Failed {
            return false;
        }
        shared.reason = Some(reason.to_owned());
        true
    }

    /// A stop that found the component `failed` with a restart still due: the restart is
    /// called off and the component is `stopped`. Returns whether that was the case. The
    /// caller holds the lifecycle lock, so no restart is starting a process right now.
    pub(super) fn call_off_restart(&self) -> bool {
        let mut shared = self.shared();
        if shared.state != ComponentState::Failed || !shared.restarts.pending {
            return false;
        }
        shared.restarts.explicit_start();
        shared.state = ComponentState::Stopped;
        shared.reason = None;
        shared.port = None;
        shared.secret = None;
        true
    }

    /// The restart loop ends for good: show `reason`, and a stop is an ordinary stop again.
    fn settle(&self, epoch: u64, reason: &str) {
        if self.restart_reason(epoch, reason) {
            self.shared().restarts.pending = false;
        }
    }

    /// The user installed or started: a kernel retry still due steps aside.
    /// An install this retry has already claimed (`installing`) is left to finish;
    /// the loop starts the component when it ends.
    pub(super) fn user_supersedes_bring_up(&self) {
        let mut shared = self.shared();
        if !shared.bring_up.pending || shared.state == ComponentState::Installing {
            return;
        }
        shared.bring_up.epoch += 1;
        shared.bring_up.pending = false;
    }

    /// A stop while a kernel retry is still due. The retry is called off. When nothing
    /// is running (`failed` or `absent`), the stop has an effect the user can see:
    /// `stopped` when the release is on disk, `absent` when the install never landed,
    /// so a later install is accepted. The caller holds the lifecycle lock.
    pub(super) fn call_off_bring_up(&self) -> bool {
        let installed = self.installed_on_disk();
        let mut shared = self.shared();
        if !shared.bring_up.pending {
            return false;
        }
        shared.bring_up.epoch += 1;
        shared.bring_up.pending = false;
        if matches!(
            shared.state,
            ComponentState::Failed | ComponentState::Absent
        ) {
            shared.state = if installed {
                ComponentState::Stopped
            } else {
                ComponentState::Absent
            };
            shared.reason = None;
            shared.port = None;
            shared.secret = None;
            true
        } else {
            false
        }
    }

    fn bring_up_is_current(&self, epoch: u64) -> bool {
        let shared = self.shared();
        shared.bring_up.pending
            && shared.bring_up.epoch == epoch
            && !self.closing.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn finish_bring_up(&self, epoch: u64) {
        let mut shared = self.shared();
        if shared.bring_up.epoch == epoch {
            shared.bring_up.pending = false;
        }
    }

    /// One retry loop after the kernel's own background install or start failed.
    /// A loop already pending is left as it is. Nothing is spawned once the kernel
    /// is shutting down, or once the user has stopped the component.
    pub(super) fn spawn_bring_up_retry(self: &Arc<Self>) {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) || self.cancel.is_cancelled() {
            return;
        }
        if self.start != Start::Background {
            return;
        }
        {
            let mut shared = self.shared();
            if shared.bring_up.pending || shared.state == ComponentState::Stopped {
                return;
            }
            shared.bring_up.pending = true;
        }
        let this = self.clone();
        tokio::spawn(this.bring_up_loop());
    }

    async fn bring_up_loop(self: Arc<Self>) {
        let policy = self.bring_up_policy;
        let epoch = self.shared().bring_up.epoch;
        // The attempt that spawned this loop is failure 1.
        let mut failures = 1u32;
        loop {
            if !self.bring_up_is_current(epoch) {
                return;
            }
            tokio::select! {
                () = self.cancel.cancelled() => {
                    self.finish_bring_up(epoch);
                    return;
                }
                () = tokio::time::sleep(policy.delay(failures)) => {}
            }
            if !self.bring_up_is_current(epoch) {
                return;
            }
            // A stop while this retry was asleep has already landed on `stopped`.
            if self.shared().state == ComponentState::Stopped {
                self.finish_bring_up(epoch);
                return;
            }
            if !self.installed_on_disk() {
                let installed = self.install_bundled().await;
                if !self.bring_up_is_current(epoch) {
                    return;
                }
                if installed.is_err() {
                    failures = failures.saturating_add(1);
                    continue;
                }
            }
            if !self.bring_up_is_current(epoch) {
                return;
            }
            match self.start_by_kernel().await {
                Ok(_) => {
                    self.finish_bring_up(epoch);
                    return;
                }
                Err(_) => {
                    if !self.bring_up_is_current(epoch) {
                        return;
                    }
                    let state = self.shared().state;
                    if matches!(state, ComponentState::Ready | ComponentState::Degraded) {
                        self.finish_bring_up(epoch);
                        return;
                    }
                    failures = failures.saturating_add(1);
                }
            }
        }
    }

    /// Called once the process of a `ready` component exited on its own and the state
    /// was set to `failed`. Boxed: the start it makes spawns the next watcher, which
    /// can call this again.
    pub(super) fn after_crash(self: Arc<Self>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.restart_loop())
    }

    async fn restart_loop(self: Arc<Self>) {
        let policy = self.restart;
        let (epoch, mut failures) = {
            let mut shared = self.shared();
            let restarts = &mut shared.restarts;
            let ran = restarts.ready_since.take().map(|since| since.elapsed());
            restarts.failures = if ran.is_some_and(|ran| ran >= policy.stable_after) {
                1
            } else {
                restarts.failures + 1
            };
            (restarts.epoch, restarts.failures)
        };
        loop {
            if !self.wants_restart() {
                self.settle(epoch, EXITED);
                return;
            }
            if failures >= policy.max_failures {
                self.settle(epoch, RESTART_GAVE_UP);
                return;
            }
            if !self.restart_reason(epoch, RESTARTING) {
                return;
            }
            tokio::time::sleep(policy.backoff(failures)).await;
            let mut op = self.op.lock().await;
            // Under the lifecycle lock: an explicit start, install or shutdown that came
            // in during the wait wins.
            if !self.restart_reason(epoch, RESTARTING) {
                return;
            }
            if !self.wants_restart() {
                self.settle(epoch, EXITED);
                return;
            }
            // Never from the network: nobody asked for this start (J-18).
            match self.start_locked(&mut op, false).await {
                Ok(_) => return,
                // The service answered but speaks another contract: starting it again
                // would not change that.
                Err(super::ResidentError::Contract(code)) => {
                    self.settle(epoch, code);
                    return;
                }
                // No verified archive, and this start may not download (J-18): trying
                // again finds none either. Ends here as `download_failed`.
                Err(super::ResidentError::Download(_)) => {
                    self.settle(epoch, super::KERNEL_START_NO_ARCHIVE);
                    return;
                }
                Err(_) => {}
            }
            let mut shared = self.shared();
            if shared.restarts.epoch != epoch {
                return;
            }
            shared.restarts.failures += 1;
            failures = shared.restarts.failures;
        }
    }

    fn record_path(&self) -> PathBuf {
        self.base().join(RECORD)
    }

    /// End what a previous kernel left running for this component (module comment).
    /// Blocks for at most the lock's grace plus [`GONE_WAIT`], and only when a recorded
    /// process checks out.
    pub(super) fn clean_leftover(&self) {
        let path = self.record_path();
        let Ok(bytes) = fs::read(&path) else {
            return;
        };
        match serde_json::from_slice::<RunRecord>(&bytes) {
            Ok(record) if record.is_ours(&self.base()) => {
                // Whether it went or not, a second check could not do better.
                let _ = terminate_group(record.pgid, record.pid, self.stop_grace());
            }
            _ => {}
        }
        let _ = fs::remove_file(&path);
    }

    pub(super) fn has_leftover_record(&self) -> bool {
        self.record_path().exists()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RunRecord {
    pid: i32,
    pgid: i32,
    start_sec: u64,
    start_usec: u64,
    /// Canonical path of the executable the kernel started.
    exe: PathBuf,
}

impl RunRecord {
    fn is_ours(&self, base: &Path) -> bool {
        let Ok(releases) = fs::canonicalize(base.join("releases")) else {
            return false;
        };
        if !self.exe.starts_with(&releases) || !agent24_os_proc::is_alive(self.pid) {
            return false;
        }
        let started = agent24_os_proc::start_time(self.pid)
            .is_ok_and(|t| (t.sec, t.usec) == (self.start_sec, self.start_usec));
        let group = Pid::from_raw(self.pid)
            .and_then(|pid| getpgid(Some(pid)).ok())
            .is_some_and(|group| group.as_raw_nonzero().get() == self.pgid);
        let running = agent24_os_proc::executable_path(self.pid)
            .and_then(fs::canonicalize)
            .is_ok_and(|exe| exe == self.exe);
        started && group && running
    }
}

/// The record of a process the kernel just started as leader of its own group. Nothing
/// is written where the platform cannot tell a process's start time.
pub(super) fn write_record(base: &Path, pid: i32, executable: &Path) {
    let Ok(start) = agent24_os_proc::start_time(pid) else {
        return;
    };
    let Ok(exe) = fs::canonicalize(executable) else {
        return;
    };
    let record = RunRecord {
        pid,
        pgid: pid,
        start_sec: start.sec,
        start_usec: start.usec,
        exe,
    };
    let path = base.join(RECORD);
    let staged = base.join(format!("{RECORD}.tmp"));
    // Best effort: without a record only the cleanup after a kernel crash is lost.
    let _ = serde_json::to_vec(&record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(&staged, bytes))
        .and_then(|()| fs::rename(&staged, &path));
}

pub(super) fn remove_record(base: &Path) {
    let _ = fs::remove_file(base.join(RECORD));
}

/// SIGTERM to the group, the leader's grace, SIGKILL to the group, then wait for the
/// leader to be gone. The leader is not our child: liveness is asked of the system.
fn terminate_group(pgid: i32, leader: i32, grace: Duration) -> bool {
    let Some(group) = Pid::from_raw(pgid) else {
        return false;
    };
    let _ = kill_process_group(group, Signal::TERM);
    let deadline = std::time::Instant::now() + grace;
    while agent24_os_proc::is_alive(leader) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = kill_process_group(group, Signal::KILL);
    let deadline = std::time::Instant::now() + GONE_WAIT;
    loop {
        if !agent24_os_proc::is_alive(leader) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_the_first_wait_up_to_the_cap() {
        let policy = RestartPolicy::default();
        let waits: Vec<_> = (1..=8).map(|n| policy.backoff(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(policy.backoff(u32::MAX), RESTART_BACKOFF_MAX);
    }

    #[test]
    fn bring_up_waits_are_thirty_seconds_then_two_minutes_then_ten_then_every_thirty() {
        let policy = BringUpPolicy::default();
        let waits: Vec<_> = (1..=5).map(|n| policy.delay(n).as_secs()).collect();
        assert_eq!(waits, [30, 120, 600, 1800, 1800]);
    }
}
