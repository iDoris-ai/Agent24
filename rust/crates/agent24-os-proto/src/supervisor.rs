//! ME3-SUP slice 3a — the supervisor loop: one module's whole life.
//!
//! ```text
//!   ┌──────────────────────────────────────────────────────────────────┐
//!   ▼                                                                  │
//! placeholder generation in `Current` (503 module_not_ready)           │
//!   → open a fresh pair of Unix sockets (D4, FU-60) → listen for the │
//!     callback → spawn                                               │
//!   → accept + handshake before the startup deadline                   │
//!   → ready → serve the callback connection (methods bound to THIS     │
//!     generation, FU-49) until one of:                                 │
//!        the process exits · the connection ends (D1) · stop requested │
//!   → stop the process (revoke first, then the group)                  │
//!   → RestartPolicy: restart after a backoff ──────────────────────────┘
//!                    or give up (the breaker)
//! ```
//!
//! Every orderly end of a run goes through [`ModuleProcess::stop`], which
//! revokes the generation before anything is killed; an aborted or panicking
//! loop drops the process instead, and its `Drop` revokes and SIGKILLs. A run whose callback
//! connection ends is over even if the process is still alive (user decision
//! D1): the connection is the generation's lifeline, and a generation does not
//! reconnect.
//!
//! Library only: the daemon does not start supervisors until ME3-SUP slice 4.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent24_domain::SpawnCommand;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::drain::{Current, Generation};
use crate::endpoint::{self, CallbackDir};
use crate::failure::{self, FailureKind, RunFailure};
use crate::initialize::{Expectation, Offer};
use crate::launch::{self, LaunchSpec, Trampoline};
use crate::rpc::{self, Methods};
use crate::supervise::{Decision, ModuleProcess, RestartPolicy, STARTUP_TIMEOUT};

/// What a supervisor starts: one installed module.
#[derive(Debug, Clone)]
pub struct ModuleSpec {
    /// The manifest's name — also what the handshake must claim.
    pub name: String,
    pub command: SpawnCommand,
    pub package_dir: PathBuf,
    pub data_dir: PathBuf,
    pub extra_read_dir: Option<PathBuf>,
    /// The digest of the manifest the kernel read; the handshake must report
    /// the same one.
    pub manifest_digest: String,
    pub trampoline: Trampoline,
    /// Let the module create LibreOffice's pipe (see
    /// [`crate::sandbox::SeatbeltInputs::office_pipe`]). The caller decides
    /// from data it trusts; nothing here knows which module that is.
    pub office_pipe: bool,
}

/// Why a package check refused the next process.
///
/// `code` is one of the integrity reason codes, copied from the typed
/// error. It is `None` for shutdown cancellation and for a failure that is
/// not an integrity refusal. Callers must not parse `message` to recover it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFailure {
    pub message: String,
    pub code: Option<&'static str>,
}

impl PackageFailure {
    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            message: "cancelled".to_owned(),
            code: None,
        }
    }

    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }
}

/// Re-checks a module's installed package before the first spawn and again
/// right before every restart (FU-61, S1-9): does `spec.package_dir` still
/// hold a package whose manifest digests to `spec.manifest_digest`?
/// `None` if yes. Synchronous and does blocking filesystem I/O — the caller
/// in `run_loop` runs it through `spawn_blocking`, not directly on the async
/// task. Built in `agent24d` (the crate that depends on `agent24-os-packages`
/// and knows the on-disk package format) and handed in as an opaque `Fn`, so
/// this crate keeps not knowing what a "package" is beyond the `path` +
/// `digest` it was handed once at mount time.
pub type PackageCheck = Arc<dyn Fn(&ModuleSpec) -> Option<PackageFailure> + Send + Sync>;

/// How long the supervisor waits for things. Production uses [`Timings::default`];
/// tests shorten them so a crash loop runs in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// From spawn to a completed handshake. Past it the run counts as a crash
    /// (SPEC §8: *"spawn 后 N 秒无 initialize 成功 → 按崩溃处理"*).
    pub startup: Duration,
    /// SIGTERM to SIGKILL when a run is stopped.
    pub stop_grace: Duration,
    /// The first restart delay; doubles per consecutive failure.
    pub backoff_base: Duration,
    /// How long a run whose callback channel broke waits — revoked already,
    /// before SIGTERM — for its process to be seen exiting, so a module that
    /// crashed is reported `exited`, not `io` (its socket closes before its
    /// exit is visible). FU-57.
    pub exit_settle: Duration,
}

/// The default [`Timings::exit_settle`].
pub const EXIT_SETTLE: Duration = Duration::from_millis(100);

/// How long a stopped module gets between SIGTERM and SIGKILL. ⚖️ Long enough
/// to flush a little state, short enough that a daemon shutdown does not hang
/// on a module that ignores it.
pub const STOP_GRACE: Duration = Duration::from_secs(3);

impl Default for Timings {
    fn default() -> Self {
        Self {
            startup: STARTUP_TIMEOUT,
            stop_grace: STOP_GRACE,
            backoff_base: crate::supervise::BASE_BACKOFF,
            exit_settle: EXIT_SETTLE,
        }
    }
}

/// Where a supervised module is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Run number `attempt` is starting: spawned or about to be, handshake not
    /// done yet. `after`: the failure of the run before it, if one failed
    /// (FU-57) — `None` for the first.
    Starting {
        attempt: u32,
        after: Option<RunFailure>,
    },
    /// Handshaken and serving.
    Running,
    /// A run is being stopped (revoked already; the process is being
    /// terminated). Next: `Backoff`, `GaveUp`, `Stopped` or `StopFailed`.
    Stopping,
    /// The last run failed — `last` says how (FU-57); the next starts after
    /// `delay`.
    Backoff {
        failures: u32,
        delay: Duration,
        last: RunFailure,
    },
    /// The breaker tripped: no more runs. `last`: how the last run failed.
    /// The loop waits for its stop and then says `Stopped`.
    GaveUp {
        failures: u32,
        within: Duration,
        last: RunFailure,
    },
    /// FU-61: the installed package's manifest changed or its directory
    /// became unusable since this module was mounted, caught right before
    /// what would have been the next restart — not after a spawn/handshake
    /// failure. The supervisor stops here rather than restarting against a
    /// manifest/digest that no longer matches what is on disk: for a
    /// missing directory that restart could only fail to spawn; for a
    /// changed digest it could only fail the handshake's `manifest_mismatch`
    /// check. Either way it is not a run that backoff can fix. `reason` is
    /// the human text. `code` is the integrity reason when there is one,
    /// copied from the typed error, never parsed out of `reason`.
    /// Cancellation uses `code: None` and `reason == "cancelled"`. The loop
    /// waits for its stop and then says `Stopped`, same shape as `GaveUp`.
    PackageChanged {
        reason: String,
        code: Option<&'static str>,
    },
    /// Ended on request. Any process it ran is confirmed gone.
    Stopped,
    /// A run's process could not be confirmed gone: its stop failed, and the
    /// process was dropped — which sends SIGKILL once more while its leader is
    /// unreaped, and nothing once it was reaped (the id may be reused). No new
    /// run is started, and the slot stays held: no other supervisor can start
    /// the module while the old group may still hold its data directory.
    StopFailed { error: String },
    /// The supervisor itself panicked — a bug. A process it held, if any, had
    /// a SIGKILL attempted; the slot says `module_stopping`, and stays held if
    /// a process was not confirmed gone.
    Panicked,
    /// The loop was cancelled before reaching `Stopped` — its handle dropped,
    /// or its runtime shut down. A process not yet confirmed gone had a
    /// SIGKILL attempted on its group, not waited for, and then the slot stays
    /// held; otherwise the slot is released.
    Killed,
}

/// Builds the callback methods for one generation. Called once per run, with
/// that run's generation, so every method it returns is bound to the
/// generation whose handshake the connection completed — not to whatever
/// `Current` holds when a callback arrives (FU-49).
pub type MethodsFor = Arc<dyn Fn(&Arc<Generation>) -> Methods + Send + Sync>;

/// A running supervisor. Dropping it without [`SupervisorHandle::stop`] aborts
/// the loop; the module process it held is dropped with it, which revokes its
/// generation and SIGKILLs its group without grace. A kill not waited for is
/// not a confirmed end, so the slot is then kept held; only a loop caught
/// holding no process (none spawned yet, or all confirmed stopped) releases
/// it.
#[derive(Debug)]
pub struct SupervisorHandle {
    /// `None` while running; `Some(drain)` once a stop was asked for, with how
    /// long a run that is serving may take to finish the requests it has.
    stop: watch::Sender<Option<Duration>>,
    restart: mpsc::Sender<Restart>,
    status: watch::Receiver<Status>,
    task: Option<tokio::task::JoinHandle<()>>,
    /// What is known about the stop, written by the loop as it goes.
    record: crate::stop_record::StopRecordHandle,
}

struct Restart {
    dir: Option<PathBuf>,
    stopped: oneshot::Sender<()>,
}

impl SupervisorHandle {
    /// Rebuild this module's sandbox. The receiver resolves when the old
    /// process has stopped and its proxy slot is waiting for the new run.
    #[must_use]
    pub fn restart_with_read_dir(&self, dir: Option<PathBuf>) -> Option<oneshot::Receiver<()>> {
        if self.status() != Status::Running {
            return None;
        }
        let (stopped, rx) = oneshot::channel();
        self.restart.try_send(Restart { dir, stopped }).ok()?;
        Some(rx)
    }

    /// Where the module is now.
    #[must_use]
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    /// A receiver of the status. A `watch`: it sees the latest value, and a
    /// slow reader can miss short-lived ones in between.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// A shared handle on what is known about this supervisor's stop — taken
    /// before the stop is asked for (the stop consumes the handle), read
    /// after, or at any deadline in between (SHUT-1a).
    #[must_use]
    pub fn stop_record(&self) -> crate::stop_record::StopRecordHandle {
        self.record.clone()
    }

    /// Stop the module (revoke, SIGTERM, grace, SIGKILL) and the loop, and
    /// wait for both. `Ok` only when the module is confirmed gone and the slot
    /// is free for the next supervisor.
    ///
    /// # Errors
    ///
    /// [`SupervisorError::StopFailed`] when a run's process could not be
    /// confirmed gone — the slot stays held, so nothing else starts the module
    /// over it; [`SupervisorError::Panicked`] when the loop itself panicked;
    /// [`SupervisorError::Killed`] when the loop had been cancelled without a
    /// stop (its runtime shut down).
    pub fn stop(self) -> impl std::future::Future<Output = Result<(), SupervisorError>> {
        self.drain_and_stop(Duration::ZERO)
    }

    /// [`SupervisorHandle::stop`], after DRAINING (SPEC §4): a run that is
    /// serving refuses new proxied requests and gets up to `drain` to finish
    /// the ones it has — its callback connection still served, since they may
    /// call back — then it is revoked and stopped. A run that is still
    /// starting, or between runs, is stopped without ever serving, and no run
    /// is started after the request: a module that crashes while draining is
    /// not restarted into a generation nobody drained (review of SUP-4,
    /// round 2).
    ///
    /// The stop is asked for when this is CALLED, not when the future is first
    /// polled: from then on no run becomes Running, and one that is serving
    /// begins DRAINING as soon as its loop is scheduled — whether or not the
    /// caller has spawned the wait yet (SUP-5).
    ///
    /// # Errors
    ///
    /// As [`SupervisorHandle::stop`].
    pub fn drain_and_stop(
        self,
        drain: Duration,
    ) -> impl std::future::Future<Output = Result<(), SupervisorError>> {
        self.drain_and_stop_unless(drain, std::future::pending())
    }

