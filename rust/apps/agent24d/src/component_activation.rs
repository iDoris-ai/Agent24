//! Out-of-process component activation.
//!
//! The registry is filled only from `mount_package`. Startup does that for the
//! catalogue `serve` scanned. A package installed later is registered the same
//! way by [`crate::domain::admit_late_package`], on the `Current` already nested
//! for that name. Disabled, refused, and missing packages are never registered:
//! [`ComponentActivation::ensure`]
//! returns [`ActivateError::NotInstalled`] and does not write `os.json`.
//!
//! `ProcessHost::activation == None` keeps the historical eager `supervise` at
//! mount. Production sets `Some` and starts a process only from [`Self::ensure`]:
//! warmup after the ready line, an admitted module HTTP call, an authorized tool
//! `check_available`, or a due module delivery.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent24_os_proto::supervisor::Status;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::domain::{ProcessHost, Supervised};

/// Why [`ComponentActivation::ensure`] did not reach a running module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateError {
    /// Not registered. Disabled, refused, and unknown names land here.
    NotInstalled,
    /// The daemon shutdown token is cancelled.
    ShuttingDown,
    /// `supervise` failed, or the supervisor is backing off / gave up.
    Failed(String),
}

impl std::fmt::Display for ActivateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("component is not installed"),
            Self::ShuttingDown => f.write_str("the daemon is shutting down"),
            Self::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

/// What [`ComponentActivation::phase`] reports. `Up` is a live running supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(test)]
pub enum ActivationPhase {
    Absent,
    Cold,
    Launching,
    Up,
    Starting,
    Failed,
}

/// Durable `last_seen` touch, applied only after `supervise` accepts the module.
#[derive(Clone)]
pub struct MemoryMark {
    pub partition: crate::os_memory::OsMemoryPartition,
    pub kv: agent24_memory::KvStore,
}

/// Everything `supervise` needs, captured at mount while the process stays cold.
pub struct StartPlan {
    pub name: String,
    pub spec: agent24_os_proto::supervisor::ModuleSpec,
    pub callback_dir: Arc<agent24_os_proto::endpoint::CallbackDir>,
    pub current: Arc<agent24_os_proto::drain::Current>,
    pub methods: agent24_os_proto::supervisor::MethodsFor,
    pub offer: agent24_os_proto::initialize::Offer,
    pub timings: agent24_os_proto::supervisor::Timings,
    pub package_check: agent24_os_proto::supervisor::PackageCheck,
    pub shutdown: CancellationToken,
    pub supervisors: Arc<crate::domain::Supervisors>,
    pub memory: Option<MemoryMark>,
}

enum Phase {
    Cold(Box<StartPlan>),
    Launching,
    Live(watch::Receiver<Status>),
    Dead(String),
}

struct Inner {
    entries: HashMap<String, Phase>,
    order: Vec<String>,
    epoch: u64,
    /// Hot stop, disable, or uninstall. Stays for this process.
    retired: HashSet<String>,
    /// Bundled names, ordered by manifest `warmup_priority` then name.
    warmup: Vec<String>,
}

/// What a list should show for a name [`ComponentActivation`] knows about.
///
/// [`Status::Stopped`] is a supervisor that has ended, or a registration
/// that was retired or failed. A cold module that has not been asked to
/// start is [`Self::Standby`], not a stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleReading {
    /// A supervisor status, or the synthesized starting/stopped reading.
    Status(Status),
    /// Registered and not started. First use starts it.
    Standby,
}

enum Seen {
    Missing,
    Dead(String),
    Live(watch::Receiver<Status>),
    Launching,
    Cold,
}

enum Step {
    Wait(watch::Receiver<u64>),
    Go(Box<StartPlan>),
    Ready(watch::Receiver<Status>),
    Stop(ActivateError),
}

/// Single-flight activation for packages registered at mount.
pub struct ComponentActivation {
    shutdown: CancellationToken,
    boot_spawned: AtomicBool,
    epoch_tx: watch::Sender<u64>,
    epoch_rx: watch::Receiver<u64>,
    inner: Mutex<Inner>,
    /// Test seam: entered after the pre-check and before `start_with`, so a
    /// retire can land in that window. Production leaves it empty.
    #[cfg(test)]
    start_window: Mutex<Option<Arc<StartWindow>>>,
}

