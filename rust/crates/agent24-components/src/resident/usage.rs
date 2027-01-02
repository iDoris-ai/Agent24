//! When a resident component runs (COMPONENT-SPEC-v1 甲.9), decided only by what its
//! lock declares:
//! - `start: background` is started by [`ResidentRegistry::start_background`], which the
//!   kernel calls after it is ready. Each start is its own task.
//! - `start: on_demand` (the default) is started by [`ResidentComponent::ensure`] and
//!   stopped again once nothing has used it for [`IDLE_STOP_AFTER`].
//!
//! "In use" is: an unexpired lease, a call the kernel is forwarding
//! ([`ResidentComponent::begin_call`]), or a content download in progress.
//!
//! Lock order: `usage`, then the component state. The idle stop moves the state to
//! `stopping` while it holds `usage`, and `ensure` and `begin_call` read the state only
//! after they have recorded their use under `usage`. So either the stop sees the use
//! and gives up, or the caller sees `stopping` and queues a start behind the stop on
//! the lifecycle lock: never two processes, never a stop under a caller that was told
//! `ready`.

use std::{
    collections::HashMap,
    sync::{
        Arc, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tokio::{task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{ResidentComponent, ResidentError, ResidentRegistry, detached};
use crate::{ComponentState, lock::Start};

/// An `on_demand` component nothing has used for this long is stopped. One value for
/// every component.
pub const IDLE_STOP_AFTER: Duration = Duration::from_secs(600);
/// A lease that is not renewed for this long counts as released. Holders renew about
/// every 60 seconds.
pub const LEASE_TTL: Duration = Duration::from_secs(150);
/// `reason` of a component the kernel stopped because nothing was using it.
pub const IDLE_STOPPED: &str = "idle_stopped";
const IDLE_SWEEP: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageTiming {
    pub idle_after: Duration,
    pub lease_ttl: Duration,
}

impl Default for UsageTiming {
    fn default() -> Self {
        Self {
            idle_after: IDLE_STOP_AFTER,
            lease_ttl: LEASE_TTL,
        }
    }
}

pub(super) struct Usage {
    /// Lease id to the instant it expires.
    leases: HashMap<String, Instant>,
    /// Calls the kernel is forwarding right now.
    calls: usize,
    /// The last instant something was known to use the component.
    last_used: Instant,
    /// A start that `ensure` triggered has not finished yet (it may still be waiting
    /// for a stop to end). Only the call that sets this reports `started`.
    start_pending: bool,
    /// Released lease ids, until the instant a renewal of them could still be in
    /// flight: such a late renewal must not bring the lease back.
    released: HashMap<String, Instant>,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            leases: HashMap::new(),
            calls: 0,
            last_used: Instant::now(),
            start_pending: false,
            released: HashMap::new(),
        }
    }
}

impl Usage {
    /// Drop expired leases. An expired lease was in use until it expired.
    fn prune(&mut self, now: Instant) {
        let mut latest = self.last_used;
        self.leases.retain(|_, expires| {
            if *expires > now {
                return true;
            }
            latest = latest.max(*expires);
            false
        });
        self.last_used = latest;
        self.released.retain(|_, until| *until > now);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnsureState {
    /// Nothing to start. `ensure` never installs.
    NotInstalled,
    /// Installed and not running. Only a lease release reports this.
    NotRunning,
    Starting,
    Ready,
}

/// The address of a component's own interface, while it is ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UiAddress {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ensured {
    pub id: String,
    pub state: EnsureState,
    /// This call triggered the start.
    pub started: bool,
    /// Renew by passing it to the next `ensure`; release it when done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiAddress>,
}

/// Why the kernel does not forward a call to the component right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CallRefused {
    #[error("the component is starting")]
    Starting,
    #[error("the component is not running")]
    NotRunning,
}

impl CallRefused {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::NotRunning => "not_running",
        }
    }
}