    /// [`SupervisorHandle::drain_and_stop`], unless `abandon` resolves first:
    /// then the loop is aborted AND waited for until it is gone — its module
    /// process dropped, which revokes the generation and attempts a SIGKILL
    /// of its group — before this returns [`SupervisorError::Killed`]. The
    /// kill is attempted, not confirmed (as for `Killed` everywhere). For an owner whose
    /// own deadline must find the kill sent, not merely scheduled: dropping a
    /// stop future only aborts the loop, which is then dropped whenever the
    /// runtime next gets to it (SUP-5, the shutdown cutting short a hot
    /// disable's drain).
    ///
    /// `Killed` only when the abort took effect: a loop that finished its
    /// stop by itself just before keeps its own answer (`Ok`, or
    /// `StopFailed`), and its stop record says it stopped rather than was cut
    /// off (review of SHUT-1a, rounds 2 and 3).
    ///
    /// # Errors
    ///
    /// As [`SupervisorHandle::stop`]; [`SupervisorError::Killed`] when
    /// abandoned.
    pub fn drain_and_stop_unless(
        mut self,
        drain: Duration,
        abandon: impl std::future::Future<Output = ()>,
    ) -> impl std::future::Future<Output = Result<(), SupervisorError>> {
        let _ = self.stop.send(Some(drain));
        async move {
            // Awaited in place, not taken out: a `stop` future dropped half-way
            // — a caller's deadline — drops `self` with the task still in it,
            // and `Drop` aborts it, which SIGKILLs the module now. Taking it
            // out left `Drop` nothing to abort, and the loop finished its
            // graceful stop, detached, past the caller's deadline (review of
            // SUP-4, round 1).
            let joined = match self.task.as_mut() {
                Some(task) => Some(tokio::select! {
                    biased;
                    joined = &mut *task => Some(joined),
                    () = abandon => None,
                }),
                None => None,
            };
            let joined = match joined {
                Some(Some(joined)) => Some(joined),
                Some(None) => {
                    // Giving up: said before the abort, so the loop's end
                    // records a cut rather than a kill (SHUT-1a) — unless the
                    // loop finished its stop by itself before the abort took,
                    // which the join below tells apart; then this is a stop
                    // like any other, and is answered as one (review of
                    // SHUT-1a, round 2).
                    self.record.abandoning();
                    let Some(task) = self.task.take() else {
                        return Err(SupervisorError::Killed);
                    };
                    task.abort();
                    // Resolves only once the task's future is dropped.
                    match task.await {
                        Err(e) if e.is_cancelled() => return Err(SupervisorError::Killed),
                        finished => Some(finished),
                    }
                }
                None => None,
            };
            self.task = None;
            if let Some(Err(e)) = joined
                && e.is_panic()
            {
                tracing::error!("the supervisor loop had panicked: {e}");
                self.record
                    .supervisor(crate::stop_record::SupervisorEnd::Panicked);
                return Err(SupervisorError::Panicked);
            }
            // Only `Stopped` is a clean stop. Anything else at this point — the
            // task cancelled by its runtime's shutdown (`Killed`), say — is
            // not, whatever the `JoinError` said (round 9).
            let status = self.status.borrow().clone();
            self.record.supervisor(match status {
                Status::Stopped | Status::StopFailed { .. } => {
                    crate::stop_record::SupervisorEnd::Stopped
                }
                Status::Panicked => crate::stop_record::SupervisorEnd::Panicked,
                _ => crate::stop_record::SupervisorEnd::Killed,
            });
            match status {
                Status::Stopped => Ok(()),
                Status::StopFailed { error } => Err(SupervisorError::StopFailed { error }),
                Status::Panicked => Err(SupervisorError::Panicked),
                _ => Err(SupervisorError::Killed),
            }
        }
    }
}

/// Why [`SupervisorHandle::stop`] could not report a clean stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorError {
    /// A run's process could not be confirmed gone.
    StopFailed { error: String },
    /// The supervisor loop panicked (a bug); its module had a SIGKILL
    /// attempted.
    Panicked,
    /// The loop was cancelled before a clean stop — its runtime shut down,
    /// say. A process not yet confirmed gone, if any, had a SIGKILL attempted,
    /// not waited for (and then the slot stays held). Not a clean stop either
    /// way.
    Killed,
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StopFailed { error } => write!(f, "{error}"),
            Self::Panicked => f.write_str("the supervisor loop panicked"),
            Self::Killed => f.write_str(
                "the supervisor loop was cancelled before a clean stop; a module process not \
                 yet confirmed gone, if any, had a SIGKILL attempted and the slot kept held",
            ),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// [`supervise`] was refused: another supervisor holds the module's slot.
/// Stop that one first — [`SupervisorHandle::stop`] returning `Ok` frees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotHeld;

impl std::fmt::Display for SlotHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another supervisor holds this module's slot; stop it first")
    }
}

impl std::error::Error for SlotHeld {}

impl Drop for SupervisorHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Start supervising `spec`. Must be called within a Tokio runtime.
///
/// `current` is the proxy's slot for this module: the supervisor puts each
/// run's generation there (and a placeholder between runs, so requests are
/// answered `503 module_not_ready` rather than reaching a dead generation).
///
/// A slot has at most one supervisor: until the one holding it has stopped —
/// its processes confirmed gone — another is refused, so two runs of a module
/// never share its data directory. A supervisor whose stop failed keeps the
/// slot for good.
///
/// `offer` is what every run's `initialize` handshake answers with (T7a/ME-3e):
/// a plain value, not a closure like `methods`, because it depends only on the
/// module's granted capabilities — decided once at mount time — and not on any
/// particular generation, so the same `Offer` is reused across restarts. See
/// `docs/design/T7a-ME3e-grants-and-events.md` §2.
///
/// # Errors
///
/// [`SlotHeld`] when another supervisor holds `current`.
#[allow(clippy::too_many_arguments)]
pub fn supervise(
    spec: ModuleSpec,
    dir: Arc<CallbackDir>,
    current: Arc<Current>,
    methods: MethodsFor,
    offer: Offer,
    timings: Timings,
    package_check: PackageCheck,
    shutdown: CancellationToken,
) -> Result<SupervisorHandle, SlotHeld> {
    // Cloned before `Slot::claim` consumes `current` — attaching the status
    // feed below needs its own handle to the same slot (design doc, Codex
    // round 1 High 7: this is the one production wiring point, and it must
    // not be possible to reach `Ok(SupervisorHandle)` without it happening).
    let current_for_status = current.clone();
    let slot = Slot::claim(current).ok_or(SlotHeld)?;
    let record = slot.record.clone();
    let (stop_tx, stop_rx) = watch::channel(None);
    let (restart, restart_rx) = mpsc::channel(1);
    let (status_tx, status_rx) = watch::channel(Status::Starting {
        attempt: 1,
        after: None,
    });
    current_for_status.attach_status(status_rx.clone());
    // Built here and moved into the task, not built inside it: a task aborted
    // before its first poll drops its future's captures — this guard — but
    // never runs a line of its body (review of ME3-SUP slice 3a, round 4).
    let exit = Exit {
        slot,
        status: status_tx,
    };
    let task = tokio::spawn(run_loop(
        spec,
        dir,
        exit,
        methods,
        offer,
        timings,
        package_check,
        shutdown,
        stop_rx,
        restart_rx,
    ));
    Ok(SupervisorHandle {
        stop: stop_tx,
        restart,
        status: status_rx,
        task: Some(task),
        record,
    })
}

/// How one run ended.
enum Run {
    Restart(Restart),
    /// A stop was requested; the process has been stopped.
    StopRequested,
    /// Shutdown cancelled the run. Either no process was created, or one was
    /// created in the spawn race and already stopped. No generation was
    /// installed and the handshake was not started.
    Cancelled,
    /// The run is over: how it failed (FU-57), and when it became ready (if
    /// it did) and when it ended for [`RestartPolicy::ran`]. `ended_at` is taken
    /// when the run's outcome is known, before the process is stopped: the
    /// stop's grace is not running time, or a module that ignores SIGTERM
    /// would earn a healthy run by being slow to die (review of ME3-SUP
    /// slice 3a).
    Ended {
        failure: RunFailure,
        ready_at: Option<std::time::Instant>,
        ended_at: std::time::Instant,
    },
}

/// This supervisor's hold on the proxy's slot: it is the slot's only
/// supervisor (see [`supervise`]), and it remembers the generation it last put
/// there, which is the one it retires.
struct Slot {
    current: Arc<Current>,
    mine: std::sync::Mutex<Arc<Generation>>,
    /// This lease was given back. `Current::release` does not know who holds
    /// the slot, so a second release by the same supervisor — after a
    /// successor claimed it — would release the successor's claim (review of
    /// ME3-SUP slice 3a, round 7). A lease releases once.
    released: std::sync::atomic::AtomicBool,
    /// A process of this supervisor's exists and is not confirmed gone: set
    /// the moment `spawn` hands one over (no await in between), cleared once
    /// its stop succeeds. What `Exit` releases the slot by — not `Status`,
    /// which says `Starting` for a loop that never got to spawn anything
    /// (review of ME3-SUP slice 3a, round 8).
    unconfirmed: std::sync::atomic::AtomicBool,
    /// What is known about this supervisor's stop (SHUT-1a); the handle
    /// holds a clone.
    record: crate::stop_record::StopRecordHandle,
}

impl Slot {
    /// Hold `current` with a fresh placeholder in it; `None` if another
    /// supervisor holds it.
    fn claim(current: Arc<Current>) -> Option<Self> {
        let mine = Generation::starting();
        current.claim(mine.clone()).then(|| Self {
            current,
            mine: std::sync::Mutex::new(mine),
            released: std::sync::atomic::AtomicBool::new(false),
            unconfirmed: std::sync::atomic::AtomicBool::new(false),
            record: crate::stop_record::StopRecordHandle::default(),
        })
    }

    fn mine(&self) -> std::sync::MutexGuard<'_, Arc<Generation>> {
        self.mine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Put `next` in. Out goes this supervisor's previous generation: a
    /// placeholder, or a run's, revoked by its stop — nothing to do.
    fn install(&self, next: Arc<Generation>) {
        let mut mine = self.mine();
        let _previous = self.current.replace(next.clone());
        *mine = next;
    }

    /// The loop's end after a confirmed stop: retire, release the slot, and
    /// only then say `Stopped` — so whoever sees `Stopped` finds the slot free
    /// (review of ME3-SUP slice 3a, round 6).
    fn stopped(&self, status: &watch::Sender<Status>) {
        self.retire();
        self.release();
        status.send_replace(Status::Stopped);
    }

    /// Give the slot back — once: later calls do nothing, whoever holds the
    /// slot by then.
    fn release(&self) {
        if !self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.current.release();
        }
    }

    /// Leave this supervisor's generation saying `module_stopping`: the module
    /// is not coming back. A run's (revoked already by its stop: a no-op) or a
    /// never-started placeholder (revoking abandons nothing).
    fn retire(&self) {
        drop(self.mine().revoke());
    }
}

/// The loop's slot and status, owned. Every way out — return, panic, the task
/// aborted, even before its first poll — drops this, which retires this
/// supervisor's generation, so no path leaves the slot promising a module that
/// will not come back. It releases the slot only when no process of this
/// supervisor's can be left (`Slot::unconfirmed` clear): after `Stopped`
/// (released already, before `Stopped` was published), or when the loop was
/// aborted with nothing spawned or everything confirmed stopped. Aborted or
/// panicking with a process — or after `StopFailed` — it keeps the slot: the
/// process had at most a SIGKILL attempted, never confirmed (review of
/// ME3-SUP slice 3a, rounds 6 and 8).
struct Exit {
    slot: Slot,
    status: watch::Sender<Status>,
}

