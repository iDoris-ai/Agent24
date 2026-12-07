//! Invoke the pinned setup contract without persisting credentials.
//!
//! Each attempt gets a fresh `instances/<id>/components/gen-<random>` directory.
//! Generations are never overwritten: no `--force` or default model selection.
//! oMLX is always managed by iDoris (`setup omlx --managed`): iDoris picks the port,
//! owns the engine key and checks the bound models under `~/.omlx/models`.
//! The caller serializes instance operations.
//!
//! Contract source: iDoris tag v0.6.1, crates/idoris-router/src/{cli,setup_omlx,setup_engine}.rs
//! and docs/interfaces/iDoris-Agent24-边界与接口规范.md (L2). The released
//! binary's `setup --help` prints the same unified usage as `cli.rs`.

use crate::{install::InstalledVersion, upstream::Endpoint};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Daily,
    Deep,
    Embed,
}
impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Deep => "deep",
            Self::Embed => "embed",
        }
    }
}
impl TryFrom<&str> for Role {
    type Error = SetupError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "daily" => Ok(Self::Daily),
            "deep" => Ok(Self::Deep),
            "embed" => Ok(Self::Embed),
            _ => Err(SetupError::InvalidBindings),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupCode {
    EngineNotInstalled,
    PortInUse,
    ModelNotInstalled,
    Unreachable,
    AuthRequired,
    AuthFailed,
    NotOmlx,
    NotOpenaiCompatible,
    InvalidId,
    IdConflict,
    SetupFailed,
    ModelNotFound,
    InvalidEndpoint,
    InvalidRole,
    OutDirNotEmpty,
    ValidationFailed,
    WriteFailed,
    InvalidApiKeyInput,
}
impl SetupCode {
    pub fn code(self) -> &'static str {
        match self {
            Self::EngineNotInstalled => "engine_not_installed",
            Self::PortInUse => "port_in_use",
            Self::ModelNotInstalled => "model_not_installed",
            Self::Unreachable => "unreachable",
            Self::AuthRequired => "auth_required",
            Self::AuthFailed => "auth_failed",
            Self::NotOmlx => "not_omlx",
            Self::NotOpenaiCompatible => "not_openai_compatible",
            Self::InvalidId => "invalid_id",
            Self::IdConflict => "id_conflict",
            Self::SetupFailed => "setup_failed",
            Self::ModelNotFound => "model_not_found",
            Self::InvalidEndpoint => "invalid_endpoint",
            Self::InvalidRole => "invalid_role",
            Self::OutDirNotEmpty => "out_dir_not_empty",
            Self::ValidationFailed => "validation_failed",
            Self::WriteFailed => "write_failed",
            Self::InvalidApiKeyInput => "invalid_api_key_input",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("iDoris setup rejected: {}", .0.code())]
    Rejected(SetupCode),
    #[error("iDoris budget or explicit core reservation is unavailable")]
    BudgetUnavailable,
    #[error("setup requires unique role bindings including daily")]
    InvalidBindings,
    #[error("setup path is outside the managed instance")]
    UnsafePath,
    #[error("setup response does not match the pinned contract")]
    InvalidResponse,
    #[error("setup output exceeds the size limit")]
    OutputTooLarge,
    #[error("setup timed out")]
    TimedOut,
    #[error("setup cancelled")]
    Cancelled,
    #[error("setup process or filesystem I/O failed")]
    Io,
}

/// Only constructed from a hardware report and an explicit core allocation.
#[derive(Clone, Copy, Debug)]
pub struct SetupBudget(u64);
impl SetupBudget {
    pub fn from_report(
        report: Option<&agent24_hw::HardwareReport>,
        core_reserved_bytes: Option<u64>,
    ) -> Result<Self, SetupError> {
        let report = report
            .filter(|report| report.profile.total_mem_bytes > 0)
            .ok_or(SetupError::BudgetUnavailable)?;
        let core = core_reserved_bytes.ok_or(SetupError::BudgetUnavailable)?;
        Ok(Self(report.idoris_budget_bytes(core)))
    }
    pub fn bytes(self) -> u64 {
        self.0
    }
}

#[derive(Debug)]
pub struct SetupOutcome {
    pub components_dir: PathBuf,
    pub bindings: BTreeMap<Role, String>,
    pub auth_required: bool,
    pub omlx: Option<OmlxSetup>,
}

/// The discovery result belongs to iDoris; Agent24 only displays it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OmlxSetup {
    pub endpoint: String,
    pub mode: OmlxMode,
    pub engine: Engine,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OmlxMode {
    Adopt,
    Managed,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Engine {
    pub engine_kind: String,
    pub installed: bool,
    pub executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Generate a loopback OpenAI-compatible card using iDoris's upstream contract.
pub async fn run_setup_upstream(
    installed: &InstalledVersion,
    instance_root: &Path,
    endpoint: &str,
    bindings: &[(Role, String)],
    id: &str,
    cancel: &CancellationToken,
) -> Result<SetupOutcome, SetupError> {
    run_setup_upstream_with_timeout(
        installed,
        instance_root,
        endpoint,
        bindings,
        id,
        cancel,
        Duration::from_secs(30),
    )
    .await
}

async fn run_setup_upstream_with_timeout(
    installed: &InstalledVersion,
    instance_root: &Path,
    endpoint: &str,
    bindings: &[(Role, String)],
    id: &str,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<SetupOutcome, SetupError> {
    use std::process::Stdio;
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(SetupError::Cancelled);
    }
    let mut url =
        url::Url::parse(endpoint).map_err(|_| SetupError::Rejected(SetupCode::InvalidEndpoint))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(SetupError::Rejected(SetupCode::InvalidEndpoint));
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    // Validate the origin after dropping OpenAI API suffixes such as /v1.
    let origin = url.origin().ascii_serialization();
    let origin = if url.host_str() == Some("localhost") {
        origin.replacen("://localhost", "://127.0.0.1", 1)
    } else {
        origin
    };
    Endpoint::parse(&origin).map_err(|_| SetupError::Rejected(SetupCode::InvalidEndpoint))?;
    let expected: BTreeMap<_, _> = bindings.iter().cloned().collect();
    if expected.len() != bindings.len()
        || !expected.contains_key(&Role::Daily)
        || !expected.contains_key(&Role::Deep)
        || bindings
            .iter()
            .any(|(_, model)| model.is_empty() || model.chars().any(char::is_control))
    {
        return Err(SetupError::InvalidBindings);
    }
    let components = components_root(instance_root)?;
    let generation = tempfile::Builder::new()
        .prefix("gen-")
        .tempdir_in(&components)
        .map_err(|_| SetupError::Io)?;
    let out_dir = generation
        .path()
        .canonicalize()
        .map_err(|_| SetupError::Io)?;
    let mut cmd = Command::new(
        installed
            .binary()
            .canonicalize()
            .map_err(|_| SetupError::Io)?,
    );
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(&components)
        .args([
            "setup",
            "upstream",
            "--kind",
            "openai_compat",
            "--endpoint",
            &origin,
            "--out-dir",
        ])
        .arg(&out_dir);
    for (role, model) in &expected {
        cmd.arg("--bind").arg(format!("{}={model}", role.as_str()));
    }
    cmd.args(["--id", id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|_| SetupError::Io)?;
    let process_group = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw);
    let stdout = child.stdout.take().ok_or(SetupError::Io)?;
    let stderr = child.stderr.take().ok_or(SetupError::Io)?;
    let operation = async {
        let wait = async { child.wait().await.map_err(|_| SetupError::Io) };
        let (stdout, _, status) =
            tokio::try_join!(read_bounded(stdout), read_bounded(stderr), wait)?;
        Ok::<_, SetupError>((stdout, status))
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SetupError::Cancelled),
        result = tokio::time::timeout(timeout, operation) => result.unwrap_or(Err(SetupError::TimedOut)),
    };
    // Descendants can close the pipes and outlive even a successful child.
    // Stop them before validating or retaining the generation directory.
    if let Some(pid) = process_group {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    let (stdout, status) = result?;
    let reply: UpstreamReply =
        serde_json::from_slice(&stdout).map_err(|_| SetupError::InvalidResponse)?;
    match reply {
        UpstreamReply::Error { code } if status.code() == Some(1) => {
            let code = serde_json::from_value(serde_json::Value::String(code))
                .unwrap_or(SetupCode::SetupFailed);
            Err(SetupError::Rejected(code))
        }
        UpstreamReply::Ok {
            card_file,
            models,
            bindings,
            id: returned_id,
        } if status.success() => {
            if returned_id != id
                || bindings != expected
                || bindings.values().any(|model| !models.contains(model))
            {
                return Err(SetupError::InvalidResponse);
            }
            let card = out_dir
                .join(card_file)
                .canonicalize()
                .map_err(|_| SetupError::UnsafePath)?;
            if !card.starts_with(&out_dir) || !card.is_file() {
                return Err(SetupError::UnsafePath);
            }
            let _ = generation.keep();
            Ok(SetupOutcome {
                components_dir: out_dir,
                bindings,
                auth_required: false,
                omlx: None,
            })
        }
        _ => Err(SetupError::InvalidResponse),
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum UpstreamReply {
    Ok {
        card_file: PathBuf,
        models: Vec<String>,
        bindings: BTreeMap<Role, String>,
        id: String,
    },
    Error {
        code: String,
    },
}

const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;

/// Generate the cards for an oMLX that iDoris starts and owns. No key is read or passed.
pub async fn run_setup_managed(
    installed: &InstalledVersion,
    instance: &Path,
    bindings: &[(Role, String)],
    budget: Option<SetupBudget>,
    cancel: &CancellationToken,
) -> Result<SetupOutcome, SetupError> {
    run_omlx_setup(
        installed,
        instance,
        bindings,
        budget,
        cancel,
        Duration::from_secs(30),
    )
    .await
}

async fn run_omlx_setup(
    installed: &InstalledVersion,
    instance: &Path,
    bindings: &[(Role, String)],
    budget: Option<SetupBudget>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<SetupOutcome, SetupError> {
    use std::process::Stdio;
    use tokio::process::Command;

    let budget = budget.ok_or(SetupError::BudgetUnavailable)?;
    if cancel.is_cancelled() {
        return Err(SetupError::Cancelled);
    }
    let expected: BTreeMap<_, _> = bindings.iter().cloned().collect();
    if !expected.contains_key(&Role::Daily)
        || expected.len() != bindings.len()
        || bindings
            .iter()
            .any(|(_, model)| model.is_empty() || model.chars().any(char::is_control))
    {
        return Err(SetupError::InvalidBindings);
    }
    let components = components_root(instance)?;
    let generation = tempfile::Builder::new()
        .prefix("gen-")
        .tempdir_in(&components)
        .map_err(|_| SetupError::Io)?;
    let out_dir = generation
        .path()
        .canonicalize()
        .map_err(|_| SetupError::Io)?;
    let mut cmd = Command::new(
        installed
            .binary()
            .canonicalize()
            .map_err(|_| SetupError::Io)?,
    );
    cmd.env_clear()
        .env("IDORIS_ALLOCATED_BUDGET_BYTES", budget.bytes().to_string())
        .current_dir(&components)
        .args(["setup", "omlx"]);
    // iDoris chooses the engine port itself; `--managed-port` is deliberately absent.
    cmd.arg("--out-dir").arg(&out_dir).arg("--managed");
    // iDoris reads the local model directory and discovers the installed engine.
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    cmd.env(
        "PATH",
        std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
    );
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for (role, model) in bindings {
        cmd.arg("--bind").arg(format!("{}={model}", role.as_str()));
    }
    let mut child = cmd.spawn().map_err(|_| SetupError::Io)?;
    let process_group = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw);
    let stdout = child.stdout.take().ok_or(SetupError::Io)?;
    let stderr = child.stderr.take().ok_or(SetupError::Io)?;
    let operation = async {
        let wait = async { child.wait().await.map_err(|_| SetupError::Io) };
        let (stdout, _, status) =
            tokio::try_join!(read_bounded(stdout), read_bounded(stderr), wait)?;
        Ok::<_, SetupError>((stdout, status))
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SetupError::Cancelled),
        result = tokio::time::timeout(timeout, operation) => result.unwrap_or(Err(SetupError::TimedOut)),
    };
    // Descendants can close the pipes and outlive even a successful child.
    // Stop them before validating or retaining the generation directory.
    if let Some(pid) = process_group {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    let (stdout, status) = result?;
    // Raw output and upstream messages never become diagnostics or log text.
    let reply: Reply = serde_json::from_slice(&stdout).map_err(|_| SetupError::InvalidResponse)?;
    match reply {
        Reply::Error { code } if !status.success() => Err(SetupError::Rejected(code)),
        Reply::Ok {
            endpoint,
            auth,
            bindings,
            components_dir,
            next,
            mode,
            engine,
        } if status.success() => {
            // A managed engine is not probed: iDoris reports `auth: "unknown"` and an
            // empty `models`, and has itself checked the bindings against the model folder.
            if bindings != expected
                || auth != "unknown"
                || !matches!(mode, Some(OmlxMode::Managed))
                || next.env.get("IDORIS_COMPONENTS_DIR") != Some(&components_dir)
            {
                return Err(SetupError::InvalidResponse);
            }
            let engine = engine
                .filter(|e| e.engine_kind == "omlx" && e.installed)
                .ok_or(SetupError::InvalidResponse)?;
            Endpoint::parse(&endpoint).map_err(|_| SetupError::InvalidResponse)?;
            let omlx = Some(OmlxSetup {
                endpoint,
                mode: OmlxMode::Managed,
                engine: *engine,
            });
            let returned = Path::new(&components_dir)
                .canonicalize()
                .map_err(|_| SetupError::UnsafePath)?;
            if returned != out_dir
                || returned.parent() != Some(components.as_path())
                || generation
                    .path()
                    .symlink_metadata()
                    .map_err(|_| SetupError::UnsafePath)?
                    .file_type()
                    .is_symlink()
                || components
                    .canonicalize()
                    .map_err(|_| SetupError::UnsafePath)?
                    != components
            {
                return Err(SetupError::UnsafePath);
            }
            for name in ["omlx.yaml", "subscription.yaml"] {
                let path = returned.join(name);
                let meta = path
                    .symlink_metadata()
                    .map_err(|_| SetupError::UnsafePath)?;
                if !meta.is_file()
                    || meta.file_type().is_symlink()
                    || path
                        .canonicalize()
                        .map_err(|_| SetupError::UnsafePath)?
                        .parent()
                        != Some(returned.as_path())
                {
                    return Err(SetupError::UnsafePath);
                }
            }
            let _ = generation.keep();
            Ok(SetupOutcome {
                components_dir: returned,
                bindings,
                auth_required: false,
                omlx,
            })
        }
        _ => Err(SetupError::InvalidResponse),
    }
}

async fn read_bounded(
    reader: impl tokio::io::AsyncRead + Unpin,
) -> Result<Zeroizing<Vec<u8>>, SetupError> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Zeroizing::new(Vec::new());
    reader
        .take(MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| SetupError::Io)?;
    if bytes.len() as u64 > MAX_OUTPUT_BYTES {
        return Err(SetupError::OutputTooLarge);
    }
    Ok(bytes)
}

fn components_root(instance: &Path) -> Result<PathBuf, SetupError> {
    use std::{fs, path::Component};
    if !instance.is_absolute()
        || instance
            .components()
            .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return Err(SetupError::UnsafePath);
    }
    let instances = instance
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "instances"))
        .ok_or(SetupError::UnsafePath)?;
    let root = instances
        .parent()
        .ok_or(SetupError::UnsafePath)?
        .canonicalize()
        .map_err(|_| SetupError::UnsafePath)?;
    let mut current = root;
    for name in [
        std::ffi::OsStr::new("instances"),
        instance.file_name().ok_or(SetupError::UnsafePath)?,
        std::ffi::OsStr::new("components"),
    ] {
        current.push(name);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(SetupError::Io),
        }
        let meta = current
            .symlink_metadata()
            .map_err(|_| SetupError::UnsafePath)?;
        if !meta.is_dir()
            || meta.file_type().is_symlink()
            || current.canonicalize().map_err(|_| SetupError::UnsafePath)? != current
        {
            return Err(SetupError::UnsafePath);
        }
    }
    Ok(current)
}

// Ignore additive fields but require the
// consumed success fields and the frozen status/code discriminants. Error
// messages and unused `next` fields are never retained in public results.
#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Reply {
    Ok {
        endpoint: String,
        auth: String,
        bindings: BTreeMap<Role, String>,
        components_dir: String,
        next: Next,
        #[serde(default)]
        mode: Option<OmlxMode>,
        #[serde(default)]
        engine: Option<Box<Engine>>,
    },
    Error {
        code: SetupCode,
    },
}
#[derive(Deserialize)]
struct Next {
    env: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests;