/// A call the kernel is forwarding. The component is in use until this is dropped.
pub struct CallGuard {
    component: Arc<ResidentComponent>,
    port: u16,
    /// The secret of the start `port` belongs to, taken under the same lock.
    secret: Option<super::LaunchSecret>,
}

impl CallGuard {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Put the kernel's `Authorization: Bearer` on a forwarded request when the lock
    /// declares `run.secret`, replacing any the client sent. Unchanged otherwise.
    pub fn authorize(&self, headers: &mut reqwest::header::HeaderMap) {
        super::secret::authorize(self.secret.as_ref(), headers);
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        let mut usage = self.component.usage();
        usage.calls = usage.calls.saturating_sub(1);
        usage.last_used = Instant::now();
    }
}

fn new_lease_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("l{nanos:x}-{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Lease ids are lowercase letters, digits and hyphens, at most 64 bytes.
pub fn lease_id_ok(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl ResidentComponent {
    pub(super) fn usage(&self) -> MutexGuard<'_, Usage> {
        self.usage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Something used the component just now.
    pub(super) fn touch_usage(&self) {
        self.usage().last_used = Instant::now();
    }

    /// What the lock declares. A lock that says nothing is `on_demand`.
    pub fn start_mode(&self) -> Start {
        self.start
    }

    /// Only while the component is ready, and only when its lock declares `ui`.
    pub(super) fn ui_address(&self, state: ComponentState, port: Option<u16>) -> Option<UiAddress> {
        let ui = self.ui.as_ref()?;
        if !matches!(state, ComponentState::Ready | ComponentState::Degraded) {
            return None;
        }
        Some(UiAddress {
            url: format!("http://127.0.0.1:{}{}", port?, ui.path),
        })
    }

    fn ensured(&self, state: EnsureState, started: bool, lease: Option<String>) -> Ensured {
        let status = self.status();
        Ensured {
            id: status.id,
            state,
            started,
            lease_ttl_seconds: lease.as_ref().map(|_| self.timing.lease_ttl.as_secs()),
            lease,
            ui: if state == EnsureState::Ready {
                status.ui
            } else {
                None
            },
        }
    }

    /// Make sure an installed component is running, without waiting for it: a component
    /// that is not running gets its start triggered. The caller holds a lease from now
    /// on (`lease` renews one it already has) and is expected to renew or release it.
    /// Never installs.
    pub fn ensure(self: &Arc<Self>, lease: Option<&str>) -> Result<Ensured, ResidentError> {
        self.refuse_when_closing()?;
        let now = Instant::now();
        // The lease goes in before the state is read (see the module comment).
        let lease = {
            let mut usage = self.usage();
            usage.prune(now);
            // A renewal that arrives after its lease was released grants nothing and
            // starts nothing.
            if lease.is_some_and(|id| usage.released.contains_key(id)) {
                drop(usage);
                return Ok(self.current(None));
            }
            usage.last_used = now;
            let id = lease.map_or_else(new_lease_id, str::to_owned);
            usage.leases.insert(id.clone(), now + self.timing.lease_ttl);
            id
        };
        let state = self.shared().state;
        let runnable = match state {
            ComponentState::Ready | ComponentState::Degraded => {
                return Ok(self.ensured(EnsureState::Ready, false, Some(lease)));
            }
            ComponentState::Starting => {
                return Ok(self.ensured(EnsureState::Starting, false, Some(lease)));
            }
            ComponentState::Absent | ComponentState::Installing | ComponentState::Incompatible => {
                false
            }
            ComponentState::Failed => self.installed_on_disk(),
            ComponentState::Installed | ComponentState::Stopped | ComponentState::Stopping => true,
        };
        if !runnable {
            self.usage().leases.remove(&lease);
            return Ok(self.ensured(EnsureState::NotInstalled, false, None));
        }
        // `ensure` is everyday assurance; bringing back what the user stopped takes
        // the elevated `start`.
        if self.explicitly_stopped() {
            self.usage().leases.remove(&lease);
            return Ok(self.current(None));
        }
        // One start per trigger: while it is on its way (also while it waits behind a
        // stop), later calls are told `starting` and did not start anything.
        if std::mem::replace(&mut self.usage().start_pending, true) {
            return Ok(self.ensured(EnsureState::Starting, false, Some(lease)));
        }
        // On its own task and not awaited. A failure is left in the component's status.
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.start_inner(true).await;
            this.usage().start_pending = false;
        });
        Ok(self.ensured(EnsureState::Starting, true, Some(lease)))
    }

    /// The component's state in `ensure` terms, starting nothing.
    fn current(&self, lease: Option<String>) -> Ensured {
        let state = match self.shared().state {
            ComponentState::Ready | ComponentState::Degraded => EnsureState::Ready,
            ComponentState::Starting => EnsureState::Starting,
            ComponentState::Absent | ComponentState::Installing | ComponentState::Incompatible => {
                EnsureState::NotInstalled
            }
            _ => EnsureState::NotRunning,
        };
        self.ensured(state, false, lease)
    }

    /// Give a lease back. Starts nothing and stops nothing: the idle clock runs from
    /// here.
    pub fn release_lease(&self, lease: &str) -> Ensured {
        {
            let now = Instant::now();
            let mut usage = self.usage();
            if usage.leases.remove(lease).is_some() {
                usage.last_used = now;
            }
            usage
                .released
                .insert(lease.to_owned(), now + self.timing.lease_ttl);
        }
        self.current(None)
    }

    /// Before the kernel forwards a call to the component. A component that is still
    /// starting refuses at once instead of holding the caller until a timeout.
    pub fn begin_call(self: &Arc<Self>) -> Result<CallGuard, CallRefused> {
        let mut usage = self.usage();
        let shared = self.shared();
        match (shared.state, shared.port) {
            (ComponentState::Ready | ComponentState::Degraded, Some(port)) => {
                usage.calls += 1;
                Ok(CallGuard {
                    component: self.clone(),
                    port,
                    secret: shared.secret.clone(),
                })
            }
            (ComponentState::Starting, _) => Err(CallRefused::Starting),
            _ => Err(CallRefused::NotRunning),
        }
    }

    /// Someone holds an unexpired lease or a forwarded call is open right now.
    pub(super) fn in_use_by_holder(&self) -> bool {
        let mut usage = self.usage();
        usage.prune(Instant::now());
        !usage.leases.is_empty() || usage.calls > 0
    }

    /// Nothing uses the component and nothing has for the idle time. Only `on_demand`
    /// components are ever idle in this sense.
    fn idle(&self, usage: &mut Usage, now: Instant) -> bool {
        if self.start != Start::OnDemand {
            return false;
        }
        usage.prune(now);
        usage.leases.is_empty()
            && usage.calls == 0
            && !self.content_download_active()
            && now.saturating_duration_since(usage.last_used) >= self.timing.idle_after
    }

    /// Stop the component if it is running and idle. Returns whether it was stopped.
    pub async fn stop_if_idle(self: &Arc<Self>) -> bool {
        let running = matches!(
            self.shared().state,
            ComponentState::Ready | ComponentState::Degraded
        );
        if !running || !self.idle(&mut self.usage(), Instant::now()) {
            return false;
        }
        let this = self.clone();
        detached(async move { this.idle_stop_inner().await })
            .await
            .unwrap_or(false)
    }

    async fn idle_stop_inner(&self) -> Result<bool, ResidentError> {
        let mut op = self.op.lock().await;
        {
            // Checked again under the lifecycle lock, and the state moves while `usage`
            // is still held (see the module comment).
            let mut usage = self.usage();
            if !self.idle(&mut usage, Instant::now())
                || self.transition(ComponentState::Stopping).is_err()
            {
                return Ok(false);
            }
        }
        self.finish_stop(&mut op, None, Some(IDLE_STOPPED)).await?;
        Ok(true)
    }
}