impl Drop for Exit {
    fn drop(&mut self) {
        self.slot.retire();
        let holds_no_process = !self
            .slot
            .unconfirmed
            .load(std::sync::atomic::Ordering::SeqCst);
        let panicking = std::thread::panicking();
        if panicking {
            tracing::error!("the supervisor loop panicked");
            self.status.send_replace(Status::Panicked);
        } else if !matches!(
            *self.status.borrow(),
            Status::Stopped | Status::StopFailed { .. }
        ) {
            // Aborted (the handle was dropped): the process went with the task,
            // SIGKILLed, not waited for — so not `Stopped`.
            self.status.send_replace(Status::Killed);
        }
        // Every way out ends the record, including an abort before the loop
        // saw the stop (review of SHUT-1a, round 1). Only `Stopped` says the
        // loop returned having finished its stop: a `StopFailed` loop is still
        // waiting for one when it is aborted, and one that saw its stop wrote
        // so itself before returning (round 2).
        let returned = matches!(*self.status.borrow(), Status::Stopped);
        self.slot
            .record
            .finalize(!holds_no_process, panicking, returned);
        if holds_no_process {
            self.slot.release();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    mut spec: ModuleSpec,
    dir: Arc<CallbackDir>,
    exit: Exit,
    methods: MethodsFor,
    offer: Offer,
    timings: Timings,
    package_check: PackageCheck,
    shutdown: CancellationToken,
    mut stop: watch::Receiver<Option<Duration>>,
    mut restart: mpsc::Receiver<Restart>,
) {
    use crate::stop_record::ProcessAtStop;
    let (slot, status) = (&exit.slot, &exit.status);
    let record = &slot.record;
    let mut policy = RestartPolicy::with_base(timings.backoff_base);
    let mut attempt = 0u32;
    let mut after = None;
    loop {
        attempt += 1;
        // The shutdown token is the same predicate `recheck` uses to return
        // "cancelled", without a hash. A cancel that arrives while
        // `launch::spawn` is still pending is handled inside `run_once`.
        // The spawn backstop is `run_once`'s shutdown `select`. This check is
        // earlier: `run_once` binds a socket pair before that `select`.
        if attempt == 1 && shutdown.is_cancelled() {
            end_because_package_changed(
                &spec,
                slot,
                status,
                record,
                &mut stop,
                PackageFailure::cancelled(),
            )
            .await;
            return;
        }
        // S1-9: the scan hash is not a proof of the bytes that will run.
        // Recheck again before the first process exists, and the restart
        // path below checks again after backoff. Skipping this call lets a
        // file changed in the scan → spawn gap run.
        if attempt == 1
            && let Some(failure) = check_package(&package_check, &spec).await
        {
            end_because_package_changed(&spec, slot, status, record, &mut stop, failure).await;
            return;
        }
        status.send_replace(Status::Starting { attempt, after });
        let (failure, ready_at, ended_at) = match run_once(
            &spec,
            &dir,
            slot,
            &methods,
            &offer,
            &timings,
            &mut stop,
            &shutdown,
            status,
            &mut restart,
        )
        .await
        {
            Err(Unconfirmed(error)) => {
                // The group's end is `failed` (written by `finish` before
                // the process was dropped); a process may still be there.
                record.process(ProcessAtStop::Running);
                // No restart over a group that may still be there.
                tracing::error!(module = %spec.name, "not restarting: {error}");
                slot.retire();
                status.send_replace(Status::StopFailed { error });
                stop_requested(&mut stop).await;
                // The stop it waited for: no drain, the group's end is
                // `failed`, and the loop returns by itself (review of
                // SHUT-1a, round 2).
                saw_stop(record, &stop, ProcessAtStop::Running);
                record.supervisor(crate::stop_record::SupervisorEnd::Stopped);
                return;
            }
            Ok(Run::Restart(request)) => {
                // A user change is not a crash. Re-enter the first-start path
                // for the full package and shutdown checks without backoff.
                spec.extra_read_dir = request.dir;
                slot.install(Generation::starting());
                attempt = 0;
                after = None;
                let _ = request.stopped.send(());
                continue;
            }
            Ok(Run::StopRequested) => {
                slot.stopped(status);
                return;
            }
            Ok(Run::Cancelled) => {
                end_because_package_changed(
                    &spec,
                    slot,
                    status,
                    record,
                    &mut stop,
                    PackageFailure::cancelled(),
                )
                .await;
                return;
            }
            Ok(Run::Ended {
                failure,
                ready_at,
                ended_at,
            }) => (failure, ready_at, ended_at),
        };
        if let Some(ready_at) = ready_at {
            policy.ran(ready_at, ended_at);
        }
        match policy.failed(failure.kind.legacy(), ended_at) {
            Decision::RestartAfter(delay) => {
                // Until the next run is handshaken the slot holds a generation
                // that was never started: requests get `503 module_not_ready`
                // (coming back), not the ended run's `module_stopping`. The one
                // taken out was revoked by its run's stop: nothing to do.
                // After a stop or a give-up the revoked generation stays — the
                // module is not coming back, and `module_stopping` says so.
                slot.install(Generation::starting());
                tracing::warn!(
                    module = %spec.name,
                    kind = %failure.kind,
                    detail = %failure.detail,
                    delay_ms = delay.as_millis(),
                    "module run ended; restarting"
                );
                status.send_replace(Status::Backoff {
                    failures: policy.consecutive_failures(),
                    delay,
                    last: failure.clone(),
                });
                after = Some(failure);
                tokio::select! {
                    biased;
                    () = stop_requested(&mut stop) => {
                        // The placeholder put in above must not outlive the
                        // module: `module_not_ready` would promise a return.
                        saw_stop(record, &stop, ProcessAtStop::None);
                        slot.stopped(status);
                        return;
                    }
                    () = tokio::time::sleep(delay) => {}
                }
                // FU-61: re-check the package right before the next spawn,
                // not before this sleep — a deletion/replacement that
                // happens DURING the backoff would otherwise be missed
                // until the following backoff cycle. Not counted as an
                // `RestartPolicy` failure: it skips the decision of
                // whether to spawn again, it does not produce a new run or
                // a new `RunFailure`.
                if let Some(failure) = check_package(&package_check, &spec).await {
                    end_because_package_changed(&spec, slot, status, record, &mut stop, failure)
                        .await;
                    return;
                }
            }
            Decision::GiveUp { after, within } => {
                tracing::error!(
                    module = %spec.name,
                    kind = %failure.kind,
                    detail = %failure.detail,
                    "{}",
                    Decision::GiveUp { after, within }
                );
                // Also when no run got as far as a process (every spawn
                // failed): the slot may hold a placeholder, never revoked.
                slot.retire();
                status.send_replace(Status::GaveUp {
                    failures: after,
                    within,
                    last: failure,
                });
                stop_requested(&mut stop).await;
                saw_stop(record, &stop, ProcessAtStop::None);
                slot.stopped(status);
                return;
            }
        }
    }
}

/// Package check refused the next process. Same end as a restart whose
/// recheck returned `cancelled`: [`Status::PackageChanged`], no spawn.
async fn end_because_package_changed(
    spec: &ModuleSpec,
    slot: &Slot,
    status: &watch::Sender<Status>,
    record: &crate::stop_record::StopRecordHandle,
    stop: &mut watch::Receiver<Option<Duration>>,
    failure: PackageFailure,
) {
    use crate::stop_record::ProcessAtStop;
    tracing::error!(
        module = %spec.name,
        reason = %failure.message,
        code = failure.code,
        "not spawning: package check failed"
    );
    slot.retire();
    status.send_replace(Status::PackageChanged {
        reason: failure.message,
        code: failure.code,
    });
    stop_requested(stop).await;
    saw_stop(record, stop, ProcessAtStop::None);
    slot.stopped(status);
}

/// Runs `check` off the async task: it does blocking filesystem I/O
/// (`symlink_metadata`, a bounded read, a YAML parse) — bounded but not
/// appropriate on a Tokio worker. `ModuleSpec` is `Clone`; cloning it and
/// the `Arc<dyn Fn>` to move into `spawn_blocking` is cheap next to the I/O
/// itself. A panicked closure is reported as a package-changed reason
/// rather than propagated — this check must never bring the supervisor
/// loop down.
async fn check_package(check: &PackageCheck, spec: &ModuleSpec) -> Option<PackageFailure> {
    let check = check.clone();
    let spec = spec.clone();
    tokio::task::spawn_blocking(move || check(&spec))
        .await
        .unwrap_or_else(|e| {
            Some(PackageFailure::message(format!(
                "the package check panicked: {e}"
            )))
        })
}

/// A run's process could not be confirmed gone: its stop failed.
struct Unconfirmed(String);

/// A stop seen where no drain runs: what there was to stop, and that nothing
/// was drained (review of SHUT-1a, round 1).
fn saw_stop(
    record: &crate::stop_record::StopRecordHandle,
    stop: &watch::Receiver<Option<Duration>>,
    process: crate::stop_record::ProcessAtStop,
) {
    record.process(process);
    record.drain_skipped((*stop.borrow()).unwrap_or_default());
}

/// What the handshake's end decided (see `run_once`).
enum Admitted {
    Ready,
    Stopping,
    Revoked,
}

/// One run: spawn, handshake, serve, and stop. Returns how it ended; the
/// process is always stopped by the time it returns — or, if that could not
/// be confirmed, dropped (one more SIGKILL) and reported as [`Unconfirmed`],
/// after which the loop starts nothing new (review of ME3-SUP slice 3a,
/// round 4).
#[allow(clippy::too_many_arguments)]
async fn run_once(
    spec: &ModuleSpec,
    dir: &CallbackDir,
    slot: &Slot,
    methods: &MethodsFor,
    offer: &Offer,
    timings: &Timings,
    stop: &mut watch::Receiver<Option<Duration>>,
    shutdown: &CancellationToken,
    status: &watch::Sender<Status>,
    restart: &mut mpsc::Receiver<Restart>,
) -> Result<Run, Unconfirmed> {
    use crate::stop_record::ProcessAtStop;
    let record = &slot.record;
    let failed = |failure: RunFailure| Run::Ended {
        failure,
        ready_at: None,
        ended_at: std::time::Instant::now(),
    };
    // D4/FU-60: a fresh pair of Unix domain sockets for every generation — the
    // callback socket and the module's inbound HTTP listener — so a
    // connection pooled or queued for the previous one can never reach this
    // one. Opened together, under one number, so the two can never mismatch
    // (see `CallbackDir::open_generation`).
    let sockets = match dir.open_generation() {
        Ok(s) => s,
        Err(e) => {
            // FU-57's Setup classification, wired in now that it's on `main`
            // (the design's own dependency note — FU-60 was implemented
            // before FU-57 merged, and deferred this rather than duplicate
            // it): neutral wording, since a failure here could be either
            // socket of the pair (`failure::listen`'s doc comment).
            let failure = failure::listen(&e);
            tracing::error!(module = %spec.name, "{failure}");
            return Ok(failed(failure));
        }
    };
    let callback = sockets.callback;
    let listener = sockets.http_listener;
    let http_path = sockets.http_path;
    // Raced against a stop: the package check before the spawn walks a whole
    // tree and can be slow. Dropping `spawn` there is safe — its only await
    // comes before the child exists, and what follows it is a plain `fn`
    // (`launch::start`), so no later await can be added (FU-58). (The
    // blocking walk itself runs on to its end on its own thread, bounded by
    // the entry cap and, for the artifact identity, the byte cap.)
    let spawned = tokio::select! {
        biased;
        () = stop_requested(stop) => {
            saw_stop(record, stop, ProcessAtStop::None);
            return Ok(Run::StopRequested);
        }
        // `close()` has not run yet, so the stop watch is still empty.
        // Dropping `spawn` here is safe: its only await is before the child
        // exists. The check after `spawn` returns only reaps a child that
        // already exists; a restart has no attempt-1 check above this.
        () = shutdown.cancelled() => {
            return Ok(Run::Cancelled);
        }
        spawned = launch::spawn(LaunchSpec {
            name: &spec.name,
            command: &spec.command,
            package_dir: &spec.package_dir,
            data_dir: &spec.data_dir,
            extra_read_dir: spec.extra_read_dir.as_deref(),
            callback_sock: callback.path(),
            trampoline: &spec.trampoline,
            office_pipe: spec.office_pipe,
            listener,
            http_path,
        }) => spawned,
    };
    let mut process = match spawned {
        Ok(mut p) => {
            slot.unconfirmed
                .store(true, std::sync::atomic::Ordering::SeqCst);
            // Dropped without a confirmed stop — the loop cut short, cancelled
            // or panicking — the process says whether it sent SIGKILL.
            let on_drop = record.clone();
            p.on_unstopped_drop(move |group| on_drop.group(group));
            p
        }
        Err(e) => {
            let failure = failure::launch(&e);
            tracing::error!(module = %spec.name, "{failure}");
            return Ok(failed(failure));
        }
    };
    // Known boundary: a cancel between the biased `shutdown` poll above and
    // `launch::spawn` returning can still create this child. Those two polls
    // are one synchronous `select`, and this slice does not make cancel and
    // spawn admission the same step, so the window stays open. Stop the child
    // now — the same `finish` a stop uses, which waits until the group is
    // gone — and do not install a generation or start the handshake.
    if shutdown.is_cancelled() {
        finish(process, timings, &spec.name, status, slot, stop, None).await?;
        return Ok(Run::Cancelled);
    }
    // Checked again: a stop sent while the (biased) select above was already
    // past its stop branch lets the spawn finish in the same poll. Stop that
    // process now rather than hand it a generation (review of SUP-4, round 3).
    if stop.borrow().is_some() {
        saw_stop(record, stop, ProcessAtStop::Running);
        finish(process, timings, &spec.name, status, slot, stop, None).await?;
        return Ok(Run::StopRequested);
    }
    let generation = process.generation().clone();
    // Out goes this supervisor's placeholder, which was never started.
    slot.install(generation.clone());
    let expect = Expectation {
        module: spec.name.clone(),
        manifest_digest: spec.manifest_digest.clone(),
        auth_token: process.token().to_owned(),
        kernel_versions: crate::version::kernel_range(),
        offer: offer.clone(),
    };
    // The same deadline for the accept and the handshake (see `accept_one`).
    let deadline = tokio::time::Instant::now() + timings.startup;
    let handshaken = tokio::select! {
        biased;
        () = stop_requested(stop) => {
            saw_stop(record, stop, ProcessAtStop::Running);
            finish(process, timings, &spec.name, status, slot, stop, None).await?;
            return Ok(Run::StopRequested);
        }
        exited = process.exited() => {
            let failure = failure::exit(&exited);
            tracing::warn!(module = %spec.name, "before its handshake: {failure}");
            return ended_by_itself(process, failure, None, timings, &spec.name, status, slot, stop)
                .await;
        }
        result = async {
            let stream = callback
                .accept_one(deadline)
                .await
                .map_err(|e| failure::accept(&e))?;
            endpoint::handshake(stream, &expect, deadline)
                .await
                .map_err(|e| failure::handshake(&e))
        } => result,
    };
    let handshaken = match handshaken {
        Ok(h) => h,
        Err(failure) => {
            tracing::warn!(module = %spec.name, "{failure}");
            return ended_by_itself(
                process, failure, None, timings, &spec.name, status, slot, stop,
            )
            .await;
        }
    };
    // Built before `Running` is published: a caller's `MethodsFor` that
    // panics must not leave the status saying a module is being served.
    let methods = methods(&generation);
    // The last stop check and `ready` are ONE step: the stop channel's read
    // guard is held across both, so a `drain_and_stop` sending its request
    // lands either before the check — and the generation never runs — or
    // after `ready`, and the serve loop below drains it. A check followed by a
    // separate `ready` let a stop land in between and a stopping module admit
    // work (review of SUP-4, rounds 3 and 4).
    let admitted = {
        let stopping = stop.borrow();
        if stopping.is_some() {
            Admitted::Stopping
        } else if generation.ready() {
            Admitted::Ready
        } else {
            Admitted::Revoked
        }
    };
    match admitted {
        Admitted::Ready => {}
        Admitted::Stopping => {
            saw_stop(record, stop, ProcessAtStop::Running);
            finish(process, timings, &spec.name, status, slot, stop, None).await?;
            return Ok(Run::StopRequested);
        }
        Admitted::Revoked => {
            // Only a revocation moves a generation out of Starting, and only
            // this run stops its process — so this is not expected. It is
            // still not a ready module.
            let failure = RunFailure::new(
                FailureKind::Io,
                "the generation was revoked during its handshake (not expected)",
            );
            tracing::error!(module = %spec.name, "{failure}");
            return ended_by_itself(
                process, failure, None, timings, &spec.name, status, slot, stop,
            )
            .await;
        }
    }
    let ready_at = std::time::Instant::now();
    status.send_replace(Status::Running);
    let serve = rpc::serve_until(
        handshaken.reader,
        handshaken.writer,
        methods,
        rpc::Limits::default(),
        {
            let generation = generation.clone();
            async move { generation.revoked().await }
        },
    );
    let mut serve = std::pin::pin!(serve);
    let outcome = tokio::select! {
        biased;
        () = stop_requested(stop) => None,
        Some(request) = restart.recv() => {
            if finish(process, timings, &spec.name, status, slot, stop, None).await? {
                return Ok(Run::StopRequested);
            }
            return Ok(Run::Restart(request));
        }
        ended = serve.as_mut() => Some(failure::serve(&ended)),
        exited = process.exited() => Some(failure::exit(&exited)),
    };
    if outcome.is_none() {
        record.process(ProcessAtStop::Running);
        let drain = (*stop.borrow()).unwrap_or_default();
        record.drain(
            drain_run(
                &spec.name,
                &generation,
                drain,
                &mut serve,
                &mut process,
                record,
            )
            .await,
        );
    }
    match outcome {
        None => {
            finish(process, timings, &spec.name, status, slot, stop, None).await?;
            Ok(Run::StopRequested)
        }
        Some(failure) => {
            ended_by_itself(
                process,
                failure,
                Some(ready_at),
                timings,
                &spec.name,
                status,
                slot,
                stop,
            )
            .await
        }
    }
}

/// A run that ended by itself: stop what is left of it and say how it failed.
/// `ended_at` is taken here, before the stop — and before the exit settle —
/// so neither counts as running time. A stop that arrived before the group
/// was confirmed gone is what the record describes, and nothing restarts.
#[allow(clippy::too_many_arguments)]
async fn ended_by_itself(
    process: ModuleProcess,
    mut failure: RunFailure,
    ready_at: Option<std::time::Instant>,
    timings: &Timings,
    name: &str,
    status: &watch::Sender<Status>,
    slot: &Slot,
    stop: &watch::Receiver<Option<Duration>>,
) -> Result<Run, Unconfirmed> {
    let ended_at = std::time::Instant::now();
    // `finish` always gets the failure now (not only for `io`): if the stop
    // itself cannot be confirmed, it logs kind and detail together with that
    // one error line — a structured-log consumer should not have to join two
    // lines to see why a run that could not be stopped had failed (review of
    // FU-57, round 1).
    match finish(
        process,
        timings,
        name,
        status,
        slot,
        stop,
        Some(&mut failure),
    )
    .await
    {
        Ok(true) => return Ok(Run::StopRequested),
        Ok(false) => {}
        Err(unconfirmed) => return Err(unconfirmed),
    }
    tracing::warn!(module = name, "run failed: {failure}");
    Ok(Run::Ended {
        failure,
        ready_at,
        ended_at,
    })
}

/// Resolves once a stop has been requested. The `watch::Ref` that `wait_for`
/// yields holds a read guard, which must not live across an await in a task
/// that is spawned: it is dropped here, and only `()` comes out.
///
/// A closed channel is not a stop: the handle closes it only by being
/// dropped, and that aborts this task — which must end as `Killed`, not run
/// a stop path to `Stopped` in the meantime (review of ME3-SUP slice 3a,
/// round 8).
async fn stop_requested(stop: &mut watch::Receiver<Option<Duration>>) {
    if stop.wait_for(Option::is_some).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Let a serving run finish what it has, for up to `drain`: DRAINING refuses
/// new proxied requests; this waits until nothing is in flight, the deadline,
/// the callback connection ending, or the process exiting — whichever is
/// first. The callback connection is served throughout (`serve` is polled
/// here), because a request finishing may call back.
async fn drain_run(
    name: &str,
    generation: &Generation,
    drain: Duration,
    serve: &mut std::pin::Pin<&mut impl std::future::Future<Output = rpc::Ended>>,
    process: &mut ModuleProcess,
    record: &crate::stop_record::StopRecordHandle,
) -> crate::stop_record::DrainEnd {
    use crate::stop_record::{DrainEnd, DrainEndedBy};
    let began = std::time::Instant::now();
    let end = |ended_by| DrainEnd {
        ended_by,
        budget: drain,
        elapsed: began.elapsed(),
    };
    if drain.is_zero() || !generation.begin_drain(began, drain) {
        return end(DrainEndedBy::Skipped);
    }
    record.drain_began(drain);
    tracing::info!(
        module = name,
        in_flight = generation.in_flight(),
        "draining before the stop"
    );
    let deadline = tokio::time::Instant::now() + drain;
    let idle = async {
        while generation.in_flight() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let ended_by = tokio::select! {
        () = idle => DrainEndedBy::Idle,
        () = tokio::time::sleep_until(deadline) => DrainEndedBy::Deadline,
        _ = serve.as_mut() => DrainEndedBy::CallbackEnded,
        _ = process.exited() => DrainEndedBy::ProcessExited,
    };
    end(ended_by)
}

/// Stop a run's process, with the status saying so while it happens. A stop
/// that fails is reported: the process is dropped, which SIGKILLs its group
/// once more, but its end is not confirmed.
///
/// Returns whether a stop had been asked for when the group was confirmed
/// gone — then its facts are what the record describes (SHUT-1a). It is read
/// at that moment, not decided by the caller beforehand: a run that ended by
/// itself while a stop arrived is that stop (review of SHUT-1a, round 1). A
/// stop that fails ends the supervisor for good and is recorded either way.
async fn finish(
    mut process: ModuleProcess,
    timings: &Timings,
    name: &str,
    status: &watch::Sender<Status>,
    slot: &Slot,
    stop: &watch::Receiver<Option<Duration>>,
    mut settle: Option<&mut RunFailure>,
) -> Result<bool, Unconfirmed> {
    let record = &slot.record;
    // Revoked before `Stopping` is published: whoever sees `Stopping` must
    // find new work already refused (review of ME3-SUP slice 3a, round 2).
    // A `false` here — revoked by someone else — is reported by `stop`.
    let _ = process.begin_stop();
    status.send_replace(Status::Stopping);
    // FU-57: a callback channel that broke is often a process that crashed —
    // its socket closes before its exit is visible. Revoked already (above),
    // so nothing is admitted meanwhile, give the exit a moment to show
    // before SIGTERM. A stop wins over both: it goes on at once, and the
    // `gone` below makes this run that stop. `settle` also carries the
    // failure for the Unconfirmed log below when this is a real stop path
    // (`None`) versus a run that ended by itself; only an `io` kind races —
    // the others already know how they ended.
    if let Some(failure) = settle.as_deref_mut()
        && failure.kind == FailureKind::Io
    {
        let mut asked = stop.clone();
        tokio::select! {
                biased;
                () = stop_requested(&mut asked) => {}
                exited = process.exited() => {
                    if let Ok(exit) = exited {
                        *failure = RunFailure::new(
                            FailureKind::Exited,
                            format!("the module {exit} (its callback ended first: {})", failure.detail),
                        );
                    }
                }
                () = tokio::time::sleep(timings.exit_settle) => {}
        }
    }
    // Recorded the moment the group is confirmed empty — before the wait for
    // the output drains and before anything that could panic (a log line
    // included), so neither a cancellation nor a panic past that point leaves
    // a stopped supervisor holding its slot (rounds 9 and 10).
    // The stop's facts are recorded right after, in one step; only then the
    // warnings — at once, not after the output drains that follow, which a
    // deadline can cut (review of SHUT-1a, round 1).
    let mut stop_seen = false;
    let gone = |facts| {
        slot.unconfirmed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let asked = *stop.borrow();
        if let Some(budget) = asked {
            record.stopped_gone(budget, facts);
            stop_seen = true;
            warn_if_tight(name, timings, &record.snapshot());
        }
    };
    match process.stop_then(timings.stop_grace, gone).await {
        Ok(report) => {
            if !report.abandoned.is_empty() {
                tracing::warn!(
                    module = name,
                    abandoned = ?report.abandoned,
                    "requests in flight when the module stopped: outcome unknown"
                );
            }
            Ok(stop_seen)
        }
        Err(failed) => {
            // Recorded before `failed` — which owns the process — is dropped:
            // the drop would otherwise describe the group first, as a mere
            // kill attempt (SHUT-1a).
            record.group(crate::stop_record::GroupEnd::Failed);
            let error = format!("the module could not be confirmed stopped: {failed}");
            drop(failed);
            // FU-57: how the run had failed, before its stop could not be
            // confirmed, in the same line (review round 1) — a structured
            // log consumer should not have to join two events.
            match settle {
                Some(failure) => tracing::error!(
                    module = name,
                    kind = %failure.kind,
                    detail = %failure.detail,
                    "{error}"
                ),
                None => tracing::error!(module = name, "{error}"),
            }
            Err(Unconfirmed(error))
        }
    }
}

/// Say so, at once, when a stop suggests a budget is too tight: the leader
/// needed SIGKILL after its grace, or the drain ran out with requests still
/// in flight (SHUT-1a). The names are the knobs a daemon exposes for them.
fn warn_if_tight(name: &str, timings: &Timings, r: &crate::stop_record::StopRecord) {
    use crate::stop_record::{DrainEndedBy, Leader};
    if r.leader == Some(Leader::KilledAfterGrace) {
        tracing::warn!(
            module = name,
            grace_ms = timings.stop_grace.as_millis(),
            stop_ms = r.stop_elapsed.unwrap_or_default().as_millis(),
            "the module did not exit within its stop grace and was SIGKILLed — raise \
             A24_COMPONENT_STOP_GRACE_MS if it needs longer to flush"
        );
    }
    let cut = r.abandoned.unwrap_or(0) + r.never_sent.unwrap_or(0);
    if let Some(drain) = r.drain
        && drain.ended_by == DrainEndedBy::Deadline
        && cut > 0
    {
        tracing::warn!(
            module = name,
            drain_ms = drain.budget.as_millis(),
            sent_outcome_unknown = r.abandoned.unwrap_or(0),
            never_sent = r.never_sent.unwrap_or(0),
            "the drain ended with {cut} request(s) still in flight — raise \
             A24_MODULE_DRAIN_MS if requests routinely run longer"
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    /// A module in Python. `mode`: `normal` (serve until the callback ends —
    /// D1's module side), `crash` (exit right after the handshake), `silent`
    /// (never connect), `hangup` (close the callback, keep running). Every
    /// `escape`: like `normal`, after starting a `sleep` in a session of its
    /// own (out of the module's group) that holds its stdout, and writing that
    /// pid to `<data>/escaped` — so a stop empties the group quickly but waits
    /// out the output drains. Every
    /// start appends `<pid> <token> <CLOCK_MONOTONIC>` to `<data>/starts` —
    /// system-wide, unlike Python's `time.monotonic()` on macOS. `early`:
    /// exit without ever connecting. `stubborn`: like `hangup`, but ignoring
    /// SIGTERM, so its stop lasts the whole grace.
    const MOCK: &str = r#"import json, os, socket, sys, time
mode, name, digest = sys.argv[1], sys.argv[2], sys.argv[3]
if mode == "stubborn_serving":
    # Before the handshake: the kernel can stop it the moment it is ready.
    import signal
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
data = os.environ["A24_DATA_DIR"]
token = os.environ["A24_HANDSHAKE_TOKEN"]
with open(os.path.join(data, "starts"), "a") as f:
    f.write("%d %s %f\n" % (os.getpid(), token, time.clock_gettime(time.CLOCK_MONOTONIC)))
if mode == "silent":
    time.sleep(60)
    sys.exit(0)
if mode == "early":
    sys.exit(4)
if mode == "badtoken":
    token = "0" * len(token)
if mode == "crash_once":
    # First invocation: crash after the handshake, like "crash". Every later
    # one: never connect, so the attempt stays in `Starting` for its whole
    # startup timeout — a long, stable window a test can wait out without
    # racing a transient state (FU-57, review round 1).
    marker = os.path.join(data, "crashed_once")
    if os.path.exists(marker):
        time.sleep(60)
        sys.exit(0)
    open(marker, "w").close()
if mode == "escape":
    import subprocess
    p = subprocess.Popen(["sleep", "30"], start_new_session=True)
    with open(os.path.join(data, "escaped"), "w") as e:
        e.write(str(p.pid))
s = socket.socket(socket.AF_UNIX)
s.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": token, "capabilities": []}}
s.sendall((json.dumps(req) + "\n").encode())
f = s.makefile("rb")
f.readline()
if mode == "crash":
    sys.exit(3)
if mode == "crash_once":
    sys.exit(3)
if mode == "gated":
    # Hang up the callback, then exit only once the test says so: whether
    # the exit is seen inside the settle window is up to the test, not the
    # scheduler (FU-57).
    f.close()
    s.close()
    while not os.path.exists(os.path.join(data, "release")):
        time.sleep(0.01)
    sys.exit(3)
if mode == "stubborn_serving":
    while f.readline():
        pass
    time.sleep(60)
    sys.exit(0)
if mode == "stubborn":
    import signal
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    f.close()
    s.close()
    time.sleep(60)
    sys.exit(0)
if mode == "hangup":
    f.close()
    s.close()
    time.sleep(60)
    sys.exit(0)
while f.readline():
    pass
sys.exit(0)
"#;

    struct Fixture {
        _state: tempfile::TempDir,
        _package: tempfile::TempDir,
        data: tempfile::TempDir,
        dir: Arc<CallbackDir>,
        spec: ModuleSpec,
    }

    fn fixture(mode: &str) -> Fixture {
        // A short state path: a socket address holds ~104 bytes.
        let state = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(package.path().join("mock.py"), MOCK).unwrap();
        let dir = Arc::new(CallbackDir::create(state.path()).unwrap());
        let spec = ModuleSpec {
            name: "mock".to_owned(),
            command: SpawnCommand {
                command: "python3".to_owned(),
                args: ["-I", "-S", "mock.py", mode, "mock", "sha256:x"]
                    .map(str::to_owned)
                    .to_vec(),
            },
            package_dir: package.path().to_owned(),
            data_dir: data.path().to_owned(),
            extra_read_dir: None,
            manifest_digest: "sha256:x".to_owned(),
            trampoline: crate::launch::test_trampoline(),
            office_pipe: false,
        };
        Fixture {
            _state: state,
            _package: package,
            data,
            dir,
            spec,
        }
    }

    fn fast() -> Timings {
        Timings {
            startup: Duration::from_secs(30),
            stop_grace: Duration::from_secs(1),
            backoff_base: Duration::from_millis(10),
            exit_settle: EXIT_SETTLE,
        }
    }

    fn no_methods() -> MethodsFor {
        Arc::new(|_| Methods::none())
    }

    /// A `PackageCheck` that never reports a change — most tests are not
    /// about FU-61 and want the package-recheck gate to be invisible.
    fn no_package_check() -> PackageCheck {
        Arc::new(|_| None)
    }

    /// Wait (bounded) until the status satisfies `pred`.
    async fn until(
        rx: &mut watch::Receiver<Status>,
        what: &str,
        pred: impl Fn(&Status) -> bool,
    ) -> Status {
        let got = tokio::time::timeout(Duration::from_secs(60), rx.wait_for(|s| pred(s)))
            .await
            .map(|r| r.map(|s| s.clone()));
        match got {
            Ok(Ok(s)) => s,
            Ok(Err(_)) => panic!(
                "never reached: {what}; the loop ended at {:?}",
                *rx.borrow()
            ),
            Err(_) => panic!("never reached: {what}; last seen {:?}", *rx.borrow()),
        }
    }

    /// The `<pid> <token>` of every start, in order. A missing file is no
    /// start yet.
    fn starts(data: &std::path::Path) -> Vec<(i32, String)> {
        start_lines(data)
            .into_iter()
            .map(|(p, t, _)| (p, t))
            .collect()
    }

    fn start_lines(data: &std::path::Path) -> Vec<(i32, String, f64)> {
        let text = match std::fs::read_to_string(data.join("starts")) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => panic!("reading the starts: {e}"),
        };
        text.lines()
            .map(|l| {
                let mut w = l.split(' ');
                let pid = w.next().unwrap().parse().unwrap();
                let token = w.next().unwrap().to_owned();
                let at = w.next().unwrap().parse().unwrap();
                (pid, token, at)
            })
            .collect()
    }

    /// Wait (bounded) until at least `n` starts were recorded.
    async fn started(data: &std::path::Path, n: usize) -> Vec<(i32, String)> {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let s = starts(data);
            if s.len() >= n {
                return s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "only {} starts",
                s.len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Start a supervisor on a slot the test knows is free. `Offer::none()`:
    /// these tests are about the supervisor loop, not about what a handshake
    /// offers — the offer-specific tests build their own.
    fn sup(
        spec: ModuleSpec,
        dir: Arc<CallbackDir>,
        current: Arc<Current>,
        methods: MethodsFor,
        timings: Timings,
    ) -> SupervisorHandle {
        supervise(
            spec,
            dir,
            current,
            methods,
            Offer::none(),
            timings,
            no_package_check(),
            CancellationToken::new(),
        )
        .expect("the slot is free")
    }

    /// Like `sup`, with a caller-supplied `PackageCheck` (FU-61 tests).
    fn sup_checked(
        spec: ModuleSpec,
        dir: Arc<CallbackDir>,
        current: Arc<Current>,
        methods: MethodsFor,
        timings: Timings,
        package_check: PackageCheck,
    ) -> SupervisorHandle {
        supervise(
            spec,
            dir,
            current,
            methods,
            Offer::none(),
            timings,
            package_check,
            CancellationToken::new(),
        )
        .expect("the slot is free")
    }

    /// Stop, bounded: a stop that hangs fails the test instead of the run.
    /// A clean stop is expected; a test of a failing one calls `stop` itself.
    async fn stop(handle: SupervisorHandle) {
        tokio::time::timeout(Duration::from_secs(30), handle.stop())
            .await
            .expect("the supervisor did not stop")
            .expect("the stop was not clean");
    }

    /// Wait (bounded) until `pid` is gone.
    async fn gone(pid: i32) -> bool {
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// The whole happy path: the module handshakes and runs, the slot holds
    /// its generation Running, and a stop leaves nothing behind.
    #[tokio::test]
    async fn a_module_is_run_to_ready_and_stopped_cleanly() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        assert_eq!(current.get().state(), crate::drain::DrainState::Running);
        let (pid, _) = started(f.data.path(), 1).await[0].clone();

        stop(handle).await;
        assert_eq!(*rx.borrow(), Status::Stopped);
        assert!(gone(pid).await, "the module outlived the stop");
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
    }

    /// A module that dies after every handshake is restarted with backoff
    /// until the breaker trips; every start had a new token (FU-44, end to
    /// end), and no process is left.
    #[tokio::test]
    async fn a_crash_loop_restarts_with_fresh_tokens_until_the_breaker_trips() {
        let f = fixture("crash");
        let current = Current::new(Generation::starting());
        let handle = sup(f.spec.clone(), f.dir.clone(), current, no_methods(), fast());
        let mut rx = handle.subscribe();
        let gave_up = until(&mut rx, "GaveUp", |s| matches!(s, Status::GaveUp { .. })).await;
        assert!(
            matches!(gave_up, Status::GaveUp { failures, .. } if failures == crate::supervise::BREAKER_THRESHOLD),
            "{gave_up:?}"
        );
        let starts = starts(f.data.path());
        assert_eq!(
            starts.len(),
            crate::supervise::BREAKER_THRESHOLD as usize,
            "{starts:?}"
        );
        let tokens: std::collections::BTreeSet<&String> = starts.iter().map(|(_, t)| t).collect();
        assert_eq!(
            tokens.len(),
            starts.len(),
            "a token was reused across restarts"
        );
        for (pid, _) in &starts {
            assert!(gone(*pid).await, "pid {pid} outlived its run");
        }
        stop(handle).await;
    }

    /// Restarts wait out the backoff: the gap before restart `i` is at least
    /// `base · 2^(i-1)`. (Launching Python alone takes longer than a small
    /// base, so the base here is large enough that only a real sleep covers
    /// the later gaps.)
    #[tokio::test]
    async fn restarts_wait_out_a_doubling_backoff() {
        let f = fixture("crash");
        let current = Current::new(Generation::starting());
        let base = Duration::from_millis(300);
        let timings = Timings {
            backoff_base: base,
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            timings,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "GaveUp", |s| matches!(s, Status::GaveUp { .. })).await;
        let at: Vec<f64> = start_lines(f.data.path()).iter().map(|l| l.2).collect();
        assert_eq!(
            at.len(),
            crate::supervise::BREAKER_THRESHOLD as usize,
            "{at:?}"
        );
        for (i, pair) in at.windows(2).enumerate() {
            let want = base.as_secs_f64() * f64::from(1u32 << i);
            assert!(
                pair[1] - pair[0] >= want,
                "gap {i}: {:.3}s < {want:.3}s ({at:?})",
                pair[1] - pair[0]
            );
        }
        stop(handle).await;
    }

    /// While a run is being stopped the status says `Stopping`, not `Running`,
    /// and the slot already refuses: revoked before `Stopping` is published, so
    /// a watcher on another worker thread cannot see `Stopping` over a
    /// generation still admitting work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_run_being_stopped_is_reported_as_stopping() {
        let f = fixture("stubborn");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            stop_grace: Duration::from_secs(3),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            timings,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Stopping", |s| *s == Status::Stopping).await;
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        stop(handle).await;
    }

    /// A `MethodsFor` that panics ends supervision visibly: the status says
    /// `Panicked` (not `Running`), the module is killed, and the slot says
    /// `module_stopping`.
    #[tokio::test]
    async fn a_panic_in_the_loop_is_reported_and_kills_the_module() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let methods: MethodsFor = Arc::new(|_| panic!("a broken MethodsFor"));
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            methods,
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Panicked", |s| *s == Status::Panicked).await;
        let (pid, _) = starts(f.data.path())[0].clone();
        assert!(gone(pid).await, "the module outlived a panicked supervisor");
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        // And `stop` says so rather than reporting a clean stop.
        assert_eq!(handle.stop().await, Err(SupervisorError::Panicked));
    }

    /// A slot has one supervisor at a time: a second is refused while the
    /// first runs, and the slot it holds is untouched; once the first stops
    /// cleanly the second starts (review of ME3-SUP slice 3a, round 5).
    #[tokio::test]
    async fn a_slot_is_supervised_by_one_supervisor_at_a_time() {
        let current = Current::new(Generation::starting());
        let a = fixture("normal");
        let first = sup(
            a.spec.clone(),
            a.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut first.subscribe(), "the first Running", |s| {
            *s == Status::Running
        })
        .await;
        let theirs = current.get();
        let b = fixture("normal");
        let refused = supervise(
            b.spec.clone(),
            b.dir.clone(),
            current.clone(),
            no_methods(),
            Offer::none(),
            fast(),
            no_package_check(),
            CancellationToken::new(),
        );
        assert_eq!(refused.err(), Some(SlotHeld));
        assert!(
            Arc::ptr_eq(&current.get(), &theirs),
            "a refused supervisor touched the slot"
        );
        assert_eq!(theirs.state(), crate::drain::DrainState::Running);
        assert!(
            starts(b.data.path()).is_empty(),
            "a refused supervisor started a module"
        );

        stop(first).await;
        let second = sup(
            b.spec.clone(),
            b.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut second.subscribe(), "the second Running", |s| {
            *s == Status::Running
        })
        .await;
        stop(second).await;
    }

    /// A lease releases once: a supervisor that released its slot and
    /// releases again (its exit guard after `stopped`) must not release a
    /// successor's claim — or a third supervisor could start beside the
    /// second (review of ME3-SUP slice 3a, round 7).
    #[test]
    fn a_lease_released_twice_does_not_release_a_successors_claim() {
        let current = Current::new(Generation::starting());
        let first = Slot::claim(current.clone()).expect("free");
        first.release();
        let _second = Slot::claim(current.clone()).expect("released");
        first.release();
        assert!(
            Slot::claim(current).is_none(),
            "a third claim beside the second"
        );
    }

    /// A loop cancelled by its runtime's shutdown is not a clean stop:
    /// `stop` called afterwards, on another runtime, says so, and the slot —
    /// its module SIGKILLed, not confirmed gone — stays held (round 9).
    #[test]
    fn a_supervisor_cancelled_by_its_runtime_does_not_report_a_clean_stop() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let first = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let handle = first.block_on(async {
            let h = sup(
                f.spec.clone(),
                f.dir.clone(),
                current.clone(),
                no_methods(),
                fast(),
            );
            until(&mut h.subscribe(), "Running", |s| *s == Status::Running).await;
            h
        });
        first.shutdown_timeout(Duration::from_secs(10));
        let second = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert_eq!(second.block_on(handle.stop()), Err(SupervisorError::Killed));
        let g = fixture("normal");
        assert_eq!(
            supervise(
                g.spec.clone(),
                g.dir.clone(),
                current,
                no_methods(),
                Offer::none(),
                fast(),
                no_package_check(),
                CancellationToken::new(),
            )
            .err(),
            Some(SlotHeld),
            "the slot was released over a module not confirmed gone"
        );
    }

    /// A stop cancelled after the group was confirmed empty — while it waits
    /// for the output drains, which a process that left the group keeps open
    /// (≈1 s) — releases the slot: nothing of the module's group is left
    /// (round 10). Cancelled by shutting its runtime down: cancelling a
    /// `stop()` future only detaches the loop, which then finishes the stop.
    #[test]
    fn a_stop_cancelled_while_draining_output_still_releases_the_slot() {
        let f = fixture("escape");
        let current = Current::new(Generation::starting());
        let first = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let handle = first.block_on(async {
            let h = sup(
                f.spec.clone(),
                f.dir.clone(),
                current.clone(),
                no_methods(),
                fast(),
            );
            until(&mut h.subscribe(), "Running", |s| *s == Status::Running).await;
            h
        });
        let (pid, _) = starts(f.data.path())[0].clone();
        let escaped: i32 = std::fs::read_to_string(f.data.path().join("escaped"))
            .unwrap()
            .parse()
            .unwrap();
        let _stopping = first.spawn(handle.stop());
        let leader = rustix::process::Pid::from_raw(pid).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while rustix::process::test_kill_process(leader) != Err(rustix::io::Errno::SRCH) {
            assert!(
                std::time::Instant::now() < deadline,
                "the module outlived its stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // The group is empty; the stop now waits for the drains. Cancel it there.
        std::thread::sleep(Duration::from_millis(300));
        first.shutdown_timeout(Duration::from_secs(10));
        let g = fixture("normal");
        let second = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        second.block_on(async {
            let next = supervise(
                g.spec.clone(),
                g.dir.clone(),
                current.clone(),
                no_methods(),
                Offer::none(),
                fast(),
                no_package_check(),
                CancellationToken::new(),
            )
            .expect("a stop cancelled after the group was confirmed empty kept the slot");
            stop(next).await;
        });
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(escaped).unwrap(),
            rustix::process::Signal::Kill,
        );
    }

    // ---- SHUT-1a: what a stop records -----------------------------------

    /// The loop runs on this test's thread (a current-thread runtime), so a
    /// thread-local subscriber sees what it logs.
    #[derive(Clone, Default)]
    struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

    impl Logs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl std::io::Write for Logs {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
        type Writer = Logs;
        fn make_writer(&'a self) -> Logs {
            self.clone()
        }
    }

    fn capture_logs() -> (Logs, tracing::subscriber::DefaultGuard) {
        let logs = Logs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    /// A stop asked for before the loop ever ran finds no process and runs
    /// no drain — and the record says both.
    #[tokio::test]
    async fn a_stop_before_the_first_spawn_records_no_process_and_no_drain() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        let record = handle.stop_record();
        // Asked for at the call, before the loop's first poll.
        stop(handle).await;
        let r = record.snapshot();
        assert_eq!(r.process, Some(ProcessAtStop::None), "{r:?}");
        assert_eq!(r.drain.map(|d| d.ended_by), Some(DrainEndedBy::Skipped));
        assert_eq!(r.group, None);
        assert_eq!(r.supervisor, Some(SupervisorEnd::Stopped));
        assert!(starts(f.data.path()).is_empty(), "a process was started");
    }

    /// A supervisor whose handle is dropped while it serves is not a clean
    /// stop: its loop is recorded killed, and its process as dropped with a
    /// SIGKILL sent — by the loop's end, which nobody waited for.
    #[tokio::test]
    async fn a_dropped_supervisor_is_recorded_as_killed_not_stopped() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        let record = handle.stop_record();
        drop(handle);
        until(&mut rx, "Killed", |s| *s == Status::Killed).await;
        let r = record.snapshot();
        assert_eq!(r.supervisor, Some(SupervisorEnd::Killed), "{r:?}");
        assert_eq!(r.process, Some(ProcessAtStop::Running));
        assert_eq!(r.group, Some(GroupEnd::KillAttempted));
    }

    /// A stop cut off the moment it is asked for — before the loop could see
    /// it — still leaves a whole record: cut off, and what there was.
    #[tokio::test]
    async fn a_stop_cut_off_at_once_still_leaves_a_whole_record() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let record = handle.stop_record();
        let stopped = handle
            .drain_and_stop_unless(Duration::from_secs(60), std::future::ready(()))
            .await;
        assert_eq!(stopped, Err(SupervisorError::Killed));
        let r = record.snapshot();
        assert_eq!(r.supervisor, Some(SupervisorEnd::CutOff), "{r:?}");
        assert_eq!(r.process, Some(ProcessAtStop::Running));
        assert_eq!(r.group, Some(GroupEnd::KillAttempted));
    }

    /// A module that goes on SIGTERM, stopped with no drain: a process was
    /// there, the drain was skipped, the leader exited within its grace, the
    /// group is gone with nothing cut, and the loop stopped by itself.
    #[tokio::test]
    async fn a_clean_stop_is_recorded_as_one() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let record = handle.stop_record();
        stop(handle).await;
        let r = record.snapshot();
        assert_eq!(r.process, Some(ProcessAtStop::Running));
        assert_eq!(r.drain.map(|d| d.ended_by), Some(DrainEndedBy::Skipped));
        assert_eq!(r.leader, Some(Leader::ExitedInGrace));
        assert_eq!(r.group, Some(GroupEnd::Gone));
        assert_eq!((r.abandoned, r.never_sent), (Some(0), Some(0)));
        assert_eq!(r.supervisor, Some(SupervisorEnd::Stopped));
    }

    /// A module that ignores SIGTERM is SIGKILLed once its grace runs out —
    /// and the record says so: the sign that the grace is too short for it.
    #[tokio::test]
    async fn a_module_that_outlives_its_grace_is_recorded_as_killed_after_it() {
        use crate::stop_record::*;
        let f = fixture("stubborn_serving");
        let timings = Timings {
            stop_grace: Duration::from_millis(200),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            timings,
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let record = handle.stop_record();
        let (logs, _guard) = capture_logs();
        stop(handle).await;
        let r = record.snapshot();
        assert_eq!(r.leader, Some(Leader::KilledAfterGrace));
        assert_eq!(r.group, Some(GroupEnd::Gone));
        assert!(
            r.stop_elapsed.unwrap() >= Duration::from_millis(200),
            "{r:?}"
        );
        let text = logs.text();
        assert!(
            text.contains("did not exit within its stop grace")
                && text.contains("A24_COMPONENT_STOP_GRACE_MS"),
            "no warning that the grace was too short:\n{text}"
        );
    }

    /// A drain that runs out with a request still in flight records that it
    /// ran out, and the request it cut.
    #[tokio::test]
    async fn a_drain_that_runs_out_records_the_request_it_cut() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let _held = current
            .get()
            .admit_request(
                "r-1".into(),
                [0u8; 32],
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        let record = handle.stop_record();
        let (logs, _guard) = capture_logs();
        let stopped = tokio::time::timeout(
            Duration::from_secs(30),
            handle.drain_and_stop(Duration::from_millis(200)),
        )
        .await
        .expect("the stop");
        assert_eq!(stopped, Ok(()));
        let r = record.snapshot();
        let drain = r.drain.unwrap();
        assert_eq!(drain.ended_by, DrainEndedBy::Deadline, "{r:?}");
        assert_eq!(drain.budget, Duration::from_millis(200));
        assert_eq!(r.abandoned.unwrap() + r.never_sent.unwrap(), 1, "{r:?}");
        assert_eq!(r.group, Some(GroupEnd::Gone));
        let text = logs.text();
        assert!(
            text.contains("still in flight") && text.contains("A24_MODULE_DRAIN_MS"),
            "no warning that the drain was too short:\n{text}"
        );
    }

    /// A stop between runs — the module crashed and the loop is backing off —
    /// finds no process: nothing to signal, and the record does not pretend
    /// otherwise.
    #[tokio::test]
    async fn a_stop_between_runs_records_that_there_was_no_process() {
        use crate::stop_record::*;
        let f = fixture("crash");
        let timings = Timings {
            backoff_base: Duration::from_secs(600),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            timings,
        );
        until(&mut handle.subscribe(), "Backoff", |s| {
            matches!(s, Status::Backoff { .. })
        })
        .await;
        let record = handle.stop_record();
        stop(handle).await;
        let r = record.snapshot();
        assert_eq!(r.process, Some(ProcessAtStop::None));
        assert_eq!(r.group, None);
        assert!(r.group_settled());
        assert_eq!(r.supervisor, Some(SupervisorEnd::Stopped));
    }

    /// A stop its owner gives up on in the middle of the drain: the drain is
    /// recorded as cut, the loop as cut off, and the group as dropped with a
    /// SIGKILL sent — none of them as a clean stop.
    #[tokio::test]
    async fn a_stop_cut_off_mid_drain_records_the_cut_and_the_kill() {
        use crate::stop_record::*;
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let generation = current.get();
        let _held = generation
            .admit_request(
                "r-1".into(),
                [0u8; 32],
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        let record = handle.stop_record();
        let (cut, cut_rx) = tokio::sync::oneshot::channel::<()>();
        let stopping = tokio::spawn(
            handle.drain_and_stop_unless(Duration::from_secs(60), async {
                let _ = cut_rx.await;
            }),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while generation.state() != crate::drain::DrainState::Draining {
            assert!(std::time::Instant::now() < deadline, "never drained");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cut.send(()).unwrap();
        assert_eq!(stopping.await.unwrap(), Err(SupervisorError::Killed));
        let r = record.snapshot();
        assert_eq!(
            r.drain.map(|d| d.ended_by),
            Some(DrainEndedBy::Cut),
            "{r:?}"
        );
        assert_eq!(r.supervisor, Some(SupervisorEnd::CutOff));
        assert_eq!(r.group, Some(GroupEnd::KillAttempted));
        assert_eq!(r.abandoned, None, "a cut stop's revocation is not known");
    }

    /// `drain_and_stop` drains a serving run before stopping it (SPEC §4):
    /// the request in flight holds the stop, new ones are refused as
    /// `Draining` meanwhile, the module keeps running — and once the request
    /// finishes, the stop goes on at once rather than waiting out the drain
    /// budget (review of SUP-4, round 2).
    #[tokio::test]
    async fn a_drain_lets_the_request_in_flight_finish_then_stops() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let (pid, _) = starts(f.data.path())[0].clone();
        let generation = current.get();
        let in_flight = generation
            .admit_request(
                "r-1".into(),
                [0u8; 32],
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        let stopping = tokio::spawn(handle.drain_and_stop(Duration::from_secs(10)));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while generation.state() != crate::drain::DrainState::Draining {
            assert!(std::time::Instant::now() < deadline, "never drained");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            generation
                .admit_request(
                    "r-2".into(),
                    [0u8; 32],
                    Instant::now(),
                    Duration::from_secs(30)
                )
                .unwrap_err(),
            crate::drain::RequestRefused::Draining
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !stopping.is_finished(),
            "stopped with a request still in flight"
        );
        assert!(
            rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap())
                .is_ok(),
            "the module was stopped while draining"
        );
        drop(in_flight);
        let stopped = tokio::time::timeout(Duration::from_secs(3), stopping)
            .await
            .expect("the stop waited out the drain budget after the request finished")
            .unwrap();
        assert_eq!(stopped, Ok(()));
        assert!(gone(pid).await);
    }

    /// The stop is asked for at the call: a run serving drains although
    /// nothing has polled the stop yet (SUP-5, which relies on it to refuse
    /// new requests before the disable returns).
    #[tokio::test]
    async fn a_drain_is_asked_for_before_anything_awaits_it() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let generation = current.get();
        let in_flight = generation
            .admit_request(
                "r-1".into(),
                [0u8; 32],
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        let stopping = handle.drain_and_stop(Duration::from_secs(10));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while generation.state() != crate::drain::DrainState::Draining {
            assert!(
                std::time::Instant::now() < deadline,
                "not drained until the stop was awaited"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(in_flight);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), stopping)
                .await
                .expect("the stop"),
            Ok(())
        );
    }

    /// A drain abandoned half-way returns only once the loop is gone — its
    /// process dropped, the generation revoked, the kill sent — not with the
    /// abort merely scheduled. On this single-threaded runtime nothing else
    /// runs between the return and the check below, so an unjoined abort
    /// would still find the generation draining (SUP-5).
    #[tokio::test]
    async fn an_abandoned_drain_has_killed_the_module_when_it_returns() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let (pid, _) = starts(f.data.path())[0].clone();
        let generation = current.get();
        let _in_flight = generation
            .admit_request(
                "r-1".into(),
                [0u8; 32],
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        let (abandon, abandoned) = tokio::sync::oneshot::channel::<()>();
        let mut stopping = std::pin::pin!(handle.drain_and_stop_unless(
            Duration::from_secs(60),
            async {
                let _ = abandoned.await;
            }
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while generation.state() != crate::drain::DrainState::Draining {
            assert!(std::time::Instant::now() < deadline, "never drained");
            tokio::select! {
                r = &mut stopping => panic!("stopped with a request in flight: {r:?}"),
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        abandon.send(()).unwrap();
        assert_eq!(stopping.await, Err(SupervisorError::Killed));
        assert_eq!(
            generation.state(),
            crate::drain::DrainState::Revoked,
            "returned before the loop was dropped"
        );
        assert!(gone(pid).await, "the module outlived the abandoned stop");
    }

    /// A `stop` whose caller gives up — its future dropped at a deadline —
    /// kills the module now: the handle, and the loop in it, go with the
    /// future, rather than the loop finishing its graceful stop detached, past
    /// the deadline (review of SUP-4, round 1). The module ignores SIGTERM and
    /// the grace is long, so only a kill ends it within the bound.
    #[tokio::test]
    async fn a_stop_given_up_on_kills_the_module_at_once() {
        let f = fixture("stubborn_serving");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            stop_grace: Duration::from_secs(10),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            timings,
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let (pid, _) = starts(f.data.path())[0].clone();
        let gave_up = tokio::time::timeout(Duration::from_millis(300), handle.stop()).await;
        assert!(
            gave_up.is_err(),
            "the stop finished inside a SIGTERM-ignoring grace: {gave_up:?}"
        );
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH) {
            assert!(
                std::time::Instant::now() < deadline,
                "the module outlived a stop its caller gave up on"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A handle dropped while its module runs keeps the slot: the SIGKILL
    /// its drop sends is not waited for, so the module is not confirmed gone
    /// and no successor may start over it. Dropped after giving up — no
    /// process left — it releases the slot, and says `Killed` (round 6).
    #[tokio::test]
    async fn a_dropped_handle_releases_the_slot_only_when_it_held_no_process() {
        let current = Current::new(Generation::starting());
        let a = fixture("normal");
        let running = sup(
            a.spec.clone(),
            a.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        until(&mut running.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        let (pid, _) = starts(a.data.path())[0].clone();
        drop(running);
        assert!(gone(pid).await, "the module outlived a dropped supervisor");
        let b = fixture("normal");
        assert_eq!(
            supervise(
                b.spec.clone(),
                b.dir.clone(),
                current.clone(),
                no_methods(),
                Offer::none(),
                fast(),
                no_package_check(),
                CancellationToken::new(),
            )
            .err(),
            Some(SlotHeld),
            "a kill not waited for released the slot"
        );

        let current = Current::new(Generation::starting());
        let c = fixture("crash");
        let gave_up = sup(
            c.spec.clone(),
            c.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        let mut rx = gave_up.subscribe();
        until(&mut rx, "GaveUp", |s| matches!(s, Status::GaveUp { .. })).await;
        drop(gave_up);
        let killed = tokio::time::timeout(
            Duration::from_secs(10),
            rx.wait_for(|s| *s == Status::Killed),
        )
        .await
        .expect("the status never said Killed")
        .is_ok();
        assert!(
            killed,
            "a supervisor dropped after giving up ended as {:?}",
            *rx.borrow()
        );
        let d = fixture("normal");
        let next = sup(
            d.spec.clone(),
            d.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        stop(next).await;
    }

    /// A run whose process cannot be confirmed gone — here a process of this
    /// test's joined the module's group, so after the SIGKILL it is a zombie
    /// only the test can reap — ends in `StopFailed`: no restart, `stop`
    /// reports it, and the slot stays held so no other supervisor starts the
    /// module over the old group (review of ME3-SUP slice 3a, round 5).
    #[tokio::test]
    async fn a_stop_that_cannot_be_confirmed_ends_supervision_and_keeps_the_slot() {
        use std::os::unix::process::CommandExt;
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        let (pid, _) = starts(f.data.path())[0].clone();
        let mut joiner = std::process::Command::new("sleep")
            .arg("30")
            .process_group(pid)
            .spawn()
            .expect("a process joining the module's group");
        // The module dies by itself; stopping that run cannot empty the group.
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(pid).unwrap(),
            rustix::process::Signal::Kill,
        )
        .unwrap();
        until(&mut rx, "StopFailed", |s| {
            matches!(s, Status::StopFailed { .. })
        })
        .await;
        // Well past a backoff the fast timings (10 ms) would have restarted
        // within.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            starts(f.data.path()).len(),
            1,
            "restarted over an unconfirmed group"
        );

        let err = tokio::time::timeout(Duration::from_secs(30), handle.stop())
            .await
            .expect("the supervisor did not stop")
            .expect_err("a failed stop was reported as clean");
        assert!(matches!(err, SupervisorError::StopFailed { .. }), "{err}");
        let g = fixture("normal");
        assert_eq!(
            supervise(
                g.spec.clone(),
                g.dir.clone(),
                current.clone(),
                no_methods(),
                Offer::none(),
                fast(),
                no_package_check(),
                CancellationToken::new(),
            )
            .err(),
            Some(SlotHeld),
            "the slot was released over a group that may still be there"
        );
        joiner.wait().unwrap(); // reap the zombie
    }

    /// While a restart is pending the slot holds a never-started placeholder
    /// (`503 module_not_ready`: coming back), not the ended run's revoked
    /// generation (`module_stopping`); once the breaker trips, the revoked one
    /// stays.
    #[tokio::test]
    async fn between_runs_the_slot_says_not_ready_and_after_giving_up_stopping() {
        let f = fixture("crash");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            backoff_base: Duration::from_secs(2),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            timings,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "the first backoff", |s| {
            matches!(s, Status::Backoff { failures: 1, .. })
        })
        .await;
        assert_eq!(current.get().state(), crate::drain::DrainState::Starting);
        // Stopped during the backoff: the placeholder must not outlive it.
        stop(handle).await;
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        let f = fixture("crash");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "GaveUp", |s| matches!(s, Status::GaveUp { .. })).await;
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        stop(handle).await;
    }

    // FU-61: the package is re-checked right after the backoff sleep, before
    // the next restart attempt — a change made DURING that sleep must be
    // caught, not missed until the following cycle.

    /// The package directory is deleted while the module is in backoff.
    /// Evidence is the STATUS TRANSITION itself (a second `Backoff` never
    /// appears), not "did a process start" — a deleted package directory
    /// makes `launch::resolve` fail before any child exists either way, so a
    /// start-marker file cannot distinguish "the check worked" from "the
    /// check did nothing but the spawn would have failed anyway."
    #[tokio::test]
    async fn a_deleted_package_directory_during_backoff_skips_straight_to_package_changed() {
        let f = fixture("crash");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            backoff_base: Duration::from_secs(5),
            ..fast()
        };
        let package_dir = f.spec.package_dir.clone();
        let package_check: PackageCheck = Arc::new(move |spec| {
            (!spec.package_dir.exists())
                .then(|| PackageFailure::message("the package directory is gone"))
        });
        let handle = sup_checked(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            timings,
            package_check,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "the first backoff", |s| {
            matches!(s, Status::Backoff { failures: 1, .. })
        })
        .await;
        std::fs::remove_dir_all(&package_dir).unwrap();
        let status = until(&mut rx, "PackageChanged", |s| {
            matches!(
                s,
                Status::PackageChanged { .. } | Status::Backoff { failures: 2, .. }
            )
        })
        .await;
        assert!(
            matches!(status, Status::PackageChanged { .. }),
            "restarted once more instead of stopping on the deleted package: {status:?}"
        );
        assert_eq!(
            starts(f.data.path()).len(),
            1,
            "a restart was attempted against a package directory known to be gone"
        );
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        stop(handle).await;
    }

    /// The package's manifest changes (a digest mismatch, in the real
    /// `PackageCheck`) while the module is in backoff, WITHOUT the directory
    /// disappearing — spawn would otherwise succeed here, so this is the
    /// case that proves the check actually prevents a second handshake
    /// attempt, not just a doomed-anyway spawn: the mock module's start
    /// marker (written before it ever reaches the handshake) must not gain a
    /// second entry.
    #[tokio::test]
    async fn a_changed_manifest_during_backoff_prevents_a_second_start() {
        let f = fixture("crash");
        let digest_file = f.spec.package_dir.join("digest.txt");
        std::fs::write(&digest_file, "sha256:original").unwrap();
        let package_check: PackageCheck = Arc::new(move |spec| {
            let current = std::fs::read_to_string(spec.package_dir.join("digest.txt")).ok();
            (current.as_deref() != Some("sha256:original"))
                .then(|| PackageFailure::message("the manifest changed"))
        });
        let current = Current::new(Generation::starting());
        let timings = Timings {
            backoff_base: Duration::from_secs(5),
            ..fast()
        };
        let handle = sup_checked(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            timings,
            package_check,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "the first backoff", |s| {
            matches!(s, Status::Backoff { failures: 1, .. })
        })
        .await;
        assert_eq!(starts(f.data.path()).len(), 1);
        std::fs::write(&digest_file, "sha256:replaced").unwrap();
        let status = until(&mut rx, "PackageChanged", |s| {
            matches!(
                s,
                Status::PackageChanged { .. } | Status::Backoff { failures: 2, .. }
            )
        })
        .await;
        assert!(
            matches!(status, Status::PackageChanged { .. }),
            "restarted against the replaced package instead of stopping: {status:?}"
        );
        assert_eq!(
            starts(f.data.path()).len(),
            1,
            "a second handshake attempt was made against the replaced package"
        );
        stop(handle).await;
    }

    /// The shutdown token is already cancelled when the supervisor task is
    /// first polled. `close()` has not run, so the stop watch is empty, and
    /// `package_check` would allow a spawn. The first run must not write a
    /// start line, and the reason matches a cancelled recheck.
    #[tokio::test]
    async fn a_cancelled_shutdown_does_not_spawn_the_first_run() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        let handle = supervise(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            Offer::none(),
            fast(),
            no_package_check(),
            shutdown,
        )
        .expect("the slot is free");
        let mut rx = handle.subscribe();
        let status = until(&mut rx, "first run settled", |s| {
            matches!(
                s,
                Status::PackageChanged { .. } | Status::Running | Status::Backoff { .. }
            )
        })
        .await;
        let Status::PackageChanged { reason, code } = &status else {
            panic!("spawned on a cancelled shutdown: {status:?}");
        };
        assert_eq!(reason, "cancelled");
        assert!(
            code.is_none(),
            "cancel is not an integrity refusal: {code:?}"
        );
        assert!(starts(f.data.path()).is_empty(), "the module ran");
        // `run_once` binds this pair before its shutdown `select`. The
        // attempt-1 check is what keeps the bind from happening; the select
        // only stops the spawn. Dropping the attempt-1 check leaves this at 1
        // even though no start line was written.
        assert_eq!(
            f.dir.generations_issued(),
            0,
            "a cancelled first attempt bound a socket pair"
        );
        stop(handle).await;
    }

    /// T7. The package check fails before any process exists. Removing the
    /// `attempt == 1` check lets this fixture reach `Running` or write a
    /// start line.
    #[tokio::test]
    async fn t7_a_failing_check_on_the_first_attempt_does_not_spawn() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let package_check: PackageCheck = Arc::new(|_| {
            Some(PackageFailure {
                message: "hash_mismatch: bin/mod".to_owned(),
                code: Some("hash_mismatch"),
            })
        });
        let handle = sup_checked(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            fast(),
            package_check,
        );
        let mut rx = handle.subscribe();
        let status = until(&mut rx, "first check settled", |s| {
            matches!(
                s,
                Status::PackageChanged { .. } | Status::Running | Status::Backoff { .. }
            )
        })
        .await;
        let Status::PackageChanged { reason, code } = &status else {
            panic!("spawned despite the first check: {status:?}");
        };
        assert_eq!(reason, "hash_mismatch: bin/mod");
        assert_eq!(*code, Some("hash_mismatch"));
        assert!(starts(f.data.path()).is_empty(), "the module ran");
        assert_eq!(f.dir.generations_issued(), 0);
        stop(handle).await;
    }

    /// The first run has already passed the attempt-1 check and is in
    /// backoff. Shutdown fires before the restart's `select`. `package_check`
    /// would allow a spawn. The biased shutdown arm must return without
    /// creating a child. The witness is the hook inside `launch::start`: it
    /// runs after the child exists and before `spawn` returns, so the
    /// post-spawn reap cannot hide that spawn. The start file is not that
    /// witness — `finish` can kill the process before the mock writes it.
    #[tokio::test]
    async fn a_cancelled_shutdown_during_backoff_does_not_spawn_the_restart() {
        let mut f = fixture("early");
        f.spec.name = "backoff-cancel".to_owned();
        let spawned = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawned_hook = spawned.clone();
        let _clear = crate::launch::arm_spawned_for_test(Arc::new(move |name, _pid| {
            if name == "backoff-cancel" {
                spawned_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }));
        let current = Current::new(Generation::starting());
        let shutdown = CancellationToken::new();
        let timings = Timings {
            backoff_base: Duration::from_secs(5),
            ..fast()
        };
        let handle = supervise(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            Offer::none(),
            timings,
            no_package_check(),
            shutdown.clone(),
        )
        .expect("the slot is free");
        let mut rx = handle.subscribe();
        until(&mut rx, "the first backoff", |s| {
            matches!(s, Status::Backoff { failures: 1, .. })
        })
        .await;
        assert_eq!(
            spawned.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the failing run did not spawn"
        );
        shutdown.cancel();
        let status = until(&mut rx, "cancelled restart", |s| {
            matches!(
                s,
                Status::PackageChanged { .. }
                    | Status::Backoff { failures: 2, .. }
                    | Status::Running
            )
        })
        .await;
        let Status::PackageChanged { reason, code } = &status else {
            panic!("restarted after shutdown: {status:?}");
        };
        assert_eq!(reason, "cancelled");
        assert!(
            code.is_none(),
            "cancel is not an integrity refusal: {code:?}"
        );
        assert_eq!(
            spawned.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the restart spawned a child"
        );
        stop(handle).await;
    }

    /// Cancel lands after the biased `select` has polled the shutdown token
    /// and before `launch::spawn` returns — the hook runs inside `start`,
    /// which is that gap. The child exists; it must be reaped, and the run
    /// must not handshake or publish `Running`.
    #[tokio::test]
    async fn a_shutdown_during_spawn_stops_the_child_without_a_handshake() {
        let mut f = fixture("normal");
        f.spec.name = "spawn-cancel-window".to_owned();
        // The mock reports argv as its module name. Keep that equal to
        // `spec.name`, or a missing cancel check fails the handshake for a
        // different reason and never shows `Running`.
        f.spec.command.args[4] = "spawn-cancel-window".to_owned();
        let current = Current::new(Generation::starting());
        let shutdown = CancellationToken::new();
        let seen: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
        let (flag, seen_hook) = (shutdown.clone(), seen.clone());
        let _clear = crate::launch::arm_spawned_for_test(Arc::new(move |name, pid| {
            if name != "spawn-cancel-window" {
                return;
            }
            *seen_hook.lock().unwrap() = Some(pid);
            flag.cancel();
        }));
        let handle = supervise(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            Offer::none(),
            fast(),
            no_package_check(),
            shutdown,
        )
        .expect("the slot is free");
        let mut rx = handle.subscribe();
        let status = until(&mut rx, "cancelled during spawn", |s| {
            matches!(
                s,
                Status::PackageChanged { .. } | Status::Running | Status::Backoff { .. }
            )
        })
        .await;
        let Status::PackageChanged { reason, code } = &status else {
            panic!("entered the handshake after a cancel during spawn: {status:?}");
        };
        assert_eq!(reason, "cancelled");
        assert!(
            code.is_none(),
            "cancel is not an integrity refusal: {code:?}"
        );
        assert_ne!(
            current.get().state(),
            crate::drain::DrainState::Running,
            "a generation was installed and became ready"
        );
        let pid = seen
            .lock()
            .unwrap()
            .expect("spawn returned a child before the cancel was noticed");
        assert!(
            gone(pid).await,
            "the child created in the spawn window was not reaped"
        );
        stop(handle).await;
    }

    /// When no run gets as far as a process — every spawn is refused, here
    /// for a package directory others can write — the breaker still trips, and
    /// the slot's never-started placeholder is revoked with it: it says
    /// `module_stopping`, not a `module_not_ready` that promises a return.
    #[tokio::test]
    async fn giving_up_without_ever_spawning_retires_the_placeholder() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture("normal");
        std::fs::set_permissions(&f.spec.package_dir, std::fs::Permissions::from_mode(0o777))
            .unwrap();
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "GaveUp", |s| matches!(s, Status::GaveUp { .. })).await;
        assert!(
            starts(f.data.path()).is_empty(),
            "a refused package was run"
        );
        assert_eq!(current.get().state(), crate::drain::DrainState::Revoked);
        stop(handle).await;
    }

    /// A module that exits before its handshake is a failed run at once — not
    /// after the whole startup deadline, which here is far longer than the
    /// test waits.
    #[tokio::test]
    async fn a_module_that_exits_before_its_handshake_fails_at_once() {
        let f = fixture("early");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            startup: Duration::from_secs(600),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            timings,
        );
        let mut rx = handle.subscribe();
        tokio::time::timeout(
            Duration::from_secs(20),
            rx.wait_for(|s| matches!(s, Status::Backoff { failures: 1, .. })),
        )
        .await
        .expect("an exit before the handshake waited for the startup deadline")
        .unwrap();
        stop(handle).await;
    }

    /// A module that never handshakes is stopped at the startup deadline and
    /// counted as a failure.
    #[tokio::test]
    async fn a_module_that_never_handshakes_is_stopped_at_the_deadline() {
        let f = fixture("silent");
        let current = Current::new(Generation::starting());
        let timings = Timings {
            startup: Duration::from_millis(500),
            ..fast()
        };
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current,
            no_methods(),
            timings,
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Backoff after the first run", |s| {
            matches!(s, Status::Backoff { failures: 1, .. })
        })
        .await;
        // The spawn that earned this `Backoff` is real, but the child writing
        // its own pid to `starts` is a second, unrelated process racing the
        // parent's deadline clock — under CPU oversubscription the child may
        // not have been scheduled yet even though `Backoff` already fired.
        // Wait it out (bounded) instead of assuming the write already landed
        // (FU-79).
        let (pid, _) = started(f.data.path(), 1).await[0].clone();
        assert!(
            gone(pid).await,
            "the silent module outlived its startup deadline"
        );
        stop(handle).await;
    }

    /// D1: when the callback connection ends, the generation is over — the
    /// process is killed even though it would have kept running, and a new
    /// run begins.
    #[tokio::test]
    async fn when_the_callback_connection_ends_the_run_ends() {
        let f = fixture("hangup");
        let current = Current::new(Generation::starting());
        let handle = sup(f.spec.clone(), f.dir.clone(), current, no_methods(), fast());
        let starts = started(f.data.path(), 2).await;
        assert!(
            gone(starts[0].0).await,
            "a module that hung up its callback was left running"
        );
        stop(handle).await;
    }

    /// FU-49: the methods serving a connection are built for the generation
    /// that completed its handshake — the one in the slot at that moment — and
    /// a later run's methods for its own. When a run ends, its generation is
    /// revoked, whatever the next one does.
    #[tokio::test]
    async fn each_run_is_served_by_methods_bound_to_its_own_generation() {
        let f = fixture("hangup");
        let current = Current::new(Generation::starting());
        let seen: Arc<Mutex<Vec<Arc<Generation>>>> = Arc::new(Mutex::new(Vec::new()));
        let methods: MethodsFor = {
            let (seen, current) = (seen.clone(), current.clone());
            Arc::new(move |g: &Arc<Generation>| {
                assert!(
                    Arc::ptr_eq(g, &current.get()),
                    "methods built for a generation not in the slot"
                );
                seen.lock().unwrap().push(g.clone());
                Methods::none()
            })
        };
        let handle = sup(f.spec.clone(), f.dir.clone(), current, methods, fast());
        started(f.data.path(), 2).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while seen.lock().unwrap().len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the second run was never served"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let seen = seen.lock().unwrap().clone();
        assert!(
            !Arc::ptr_eq(&seen[0], &seen[1]),
            "two runs shared a generation"
        );
        assert_eq!(seen[0].state(), crate::drain::DrainState::Revoked);
        stop(handle).await;
    }

    /// A handle dropped before its task was ever polled still retires the
    /// slot: the exit guard is built before the spawn and moved into the task,
    /// so it runs even when not one line of the loop did (review of ME3-SUP
    /// slice 3a, round 4). On this single-threaded runtime nothing is polled
    /// until the test awaits.
    #[tokio::test]
    async fn a_handle_dropped_before_the_first_poll_still_retires_the_slot() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        drop(sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while current.get().state() != crate::drain::DrainState::Revoked {
            assert!(
                std::time::Instant::now() < deadline,
                "the placeholder was left promising a module"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            starts(f.data.path()).is_empty(),
            "an aborted supervisor started a module"
        );
        // It never had a process, so the slot is free again (round 8).
        let next = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            fast(),
        );
        stop(next).await;
    }

    /// Dropping the handle without stopping is still a kill path: the loop is
    /// aborted, the process it held is dropped, and dropping it kills the group.
    #[tokio::test]
    async fn dropping_the_handle_kills_the_module() {
        let f = fixture("normal");
        let current = Current::new(Generation::starting());
        let handle = sup(f.spec.clone(), f.dir.clone(), current, no_methods(), fast());
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        let (pid, _) = starts(f.data.path())[0].clone();
        drop(handle);
        assert!(gone(pid).await, "the module outlived a dropped supervisor");
        // `Killed`, not `Stopped`: the kill was sent, its end not waited for.
        let killed = tokio::time::timeout(
            Duration::from_secs(10),
            rx.wait_for(|s| *s == Status::Killed),
        )
        .await
        .expect("the status never said Killed")
        .is_ok();
        assert!(killed, "the status ended as {:?}, not Killed", *rx.borrow());
    }

    // ---- FU-57: how a run failed ------------------------------------------

    /// The first `Backoff` a module's supervisor reaches, and how it says the
    /// run failed.
    async fn first_failure(mode: &str, timings: Timings) -> RunFailure {
        let f = fixture(mode);
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            Timings {
                backoff_base: Duration::from_secs(600),
                ..timings
            },
        );
        let got = until(&mut handle.subscribe(), "Backoff", |s| {
            matches!(s, Status::Backoff { .. })
        })
        .await;
        stop(handle).await;
        match got {
            Status::Backoff { last, .. } => last,
            other => unreachable!("{other:?}"),
        }
    }

    /// A command that is not in the package never becomes a process: setup.
    /// Control: a module that starts and exits by itself is `exited`, with
    /// its code.
    #[tokio::test]
    async fn a_module_that_cannot_be_started_fails_at_setup_and_one_that_exits_as_exited() {
        let mut f = fixture("normal");
        f.spec.command.command = "./not-in-the-package".to_owned();
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            Timings {
                backoff_base: Duration::from_secs(600),
                ..fast()
            },
        );
        let got = until(&mut handle.subscribe(), "Backoff", |s| {
            matches!(s, Status::Backoff { .. })
        })
        .await;
        stop(handle).await;
        let Status::Backoff { last, .. } = got else {
            unreachable!()
        };
        assert_eq!(last.kind, FailureKind::Setup, "{last}");

        let exited = first_failure("early", fast()).await;
        assert_eq!(exited.kind, FailureKind::Exited, "{exited}");
        assert!(exited.detail.contains("code 4"), "{exited}");
    }

    /// A wrong token is refused at the handshake: `refused`, not a timeout.
    /// Control: the same module with its token is served.
    #[tokio::test]
    async fn a_module_refused_at_its_handshake_is_refused() {
        let refused = first_failure("badtoken", fast()).await;
        assert_eq!(refused.kind, FailureKind::Refused, "{refused}");
        let f = fixture("normal");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        until(&mut handle.subscribe(), "Running", |s| {
            *s == Status::Running
        })
        .await;
        stop(handle).await;
    }

    /// A module that never connects fails at the deadline: `timeout`. (Its
    /// control — the same fixture handshaking — is the test above.)
    #[tokio::test]
    async fn a_module_that_never_connects_times_out() {
        let failed = first_failure(
            "silent",
            Timings {
                startup: Duration::from_millis(300),
                ..fast()
            },
        )
        .await;
        assert_eq!(failed.kind, FailureKind::Timeout, "{failed}");
    }

    /// The exit settle, both ways, without leaning on the scheduler: the
    /// module hangs up its callback and exits only when released. Released
    /// inside a long window → `exited`; never released with no window →
    /// `io`. While the window is open the generation is already revoked
    /// (review of the FU-57 design, H1).
    #[tokio::test]
    async fn a_crash_that_hangs_up_first_is_still_reported_as_an_exit() {
        let f = fixture("gated");
        let current = Current::new(Generation::starting());
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            current.clone(),
            no_methods(),
            Timings {
                exit_settle: Duration::from_secs(30),
                backoff_base: Duration::from_secs(600),
                ..fast()
            },
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        until(&mut rx, "Stopping", |s| *s == Status::Stopping).await;
        assert_eq!(
            current.get().state(),
            crate::drain::DrainState::Revoked,
            "the generation still admits work while its exit is awaited"
        );
        std::fs::write(f.data.path().join("release"), b"").unwrap();
        let got = until(&mut rx, "Backoff", |s| matches!(s, Status::Backoff { .. })).await;
        let Status::Backoff { last, .. } = got else {
            unreachable!()
        };
        assert_eq!(last.kind, FailureKind::Exited, "{last}");
        assert!(last.detail.contains("code 3"), "{last}");
        stop(handle).await;

        let hung = first_failure(
            "gated",
            Timings {
                exit_settle: Duration::ZERO,
                ..fast()
            },
        )
        .await;
        assert_eq!(hung.kind, FailureKind::Io, "{hung}");
    }

    /// A stop that lands while the exit is awaited wins at once: the stop
    /// returns long before the window would have closed, nothing restarts,
    /// and the record is that of a stop.
    #[tokio::test]
    async fn a_stop_during_the_exit_settle_is_a_stop_not_a_failure() {
        use crate::stop_record::*;
        let (logs, _guard) = capture_logs();
        let f = fixture("gated");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            Timings {
                exit_settle: Duration::from_secs(600),
                ..fast()
            },
        );
        let mut rx = handle.subscribe();
        until(&mut rx, "Running", |s| *s == Status::Running).await;
        until(&mut rx, "Stopping", |s| *s == Status::Stopping).await;
        let record = handle.stop_record();
        let began = std::time::Instant::now();
        stop(handle).await;
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "the stop waited out the settle window"
        );
        assert_eq!(*rx.borrow(), Status::Stopped);
        let r = record.snapshot();
        assert_eq!(r.process, Some(ProcessAtStop::Running));
        assert_eq!(r.supervisor, Some(SupervisorEnd::Stopped));
        assert!(r.group_settled(), "{r:?}");
        let text = logs.text();
        assert!(
            !text.contains("module run ended; restarting"),
            "a stopped run was counted as a failure:\n{text}"
        );
    }

    /// `Starting.after` carries the previous run's failure into the next
    /// attempt — observed without racing a transient watch value: the
    /// "crash_once" fixture crashes on its first run and then never connects
    /// again, so the second attempt sits in `Starting` for its whole (long)
    /// startup timeout — a stable window, not a flash (review of FU-57,
    /// round 1: the earlier version of this check raced a fixture that could
    /// crash again immediately, and could miss the transient state).
    #[tokio::test]
    async fn starting_after_a_failure_carries_it_into_the_next_attempt() {
        let f = fixture("crash_once");
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            Timings {
                startup: Duration::from_secs(600),
                backoff_base: Duration::from_millis(10),
                ..fast()
            },
        );
        let mut rx = handle.subscribe();
        let got = until(&mut rx, "Backoff", |s| matches!(s, Status::Backoff { .. })).await;
        let Status::Backoff { last, .. } = got else {
            unreachable!()
        };
        assert_eq!(last.kind, FailureKind::Exited, "{last}");
        assert!(last.detail.contains("code 3"), "{last}");
        // The second attempt never connects, so it is stuck in `Starting` for
        // the full `startup` timeout above — plenty of margin to observe it.
        let next = until(&mut rx, "the next start", |s| {
            matches!(s, Status::Starting { attempt: 2, .. })
        })
        .await;
        assert_eq!(
            next,
            Status::Starting {
                attempt: 2,
                after: Some(last)
            }
        );
        stop(handle).await;
    }

    /// The first start has nothing before it.
    #[test]
    fn the_first_start_follows_no_failure() {
        let f = fixture("normal");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _in_rt = rt.enter();
        let handle = sup(
            f.spec.clone(),
            f.dir.clone(),
            Current::new(Generation::starting()),
            no_methods(),
            fast(),
        );
        assert_eq!(
            handle.status(),
            Status::Starting {
                attempt: 1,
                after: None
            }
        );
        rt.block_on(stop(handle));
    }
}
