//! Generic lifecycle for resident components (R-43): install by lock, start, stop.
//!
//! One [`ResidentComponent`] per lock that carries a `run` section of form `resident`.
//! Layout under `<root>/<id>/`: `cache/` (verified archive), `releases/<version>/`
//! (immutable install), `data/` (the component's own files), `component.log`.
//!
//! Not here yet: restart after a crash, `degraded` health sampling, the contract check
//! (`incompatible`), bare-binary assets.
//!
//! Stopping is by process group ([`stop_group`]). The kernel's other group-stop code
//! cannot be called from here: `agent24-os-proto`'s `ModuleProcess` only exists for a
//! module generation (callback socket, handshake, revocation), the Hyphae one is private
//! to `agent24-comm`, and iDoris's lives in a crate that depends on this one. The rule
//! they share is kept: the leader is not reaped until every signal has been sent.

mod ark;
mod open_design;

use crate::{
    ComponentLock, ComponentState, DownloadError, DownloadOptions, Form, SignatureVerifier,
    SigningRequirement, VerifyMode, download_locked_asset,
    install::{InstallError, InstallOptions, InstalledVersion, install_locked_asset},
    lock::{Run, RunForm},
};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{process::Child, sync::oneshot, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

pub type SharedVerifier = Arc<dyn SignatureVerifier + Send + Sync>;

const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(5);
const READY_POLL: Duration = Duration::from_millis(200);
/// How often a running leader is checked for an exit nobody asked for.
const EXIT_POLL: Duration = Duration::from_millis(500);
/// After SIGKILL, how long the group may take to disappear before the stop is a failure.
const GONE_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct ResidentOptions {
    /// `<state dir>/components`.
    pub root: PathBuf,
    /// The host binary and the hidden-subcommand arguments that reach
    /// [`crate::run_install_child`].
    pub child_program: PathBuf,
    pub child_args: Vec<String>,
    /// Lock platform key (`darwin-arm64`).
    pub platform: String,
    pub verifier: SharedVerifier,
    pub ready_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResidentStatus {
    pub id: String,
    pub version: String,
    pub state: ComponentState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Loopback port while the component is running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResidentError {
    #[error("not possible while the component is {0:?}")]
    InvalidState(ComponentState),
    #[error("Open Design 正由桌面应用运行")]
    OpenDesignRunningInDesktop,
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Install(#[from] InstallError),
    #[error("component failed to start: {0}")]
    Start(String),
    #[error("the component's process group did not exit")]
    Stop,
    #[error("the daemon is shutting down")]
    ShuttingDown,
}

struct Shared {
    state: ComponentState,
    reason: Option<String>,
    port: Option<u16>,
}

struct Running {
    /// The instant SIGKILL is due at the latest; `None` is the lock's grace.
    stop: oneshot::Sender<Option<Instant>>,
    /// Whether the whole group was seen gone.
    task: JoinHandle<bool>,
}

enum ResidentLock {
    Release(Box<ComponentLock>),
    Ark(Box<ark::Ark>),
    OpenDesign(Box<open_design::OpenDesign>),
}

pub struct ResidentComponent {
    lock: ResidentLock,
    run: Run,
    opts: ResidentOptions,
    shared: Arc<Mutex<Shared>>,
    /// Set by [`ResidentRegistry::shutdown`]: nothing is installed or started any more.
    closing: Arc<AtomicBool>,
    /// Serializes install, start and stop; holds the running process.
    op: tokio::sync::Mutex<Option<Running>>,
}

struct ArcVerifier(SharedVerifier);
impl SignatureVerifier for ArcVerifier {
    #[cfg(debug_assertions)]
    fn verify_adhoc(&self, executable: &Path) -> Result<(), InstallError> {
        self.0.verify_adhoc(executable)
    }
    fn team_id(&self, executable: &Path) -> Result<String, InstallError> {
        self.0.team_id(executable)
    }
    fn check_platform(&self) -> Result<(), InstallError> {
        self.0.check_platform()
    }
    fn verify(&self, executable: &Path, required: &SigningRequirement) -> Result<(), InstallError> {
        self.0.verify(executable, required)
    }
}

impl ResidentComponent {
    /// `None` when the lock has no `run` section: such a component is not ours to start.
    pub fn new(lock: ComponentLock, opts: ResidentOptions) -> Option<Arc<Self>> {
        Self::with_closing(ResidentLock::Release(Box::new(lock)), opts, Arc::default())
    }

    fn with_closing(
        lock: ResidentLock,
        opts: ResidentOptions,
        closing: Arc<AtomicBool>,
    ) -> Option<Arc<Self>> {
        let run = match &lock {
            ResidentLock::Release(lock) => lock.run.clone()?,
            ResidentLock::Ark(ark) => ark.run.clone(),
            ResidentLock::OpenDesign(od) => od.lock.run.clone(),
        };
        if run.form != RunForm::Resident {
            return None;
        }
        let this = Self {
            lock,
            run,
            opts,
            shared: Arc::new(Mutex::new(Shared {
                state: ComponentState::Absent,
                reason: None,
                port: None,
            })),
            closing,
            op: tokio::sync::Mutex::new(None),
        };
        let installed = match &this.lock {
            ResidentLock::Release(lock) => this.version_dir(lock).is_dir(),
            ResidentLock::Ark(ark) => ark.installed(&this.base()),
            ResidentLock::OpenDesign(od) => od.installed(&this.base()),
        };
        if installed {
            this.shared().state = ComponentState::Installed;
        }
        Some(Arc::new(this))
    }

    pub fn release_lock(&self) -> Option<&ComponentLock> {
        match &self.lock {
            ResidentLock::Release(lock) => Some(lock),
            ResidentLock::Ark(_) | ResidentLock::OpenDesign(_) => None,
        }
    }

    fn identity(&self) -> (&str, &str) {
        match &self.lock {
            ResidentLock::Release(lock) => (&lock.id, &lock.version),
            ResidentLock::Ark(ark) => (&ark.id, &ark.version),
            ResidentLock::OpenDesign(od) => (&od.lock.id, &od.lock.version),
        }
    }

    pub fn status(&self) -> ResidentStatus {
        let shared = self.shared();
        ResidentStatus {
            id: self.identity().0.to_owned(),
            version: self.identity().1.to_owned(),
            state: shared.state,
            reason: shared.reason.clone(),
            port: shared.port,
        }
    }

    /// Download (or reuse the verified cache), unpack and verify. Runs to the end even
    /// if the caller stops waiting.
    pub async fn install(self: &Arc<Self>) -> Result<ResidentStatus, ResidentError> {
        let this = self.clone();
        detached(async move { this.install_inner().await }).await
    }

    /// Verify the installation, start the process and wait until it answers ready.
    pub async fn start(self: &Arc<Self>) -> Result<ResidentStatus, ResidentError> {
        let this = self.clone();
        detached(async move { this.start_inner().await }).await
    }

    /// SIGTERM to the process group, SIGKILL to the group once the leader is gone or
    /// after the lock's `stop_grace_ms`. `stopped` only once the group is empty.
    pub async fn stop(self: &Arc<Self>) -> Result<ResidentStatus, ResidentError> {
        self.stop_by(None).await
    }

    async fn stop_by(
        self: &Arc<Self>,
        kill_by: Option<Instant>,
    ) -> Result<ResidentStatus, ResidentError> {
        let this = self.clone();
        detached(async move { this.stop_inner(kill_by).await }).await
    }

    fn external_open_design_group(&self) -> Option<Pid> {
        let ResidentLock::OpenDesign(od) = &self.lock else {
            return None;
        };
        // Our own sidecar also writes the shared pgid file.
        use ComponentState::{Degraded, Ready, Starting, Stopping};
        let state = self.shared().state;
        if matches!(state, Starting | Ready | Degraded | Stopping) {
            return None;
        }
        od.live_group()
    }

    pub fn open_design_running_in_desktop(&self) -> bool {
        self.external_open_design_group().is_some()
    }

    fn check_open(&self) -> Result<(), ResidentError> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(ResidentError::ShuttingDown);
        }
        Ok(())
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn base(&self) -> PathBuf {
        self.opts.root.join(self.identity().0)
    }

    fn version_dir(&self, lock: &ComponentLock) -> PathBuf {
        self.base()
            .join("releases")
            .join(lock.version.trim_start_matches('v'))
    }

    fn transition(&self, to: ComponentState) -> Result<(), ResidentError> {
        let mut shared = self.shared();
        if !Form::Resident.can_transition(shared.state, to) {
            return Err(ResidentError::InvalidState(shared.state));
        }
        shared.state = to;
        shared.reason = None;
        Ok(())
    }

    fn set(&self, state: ComponentState, reason: Option<String>, port: Option<u16>) {
        let mut shared = self.shared();
        shared.state = state;
        shared.reason = reason;
        shared.port = port;
    }

    async fn archive(&self, lock: &ComponentLock) -> Result<crate::VerifiedArchive, DownloadError> {
        download_locked_asset(
            lock,
            &self.opts.platform,
            &self.base().join("cache"),
            &DownloadOptions::default(),
            &CancellationToken::new(),
        )
        .await
    }

    async fn install_inner(&self) -> Result<ResidentStatus, ResidentError> {
        let _op = self.op.lock().await;
        self.check_open()?;
        if self.open_design_running_in_desktop() {
            return Err(ResidentError::OpenDesignRunningInDesktop);
        }
        self.transition(ComponentState::Installing)?;
        let result: Result<(), ResidentError> = async {
            let lock = match &self.lock {
                ResidentLock::Ark(ark) => return ark.install(self.base()).await,
                ResidentLock::OpenDesign(od) => return od.install(self.base(), &self.opts).await,
                ResidentLock::Release(lock) => lock,
            };
            let archive = self.archive(lock).await?;
            let mut options =
                InstallOptions::new(self.base().join("releases"), &self.opts.child_program);
            options.child_args = self.opts.child_args.clone();
            install_locked_asset(
                lock,
                &self.opts.platform,
                &archive,
                &options,
                ArcVerifier(self.opts.verifier.clone()),
                &CancellationToken::new(),
            )
            .await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                self.set(ComponentState::Installed, None, None);
                Ok(self.status())
            }
            Err(e) => {
                self.set(ComponentState::Failed, Some(e.to_string()), None);
                Err(e)
            }
        }
    }

    async fn start_inner(&self) -> Result<ResidentStatus, ResidentError> {
        let mut op = self.op.lock().await;
        // Checked under the operation lock: a shutdown that began while this start was
        // queued refuses it, and one that begins later waits here and then stops it.
        self.check_open()?;
        if let ResidentLock::OpenDesign(od) = &self.lock {
            let status = self.status();
            if status.state == ComponentState::Ready {
                return Ok(status);
            }
            let restored = status.state == ComponentState::Absent
                && od.rediscovered(&self.opts, &self.base()).await;
            if let Some(group) = self.external_open_design_group() {
                if !restored
                    && !Form::Resident.can_transition(status.state, ComponentState::Starting)
                {
                    return Err(ResidentError::OpenDesignRunningInDesktop);
                }
                od.reclaim_orphan(group).await?;
            }
            if restored {
                self.set(ComponentState::Installed, None, None);
            }
        }
        self.transition(ComponentState::Starting)?;
        match self.launch().await {
            Ok((running, port)) => {
                *op = Some(running);
                self.set(ComponentState::Ready, None, Some(port));
                Ok(self.status())
            }
            Err(e) => {
                self.set(ComponentState::Failed, Some(e.to_string()), None);
                Err(e)
            }
        }
    }

    async fn stop_inner(&self, kill_by: Option<Instant>) -> Result<ResidentStatus, ResidentError> {
        let mut op = self.op.lock().await;
        self.transition(ComponentState::Stopping)?;
        let gone = match op.take() {
            Some(running) => {
                let _ = running.stop.send(kill_by);
                running.task.await.unwrap_or(false)
            }
            None => true,
        };
        if !gone {
            let error = ResidentError::Stop;
            self.set(ComponentState::Failed, Some(error.to_string()), None);
            return Err(error);
        }
        self.set(ComponentState::Stopped, None, None);
        Ok(self.status())
    }

    async fn release_binary(&self, lock: &ComponentLock) -> Result<PathBuf, ResidentError> {
        // The installed tree is re-checked against the pinned archive on every start.
        let archive = self.archive(lock).await?;
        let (directory, lock, platform, verifier) = (
            self.version_dir(lock),
            lock.clone(),
            self.opts.platform.clone(),
            self.opts.verifier.clone(),
        );
        let installed = tokio::task::spawn_blocking(move || {
            InstalledVersion::verify_existing(
                &directory,
                &lock,
                &platform,
                &archive,
                &ArcVerifier(verifier),
                VerifyMode::AtRest,
            )
        })
        .await
        .map_err(|e| ResidentError::Start(e.to_string()))??;

        Ok(installed.binary())
    }

    async fn command(&self) -> Result<(tokio::process::Command, Option<u16>), ResidentError> {
        let start = |e: std::io::Error| ResidentError::Start(e.to_string());
        let data = self.base().join("data");
        if !matches!(self.lock, ResidentLock::OpenDesign(_)) {
            crate::storage::private_directory(&data).map_err(start)?;
        }
        let (binary, extra) = match &self.lock {
            ResidentLock::OpenDesign(od) => {
                return Ok((od.command(self.base(), &self.opts).await?, None));
            }
            ResidentLock::Release(lock) => (self.release_binary(lock).await?, Vec::new()),
            ResidentLock::Ark(ark) => ark.launch(&self.base())?,
        };
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(start)?
            .port();
        let data_text = data.to_string_lossy();
        let args = self.run.args.iter().map(|a| {
            a.replace("{port}", &port.to_string())
                .replace("{data_dir}", &data_text)
        });
        let mut command = tokio::process::Command::new(binary);
        command
            .args(args)
            .args(extra)
            .current_dir(&data)
            .env_clear()
            .envs(
                ["PATH", "HOME", "TMPDIR", "LANG"]
                    .into_iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            );
        Ok((command, Some(port)))
    }

    async fn launch(&self) -> Result<(Running, u16), ResidentError> {
        let start = |e: std::io::Error| ResidentError::Start(e.to_string());
        let (mut command, port) = self.command().await?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.base().join("component.log"))
            .map_err(start)?;
        command
            .stdin(Stdio::null())
            .stdout(if port.is_some() {
                log.try_clone().map_err(start)?.into()
            } else {
                Stdio::piped()
            })
            .stderr(log)
            // Its own group, so stop reaches helpers the component spawned.
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(start)?;
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .ok_or_else(|| ResidentError::Start("the spawned process has no pid".into()))?;

        let ready = async {
            let port = match port {
                Some(port) => port,
                None => {
                    open_design::ready_port(
                        &mut child,
                        group,
                        self.identity().1,
                        self.opts.ready_timeout,
                    )
                    .await?
                }
            };
            self.wait_ready(group, port).await?;
            let pgid = match &self.lock {
                ResidentLock::OpenDesign(od) => {
                    Some(od.record_group(group).map_err(|e| e.to_string())?)
                }
                _ => None,
            };
            Ok::<_, String>((port, pgid))
        }
        .await;
        let (port, pgid) = match ready {
            Ok(ready) => ready,
            Err(reason) => {
                stop_group(&mut child, group, Instant::now(), false).await;
                return Err(ResidentError::Start(reason));
            }
        };

        let (stop, stopped) = oneshot::channel::<Option<Instant>>();
        let shared = self.shared.clone();
        let design = pgid.is_some();
        let grace = if design {
            open_design::STOP_GRACE
        } else {
            self.release_lock()
                .and_then(|lock| lock.stop_grace_ms)
                .map_or(DEFAULT_STOP_GRACE, Duration::from_millis)
        };
        let task = tokio::spawn(async move {
            let gone = tokio::select! {
                // The leader ended on its own. Whatever it left in the group goes too.
                () = leader_exit(group) => {
                    let gone = stop_group(&mut child, group, Instant::now(), false).await;
                    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(shared.state, ComponentState::Ready | ComponentState::Degraded) {
                        shared.state = ComponentState::Failed;
                        shared.reason = Some("the process exited".into());
                        shared.port = None;
                    }
                    gone
                }
                // A stop request, or the component itself was dropped.
                kill_by = stopped => {
                    let grace_ends = Instant::now() + grace;
                    let kill_at = kill_by.ok().flatten().map_or(grace_ends, |at| at.min(grace_ends));
                    stop_group(&mut child, group, kill_at, design).await
                }
            };
            if gone && let Some(path) = pgid {
                open_design::clear_group(&path, group);
            }
            gone
        });
        Ok((Running { stop, task }, port))
    }

    async fn wait_ready(&self, group: Pid, port: u16) -> Result<(), String> {
        let ark = matches!(self.lock, ResidentLock::Ark(_));
        let builder = reqwest::Client::builder();
        let builder = if matches!(self.lock, ResidentLock::OpenDesign(_)) {
            builder.redirect(reqwest::redirect::Policy::none())
        } else {
            builder
        };
        let client = builder
            .no_proxy()
            .timeout(Duration::from_secs(if ark { 1 } else { 2 }))
            .build()
            .map_err(|e| e.to_string())?;
        let url = format!("http://127.0.0.1:{port}{}", self.run.ready_http_path);
        let deadline = Instant::now() + self.opts.ready_timeout;
        loop {
            if leader_exited(group) {
                return Err("the process exited before it was ready".into());
            }
            if client.get(&url).send().await.is_ok_and(|r| {
                if ark {
                    r.status() == reqwest::StatusCode::OK
                } else {
                    r.status().is_success()
                }
            }) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("the process did not become ready in time".into());
            }
            tokio::time::sleep(if ark {
                Duration::from_millis(100)
            } else {
                READY_POLL
            })
            .await;
        }
    }
}