impl ResidentRegistry {
    /// Replace the idle time and lease time of every component. For tests; must be
    /// called while the registry is being built.
    pub fn set_usage_timing(&mut self, timing: UsageTiming) {
        self.timing = timing;
        for component in self.components.values_mut() {
            if let Some(component) = Arc::get_mut(component) {
                component.timing = timing;
            }
        }
    }

    /// Replace the restart numbers of every component. For tests; must be called while
    /// the registry is being built. Production keeps [`super::RestartPolicy::default`].
    pub fn set_restart_policy(&mut self, policy: super::RestartPolicy) {
        for component in self.components.values_mut() {
            if let Some(component) = Arc::get_mut(component) {
                component.restart = policy;
            }
        }
    }

    /// Replace how often a running component's ready answer is asked again (J-20). For
    /// tests; must be called while the registry is being built. Production keeps 5 s.
    pub fn set_health_poll(&mut self, every: std::time::Duration) {
        for component in self.components.values_mut() {
            if let Some(component) = Arc::get_mut(component) {
                component.health_poll = every;
            }
        }
    }

    /// Replace the waits before the kernel retries its own background install or start.
    /// For tests; must be called while the registry is being built. Production keeps
    /// [`super::BringUpPolicy::default`].
    pub fn set_bring_up_policy(&mut self, policy: super::BringUpPolicy) {
        for component in self.components.values_mut() {
            if let Some(component) = Arc::get_mut(component) {
                component.bring_up_policy = policy;
            }
        }
    }

