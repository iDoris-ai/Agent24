//! Daemon discovery state file (`~/.agent24/daemon.json`).
//!
//! Written by agent24d after the ready line, removed on graceful shutdown.
//! The CLI's attached mode reads it to find a running daemon. Legacy state
//! contains the bearer token; capability-mode state deliberately does not.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The authentication authority advertised by a daemon discovery record.
///
/// This is intentionally an enum rather than a boolean. Adding another mode
/// must be an explicit protocol change, and serde rejects unknown values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// The migration-era, broad daemon bearer stored in `daemon.json`.
    #[default]
    LegacySingleToken,
    /// Discovery contains endpoint metadata only; host authority stays in
    /// the trusted desktop process memory.
    Capabilities,
}

impl AuthMode {
    pub fn is_capabilities(self) -> bool {
        matches!(self, Self::Capabilities)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonState {
    pub port: u16,
    /// Absent in capability mode. `default` keeps old daemon.json files
    /// readable while `skip_serializing_if` prevents a capability record from
    /// accidentally growing an empty bearer field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    pub pid: u32,
    pub version: String,
    /// A daemon incarnation identifier. Older discovery files did not have
    /// this field, so an empty value is accepted only for legacy records.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub generation: String,
    /// Missing means the pre-capability legacy format.
    #[serde(default)]
    pub auth_mode: AuthMode,
    /// Wire protocol this daemon speaks. Absent on discovery files written
    /// before version negotiation; readers treat absence as unknown, which
    /// is incompatible ([`crate::protocol_compatibility`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    /// Path of the enrolment socket (`<data_dir>/enroll.sock`), published by
    /// capability daemons that run the endpoint (CORE-2e). A path, never a
    /// credential; absent for legacy daemons and for older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enroll_endpoint: Option<String>,
    /// A parent owns this daemon over stdio even though it also accepts enrolment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_child: bool,
    /// `"docked"` while the daemon runs only the migration-guard diagnostics
    /// (CORE-5 D6); absent for a normal daemon. Never a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_state: Option<String>,
}

impl DaemonState {
    /// Construct and validate a legacy discovery record.
    pub fn new_legacy(
        port: u16,
        token: impl Into<String>,
        pid: u32,
        version: impl Into<String>,
        generation: impl Into<String>,
    ) -> Result<Self, String> {
        let state = Self {
            port,
            token: token.into(),
            pid,
            version: version.into(),
            generation: generation.into(),
            auth_mode: AuthMode::LegacySingleToken,
            protocol_version: Some(crate::PROTOCOL_VERSION),
            enroll_endpoint: None,
            host_child: false,
            startup_state: None,
        };
        state.validate().map(|()| state)
    }

    /// Construct and validate a capability discovery record. No bearer is
    /// accepted by this constructor, making the safe shape easy to use.
    pub fn new_capabilities(
        port: u16,
        pid: u32,
        version: impl Into<String>,
        generation: impl Into<String>,
    ) -> Result<Self, String> {
        let state = Self {
            port,
            token: String::new(),
            pid,
            version: version.into(),
            generation: generation.into(),
            auth_mode: AuthMode::Capabilities,
            protocol_version: Some(crate::PROTOCOL_VERSION),
            enroll_endpoint: None,
            host_child: false,
            startup_state: None,
        };
        state.validate().map(|()| state)
    }

    /// Advertise the enrolment socket. Only capability records may carry it
    /// ([`Self::validate`] rejects it elsewhere).
    #[must_use]
    pub fn with_enroll_endpoint(mut self, path: impl Into<String>) -> Self {
        self.enroll_endpoint = Some(path.into());
        self
    }

    /// Mark this record as a docked (diagnostics-only) daemon (CORE-5 D6).
    #[must_use]
    pub fn docked(mut self) -> Self {
        self.startup_state = Some("docked".to_owned());
        self
    }

    /// Check the mutually-exclusive credential contract.
    pub fn validate(&self) -> Result<(), String> {
        if self.enroll_endpoint.is_some() && self.auth_mode != AuthMode::Capabilities {
            return Err("enroll_endpoint is valid only in capabilities auth mode".to_owned());
        }
        match self.auth_mode {
            AuthMode::LegacySingleToken => {
                if self.token.is_empty() {
                    return Err(
                        "legacy_single_token auth mode requires a non-empty token".to_owned()
                    );
                }
            }
            AuthMode::Capabilities => {
                if !self.token.is_empty() {
                    return Err("capabilities auth mode must not contain a token".to_owned());
                }
                if self.generation.is_empty() {
                    return Err("capabilities auth mode requires a daemon generation".to_owned());
                }
            }
        }
        Ok(())
    }

    /// Return the bearer usable by a host-authority caller. Capability mode
    /// intentionally has no such value in discovery and fails closed.
    pub fn bearer_token(&self) -> Result<&str, &'static str> {
        self.validate()
            .map_err(|_| "invalid daemon discovery state")?;
        match self.auth_mode {
            AuthMode::LegacySingleToken if self.token.is_empty() => {
                Err("legacy daemon discovery token missing")
            }
            AuthMode::LegacySingleToken => Ok(&self.token),
            AuthMode::Capabilities => Err("host authority unavailable"),
        }
    }
}

pub use crate::data_dir::DATA_DIR_ENV;

/// Compatibility alias for [`crate::data_dir::data_dir`]; `None` when the
/// platform root cannot be resolved (no `HOME`, or no `LOCALAPPDATA` on
/// Windows). The single resolver lives in `data_dir.rs`.
pub fn state_dir() -> Option<PathBuf> {
    crate::data_dir::data_dir().ok()
}

pub fn state_path() -> Option<PathBuf> {
    state_dir().map(|d| d.join("daemon.json"))
}

/// Exclusive advisory lock guarding every write / read-check-delete sequence
/// on daemon.json — without it, an exiting old daemon could race a starting
/// new daemon and delete the newcomer's freshly-written state (TOCTOU).
/// The lock file itself is permanent and content-free.
fn hold_lock(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    use fs2::FileExt;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("daemon.lock"))?;
    lock.lock_exclusive()?;
    Ok(lock) // unlocks on drop
}

