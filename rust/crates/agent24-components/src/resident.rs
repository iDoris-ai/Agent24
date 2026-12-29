//! Generic lifecycle for resident components (R-43): install by lock, start, stop.
//!
//! One [`ResidentComponent`] per lock that carries a `run` section of form `resident`.
//! Everything a component needs is read from its lock: the asset to download and its
//! signing rule, `run`, `content` and `content_dir`, `ui` and `start`. Nothing here
//! knows a component by name.
//! Layout under `<root>/<id>/`: `cache/` (verified archive), `releases/<version>/`
//! (immutable install), `data/` (the component's own files), `component.log`.
//!
//! Restart after a crash and the cleanup of a process a previous kernel left are in
//! [`supervise`]; the launch secret and the contract check at ready in [`secret`]. Not
//! here yet: `degraded` health sampling, bare-binary assets.
//!
//! Stopping is by process group ([`stop_group`]). The kernel's other group-stop code
//! cannot be called from here: `agent24-os-proto`'s `ModuleProcess` only exists for a
//! module generation (callback socket, handshake, revocation), the Hyphae one is private
//! to `agent24-comm`, and iDoris's lives in a crate that depends on this one. The rule
//! they share is kept: the leader is not reaped until every signal has been sent.

mod content;
mod secret;
mod supervise;
mod usage;

#[cfg(test)]
mod lock_tests;

pub use content::{
    ContentCatalog, ContentDownload, ContentError, ContentFailure, ContentItem, ContentItemView,
    ContentStatus,
};
pub use secret::{CONTRACT_MISMATCH, Endpoint, LaunchSecret, SERVICE_MISMATCH};
pub use supervise::{
    RESTART_BACKOFF_FIRST, RESTART_BACKOFF_MAX, RESTART_GAVE_UP, RESTART_MAX_FAILURES,
    RESTART_STABLE_AFTER, RESTARTING, RestartPolicy,
};
pub use usage::{
    CallGuard, CallRefused, EnsureState, Ensured, IDLE_STOP_AFTER, IDLE_STOPPED, LEASE_TTL,
    UiAddress, UsageTiming, lease_id_ok,
};