    /// Start every component whose lock declares `start: background`, each on its own
    /// task, so a slow or failing one holds up nothing else. The kernel calls this after
    /// it is ready; nothing here is awaited by it. One that is not installed is first
    /// installed from the archive shipped with the app (J-18), never from the network;
    /// without such an archive it stays `absent`. A failed attempt is tried again
    /// (see `supervise`, bring-up); neither the attempt nor the retry uses the network.
    /// Components that declare nothing are `on_demand` and are left alone.
    pub fn start_background(&self) -> Vec<JoinHandle<()>> {
        self.background_on.store(true, Ordering::SeqCst);
        self.components
            .values()
            .filter(|component| component.start == Start::Background)
            .filter(|component| {
                component.installed_on_disk() || component.bundled_archive().is_some()
            })
            .cloned()
            .map(|component| {
                tokio::spawn(async move {
                    // A failure is left in the component's status and retried on the
                    // bring-up waits. Neither step uses the network. An install that
                    // someone else started meanwhile starts the component when it ends
                    // (`background_on`), so a refused start here loses nothing.
                    if !component.installed_on_disk() && component.install_bundled().await.is_err()
                    {
                        component.spawn_bring_up_retry();
                        return;
                    }
                    if component.start_by_kernel().await.is_err()
                        && matches!(
                            component.status().state,
                            ComponentState::Failed | ComponentState::Absent
                        )
                    {
                        component.spawn_bring_up_retry();
                    }
                })
            })
            .collect()
    }

    /// One pass: stop every `on_demand` component that has been idle long enough.
    pub async fn stop_idle(&self) -> usize {
        let mut stopped = 0;
        for component in self.components.values() {
            if component.stop_if_idle().await {
                stopped += 1;
            }
        }
        stopped
    }

    /// Run [`Self::stop_idle`] until `cancel`.
    pub fn spawn_idle_monitor(self: &Arc<Self>, cancel: CancellationToken) -> JoinHandle<()> {
        let registry = self.clone();
        let every = IDLE_SWEEP
            .min(registry.timing.idle_after / 4)
            .max(Duration::from_millis(10));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(every) => {}
                }
                registry.stop_idle().await;
            }
        })
    }
}