pub fn write(state: &DaemonState) -> std::io::Result<()> {
    let Some(dir) = state_dir() else {
        return Err(std::io::Error::other("HOME not set"));
    };
    write_in(&dir, state)
}

/// [`write`] into an explicit directory.
pub fn write_in(dir: &std::path::Path, state: &DaemonState) -> std::io::Result<()> {
    state.validate().map_err(std::io::Error::other)?;
    // Before the lock file and daemon.json. A dedicated directory is created
    // 0700, or tightened if it already exists. Shared roots and an existing
    // wide directory that is not an Agent24 root are refused first.
    crate::data_dir::ensure_owner_only_dir(dir)?;
    let _lock = hold_lock(dir)?;
    let path = dir.join("daemon.json");
    let json = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    // Never a world-readable window: create the temp file 0600 from the start,
    // write, then atomically rename over the destination.
    let tmp = dir.join(format!("daemon.json.tmp.{}", state.pid));
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Lifetime singleton lock for non-ephemeral daemons: acquired (non-blocking)
/// at startup and held until process exit. A second daemon fails fast instead
/// of racing — this closes the concurrent-`daemon start` double-spawn leak
/// (two CLIs both deciding "nothing running" and both spawning).
/// Returns Ok(None) when another daemon already holds the lock.
pub fn try_acquire_singleton() -> std::io::Result<Option<std::fs::File>> {
    let Some(dir) = state_dir() else {
        return Err(std::io::Error::other("HOME not set"));
    };
    try_acquire_singleton_in(&dir)
}

/// `<dir>/daemon.singleton.lock`, the same non-blocking `fs2` lock.
/// `Ok(None)` means it is already held. The file releases the lock on drop.
///
/// This is the first data-directory filesystem operation of a normal
/// (non-ephemeral) daemon start: `serve` opens the store and memory database
/// only after it returns. The dedicated directory is therefore created `0700`,
/// or tightened to `0700`, before the lock file exists. A wide directory that
/// is not an Agent24 root is refused before that lock file is created.
pub fn try_acquire_singleton_in(dir: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    use fs2::FileExt;
    crate::data_dir::ensure_owner_only_dir(dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("daemon.singleton.lock"))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(_) => Ok(None),
    }
}

/// Read the state file. Returns None if absent/unreadable/stale (pid dead).
/// pid liveness is ONLY a stale-file heuristic — never a kill target; daemon
/// termination goes through the authenticated /api/v1/shutdown endpoint.
pub fn read_live() -> Option<DaemonState> {
    let path = state_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let state: DaemonState = serde_json::from_str(&raw).ok()?;
    state.validate().ok()?;
    if pid_alive(state.pid) {
        Some(state)
    } else {
        None
    }
}

/// Remove the state file only if it belongs to `pid`. The read-check-delete
/// sequence runs under the same exclusive lock as `write()` — an exiting old
/// daemon can never delete a newer daemon's freshly-written state.
pub fn remove_if_owner(pid: u32) {
    let Some(dir) = state_dir() else { return };
    remove_if_owner_in(&dir, pid, None);
}