use crate::{
    ComponentLock, ComponentState, DownloadError, DownloadOptions, Form, SignatureVerifier,
    SigningRequirement, VerifiedLock, VerifyMode, download_verified_asset,
    install::{InstallError, InstallOptions, InstalledVersion, install_verified_asset},
    lock::{
        RUN_ARG_CONTENT_FILES, RUN_ARG_DATA_DIR, RUN_ARG_PORT, Run, RunForm, RunSecret, Start, Ui,
    },
};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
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
pub(crate) const GONE_WAIT: Duration = Duration::from_secs(5);
/// `reason` of a component whose start was refused for lack of content.
pub const NO_CONTENT: &str = "no_content";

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
    /// Where the component's own interface is, while it is ready and its lock
    /// declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiAddress>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResidentError {
    #[error("not possible while the component is {0:?}")]
    InvalidState(ComponentState),
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Install(#[from] InstallError),
    #[error("component failed to start: {0}")]
    Start(String),
    /// The ready answer does not match the lock's `contract`: [`SERVICE_MISMATCH`] or
    /// [`CONTRACT_MISMATCH`]. A restart would not change it.
    #[error("component failed to start: {0}")]
    Contract(&'static str),
    /// The lock's `run.args` take `{content_files}` and no content file is installed.
    #[error("the component has no content to start with")]
    NoContent,
    #[error("the component's process group did not exit")]
    Stop,
    #[error("the daemon is shutting down")]
    ShuttingDown,
}

struct Shared {
    state: ComponentState,
    reason: Option<String>,
    port: Option<u16>,
    /// The secret of the running start; set and cleared together with `port`.
    secret: Option<LaunchSecret>,
    restarts: supervise::Restarts,
}

struct Running {
    /// The instant SIGKILL is due at the latest; `None` is the lock's grace.
    stop: oneshot::Sender<Option<Instant>>,
    /// Whether the whole group was seen gone.
    task: JoinHandle<bool>,
}

pub struct ResidentComponent {
    lock: Arc<VerifiedLock>,
    run: Run,
    /// When the kernel starts it; what the lock declares, `on_demand` otherwise.
    start: Start,
    /// The interface the lock declares, if any.
    ui: Option<Ui>,
    timing: UsageTiming,
    restart: RestartPolicy,
    usage: Mutex<usage::Usage>,
    opts: ResidentOptions,
    shared: Arc<Mutex<Shared>>,
    /// Set by [`ResidentRegistry::shutdown`]: nothing is installed or started any more.
    closing: Arc<AtomicBool>,
    /// The downloadable data files the component declares, if any.
    content: Option<ContentCatalog>,
    downloads: Mutex<content::Downloads>,
    /// Serializes install, start and stop; holds the running process.
    op: tokio::sync::Mutex<Option<Running>>,
}

/// The lifecycle lock held by a test, so it can queue a stop behind it.
#[cfg(feature = "test-support")]
pub struct LifecycleHold<'a> {
    _guard: tokio::sync::MutexGuard<'a, Option<Running>>,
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
    /// Only an embedded lock is accepted: a parsed `ComponentLock` cannot get here.
    pub fn new(lock: VerifiedLock, opts: ResidentOptions) -> Option<Arc<Self>> {
        Self::with_closing(Arc::new(lock), opts, Arc::default())
    }

    fn with_closing(
        lock: Arc<VerifiedLock>,
        opts: ResidentOptions,
        closing: Arc<AtomicBool>,
    ) -> Option<Arc<Self>> {
        let run = lock.run.clone()?;
        if run.form != RunForm::Resident {
            return None;
        }
        let this = Self {
            run,
            start: lock.start,
            ui: lock.ui.clone(),
            content: ContentCatalog::from_lock(&lock),
            lock,
            timing: UsageTiming::default(),
            restart: RestartPolicy::default(),
            usage: Mutex::default(),
            opts,
            shared: Arc::new(Mutex::new(Shared {
                state: ComponentState::Absent,
                reason: None,
                port: None,
                secret: None,
                restarts: supervise::Restarts::default(),
            })),
            closing,
            downloads: Mutex::default(),
            op: tokio::sync::Mutex::new(None),
        };
        if this.installed_on_disk() {
            this.shared().state = ComponentState::Installed;
        }
        this.clean_leftover();
        Some(Arc::new(this))
    }

    /// Hold the lifecycle lock until the result is dropped. Tests only.
    #[cfg(feature = "test-support")]
    pub async fn hold_lifecycle_for_test(&self) -> LifecycleHold<'_> {
        LifecycleHold {
            _guard: self.op.lock().await,
        }
    }

    fn installed_on_disk(&self) -> bool {
        self.version_dir(&self.lock).is_dir()
    }

    /// The embedded lock this component is installed and run by.
    pub fn lock(&self) -> &ComponentLock {
        &self.lock
    }

    fn identity(&self) -> (&str, &str) {
        (&self.lock.id, &self.lock.version)
    }

    /// See [`ResidentRegistry::endpoint`].
    pub fn endpoint(&self) -> Option<Endpoint> {
        let shared = self.shared();
        match (shared.state, shared.port) {
            (ComponentState::Ready | ComponentState::Degraded, Some(port)) => {
                Some(Endpoint::new(port, shared.secret.clone()))
            }
            _ => None,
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
            ui: self.ui_address(shared.state, shared.port),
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

    fn refuse_when_closing(&self) -> Result<(), ResidentError> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(ResidentError::ShuttingDown);
        }
        Ok(())
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop_grace(&self) -> Duration {
        self.lock
            .stop_grace_ms
            .map_or(DEFAULT_STOP_GRACE, Duration::from_millis)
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
        shared.secret = None;
    }

    async fn archive(&self, lock: &VerifiedLock) -> Result<crate::VerifiedArchive, DownloadError> {
        download_verified_asset(
            lock,
            &self.opts.platform,
            &self.base().join("cache"),
            &DownloadOptions::default(),
            &CancellationToken::new(),
        )
        .await
    }

    /// The installer only works in a component directory that is ours with mode 0700.
    /// The directory can be older than the installation: content is downloaded into it
    /// first, and earlier versions created it with the default mode. One that is ours
    /// and that nobody else could write to is closed here; anything else is left for
    /// the installer to refuse.
    fn close_base(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let base = self.base();
            let Ok(metadata) = std::fs::symlink_metadata(&base) else {
                return Ok(());
            };
            let mode = metadata.mode() & 0o7777;
            if metadata.is_dir()
                && metadata.uid() == rustix::process::geteuid().as_raw()
                && mode & 0o022 == 0
                && mode != 0o700
            {
                std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    async fn install_inner(&self) -> Result<ResidentStatus, ResidentError> {
        let _op = self.op.lock().await;
        self.refuse_when_closing()?;
        self.transition(ComponentState::Installing)?;
        let result: Result<(), ResidentError> = async {
            let lock = &self.lock;
            self.close_base().map_err(DownloadError::Io)?;
            let archive = self.archive(lock).await?;
            let mut options =
                InstallOptions::new(self.base().join("releases"), &self.opts.child_program);
            options.child_args = self.opts.child_args.clone();
            install_verified_asset(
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

    /// An explicit start (`start` or `ensure`).
    async fn start_inner(self: &Arc<Self>) -> Result<ResidentStatus, ResidentError> {
        let mut op = self.op.lock().await;
        // Checked under the operation lock: a shutdown that began while this start was
        // queued refuses it, and one that begins later waits here and then stops it.
        self.refuse_when_closing()?;
        self.shared().restarts.explicit_start();
        self.start_locked(&mut op).await
    }

    /// The rest of a start, for a caller that holds the lifecycle lock.
    async fn start_locked(
        self: &Arc<Self>,
        op: &mut Option<Running>,
    ) -> Result<ResidentStatus, ResidentError> {
        self.refuse_when_closing()?;
        let previous = self.shared().state;
        self.transition(ComponentState::Starting)?;
        // Nothing was started: the component stays what it was, with the reason shown.
        if self.run.args.iter().any(|arg| arg == RUN_ARG_CONTENT_FILES)
            && self.installed_content_files().is_empty()
        {
            let error = ResidentError::NoContent;
            self.set(previous, Some(NO_CONTENT.into()), None);
            return Err(error);
        }
        match self.launch().await {
            Ok((running, port, secret)) => {
                *op = Some(running);
                {
                    // One lock: a crash the watcher sees right after must stay pending,
                    // and the port and the secret of this start appear together.
                    let mut shared = self.shared();
                    shared.state = ComponentState::Ready;
                    shared.reason = None;
                    shared.port = Some(port);
                    shared.secret = secret;
                    shared.restarts.ready();
                }
                // The idle time counts from ready, not from the request to start.
                self.touch_usage();
                Ok(self.status())
            }
            Err(e) => {
                let reason = match &e {
                    ResidentError::Contract(code) => (*code).to_owned(),
                    e => e.to_string(),
                };
                self.set(ComponentState::Failed, Some(reason), None);
                Err(e)
            }
        }
    }

    async fn stop_inner(&self, kill_by: Option<Instant>) -> Result<ResidentStatus, ResidentError> {
        let mut op = self.op.lock().await;
        // Crashed with a restart due: the process is already gone, so the stop is to call
        // the restart off (also at shutdown).
        if self.call_off_restart() {
            if let Some(running) = op.take() {
                let _ = running.task.await;
            }
            return Ok(self.status());
        }
        self.transition(ComponentState::Stopping)?;
        self.finish_stop(&mut op, kill_by, None).await
    }

    /// The rest of a stop, for a caller that holds the lifecycle lock and has moved the
    /// state to `stopping`.
    async fn finish_stop(
        &self,
        op: &mut Option<Running>,
        kill_by: Option<Instant>,
        reason: Option<&str>,
    ) -> Result<ResidentStatus, ResidentError> {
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
        self.set(ComponentState::Stopped, reason.map(str::to_owned), None);
        Ok(self.status())
    }

    async fn release_binary(&self, lock: &Arc<VerifiedLock>) -> Result<PathBuf, ResidentError> {
        // The installed tree is re-checked against the pinned archive on every start.
        let archive = self.archive(lock).await?;
        let (directory, lock, platform, verifier) = (
            self.version_dir(lock),
            lock.clone(),
            self.opts.platform.clone(),
            self.opts.verifier.clone(),
        );
        let installed = tokio::task::spawn_blocking(move || {
            InstalledVersion::verify_existing_verified(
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

    async fn launch(
        self: &Arc<Self>,
    ) -> Result<(Running, u16, Option<LaunchSecret>), ResidentError> {
        let start = |e: std::io::Error| ResidentError::Start(e.to_string());
        // A record still here means a stop that did not see the group go.
        if self.has_leftover_record() {
            let this = self.clone();
            let _ = tokio::task::spawn_blocking(move || this.clean_leftover()).await;
        }
        let base = self.base();
        let data = base.join("data");
        crate::storage::private_directory(&data).map_err(start)?;
        let binary = self.release_binary(&self.lock).await?;
        // Content is read at startup: what is on disk now is what the process sees.
        self.downloads().needs_restart = false;
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(start)?
            .port();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.base().join("component.log"))
            .map_err(start)?;
        // A new one for every start; it never leaves this process except on that stdin.
        let secret = match self.run.secret {
            Some(RunSecret::Stdin) => Some(LaunchSecret::generate().map_err(|e| {
                ResidentError::Start(format!("no randomness for the launch secret: {e}"))
            })?),
            None => None,
        };
        let mut command = tokio::process::Command::new(&binary);
        command
            .args(self.launch_args(port, &data))
            .current_dir(&data)
            .env_clear()
            .envs(
                ["PATH", "HOME", "TMPDIR", "LANG"]
                    .into_iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            )
            .stdin(if secret.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(log.try_clone().map_err(start)?)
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
        supervise::write_record(&base, group.as_raw_nonzero().get(), &binary);

        let ready = match (&secret, child.stdin.take()) {
            (Some(secret), Some(stdin)) => hand_over(stdin, secret).await,
            _ => Ok(()),
        };
        let ready = match ready {
            Ok(()) => self.wait_ready(group, port).await,
            Err(e) => Err(e),
        };
        if let Err(error) = ready {
            if stop_group(&mut child, group, Instant::now()).await {
                supervise::remove_record(&base);
            }
            return Err(error);
        }

        let (stop, stopped) = oneshot::channel::<Option<Instant>>();
        let shared = self.shared.clone();
        let grace = self.stop_grace();
        let component = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            tokio::select! {
                // The leader ended on its own. Whatever it left in the group goes too.
                () = leader_exit(group) => {
                    if stop_group(&mut child, group, Instant::now()).await {
                        supervise::remove_record(&base);
                    }
                    let crashed = {
                        let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        let crashed = matches!(
                            shared.state,
                            ComponentState::Ready | ComponentState::Degraded
                        );
                        if crashed {
                            shared.state = ComponentState::Failed;
                            shared.reason = Some(supervise::EXITED.into());
                            shared.port = None;
                            shared.secret = None;
                            shared.restarts.crashed();
                        }
                        crashed
                    };
                    // Not while a stop is under way: then the state is `stopping`.
                    if let Some(component) = component.upgrade().filter(|_| crashed) {
                        tokio::spawn(component.after_crash());
                    }
                    true
                }
                // A stop request, or the component itself was dropped.
                kill_by = stopped => {
                    let grace_ends = Instant::now() + grace;
                    let kill_at = kill_by.ok().flatten().map_or(grace_ends, |at| at.min(grace_ends));
                    let gone = stop_group(&mut child, group, kill_at).await;
                    if gone {
                        supervise::remove_record(&base);
                    }
                    gone
                }
            }
        });
        Ok((Running { stop, task }, port, secret))
    }

    /// `run.args` with the lock's template variables filled in. `{content_files}` is
    /// one argument per installed content file, in the lock's order.
    fn launch_args(&self, port: u16, data: &Path) -> Vec<OsString> {
        let data_text = data.to_string_lossy();
        let mut args = Vec::new();
        for arg in &self.run.args {
            if arg == RUN_ARG_CONTENT_FILES {
                args.extend(
                    self.installed_content_files()
                        .into_iter()
                        .map(PathBuf::into_os_string),
                );
            } else {
                args.push(
                    arg.replace(RUN_ARG_PORT, &port.to_string())
                        .replace(RUN_ARG_DATA_DIR, &data_text)
                        .into(),
                );
            }
        }
        args
    }

    /// Poll `ready_http_path` without credentials until 2xx, then check the answer
    /// against the lock's `contract` (once: a wrong answer does not get better).
    async fn wait_ready(&self, group: Pid, port: u16) -> Result<(), ResidentError> {
        let failed = |reason: &str| ResidentError::Start(reason.to_owned());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| failed(&e.to_string()))?;
        let url = format!("http://127.0.0.1:{port}{}", self.run.ready_http_path);
        let deadline = Instant::now() + self.opts.ready_timeout;
        loop {
            if leader_exited(group) {
                return Err(failed("the process exited before it was ready"));
            }
            if let Ok(response) = client.get(&url).send().await
                && response.status().is_success()
            {
                return secret::check_ready_answer(&self.lock, response)
                    .await
                    .map_err(ResidentError::Contract);
            }
            if Instant::now() >= deadline {
                return Err(failed("the process did not become ready in time"));
            }
            tokio::time::sleep(READY_POLL).await;
        }
    }
}

/// Write the secret line to the process's stdin and close it.
async fn hand_over(
    mut stdin: tokio::process::ChildStdin,
    secret: &LaunchSecret,
) -> Result<(), ResidentError> {
    use tokio::io::AsyncWriteExt;
    let written = async {
        stdin.write_all(secret.stdin_line().as_bytes()).await?;
        stdin.shutdown().await
    }
    .await;
    drop(stdin);
    written.map_err(|e| ResidentError::Start(format!("could not hand over the launch secret: {e}")))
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
async fn stop_group(child: &mut Child, group: Pid, kill_at: Instant) -> bool {
    let _ = kill_process_group(group, Signal::TERM);
    while !leader_exited(group) && Instant::now() < kill_at {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Still before the reap, so the id cannot have been reused.
    let _ = kill_process_group(group, Signal::KILL);
    let _ = child.wait().await;
    // From here the id is only probed. Killed helpers are reaped by init.
    let deadline = Instant::now() + GONE_WAIT;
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
    /// Ids of resident locks that have no asset for this platform.
    unsupported: Vec<String>,
    closing: Arc<AtomicBool>,
    timing: UsageTiming,
}

impl ResidentRegistry {
    /// Locks without a resident `run` section are skipped. Only embedded locks are
    /// accepted: parsing a lock does not make it eligible to run.
    pub fn new(locks: Vec<VerifiedLock>, opts: &ResidentOptions) -> Self {
        let closing = Arc::<AtomicBool>::default();
        let mut components = BTreeMap::new();
        let mut unsupported = Vec::new();
        for lock in locks {
            let has_asset = lock.asset_for(&opts.platform).is_some();
            let id = lock.id.clone();
            let Some(component) =
                ResidentComponent::with_closing(Arc::new(lock), opts.clone(), closing.clone())
            else {
                continue;
            };
            if has_asset {
                components.insert(id, component);
            } else {
                unsupported.push(id);
            }
        }
        Self {
            components,
            unsupported,
            closing,
            timing: UsageTiming::default(),
        }
    }

    /// Ids of the resident locks that cannot run here: no asset for this platform.
    pub fn unsupported(&self) -> impl Iterator<Item = &str> {
        self.unsupported.iter().map(String::as_str)
    }

    pub fn get(&self, id: &str) -> Option<&Arc<ResidentComponent>> {
        self.components.get(id)
    }

    /// For the kernel's own callers of a component (a capability user such as the model
    /// gateway): where it answers now and the secret of its current start. `None` unless
    /// it is ready. Taken again for each use: a restart changes both.
    pub fn endpoint(&self, id: &str) -> Option<Endpoint> {
        self.components.get(id)?.endpoint()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<ResidentComponent>> {
        self.components.values()
    }

    /// Daemon shutdown: from now on installs and starts are refused, and everything
    /// running is stopped, with SIGKILL due at `kill_by` at the latest. The stops run
    /// to the end on their own tasks even if the caller stops waiting.
    pub async fn shutdown(&self, kill_by: Instant) {
        self.closing.store(true, Ordering::SeqCst);
        for component in self.iter() {
            component.cancel_active_content();
        }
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