/// Pauses the first start between the retired pre-check and
/// `supervisors.start_with`. The re-check runs under the supervisors lock,
/// after [`StartWindow::release`].
#[cfg(test)]
#[derive(Default)]
pub struct StartWindow {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
impl StartWindow {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Resolves once `launch` is inside the window.
    pub async fn entered(&self) {
        self.entered.notified().await;
    }

    /// Lets `launch` take the supervisors lock and re-check retire.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

impl ComponentActivation {
    #[must_use]
    pub fn new(shutdown: CancellationToken) -> Arc<Self> {
        let (epoch_tx, epoch_rx) = watch::channel(0u64);
        Arc::new(Self {
            shutdown,
            boot_spawned: AtomicBool::new(false),
            epoch_tx,
            epoch_rx,
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: Vec::new(),
                epoch: 0,
                retired: HashSet::new(),
                warmup: Vec::new(),
            }),
            #[cfg(test)]
            start_window: Mutex::new(None),
        })
    }

    /// Arm the window in front of the next `start_with`. Tests only.
    #[cfg(test)]
    pub fn arm_start_window(&self, window: Arc<StartWindow>) {
        *self
            .start_window
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(window);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bump(epoch_tx: &watch::Sender<u64>, inner: &mut Inner) {
        inner.epoch = inner.epoch.wrapping_add(1);
        let _ = epoch_tx.send(inner.epoch);
    }

    /// Hot stop, disable, or uninstall. A cold or in-flight start does not
    /// supervise afterwards. A module already live is left to `Supervisors::disable`.
    /// Enable does not undo this; the next daemon start mounts it again.
    /// Does not write `os.json`.
    pub fn retire(&self, name: &str) {
        let epoch_tx = self.epoch_tx.clone();
        let mut inner = self.lock();
        inner.retired.insert(name.to_owned());
        let cold = matches!(
            inner.entries.get(name),
            Some(Phase::Cold(_)) | Some(Phase::Launching)
        );
        if cold {
            inner
                .entries
                .insert(name.to_owned(), Phase::Dead("disabled".to_owned()));
            Self::bump(&epoch_tx, &mut inner);
        }
    }

    /// Hot stop, disable, or uninstall has retired `name` for this process.
    /// Enable does not clear it.
    #[must_use]
    pub fn is_retired(&self, name: &str) -> bool {
        self.lock().retired.contains(name)
    }

    pub fn set_warmup(&self, names: Vec<String>) {
        self.lock().warmup = names;
    }

    /// Remember `plan` cold. A second register of the same name is ignored.
    pub fn register(&self, plan: StartPlan) {
        let mut inner = self.lock();
        let name = plan.name.clone();
        inner
            .entries
            .entry(name)
            .or_insert_with(|| Phase::Cold(Box::new(plan)));
    }

    #[must_use]
    pub fn needs_activation(&self, name: &str) -> bool {
        matches!(self.lock().entries.get(name), Some(Phase::Cold(_)))
    }

    #[must_use]
    pub fn knows(&self, name: &str) -> bool {
        self.lock().entries.contains_key(name)
    }

    #[must_use]
    #[cfg(test)]
    pub fn launch_order(&self) -> Vec<String> {
        self.lock().order.clone()
    }

    #[must_use]
    #[cfg(test)]
    pub fn phase(&self, name: &str) -> ActivationPhase {
        let inner = self.lock();
        match inner.entries.get(name) {
            None => ActivationPhase::Absent,
            Some(Phase::Cold(_)) => ActivationPhase::Cold,
            Some(Phase::Launching) => ActivationPhase::Launching,
            Some(Phase::Dead(_)) => ActivationPhase::Failed,
            Some(Phase::Live(rx)) => match &*rx.borrow() {
                Status::Running => ActivationPhase::Up,
                Status::Starting { .. } | Status::Stopping => ActivationPhase::Starting,
                _ => ActivationPhase::Failed,
            },
        }
    }

    /// A caller arriving during the first handshake shares that wait. Once a
    /// generation has run, its proxy owns the drain, stop, and restart responses.
    fn wait_before_proxy(&self, name: &str) -> bool {
        match self.lock().entries.get(name) {
            Some(Phase::Live(status)) => matches!(
                *status.borrow(),
                Status::Starting {
                    attempt: 1,
                    after: None
                }
            ),
            Some(Phase::Cold(_) | Phase::Launching | Phase::Dead(_)) => true,
            None => false,
        }
    }

    /// Component discovery can precede the first supervisor. Only its actual
    /// handshake may report Running.
    ///
    /// A cold module outside the bundled warmup list is [`ModuleReading::Standby`]:
    /// mounted, and started on first use. [`Status::Stopped`] stays the
    /// reading after retire or a failed start, so that case and a module
    /// that has not started yet stay distinct.
    pub fn live_status(&self, name: &str) -> Option<ModuleReading> {
        let inner = self.lock();
        Some(match inner.entries.get(name)? {
            Phase::Cold(_) if !inner.warmup.iter().any(|have| have == name) => {
                ModuleReading::Standby
            }
            Phase::Cold(_) | Phase::Launching => ModuleReading::Status(Status::Starting {
                attempt: 1,
                after: None,
            }),
            Phase::Live(rx) => ModuleReading::Status(rx.borrow().clone()),
            Phase::Dead(_) => ModuleReading::Status(Status::Stopped),
        })
    }

    /// Start `name` if it is cold. Concurrent callers share that one start.
    ///
    /// # Errors
    ///
    /// [`ActivateError::NotInstalled`] when `name` was never registered.
    /// [`ActivateError::ShuttingDown`] when the daemon token is cancelled.
    /// [`ActivateError::Failed`] when the supervisor did not reach `Running`.
    /// A backoff still belongs to that same supervisor; the next `ensure` waits
    /// on it instead of calling `supervise` again.
    pub async fn ensure(&self, name: &str) -> Result<(), ActivateError> {
        loop {
            let step = {
                let shutdown = self.shutdown.clone();
                let epoch_tx = self.epoch_tx.clone();
                let mut epoch_rx = self.epoch_rx.clone();
                let mut inner = self.lock();
                let seen = match inner.entries.get(name) {
                    None => Seen::Missing,
                    Some(Phase::Dead(reason)) => Seen::Dead(reason.clone()),
                    Some(Phase::Live(rx)) => Seen::Live(rx.clone()),
                    Some(Phase::Launching) => Seen::Launching,
                    Some(Phase::Cold(_)) => Seen::Cold,
                };
                match seen {
                    Seen::Missing => Step::Stop(ActivateError::NotInstalled),
                    Seen::Dead(reason) => {
                        if shutdown.is_cancelled() {
                            Step::Stop(ActivateError::ShuttingDown)
                        } else {
                            Step::Stop(ActivateError::Failed(reason))
                        }
                    }
                    Seen::Live(rx) => Step::Ready(rx),
                    Seen::Launching => {
                        epoch_rx.borrow_and_update();
                        Step::Wait(epoch_rx)
                    }
                    Seen::Cold => {
                        if shutdown.is_cancelled() {
                            Step::Stop(ActivateError::ShuttingDown)
                        } else {
                            let Some(Phase::Cold(plan)) = inner.entries.remove(name) else {
                                unreachable!("name was Cold");
                            };
                            inner.entries.insert(name.to_owned(), Phase::Launching);
                            Self::bump(&epoch_tx, &mut inner);
                            Step::Go(plan)
                        }
                    }
                }
            };
            match step {
                Step::Stop(err) => return Err(err),
                Step::Ready(rx) => return self.wait_status(rx).await,
                Step::Wait(mut rx) => {
                    if rx.changed().await.is_err() {
                        return Err(ActivateError::ShuttingDown);
                    }
                }
                Step::Go(plan) => return self.launch(name, *plan).await,
            }
        }
    }

    async fn launch(&self, name: &str, plan: StartPlan) -> Result<(), ActivateError> {
        let StartPlan {
            spec,
            callback_dir,
            current,
            methods,
            offer,
            timings,
            package_check,
            shutdown,
            supervisors,
            memory,
            name: _,
        } = plan;
        if self.is_retired(name) {
            self.finish_dead(name, "disabled");
            return Err(ActivateError::Failed("disabled".to_owned()));
        }
        // The pre-check above drops the activation lock before `start_with`
        // takes the supervisors lock. `retire` then `hand_off` can both finish
        // in that gap and answer "stopped" while nothing is registered.
        // Re-check inside the closure: it holds the same lock `hand_off`
        // needs, so either this closure sees the retire, or `hand_off` sees
        // the supervisor this closure just registered.
        #[cfg(test)]
        {
            let window = self
                .start_window
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(window) = window {
                window.entered.notify_one();
                window.release.notified().await;
            }
        }
        let supervised_name = name.to_owned();
        enum StartMiss {
            Retired,
            Slot(agent24_os_proto::supervisor::SlotHeld),
        }
        let started = supervisors.start_with(|| {
            if self.is_retired(name) {
                return Err(StartMiss::Retired);
            }
            agent24_os_proto::supervisor::supervise(
                spec,
                callback_dir,
                Arc::clone(&current),
                methods,
                offer,
                timings,
                package_check,
                shutdown.clone(),
            )
            .map(|handle| Supervised {
                name: supervised_name.clone(),
                handle,
                current: Arc::clone(&current),
            })
            .map_err(StartMiss::Slot)
        });
        match started {
            None => {
                self.finish_dead(name, "shutting down");
                return Err(ActivateError::ShuttingDown);
            }
            Some(Err(StartMiss::Retired)) => {
                self.finish_dead(name, "disabled");
                return Err(ActivateError::Failed("disabled".to_owned()));
            }
            Some(Err(StartMiss::Slot(err))) => {
                let reason = err.to_string();
                self.finish_dead(name, &reason);
                return Err(ActivateError::Failed(reason));
            }
            Some(Ok(())) => {}
        }
        let Some(rx) = supervisors.statuses().remove(name) else {
            self.finish_dead(name, "supervisor did not publish a status");
            return Err(ActivateError::Failed(
                "supervisor did not publish a status".to_owned(),
            ));
        };
        if self.is_retired(name) {
            let _ = supervisors.disable(name, std::time::Duration::ZERO, std::future::pending());
            self.finish_dead(name, "disabled");
            return Err(ActivateError::Failed("disabled".to_owned()));
        }
        {
            let epoch_tx = self.epoch_tx.clone();
            let mut inner = self.lock();
            if !inner.order.iter().any(|n| n == name) {
                inner.order.push(name.to_owned());
            }
            inner
                .entries
                .insert(name.to_owned(), Phase::Live(rx.clone()));
            Self::bump(&epoch_tx, &mut inner);
        }
        if let Some(memory) = memory {
            let mut catalog = crate::os_memory::OsMemoryCatalog::default();
            catalog
                .mark_mounted(memory.partition, &memory.kv, &agent24_memory::SystemClock)
                .await;
        }
        if shutdown.is_cancelled() && !matches!(*rx.borrow(), Status::Running) {
            self.finish_dead(name, "shutting down");
            return Err(ActivateError::ShuttingDown);
        }
        self.wait_status(rx).await
    }

    fn finish_dead(&self, name: &str, reason: &str) {
        let epoch_tx = self.epoch_tx.clone();
        let mut inner = self.lock();
        inner
            .entries
            .insert(name.to_owned(), Phase::Dead(reason.to_owned()));
        Self::bump(&epoch_tx, &mut inner);
    }

    async fn wait_status(&self, mut rx: watch::Receiver<Status>) -> Result<(), ActivateError> {
        loop {
            let status = rx.borrow().clone();
            if let Some(done) = verdict(&status) {
                return done;
            }
            if self.shutdown.is_cancelled() {
                return if matches!(status, Status::Running) {
                    Ok(())
                } else {
                    Err(ActivateError::ShuttingDown)
                };
            }
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => {
                    let status = rx.borrow().clone();
                    return if matches!(status, Status::Running) {
                        Ok(())
                    } else {
                        Err(ActivateError::ShuttingDown)
                    };
                }
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Err(ActivateError::Failed(
                            "supervisor did not publish a status".to_owned(),
                        ));
                    }
                }
            }
        }
    }

    /// Warm bundled names in catalog order, then resident names that are
    /// mounted and not in that list. One failure does not stop the next name.
    pub async fn run_boot(&self, resident: HashSet<String>) {
        let warmup = self.lock().warmup.clone();
        for name in &warmup {
            if self.shutdown.is_cancelled() {
                return;
            }
            if !self.knows(name) {
                continue;
            }
            if let Err(err) = self.ensure(name).await {
                tracing::warn!("domain OS {name} warmup failed: {err}");
            }
        }
        let mut extra: Vec<String> = resident
            .into_iter()
            .filter(|name| self.knows(name) && !warmup.iter().any(|have| have == name))
            .collect();
        extra.sort();
        for name in extra {
            if self.shutdown.is_cancelled() {
                return;
            }
            if let Err(err) = self.ensure(&name).await {
                tracing::warn!("domain OS {name} resident start failed: {err}");
            }
        }
    }
}