/// [`remove_if_owner`] in an explicit directory. With `generation`, the file
/// must also be of that daemon generation, so a same-pid record of another
/// incarnation is never deleted (CORE-5 D6).
pub fn remove_if_owner_in(dir: &std::path::Path, pid: u32, generation: Option<&str>) {
    let Ok(_lock) = hold_lock(dir) else { return };
    let path = dir.join("daemon.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    if let Ok(state) = serde_json::from_str::<DaemonState>(&raw)
        && state.validate().is_ok()
        && state.pid == pid
        && generation.is_none_or(|g| state.generation == g)
    {
        let _ = std::fs::remove_file(&path);
    }
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0: existence probe without sending anything
        unsafe_free_kill(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true // conservatively assume alive on non-unix (Windows lands later)
    }
}

#[cfg(unix)]
fn unsafe_free_kill(pid: u32) -> bool {
    // std has no direct kill(0); probe via /proc on linux or `ps` fallback.
    if std::path::Path::new(&format!("/proc/{pid}")).exists() {
        return true;
    }
    // macOS has no /proc — use ps (cheap, and only on CLI/daemon boundary paths).
    // I-1: by absolute path. A bare `ps` depends on the caller's PATH, and
    // a PATH without /bin made every live daemon look dead, so the CLI
    // spawned a second one that lost the singleton lock (`daemon_unavailable`).
    let ps = if std::path::Path::new("/bin/ps").exists() {
        "/bin/ps"
    } else {
        "ps"
    };
    std::process::Command::new(ps)
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Locked to the TS parser (`packages/data-dir/src/daemon-state.ts`) by
    /// the shared fixture: same records accepted / refused, same bearer rule.
    #[test]
    fn shared_fixture_agrees_with_the_ts_parser() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../protocol/fixtures/daemon-state/cases.json");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 20);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let raw = match case.get("text") {
                Some(t) => t.as_str().unwrap().to_owned(),
                None => case["json"].to_string(),
            };
            let expect = &case["expect"];
            let parsed = serde_json::from_str::<DaemonState>(&raw)
                .map_err(|e| e.to_string())
                .and_then(|s| s.validate().map(|()| s));
            match expect["outcome"].as_str().unwrap() {
                "legacy" => {
                    let s = parsed.unwrap_or_else(|e| panic!("{name}: {e}"));
                    assert_eq!(
                        s.bearer_token(),
                        Ok(expect["bearer"].as_str().unwrap()),
                        "{name}"
                    );
                }
                "capabilities" => {
                    let s = parsed.unwrap_or_else(|e| panic!("{name}: {e}"));
                    assert!(s.auth_mode.is_capabilities(), "{name}");
                    assert!(s.bearer_token().is_err(), "{name}");
                }
                "rejected" => assert!(parsed.is_err(), "{name} must be refused"),
                other => panic!("{name}: unknown outcome {other}"),
            }
        }
    }

    #[test]
    fn state_dir_is_the_data_dir_alias() {
        if crate::data_dir::tests::run_in_temp_home() {
            return;
        }
        assert_eq!(state_dir(), crate::data_dir::data_dir().ok());
    }

    #[cfg(unix)]
    fn scratch(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("a24-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    /// The singleton lock is the first data-directory file a normal start
    /// creates. The directory must already be 0700, and the parent untouched.
    #[test]
    #[cfg(unix)]
    fn singleton_lock_is_created_only_after_the_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let parent = scratch("lock-new");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = parent.join(".agent24");
        let lock = try_acquire_singleton_in(&data).unwrap().unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        assert!(data.join("daemon.singleton.lock").is_file());
        drop(lock);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn singleton_tightens_an_existing_directory_and_keeps_its_files() {
        use std::os::unix::fs::PermissionsExt;
        let parent = scratch("lock-old");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = parent.join("custom");
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(data.join("agent24.db"), "db").unwrap();
        std::fs::write(data.join("notes.txt"), "stay").unwrap();
        let lock = try_acquire_singleton_in(&data).unwrap().unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("notes.txt")).unwrap(),
            "stay"
        );
        drop(lock);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn singleton_refuses_a_wide_foreign_directory_without_creating_a_lock() {
        use std::os::unix::fs::PermissionsExt;
        let parent = scratch("lock-foreign");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = parent.join("Documents");
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(data.join("notes.txt"), "stay").unwrap();
        let err = try_acquire_singleton_in(&data).unwrap_err();
        assert!(
            err.to_string()
                .contains("choose a dedicated Agent24 directory"),
            "{err}"
        );
        assert_eq!(mode_of(&data), 0o755);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("notes.txt")).unwrap(),
            "stay"
        );
        assert!(!data.join("daemon.singleton.lock").exists());
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn write_in_tightens_an_existing_directory_before_daemon_json() {
        use std::os::unix::fs::PermissionsExt;
        let parent = scratch("write");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = parent.join("custom");
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(data.join("memory.db"), "db").unwrap();
        std::fs::write(data.join("notes.txt"), "stay").unwrap();
        let state = DaemonState::new_capabilities(9, 8, "0.0.0-test", "gen").unwrap();
        write_in(&data, &state).unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("notes.txt")).unwrap(),
            "stay"
        );
        let json = data.join("daemon.json");
        assert_eq!(mode_of(&json), 0o600);
        let raw = std::fs::read_to_string(&json).unwrap();
        assert!(raw.contains("capabilities"));
        assert!(!raw.contains("\"token\""));
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn write_in_refuses_a_wide_foreign_directory_without_writing_daemon_json() {
        use std::os::unix::fs::PermissionsExt;
        let parent = scratch("write-foreign");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = parent.join("project");
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(data.join("main.rs"), "fn main() {}").unwrap();
        let state = DaemonState::new_capabilities(9, 8, "0.0.0-test", "gen").unwrap();
        let err = write_in(&data, &state).unwrap_err();
        assert!(
            err.to_string()
                .contains("choose a dedicated Agent24 directory"),
            "{err}"
        );
        assert_eq!(mode_of(&data), 0o755);
        assert!(!data.join("daemon.json").exists());
        assert!(!data.join("daemon.lock").exists());
        assert_eq!(
            std::fs::read_to_string(data.join("main.rs")).unwrap(),
            "fn main() {}"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn current_pid_is_alive() {
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn bogus_pid_is_dead() {
        // PID_MAX on macOS is 99998; 4194304 is safely out of range on linux defaults too
        assert!(!pid_alive(4_194_303));
    }

    #[test]
    fn old_json_defaults_to_legacy_mode() {
        let state: DaemonState =
            serde_json::from_str(r#"{"port":1234,"token":"old-token","pid":42,"version":"0.3.0"}"#)
                .unwrap();
        assert_eq!(state.auth_mode, AuthMode::LegacySingleToken);
        assert_eq!(state.generation, "");
        assert_eq!(state.protocol_version, None);
        assert_eq!(state.bearer_token(), Ok("old-token"));
    }

    #[test]
    fn capability_state_omits_token_and_requires_generation() {
        let state = DaemonState::new_capabilities(1234, 42, "0.3.0", "gen-1").unwrap();
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["auth_mode"], "capabilities");
        assert_eq!(json["generation"], "gen-1");
        assert_eq!(json["protocol_version"], crate::PROTOCOL_VERSION);
        assert!(json.get("token").is_none());
        assert_eq!(state.bearer_token(), Err("host authority unavailable"));
    }

    #[test]
    fn auth_modes_reject_mutually_incompatible_credentials() {
        let with_token = DaemonState {
            port: 1,
            token: "secret".into(),
            pid: 1,
            version: "v".into(),
            generation: "gen".into(),
            auth_mode: AuthMode::Capabilities,
            protocol_version: Some(crate::PROTOCOL_VERSION),
            enroll_endpoint: None,
            host_child: false,
            startup_state: None,
        };
        assert!(with_token.validate().is_err());
        let without_token = DaemonState {
            port: 1,
            token: String::new(),
            pid: 1,
            version: "v".into(),
            generation: "gen".into(),
            auth_mode: AuthMode::LegacySingleToken,
            protocol_version: None,
            enroll_endpoint: None,
            host_child: false,
            startup_state: None,
        };
        assert!(without_token.validate().is_err());
    }

    #[test]
    fn enroll_endpoint_is_a_capability_only_path_with_no_token() {
        let state = DaemonState::new_capabilities(1, 2, "v", "g")
            .unwrap()
            .with_enroll_endpoint("/d/enroll.sock");
        state.validate().unwrap();
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["enroll_endpoint"], "/d/enroll.sock");
        assert!(json.get("token").is_none());
        let mut legacy = DaemonState::new_legacy(1, "t", 2, "v", "g").unwrap();
        legacy.enroll_endpoint = Some("/d/enroll.sock".to_owned());
        assert!(legacy.validate().is_err());
        // Old files without the field still parse.
        let old: DaemonState =
            serde_json::from_str(r#"{"port":1,"token":"t","pid":2,"version":"v"}"#).unwrap();
        assert_eq!(old.enroll_endpoint, None);
    }
}