/// Whether the group leader has exited, asked without reaping it: an unreaped leader
/// keeps the group id from being reused while signals are still to be sent.
fn leader_exited(group: Pid) -> bool {
    !matches!(
        waitid(
            WaitId::Pid(group),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ),
        Ok(None)
    )
}

async fn leader_exit(group: Pid) {
    while !leader_exited(group) {
        tokio::time::sleep(EXIT_POLL).await;
    }
}

/// Stop the whole process group: SIGTERM, wait for the leader until `kill_at`, SIGKILL
/// the group (helpers that outlived the leader included), reap the leader, then wait
/// until no member is left. Returns whether the group was seen gone.
async fn stop_group(child: &mut Child, group: Pid, kill_at: Instant, leader_only: bool) -> bool {
    if leader_only {
        let _ = rustix::process::kill_process(group, Signal::TERM);
    } else {
        let _ = kill_process_group(group, Signal::TERM);
    }
    while !leader_exited(group) && Instant::now() < kill_at {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Still before the reap, so the id cannot have been reused.
    let _ = kill_process_group(group, Signal::KILL);
    let _ = child.wait().await;
    // From here the id is only probed. Killed helpers are reaped by init.
    wait_group_gone(group, GONE_WAIT).await
}

async fn wait_group_gone(group: Pid, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if matches!(test_kill_process_group(group), Err(e) if e == rustix::io::Errno::SRCH) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Run to completion on its own task: an HTTP caller that goes away must not leave the
/// state machine in `installing` or `starting`.
async fn detached<T: Send + 'static>(
    work: impl Future<Output = Result<T, ResidentError>> + Send + 'static,
) -> Result<T, ResidentError> {
    tokio::spawn(work)
        .await
        .map_err(|e| ResidentError::Start(e.to_string()))?
}

/// Every resident component the kernel manages by lock, by id.
#[derive(Default)]
pub struct ResidentRegistry {
    components: BTreeMap<String, Arc<ResidentComponent>>,
    closing: Arc<AtomicBool>,
}

impl ResidentRegistry {
    /// Locks without a resident `run` section are skipped.
    pub fn new(locks: Vec<ComponentLock>, opts: &ResidentOptions) -> Self {
        let closing = Arc::<AtomicBool>::default();
        Self {
            components: locks
                .into_iter()
                .filter_map(|lock| {
                    ResidentComponent::with_closing(
                        ResidentLock::Release(Box::new(lock)),
                        opts.clone(),
                        closing.clone(),
                    )
                })
                .map(|c| (c.identity().0.to_owned(), c))
                .collect(),
            closing,
        }
    }

    pub fn register_ark(&mut self, opts: &ResidentOptions) -> Result<(), serde_json::Error> {
        if let Some(ark) = ark::Ark::embedded(&opts.platform)? {
            let mut opts = opts.clone();
            opts.ready_timeout = Duration::from_secs(15);
            if let Some(component) = ResidentComponent::with_closing(
                ResidentLock::Ark(Box::new(ark)),
                opts,
                self.closing.clone(),
            ) {
                self.components
                    .insert(component.identity().0.to_owned(), component);
            }
        }
        Ok(())
    }

    pub fn register_open_design(
        &mut self,
        opts: &ResidentOptions,
    ) -> Result<(), serde_json::Error> {
        let od = open_design::OpenDesign::embedded(opts)?;
        if let Some(component) = ResidentComponent::with_closing(
            ResidentLock::OpenDesign(Box::new(od)),
            opts.clone(),
            self.closing.clone(),
        ) {
            self.components
                .insert(component.identity().0.to_owned(), component);
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Arc<ResidentComponent>> {
        self.components.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<ResidentComponent>> {
        self.components.values()
    }

    /// Daemon shutdown: from now on installs and starts are refused, and everything
    /// running is stopped, with SIGKILL due at `kill_by` at the latest. The stops run
    /// to the end on their own tasks even if the caller stops waiting.
    pub async fn shutdown(&self, kill_by: Instant) {
        self.closing.store(true, Ordering::SeqCst);
        let stops: Vec<_> = self
            .components
            .values()
            .cloned()
            .map(|c| tokio::spawn(async move { c.stop_by(Some(kill_by)).await }))
            .collect();
        for stop in stops {
            let _ = stop.await;
        }
    }
}