fn verdict(status: &Status) -> Option<Result<(), ActivateError>> {
    match status {
        Status::Running => Some(Ok(())),
        Status::Starting { .. } | Status::Stopping => None,
        Status::Backoff { last, .. } | Status::GaveUp { last, .. } => {
            Some(Err(ActivateError::Failed(last.to_string())))
        }
        Status::PackageChanged { reason, .. } => Some(Err(ActivateError::Failed(reason.clone()))),
        Status::Stopped => Some(Err(ActivateError::Failed("stopped".to_owned()))),
        Status::StopFailed { error } => Some(Err(ActivateError::Failed(error.clone()))),
        Status::Panicked => Some(Err(ActivateError::Failed("panicked".to_owned()))),
        Status::Killed => Some(Err(ActivateError::Failed("killed".to_owned()))),
    }
}

/// Schedule owners plus inbound allowlist and watermark sources.
/// A read error contributes nothing and does not fail the daemon.
pub async fn resident_names(store: &agent24_store::Store) -> HashSet<String> {
    let mut names = HashSet::new();
    match store.schedule_owner_modules().await {
        Ok(owners) => names.extend(owners),
        Err(err) => tracing::warn!("schedule owners unreadable, skipping resident start: {err}"),
    }
    match store.inbound_subscription_sources().await {
        Ok(sources) => names.extend(sources),
        Err(err) => {
            tracing::warn!("inbound subscription sources unreadable, skipping them: {err}");
        }
    }
    names
}

/// After the ready line. A second call does nothing. The spawn lives here so
/// `serve` does not grow another `.run(` loop.
pub fn spawn_after_ready(
    host: &Result<ProcessHost, String>,
    store: agent24_store::Store,
    cancel: CancellationToken,
) {
    let Ok(host) = host else {
        return;
    };
    let Some(activation) = host.activation.clone() else {
        return;
    };
    if activation.boot_spawned.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        if cancel.is_cancelled() {
            return;
        }
        let resident = resident_names(&store).await;
        activation.run_boot(resident).await;
    });
}

fn module_name(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/")?;
    let segment = rest.split('/').next()?;
    if segment.is_empty() {
        None
    } else {
        Some(segment.to_owned())
    }
}

/// Module-router gate. A registered name that has no supervisor yet is started
/// before the proxy runs. A name that already has one keeps that slot's answer
/// (`module_draining`, `module_stopping`, a not-ready generation). Disabled and
/// unknown names are left to the router.
pub async fn admit(activation: Arc<ComponentActivation>, req: Request, next: Next) -> Response {
    if let Some(name) = module_name(req.uri().path())
        && activation.wait_before_proxy(&name)
        && let Err(err) = activation.ensure(&name).await
    {
        return agent24_domain::http::error_response(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "module_not_ready",
            &err.to_string(),
        )
        .into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn warmup_is_spawned_after_the_ready_line() {
        let src = include_str!("server/serve.rs");
        let start = src.find("pub async fn serve(").expect("serve must exist");
        let body = &src[start..];
        let end = body.find("\n}\n").expect("serve must be brace-terminated");
        let body = &body[..end];
        let ready = body
            .find("advertise_readiness(")
            .expect("serve must advertise readiness");
        let still = body
            .find("let Some(still) = still")
            .expect("serve must keep going only when still up");
        let warm = body
            .find("spawn_after_ready(")
            .expect("serve must spawn warmup after ready");
        assert!(warm > ready, "warmup must follow advertise_readiness");
        assert!(
            warm > still,
            "warmup must follow the still-up check, so a daemon that is not ready does not start it"
        );
    }

    #[tokio::test]
    async fn resident_names_union_schedule_owners_and_inbound_sources() {
        let store = agent24_store::Store::open_memory().await.unwrap();
        let desired = agent24_store::ModuleScheduleDesired {
            spec: agent24_protocol::ScheduleSpec::Every { secs: 60 },
            enabled: true,
            label: "k".to_owned(),
        };
        store
            .upsert_module_schedule(
                "sch_resident",
                "scheduled-mod",
                "k",
                &desired,
                Some("2026-09-23T09:01:00Z"),
                "2026-09-23T09:00:00Z",
                8,
            )
            .await
            .unwrap();
        store
            .replace_inbound_allowlist(
                &[agent24_store::InboundAllowWrite {
                    source: "hyphae".to_owned(),
                    actor: "ada".to_owned(),
                    note: None,
                }],
                "2026-11-29T00:00:00Z",
            )
            .await
            .unwrap();
        let names = resident_names(&store).await;
        assert!(names.contains("scheduled-mod"));
        assert!(names.contains("hyphae"));
        assert!(!names.contains("sin90"));
    }
}
