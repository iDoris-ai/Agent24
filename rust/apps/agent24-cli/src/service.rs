//! 24/7 unattended operation (M-F): install `agent24d` as a macOS LaunchAgent.
//!
//! Deliberately does NOT implement its own supervisor. launchd already provides
//! everything the "24/7" requirement needs, and does it better than a hand-rolled
//! parent process could:
//! - `RunAtLoad` → starts at login without anyone typing a command;
//! - `KeepAlive{SuccessfulExit:false}` → restarts a CRASH, but honours a clean
//!   `agent24 daemon stop` (exit 0) instead of resurrecting it against the user's
//!   wishes — the distinction a naive "always restart" supervisor gets wrong;
//! - `ThrottleInterval` → a crash loop backs off instead of hammering the CPU;
//! - `StandardOut/ErrorPath` → crash output survives for diagnosis.
//!
//! A supervisor of our own would also die with its own bugs; launchd is started
//! by the OS and cannot.

use std::path::{Path, PathBuf};

/// launchd job label; matches the desktop bundle's appId.
pub const LABEL: &str = "ai.idoris.agent24";

/// Best-effort mirror of desktop service consent, shared with the packaged app.
pub fn write_resident_consent(answer: &str) -> Result<(), String> {
    if keeps_consent(
        std::env::var("AGENT24_SERVICE_KEEP_CONSENT")
            .ok()
            .as_deref(),
    ) {
        return Ok(());
    }
    let data_dir = agent24_protocol::data_dir::data_dir().map_err(|e| e.to_string())?;
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    write_resident_consent_at(&data_dir.join("desktop/resident-consent.json"), answer, &at)
}

/// The desktop app's rollback of a failed install sets this, so the next launch retries.
fn keeps_consent(value: Option<&str>) -> bool {
    value == Some("1")
}

fn write_resident_consent_at(file: &Path, answer: &str, at: &str) -> Result<(), String> {
    let bytes = serde_json::to_vec(&serde_json::json!({"version": 2, "answer": answer, "at": at}))
        .map_err(|e| e.to_string())?;
    write_private_file(file, "resident-consent", &bytes)
}

/// Replace only after the owner-only file is complete. A failed refresh must
/// leave launchd a usable old plist to bootstrap.
fn write_private_file(file: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let dir = file.parent().ok_or("file has no parent")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let temp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&temp)?;
        f.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.sync_all()?;
        std::fs::rename(&temp, file)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(temp);
        return Err(e.to_string());
    }
    Ok(())
}

/// `~/Library/LaunchAgents/ai.idoris.agent24.plist`
pub fn plist_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| plist_path_in(Path::new(&h)))
}

/// Pure form, so the layout is testable without mutating the process env.
pub fn plist_path_in(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

/// Where launchd writes the daemon's stdout/stderr.
pub fn log_dir() -> Option<PathBuf> {
    agent24_protocol::state_file::state_dir().map(|d| d.join("logs"))
}

/// M5 B1 (#1710): the daemon the LaunchAgent runs, a copy of the one given to
/// `install` at `<data_dir>/bin/agent24d`. launchd execs the path in the plist
/// literally, and the daemon runs its modules from its own path
/// (agent24d `server.rs`, the module trampoline): a path inside the app bundle
/// breaks when the app is moved, and changes under a running daemon when it
/// is upgraded. The copy changes only in `install`, between stopping the old
/// daemon and starting the new one. Under the data dir, as the Hyphae binary
/// is, so `AGENT24_DATA_DIR` keeps it apart too.
pub fn daemon_copy_path() -> Option<PathBuf> {
    agent24_protocol::state_file::state_dir().map(|d| daemon_copy_path_in(&d))
}

/// Pure form of [`daemon_copy_path`].
pub fn daemon_copy_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("bin").join("agent24d")
}

/// The daemon's system-authentication helper (agent24d
/// `presence_system_auth.rs`): the daemon starts the file of this name next
/// to its own binary, so the copy the LaunchAgent runs needs its own.
pub const SYSAUTH_HELPER: &str = "agent24-sysauth";

/// Puts the helper that sits beside `exec` beside the daemon copy `copy`, the
/// same way the daemon itself is copied. With no helper beside `exec` (a dev
/// build, another platform) nothing is copied, and a helper left by an
/// earlier install is removed so the new daemon never starts an old one.
pub fn copy_sysauth_helper(exec: &Path, copy: &Path) -> Result<(), String> {
    let dest = copy.with_file_name(SYSAUTH_HELPER);
    let source = exec.with_file_name(SYSAUTH_HELPER);
    if source.is_file() {
        copy_daemon(&source, &dest)
    } else {
        remove_if_there(&dest)
    }
}

/// The command line. A component the daemon runs may call it by name: the daemon puts
/// its own directory first in a component's `PATH` (COMPONENT-SPEC-v1 甲.5, J-16), so
/// the daemon copy needs the CLI beside it, as the packaged app has them side by side.
pub const CLI_BINARY: &str = "agent24";

/// Puts the `agent24` beside `exec` beside the daemon copy `copy`, the way the daemon
/// itself is copied, so each install brings it up to date. Never fails the install: with
/// no CLI beside `exec` (a dev layout) or a copy that fails, a note goes to stderr and
/// the daemon is installed without it. A link already at that path (such as the one
/// the desktop puts at `~/.agent24/bin/agent24`) is left as it is, whatever it points
/// to, and so are the same bytes. Not removed on uninstall, for the same link.
pub fn copy_cli(exec: &Path, copy: &Path) {
    let source = exec.with_file_name(CLI_BINARY);
    let dest = copy.with_file_name(CLI_BINARY);
    if std::fs::symlink_metadata(&dest).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let Ok(bytes) = std::fs::read(&source) else {
        eprintln!(
            "note: no {CLI_BINARY} beside {}; components that call it by name will not find it",
            exec.display()
        );
        return;
    };
    if std::fs::read(&dest).is_ok_and(|current| current == bytes) {
        return;
    }
    if let Err(e) = copy_daemon(&source, &dest) {
        eprintln!("note: {e}; components that call {CLI_BINARY} by name will not find it");
    }
}

/// Puts a copy of `exec` at `dest`, replacing what is there at once: written
/// to a new file next to it, made executable, then renamed over. Bytes only:
/// not `std::fs::copy`, which on macOS carries the source's extended
/// attributes along, a quarantine flag among them. The code signature is in
/// the bytes and comes along. Nothing is left behind when it fails.
pub fn copy_daemon(exec: &Path, dest: &Path) -> Result<(), String> {
    use std::io::Write;
    let bytes = std::fs::read(exec).map_err(|e| format!("reading {}: {e}", exec.display()))?;
    let dir = dest
        .parent()
        .ok_or_else(|| format!("{} has no parent", dest.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // What launchd runs is only the owner's to change: not a link to some
    // other directory, and owner-only (Codex B1 C1).
    let meta =
        std::fs::symlink_metadata(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "{} is not a directory (a link is refused)",
            dir.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("securing {}: {e}", dir.display()))?;
    }
    let temp = dir.join(format!(".agent24d.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o755);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&bytes)?;
        // The mode given at creation is cut by the umask (Codex B1 C5).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        file.sync_all()?;
        std::fs::rename(&temp, dest)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "copying {} to {}: {e}",
            exec.display(),
            dest.display()
        ));
    }
    Ok(())
}

/// Escape text destined for an XML text node. Paths can legitimately contain
/// `&` or `<` (e.g. a folder named "R&D"), which would otherwise produce a plist
/// launchd silently refuses to load.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Seconds launchd waits after SIGTERM before it SIGKILLs the daemon. Its default is 20, which
/// is less than the daemon's stop grace allows (ADR-038 D5: 15s by default, tunable up);
/// derived from the same worst-case bound the daemon and `agent24 daemon stop` use.
const EXIT_TIMEOUT: u64 = agent24_protocol::shutdown_bounds::WAIT_SECS;

/// Render the LaunchAgent plist.
///
/// `ThrottleInterval` is 10s: launchd's own minimum, and enough that a daemon
/// crash-looping on a bad config burns ~0.1 CPU instead of a core.
pub fn render_plist(
    exec: &Path,
    out_log: &Path,
    err_log: &Path,
    env: &[(String, String)],
) -> String {
    let exec = xml_escape(&exec.to_string_lossy());
    let out_log = xml_escape(&out_log.to_string_lossy());
    let err_log = xml_escape(&err_log.to_string_lossy());
    let env_block = if env.is_empty() {
        String::new()
    } else {
        let mut b = String::from("    <key>EnvironmentVariables</key>\n    <dict>\n");
        for (k, v) in env {
            b.push_str(&format!(
                "        <key>{}</key>\n        <string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            ));
        }
        b.push_str("    </dict>\n");
        b
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exec}</string>
        <string>serve</string>
        <string>--port</string>
        <string>0</string>
        <string>--auth-mode</string>
        <string>capabilities</string>
        <string>--enroll-endpoint</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>ExitTimeOut</key>
    <integer>{EXIT_TIMEOUT}</integer>
    <key>ProcessType</key>
    <string>Background</string>
{env_block}    <key>StandardOutPath</key>
    <string>{out_log}</string>
    <key>StandardErrorPath</key>
    <string>{err_log}</string>
</dict>
</plist>
"#
    )
}

/// Config the daemon reads from the environment. launchd gives a LaunchAgent
/// NONE of the login shell's environment, so without capturing these the 24/7
/// daemon silently behaves differently from a manually started one.
pub const PASSTHROUGH_VARS: [&str; 23] = [
    // MAINT-03: the data root (`daemon.json`, `agent24.db`, `logs/`, the tool
    // workspace). Without it a LaunchAgent-started daemon keeps using
    // `~/.agent24` while the CLI that ran `service install` and the desktop app
    // look in the override directory, so neither ever finds the daemon. Caught
    // by `passthrough_list_matches_what_the_daemon_actually_reads`.
    "AGENT24_DATA_DIR",
    // COMPONENT-SPEC-v1 J-18: the archives shipped with the app for the generic
    // resident services. The daemon copy this plist runs has no app beside it.
    "AGENT24_BUNDLED_COMPONENTS",
    // Domain packages shipped under the app's Contents/Resources. The
    // service-mode copy is outside the app, so the lookup beside the
    // executable misses that directory. Absolute path, snapshotted at install.
    "AGENT24_BUNDLED_RESOURCES",
    // Keep exclusive gateway selection after service installation. The data key
    // is never written to a plist; v0.3.1 supports manual startup until separate
    // credential delivery is implemented. Missing key fails closed.
    "DEFAULT_MODEL",
    // VR-1: `EmbeddingClient::from_env` reads this. Unset means bge-m3-mlx-fp16.
    // A LaunchAgent that should pin another local embedding model only sees it
    // if install snapshotted it.
    "A24_EMBED_MODEL",
    "A24_GUARDIAN",
    "A24_GUARDIAN_ALWAYS_REVIEW",
    // `module_notify::start` reads `A24_REMINDER_ALERT`; `off` keeps the daemon
    // from posting notifications and chimes for a manifest-declared event.
    "A24_REMINDER_ALERT",
    // D0-3: decision-model download consent (`GET /api/v1/decide/profile`).
    // Without it a launchd-started daemon always reports effective tier T0.
    "A24_DECIDE_DOWNLOAD_CONSENT",
    // HW-1: clamps the effective memory budget (GiB) for single-machine tier
    // simulation; `hardware.json` is written by the daemon at startup.
    "A24_HW_BUDGET_CAP_GB",
    "A24_APPROVAL_TIMEOUT_SECS",
    "A24_SCHEDULER_TICK_SECS",
    // K1-6a-A4b: the host's switch for module tool decisions and their
    // bound. A service started without them takes no decisions.
    "A24_MODULE_TOOL_GRANTS",
    "A24_MODULE_GRANT_MAX_DAYS",
    // ME-3a. Missing it meant `agent24 os install` wrote to the override
    // directory while the launchd-started daemon kept scanning
    // `~/.agent24/packages` — and the CLI still printed "it takes effect at the
    // next daemon start".
    "A24_OS_PACKAGES",
    // SHUT-1b: the modules' shutdown budgets. A service that should run with
    // raised ones gets them only through here — and only after `agent24 service
    // install` is re-run, since this is a snapshot.
    "A24_MODULE_DRAIN_MS",
    "A24_COMPONENT_STOP_GRACE_MS",
    // Deprecated alias of the above (ADR-038 D5), kept for one release.
    "A24_MODULE_STOP_GRACE_MS",
    // FU-64 §B: the idle-connection-pool age cap. Best-effort only (see the
    // design doc), but still a knob that must reach the daemon.
    "A24_MODULE_IDLE_CONN_MAX_MS",
    // ME4-S3 §4.3: `agent24_os_fd::take_inherited_listener` reads this by
    // its own `ENV_LISTEN_FD` constant. The daemon itself never calls that
    // function — it MINTS this variable per spawn for the CHILD module
    // (`launch.rs`), it does not need it from ITS OWN environment — but
    // `agent24-os-fd` lives under `rust/crates/` and is a (transitive)
    // dependency of the daemon, so this test's source scan finds the read
    // regardless of whether the daemon ever reaches that code path.
    // Harmless to pass through: a launchd-started daemon has no reason to
    // have this set at all.
    "A24_LISTEN_FD",
    // COMM-2a: which Hyphae binary `comm_routes::build` installs and runs
    // (COMM-HYPHAE.md §3). `A24_SPEAKER_BIN` is the deprecated fallback name
    // (D8) — both are read literally in `apps/agent24d/src/comm_routes.rs`.
    "A24_HYPHAE_BIN",
    "A24_SPEAKER_BIN",
    // COMM-HYPHAE.md §6.4: which `PasswordStore` backend `comm_routes::build`
    // constructs (`keyring` default, or `memory` for isolated test/joint-
    // debug environments that must never touch the real OS keychain).
    "A24_COMM_PASSWORD_STORE",
];

/// Snapshot the environment the daemon should run with.
///
/// PATH matters most: launchd's default is only `/usr/bin:/bin:/usr/sbin:/sbin`,
/// so a `shell_exec` tool call for `node`/`git`/`python3` would fail under 24/7
/// while working when started by hand — the worst kind of bug to diagnose.
/// This is a SNAPSHOT taken at install time; re-run install to refresh it.
pub fn capture_env() -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        out.push(("PATH".to_owned(), path.to_string_lossy().into_owned()));
    }
    for key in PASSTHROUGH_VARS {
        if let Some(val) = std::env::var_os(key) {
            out.push((key.to_owned(), val.to_string_lossy().into_owned()));
        }
    }
    out
}

fn launchctl(args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|e| format!("running launchctl {}: {e}", args.join(" ")))
}

fn launchctl_strings(args: &[String]) -> Result<std::process::Output, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    launchctl(&refs)
}

/// `install`'s launchctl calls, in order. `enable gui/<uid>/<label>` first:
/// a label marked disabled refuses `bootstrap`. Then `bootstrap gui/<uid> <plist>`.
pub fn install_launchctl_args(uid: u32, label: &str, plist: &Path) -> [Vec<String>; 2] {
    [
        vec!["enable".to_owned(), format!("gui/{uid}/{label}")],
        vec![
            "bootstrap".to_owned(),
            format!("gui/{uid}"),
            plist.to_string_lossy().into_owned(),
        ],
    ]
}

fn uid() -> u32 {
    // SAFETY-free: getuid via `id -u` avoids a libc dependency for one number.
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(501)
}

/// `launchctl bootout` the job if loaded. Not-loaded is success, not an error.
fn bootout_if_loaded(label: &str) {
    let target = format!("gui/{}/{label}", uid());
    let _ = launchctl(&["bootout", &target]);
}

/// Whether launchd has the job now.
fn loaded() -> bool {
    launchctl(&["print", &format!("gui/{}/{LABEL}", uid())]).is_ok_and(|o| o.status.success())
}

/// How long `install` waits for the daemon it stopped to exit:
/// launchd's own wait before it kills it, and a little more.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(EXIT_TIMEOUT + 5);

/// The pid of the process launchd runs for the job: `launchctl print`'s
/// `pid = N`. None when the job is not loaded, or is loaded with no process
/// (between the runs of one that keeps exiting).
pub fn service_pid() -> Option<u32> {
    job_pid_for_label(LABEL)
}

fn job_pid_for_label(label: &str) -> Option<u32> {
    let out = launchctl(&["print", &format!("gui/{}/{label}", uid())]).ok()?;
    if !out.status.success() {
        return None;
    }
    job_pid(&String::from_utf8_lossy(&out.stdout))
}

/// The job's own `pid = N`, one tab in; a nested block's is not it.
fn job_pid(print: &str) -> Option<u32> {
    print
        .lines()
        .find_map(|l| l.strip_prefix("\tpid = ")?.trim().parse().ok())
}

/// Whether `pid` is a process: `kill(pid, 0)`. EPERM is one that is not ours.
fn process_alive(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process};
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|p| !matches!(test_kill_process(p), Err(rustix::io::Errno::SRCH)))
}

/// Waits for the daemon the service ran, `pid`, to exit, for `budget`.
/// `install` replaces its file only after; `uninstall` removes that file only
/// after. It waits for that process, not for the data dir's lock, which a
/// daemon the desktop runs can hold (Codex B1 R2 C2).
pub fn wait_until_exited(pid: u32, budget: std::time::Duration) -> Result<(), String> {
    let deadline = std::time::Instant::now() + budget;
    while process_alive(pid) {
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "the daemon the service ran (pid {pid}) is still running after {}s; \
                 the service is unloaded and its copy left as it was",
                budget.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

/// `launchctl bootout`, then wait until the process that job was running has
/// exited. No loaded job, or a loaded job with no process, returns at once.
/// Same path for `install` and `uninstall`.
fn unload_and_wait(label: &str) -> Result<(), String> {
    let running = job_pid_for_label(label);
    bootout_if_loaded(label);
    if let Some(pid) = running {
        wait_until_exited(pid, STOP_WAIT)?;
    }
    Ok(())
}

/// The label before the rename to iDoris. Only this handoff reads it: an install
/// or uninstall takes the old job and its plist away. Remove once upgrades from
/// versions up to 0.8.0 are retired.
const LEGACY_LABEL: &str = "ai.auraai.agent24";

fn unload_services(plist: &Path) -> Result<(), String> {
    let legacy = LEGACY_LABEL;
    let old = plist.with_file_name(format!("{legacy}.plist"));
    if old.exists() {
        unload_and_wait(legacy)?;
        remove_if_there(&old)?;
    }
    unload_and_wait(LABEL)
}

/// M5 B1: stops the daemon the service runs, as `agent24 daemon stop` does a
/// legacy one. A SIGTERM to launchd's job, not to a pid: launchd signals only
/// the process it started, so no other one can be hit. The daemon ends
/// cleanly on SIGTERM and exits 0, which `KeepAlive{SuccessfulExit:false}`
/// does not restart. Errs when launchd does not have the job.
pub fn stop_service_daemon() -> Result<(), String> {
    let target = format!("gui/{}/{LABEL}", uid());
    let out = launchctl(&["kill", "SIGTERM", &target])?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "launchctl kill failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// S-04: the logs hold daemon output and a stray secret is one `tracing` line
/// away. The logs directory is owner-only (0700) and each file is 0600 before
/// launchd opens it for `StandardOutPath`. Only the logs directory is chmod'd;
/// its parent (the data directory, or anything above it) is left alone here.
/// The data directory itself is secured in [`install`] before this runs.
fn prepare_log_files(dir: &Path, files: &[&Path]) -> Result<(), String> {
    agent24_protocol::data_dir::ensure_owner_only_log_dir(dir)
        .map_err(|e| format!("securing {}: {e}", dir.display()))?;
    for file in files {
        secure_log_file(file)?;
    }
    Ok(())
}

/// Existing log files are tightened before they are opened. New files are
/// created mode 0600. A symlink is refused so the mode change cannot land on
/// some other path.
fn secure_log_file(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(format!("{} is not a regular log file", path.display()));
                }
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("securing {}: {e}", path.display()))?;
                if meta.len() > 20 * 1024 * 1024 {
                    std::fs::rename(path, path.with_added_extension("1"))
                        .map_err(|e| format!("archiving {}: {e}", path.display()))?;
                } else {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("reading {}: {error}", path.display()));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let file = options
            .open(path)
            .map_err(|e| format!("creating {}: {e}", path.display()))?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("securing {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn log_paths(logs: &Path) -> [PathBuf; 2] {
    [logs.join("agent24d.out.log"), logs.join("agent24d.err.log")]
}

fn service_plist(copy: &Path, logs: &Path, env: &[(String, String)]) -> String {
    let [out, err] = log_paths(logs);
    render_plist(copy, &out, &err, env)
}

fn write_plist(plist: &Path, body: &str) -> Result<(), String> {
    write_private_file(plist, LABEL, body.as_bytes())
        .map_err(|e| format!("writing {}: {e}", plist.display()))
}

fn write_install_files(
    copy: &Path,
    plist: &Path,
    logs: &Path,
    env: &[(String, String)],
) -> Result<(), String> {
    let [out, err] = log_paths(logs);
    prepare_log_files(logs, &[&out, &err])?;
    write_plist(plist, &service_plist(copy, logs, env))
}

/// Only the packaged desktop's resource paths (main.ts, app.whenReady) follow
/// the app on upgrade. Also accept the old iDoris name when explicitly supplied.
/// Everything else, including PATH, belongs to the original install environment.
const APP_RESOURCE_VARS: [&str; 3] = [
    "AGENT24_BUNDLED_COMPONENTS",
    "AGENT24_BUNDLED_RESOURCES",
    "AGENT24_IDORIS_BUNDLE",
];

/// Read one text node emitted by render_plist. Decode ampersands last so
/// literal entity names survive, and reject unknown entities or nested markup.
fn plist_text(input: &mut &str, open: &str, close: &str) -> Option<String> {
    let (raw, rest) = input.strip_prefix(open)?.split_once(close)?;
    let value = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    *input = rest;
    (xml_escape(&value) == raw).then_some(value)
}

/// Recognize our job while allowing older daemon paths, flags and launchd
/// settings. An absent environment is valid only at the template's log section.
fn installed_env(body: &str) -> Option<Vec<(String, String)>> {
    let (header, mut job) = body.split_once("    <key>ProgramArguments</key>\n    <array>\n")?;
    if !header.starts_with("<?xml version=\"1.0\"")
        || !header.ends_with(&format!(
            "<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{LABEL}</string>\n"
        ))
    {
        return None;
    }
    plist_text(&mut job, "        <string>", "</string>\n")?;
    job = job.strip_prefix("        <string>serve</string>\n")?;
    while job.starts_with("        <string>") {
        plist_text(&mut job, "        <string>", "</string>\n")?;
    }
    let mut tail = job.strip_prefix(concat!(
        "    </array>\n    <key>RunAtLoad</key>\n    <true/>\n",
        "    <key>KeepAlive</key>\n    <dict>\n",
        "        <key>SuccessfulExit</key>\n        <false/>\n    </dict>\n",
    ))?;
    for key in ["ThrottleInterval", "ExitTimeOut"] {
        if let Some(rest) = tail.strip_prefix(&format!("    <key>{key}</key>\n")) {
            tail = rest;
            plist_text(&mut tail, "    <integer>", "</integer>\n")?
                .parse::<u64>()
                .ok()?;
        }
    }
    tail = tail.strip_prefix("    <key>ProcessType</key>\n    <string>Background</string>\n")?;
    let mut env = Vec::new();
    if let Some(entries) = tail.strip_prefix("    <key>EnvironmentVariables</key>\n    <dict>\n") {
        tail = entries;
        while tail.starts_with("        <key>") {
            let key = plist_text(&mut tail, "        <key>", "</key>\n")?;
            let value = plist_text(&mut tail, "        <string>", "</string>\n")?;
            env.push((key, value));
        }
        tail = tail.strip_prefix("    </dict>\n")?;
    }
    for key in ["StandardOutPath", "StandardErrorPath"] {
        tail = tail.strip_prefix(&format!("    <key>{key}</key>\n"))?;
        plist_text(&mut tail, "    <string>", "</string>\n")?;
    }
    (tail == "</dict>\n</plist>\n").then_some(env)
}

/// Check the installed snapshot without calling launchctl or changing consent.
pub fn installed_plist_stale(refresh: bool) -> Result<bool, String> {
    let plist = plist_path().ok_or("HOME not set")?;
    let copy = daemon_copy_path().ok_or("HOME not set")?;
    let logs = log_dir().ok_or("HOME not set")?;
    sync_plist(&plist, &copy, &logs, refresh, |key| std::env::var(key).ok())
}

fn sync_plist(
    plist: &Path,
    copy: &Path,
    logs: &Path,
    refresh: bool,
    current: impl Fn(&str) -> Option<String>,
) -> Result<bool, String> {
    let installed =
        std::fs::read(plist).map_err(|e| format!("reading {}: {e}", plist.display()))?;
    let Some(mut env) = std::str::from_utf8(&installed).ok().and_then(installed_env) else {
        if refresh {
            return Err(format!("unrecognized Agent24 plist: {}", plist.display()));
        }
        return Ok(false);
    };
    for key in APP_RESOURCE_VARS {
        let Some(value) = current(key) else { continue };
        if let Some((_, old)) = env.iter_mut().find(|(k, _)| k == key) {
            *old = value;
        } else {
            env.push((key.to_owned(), value));
        }
    }
    let expected = service_plist(copy, logs, &env);
    let stale = installed != expected.as_bytes();
    if stale && refresh {
        write_plist(plist, &expected)?;
        return Ok(false);
    }
    Ok(stale)
}

/// Install (or reinstall) the LaunchAgent and start it, running a copy of
/// `exec` ([`daemon_copy_path`]). Returns the plist, the copy, and the names
/// of the variables captured into it.
pub fn install(exec: &Path) -> Result<(PathBuf, PathBuf, Vec<String>), String> {
    if !exec.exists() {
        return Err(format!(
            "agent24d not found at {} — build it (cargo build --release -p agent24d) \
             or set AGENT24D_BIN",
            exec.display()
        ));
    }
    let plist = plist_path().ok_or("HOME not set")?;
    let logs = log_dir().ok_or("HOME not set")?;
    let copy = daemon_copy_path().ok_or("HOME not set")?;
    let data = agent24_protocol::state_file::state_dir().ok_or("HOME not set")?;
    // Before the daemon copy and the service logs. A new dedicated data
    // directory is 0700 from the start; an existing one is tightened here,
    // not by walking up to HOME or /tmp.
    agent24_protocol::data_dir::ensure_owner_only_dir(&data)
        .map_err(|e| format!("securing {}: {e}", data.display()))?;
    // Reinstall must unload the old job first, or launchd keeps running the
    // previous ProgramArguments and the new plist looks like it did nothing.
    // It also stops the old daemon, and its file is replaced only once it
    // has exited.
    unload_services(&plist)?;
    copy_daemon(exec, &copy)?;
    copy_sysauth_helper(exec, &copy)?;
    copy_cli(exec, &copy);

    let env = capture_env();
    write_install_files(&copy, &plist, &logs, &env)?;

    let steps = install_launchctl_args(uid(), LABEL, &plist);
    // Best-effort. A disabled label refuses bootstrap; enable failing (the job
    // is not loaded yet, or launchctl itself errors) must not hide that.
    let _ = launchctl_strings(&steps[0]);
    let out = launchctl_strings(&steps[1])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "launchctl bootstrap failed: {}",
            if stderr.is_empty() {
                format!("exit {:?}", out.status.code())
            } else {
                stderr
            }
        ));
    }
    Ok((plist, copy, env.into_iter().map(|(k, _)| k).collect()))
}

/// Stop and remove the LaunchAgent. Idempotent.
pub fn uninstall() -> Result<(), String> {
    let plist = plist_path().ok_or("HOME not set")?;
    unload_services(&plist)?;
    remove_if_there(&plist)?;
    let copy = daemon_copy_path().ok_or("HOME not set")?;
    remove_if_there(&copy.with_file_name(SYSAUTH_HELPER))?;
    remove_if_there(&copy)
}

fn remove_if_there(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("removing {}: {e}", path.display())),
    }
}

/// Whether launchd currently knows about the job, and the plist path.
pub fn status() -> (bool, Option<PathBuf>, bool) {
    let plist = plist_path();
    let installed = plist.as_ref().is_some_and(|p| p.exists());
    (installed, plist, loaded())
}

/// The LaunchAgent plist is on disk (`status`'s `installed`). A clean
/// `daemon stop` then a manual `daemon start` would leave that daemon
/// outside launchd (FU-68).
pub fn service_installed() -> bool {
    plist_path().is_some_and(|p| p.is_file())
}

/// Restart command for the operator. Installed: `launchctl kickstart -k`
/// so launchd still owns the process. Not installed: the manual pair.
pub fn restart_command(service_installed: bool) -> &'static str {
    if service_installed {
        "launchctl kickstart -k gui/$(id -u)/ai.idoris.agent24"
    } else {
        "agent24 daemon stop && agent24 daemon start"
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn resident_consent_is_atomic_owner_only_and_uses_desktop_format() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("desktop/resident-consent.json");
        write_resident_consent_at(&file, "declined", "2026-11-19T13:16:06.609Z").unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"version": 2, "answer": "declined", "at": "2026-11-19T13:16:06.609Z"})
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn keep_consent_only_for_the_rollback_marker() {
        assert!(keeps_consent(Some("1")));
        assert!(!keeps_consent(None));
        assert!(!keeps_consent(Some("0")));
    }

    #[test]
    fn plist_has_the_supervision_keys_that_make_it_24_7() {
        let p = render_plist(
            Path::new("/opt/agent24d"),
            Path::new("/logs/out.log"),
            Path::new("/logs/err.log"),
            &[],
        );
        assert!(p.contains("<string>ai.idoris.agent24</string>"));
        assert!(p.contains("<string>/opt/agent24d</string>"));
        // starts at login
        assert!(p.contains("<key>RunAtLoad</key>\n    <true/>"));
        // restarts a crash…
        assert!(p.contains("<key>KeepAlive</key>"));
        // …but NOT a clean stop: SuccessfulExit=false means "only if it failed"
        assert!(p.contains("<key>SuccessfulExit</key>\n        <false/>"));
        // crash loops back off
        assert!(p.contains("<key>ThrottleInterval</key>"));
        // launchd's default ExitTimeOut (20s) would SIGKILL a daemon inside its own 15s
        // stop grace plus drain; the plist carries the derived bound instead.
        assert!(
            p.contains(&format!(
                "<key>ExitTimeOut</key>\n    <integer>{}</integer>",
                agent24_protocol::shutdown_bounds::WAIT_SECS
            )),
            "{p}"
        );
        const { assert!(EXIT_TIMEOUT > 20) };
        // output survives for diagnosis
        assert!(p.contains("/logs/out.log"));
        assert!(p.contains("/logs/err.log"));
    }

    #[test]
    fn plist_runs_the_daemon_in_service_mode_and_nothing_else() {
        // M5 B1 (#1710): a capability daemon with its enrolment endpoint, no
        // token anywhere (daemon.json, the ready line, the log), no legacy flag.
        let p = render_plist(
            Path::new("/a/agent24d"),
            Path::new("/o"),
            Path::new("/e"),
            &[],
        );
        let args = p
            .split("<key>ProgramArguments</key>")
            .nth(1)
            .and_then(|rest| rest.split("</array>").next())
            .unwrap();
        let args: Vec<&str> = args
            .lines()
            .filter_map(|l| l.trim().strip_prefix("<string>")?.strip_suffix("</string>"))
            .collect();
        assert_eq!(
            args,
            [
                "/a/agent24d",
                "serve",
                "--port",
                "0",
                "--auth-mode",
                "capabilities",
                "--enroll-endpoint"
            ]
        );
    }

    #[test]
    fn the_copy_lives_in_the_data_dir() {
        assert_eq!(
            daemon_copy_path_in(Path::new("/d")),
            Path::new("/d/bin/agent24d")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_sysauth_helper_follows_the_daemon_copy_and_a_missing_one_is_not_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-sysauth-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).unwrap();
        let exec = root.join("app/agent24d");
        std::fs::write(&exec, b"daemon").unwrap();
        let copy = root.join("data/bin/agent24d");
        let helper = root.join("data/bin").join(SYSAUTH_HELPER);

        // No helper beside the source: the daemon is installed as before.
        copy_daemon(&exec, &copy).unwrap();
        copy_sysauth_helper(&exec, &copy).unwrap();
        assert!(!helper.exists());

        // A helper beside the source lands beside the copy, executable.
        std::fs::write(root.join("app").join(SYSAUTH_HELPER), b"helper v2").unwrap();
        copy_sysauth_helper(&exec, &copy).unwrap();
        assert_eq!(std::fs::read(&helper).unwrap(), b"helper v2");
        assert_eq!(
            std::fs::metadata(&helper).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"daemon");

        // Reinstalled from a source without one: the old helper goes.
        std::fs::remove_file(root.join("app").join(SYSAUTH_HELPER)).unwrap();
        copy_sysauth_helper(&exec, &copy).unwrap();
        assert!(!helper.exists());
        assert_eq!(std::fs::read(&copy).unwrap(), b"daemon");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// J-16: the CLI beside the source lands beside the daemon copy, executable, and is
    /// brought up to date by the next install; the same bytes behind a link stay a link;
    /// no CLI beside the source is not an error.
    #[cfg(unix)]
    #[test]
    fn the_cli_follows_the_daemon_copy_and_a_missing_one_is_not_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-cli-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).unwrap();
        let exec = root.join("app/agent24d");
        std::fs::write(&exec, b"daemon").unwrap();
        let copy = root.join("data/bin/agent24d");
        let cli = root.join("data/bin").join(CLI_BINARY);

        // No CLI beside the source: the daemon is installed as before.
        copy_daemon(&exec, &copy).unwrap();
        copy_cli(&exec, &copy);
        assert!(!cli.exists());
        assert_eq!(std::fs::read(&copy).unwrap(), b"daemon");

        std::fs::write(root.join("app").join(CLI_BINARY), b"cli v1").unwrap();
        copy_cli(&exec, &copy);
        assert_eq!(std::fs::read(&cli).unwrap(), b"cli v1");
        assert_eq!(
            std::fs::metadata(&cli).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // An upgrade replaces it.
        std::fs::write(root.join("app").join(CLI_BINARY), b"cli v2").unwrap();
        copy_cli(&exec, &copy);
        assert_eq!(std::fs::read(&cli).unwrap(), b"cli v2");

        // A link (the desktop's CLI link) is left a link, even to other bytes.
        std::fs::remove_file(&cli).unwrap();
        std::fs::write(root.join("elsewhere"), b"desktop cli").unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), &cli).unwrap();
        copy_cli(&exec, &copy);
        assert_eq!(std::fs::read(&cli).unwrap(), b"desktop cli");
        assert!(
            std::fs::symlink_metadata(&cli)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn copies_the_daemon_executable_and_replaces_an_old_copy_whole() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let exec = root.join("agent24d");
        std::fs::write(&exec, b"new daemon").unwrap();
        let dest = root.join("data/bin/agent24d");

        copy_daemon(&exec, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new daemon");
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o755
        );

        // An old copy, and a temp file left by an install that died: replaced,
        // and nothing else stays in the directory.
        std::fs::write(&dest, b"old daemon, longer than the new one").unwrap();
        std::fs::write(
            dest.with_file_name(format!(".agent24d.{}.tmp", std::process::id())),
            b"x",
        )
        .unwrap();
        copy_daemon(&exec, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new daemon");
        let left: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["agent24d"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn the_copys_directory_is_the_owners_alone_and_not_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-copy-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        let exec = root.join("agent24d");
        std::fs::write(&exec, b"daemon").unwrap();
        copy_daemon(&exec, &root.join("data/bin/agent24d")).unwrap();
        assert_eq!(
            std::fs::metadata(root.join("data/bin"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        std::os::unix::fs::symlink(root.join("elsewhere"), root.join("linked")).unwrap();
        let err = copy_daemon(&exec, &root.join("linked/agent24d")).unwrap_err();
        assert!(err.contains("a link is refused"), "{err}");
        assert!(!root.join("elsewhere/agent24d").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_jobs_pid_is_its_own_line_not_a_nested_one() {
        let print = "gui/501/ai.idoris.agent24 = {\n\tactive count = 1\n\tstate = running\n\
                     \tendpoints = {\n\t\tpid = 9\n\t}\n\tpid = 4242\n}\n";
        assert_eq!(job_pid(print), Some(4242));
        let between_runs = "gui/501/ai.idoris.agent24 = {\n\tstate = not running\n\
                            \tendpoints = {\n\t\tpid = 9\n\t}\n}\n";
        assert_eq!(job_pid(between_runs), None);
    }

    #[test]
    fn waits_for_the_services_daemon_to_exit_and_says_when_it_does_not() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.6")
            .spawn()
            .unwrap();
        let pid = child.id();
        let err = wait_until_exited(pid, std::time::Duration::from_millis(200)).unwrap_err();
        assert!(
            err.contains("still running") && err.contains("unloaded"),
            "{err}"
        );
        // Reaped once it exits, or it lingers as a zombie kill(0) still finds.
        let reaper = std::thread::spawn(move || child.wait().unwrap());
        wait_until_exited(pid, std::time::Duration::from_secs(5)).unwrap();
        reaper.join().unwrap();
    }

    #[test]
    fn a_daemon_that_is_not_there_is_not_copied_and_leaves_nothing() {
        let root = std::env::temp_dir().join(format!("a24-copy-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dest = root.join("bin/agent24d");
        assert!(copy_daemon(&root.join("nowhere"), &dest).is_err());
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_copy_does_not_carry_the_sources_extended_attributes() {
        // A quarantine flag on the app's daemon must not follow it to the copy
        // launchd runs (std::fs::copy would carry it along).
        let root = std::env::temp_dir().join(format!("a24-copy-xattr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let exec = root.join("agent24d");
        std::fs::write(&exec, b"daemon").unwrap();
        let set = std::process::Command::new("xattr")
            .args(["-w", "com.apple.quarantine", "0081;00000000;Test;"])
            .arg(&exec)
            .status()
            .unwrap();
        assert!(set.success(), "control: the source carries the attribute");
        let dest = root.join("bin/agent24d");
        copy_daemon(&exec, &dest).unwrap();
        let listed = std::process::Command::new("xattr")
            .arg(&dest)
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&listed.stdout).contains("com.apple.quarantine"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn new_log_dir_is_0700_and_its_parent_is_not_chmodded() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-logs-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let logs = root.join("logs");
        let (out, err) = (logs.join("o.log"), logs.join("e.log"));
        prepare_log_files(&logs, &[&out, &err]).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&logs), 0o700);
        assert_eq!(mode(&root), 0o755);
        assert_eq!(mode(&out), 0o600);
        assert_eq!(mode(&err), 0o600);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_log_root_is_not_chmodded() {
        use std::os::unix::fs::PermissionsExt;
        let real = std::fs::canonicalize("/tmp").unwrap();
        let before = std::fs::symlink_metadata(&real)
            .unwrap()
            .permissions()
            .mode();
        assert!(prepare_log_files(&real, &[]).is_err());
        let after = std::fs::symlink_metadata(&real)
            .unwrap()
            .permissions()
            .mode();
        if after != before {
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(before)).unwrap();
        }
        assert_eq!(after, before);
    }

    #[cfg(unix)]
    #[test]
    fn log_dir_is_0700_and_log_files_0600_even_when_they_pre_exist() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (out, err) = (logs.join("o.log"), logs.join("e.log"));
        std::fs::write(&out, "old").unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(logs.join("extra.txt"), "keep").unwrap();
        prepare_log_files(&logs, &[&out, &err]).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&logs), 0o700);
        assert_eq!(mode(&out), 0o600);
        assert_eq!(mode(&err), 0o600);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "old");
        assert_eq!(
            std::fs::read_to_string(logs.join("extra.txt")).unwrap(),
            "keep"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn service_log_archive_moves_a_sparse_log_past_20_mib_to_dot_1() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let logs = root.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let out = logs.join("agent24d.out.log");
        let mut file = std::fs::File::create(&out).unwrap();
        file.write_all(b"kept").unwrap();
        file.set_len(20 * 1024 * 1024 + 1).unwrap();
        drop(file);
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = logs.join("agent24d.err.log");
        prepare_log_files(&logs, &[&out, &err]).unwrap();
        let archived = logs.join("agent24d.out.log.1");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            std::fs::metadata(&archived).unwrap().len(),
            20 * 1024 * 1024 + 1
        );
        let mut prefix = [0; 4];
        std::fs::File::open(&archived)
            .unwrap()
            .read_exact(&mut prefix)
            .unwrap();
        assert_eq!(&prefix, b"kept");
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 0);
        assert_eq!(mode(&archived), 0o600);
        assert_eq!(mode(&out), 0o600);
        assert_eq!(mode(&err), 0o600);
        assert_eq!(mode(&logs), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn reinstall_over_an_old_plist_moves_it_to_service_mode_and_tightens_the_logs() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a24-reinstall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("logs");
        let plist = root.join("LaunchAgents/ai.idoris.agent24.plist");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        let [out, err] = log_paths(&logs);
        // An install from before service mode: legacy flags, loose permissions.
        let old = render_plist(Path::new("/old/agent24d"), &out, &err, &[]).replace(
            "        <string>--auth-mode</string>\n        <string>capabilities</string>\n        <string>--enroll-endpoint</string>\n",
            "        <string>--ready-omit-token</string>\n",
        );
        std::fs::write(&plist, &old).unwrap();
        std::fs::set_permissions(&plist, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&out, "x").unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let service_mode = |p: &Path| {
            std::fs::read_to_string(p)
                .unwrap()
                .contains("<string>--enroll-endpoint</string>")
        };
        assert!(
            !service_mode(&plist),
            "control: the old plist is not in service mode"
        );

        write_install_files(Path::new("/new/agent24d"), &plist, &logs, &[]).unwrap();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert!(service_mode(&plist));
        assert!(
            !std::fs::read_to_string(&plist)
                .unwrap()
                .contains("--ready-omit-token")
        );
        assert!(
            std::fs::read_to_string(&plist)
                .unwrap()
                .contains("/new/agent24d")
        );
        assert_eq!(mode(&plist), 0o600);
        assert_eq!(mode(&logs), 0o700);
        assert_eq!(mode(&out), 0o600);
        assert_eq!(mode(&err), 0o600);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sync_with_env(
        plist: &Path,
        current: &[(&str, &str)],
        refresh: bool,
    ) -> Result<bool, String> {
        let copy = Path::new("/daemon");
        let logs = Path::new("/logs");
        sync_plist(plist, copy, logs, refresh, |key| {
            current
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn plist_refresh_adds_resources_and_preserves_the_install_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let plist = plist_path_in(home.path());
        let copy = Path::new("/daemon");
        let logs = Path::new("/logs");
        let mut env = vec![
            ("PATH".into(), "/opt/R&D <beta>/bin:/usr/bin".into()),
            ("OMLX_API_KEY".into(), "dummy&<>'\"&lt;".into()),
        ];
        let old = service_plist(copy, logs, &env);
        write_plist(&plist, &old).unwrap();
        let resources = "AGENT24_BUNDLED_RESOURCES";
        let path = "/App/R&D <Resources>";
        let finder = [("PATH", "/usr/bin"), (resources, path)];
        assert!(sync_with_env(&plist, &finder, false).unwrap());
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), old);
        assert!(!sync_with_env(&plist, &finder, true).unwrap());
        env.push((resources.into(), path.into()));
        assert_eq!(
            std::fs::read_to_string(&plist).unwrap(),
            service_plist(copy, logs, &env)
        );
        assert!(!sync_with_env(&plist, &finder, false).unwrap());
    }

    #[test]
    fn plist_refresh_updates_only_supplied_app_paths() {
        let home = tempfile::tempdir().unwrap();
        let plist = plist_path_in(home.path());
        let components = "AGENT24_BUNDLED_COMPONENTS";
        let legacy = "AGENT24_IDORIS_BUNDLE";
        let mut env = [
            (components.into(), "/old/components".into()),
            (legacy.into(), "/old/idoris".into()),
        ];
        let render =
            |env: &[(String, String)]| service_plist(Path::new("/daemon"), Path::new("/logs"), env);
        write_plist(&plist, &render(&env)).unwrap();
        for (i, (key, path)) in [(components, "/components"), (legacy, "/idoris")]
            .into_iter()
            .enumerate()
        {
            let current = [(key, path)];
            assert!(sync_with_env(&plist, &current, false).unwrap());
            sync_with_env(&plist, &current, true).unwrap();
            env[i].1 = path.into();
            assert_eq!(std::fs::read_to_string(&plist).unwrap(), render(&env));
        }
    }

    #[test]
    fn plist_refresh_still_updates_program_and_flags_without_an_env_block() {
        let home = tempfile::tempdir().unwrap();
        let plist = plist_path_in(home.path());
        let fresh = service_plist(Path::new("/daemon"), Path::new("/logs"), &[]);
        for old in [
            fresh.replace("/daemon", "/old/daemon"),
            fresh.replace("--enroll-endpoint", "--ready-omit-token"),
            fresh.replace("<integer>10</integer>", "<integer>20</integer>"),
        ] {
            write_plist(&plist, &old).unwrap();
            assert!(sync_with_env(&plist, &[], false).unwrap());
            sync_with_env(&plist, &[], true).unwrap();
            assert_eq!(std::fs::read_to_string(&plist).unwrap(), fresh);
        }
    }

    #[test]
    fn plist_ignores_shell_changes_and_absent_resource_vars() {
        let home = tempfile::tempdir().unwrap();
        let plist = plist_path_in(home.path());
        let resources = "AGENT24_BUNDLED_RESOURCES";
        let env = [
            ("PATH".into(), "/opt/bin:/usr/bin".into()),
            (resources.into(), "/App/Resources".into()),
        ];
        let old = service_plist(Path::new("/daemon"), Path::new("/logs"), &env);
        write_plist(&plist, &old).unwrap();
        let finder = [("PATH", "/usr/bin"), (resources, "/App/Resources")];
        assert!(!sync_with_env(&plist, &finder, false).unwrap());
        assert!(!sync_with_env(&plist, &[], false).unwrap());
        assert!(!sync_with_env(&plist, &[], true).unwrap());
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), old);
    }

    #[test]
    fn plist_check_skips_unrecognized_files_and_refresh_refuses_them() {
        let home = tempfile::tempdir().unwrap();
        let plist = plist_path_in(home.path());
        let env = [("PATH".into(), "/opt/bin".into())];
        let valid = service_plist(Path::new("/daemon"), Path::new("/logs"), &env);
        for old in [
            "not a plist".into(),
            valid.replace(LABEL, "other.job"),
            valid.replace("<integer>10</integer>", "<integer>10"),
            valid.replace("<string>/opt/bin</string>", "<true/>"),
            valid.replace("/opt/bin", "&unknown;"),
        ] {
            write_plist(&plist, &old).unwrap();
            assert!(!sync_with_env(&plist, &[], false).unwrap());
            assert!(sync_with_env(&plist, &[], true).is_err());
            assert_eq!(std::fs::read_to_string(&plist).unwrap(), old);
        }
    }

    #[test]
    fn daemon_is_launched_with_a_dynamic_port() {
        // The port must stay dynamic: the daemon publishes it via the state
        // file, and a hard-coded port would collide with a manually started one.
        let p = render_plist(Path::new("/a"), Path::new("/o"), Path::new("/e"), &[]);
        assert!(p.contains("<string>serve</string>"));
        assert!(p.contains("<string>--port</string>"));
        assert!(p.contains("<string>0</string>"));
    }

    #[test]
    fn paths_with_xml_metacharacters_do_not_corrupt_the_plist() {
        // A folder literally named "R&D <beta>" is legal on macOS and would
        // otherwise produce a plist launchd silently refuses to load.
        let p = render_plist(
            Path::new("/Users/x/R&D <beta>/agent24d"),
            Path::new("/o"),
            Path::new("/e"),
            &[],
        );
        assert!(p.contains("/Users/x/R&amp;D &lt;beta&gt;/agent24d"));
        assert!(!p.contains("R&D <beta>"));
    }

    #[test]
    fn captured_env_lands_in_the_plist_but_model_upstream_secrets_do_not() {
        // launchd's default PATH is only /usr/bin:/bin:/usr/sbin:/sbin, so
        // without this a shell_exec for `node` works by hand and fails at 3am.
        let env = vec![
            ("PATH".to_owned(), "/opt/homebrew/bin:/usr/bin".to_owned()),
            (
                "AGENT24_BUNDLED_RESOURCES".to_owned(),
                "/App/Resources".to_owned(),
            ),
        ];
        let p = render_plist(Path::new("/a"), Path::new("/o"), Path::new("/e"), &env);
        assert!(p.contains("<key>EnvironmentVariables</key>"));
        assert!(p.contains("<key>PATH</key>"));
        assert!(p.contains("<string>/opt/homebrew/bin:/usr/bin</string>"));
        assert!(p.contains("<key>AGENT24_BUNDLED_RESOURCES</key>"));
        assert!(p.contains("<string>/App/Resources</string>"));
        assert!(PASSTHROUGH_VARS.contains(&"AGENT24_BUNDLED_RESOURCES"));
        for upstream in ["IDORIS_URL", "OMLX_URL", "OMLX_API_KEY"] {
            assert!(!PASSTHROUGH_VARS.contains(&upstream));
            assert!(!capture_env().iter().any(|(key, _)| key == upstream));
        }
    }

    #[test]
    fn no_env_block_when_nothing_captured() {
        let p = render_plist(Path::new("/a"), Path::new("/o"), Path::new("/e"), &[]);
        assert!(!p.contains("EnvironmentVariables"));
    }

    #[test]
    fn env_values_are_xml_escaped_too() {
        let env = vec![(
            "A24_GUARDIAN_ALWAYS_REVIEW".to_owned(),
            "exec&<fs".to_owned(),
        )];
        let p = render_plist(Path::new("/a"), Path::new("/o"), Path::new("/e"), &env);
        assert!(p.contains("exec&amp;&lt;fs"));
        assert!(!p.contains("exec&<fs"));
    }

    #[test]
    fn service_snapshot_never_persists_idoris_data_key() {
        assert!(!PASSTHROUGH_VARS.contains(&"IDORIS_API_KEY"));
        assert!(capture_env().iter().all(|(key, _)| key != "IDORIS_API_KEY"));
    }

    /// Every environment variable the daemon side READS must be in
    /// `PASSTHROUGH_VARS`, because launchd hands a LaunchAgent none of the login
    /// shell's environment.
    ///
    /// This scans the SOURCE rather than listing the names a second time. The list
    /// it replaced was a hand-copy of the constant, so it could only fail if a
    /// name were deleted from the constant — it could never notice one that was
    /// never added, and that is exactly how this list drifted: the daemon read
    /// `A24_OS_PACKAGES` while the old test stayed green.
    ///
    /// It resolves `env::var(SOME_CONST)` as well as a string literal. That is not
    /// speculative generality: the first version only understood literals, and the
    /// very next commit turned one read into a `const` reference — the positive
    /// control below fired within the hour. A scanner that only sees one spelling
    /// of the thing it looks for goes quiet exactly when the code is refactored.
    #[test]
    fn passthrough_list_matches_what_the_daemon_actually_reads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut sources: Vec<String> = Vec::new();
        for dir in ["apps/agent24d/src", "crates"] {
            walk_rs(&root.join(dir), &mut |path| {
                if let Ok(text) = std::fs::read_to_string(path) {
                    sources.push(text);
                }
            });
        }
        // Positive control #1: an empty corpus makes every assertion below vacuous,
        // and a renamed directory is how that happens with no other symptom.
        assert!(
            sources.len() > 10,
            "scanned only {} files — the paths are wrong",
            sources.len()
        );

        // `const NAME: &str = "VALUE";` — so an env read spelled as a constant can
        // be resolved back to the variable it names.
        let mut consts: Vec<(String, String)> = Vec::new();
        for text in &sources {
            let mut rest = text.as_str();
            while let Some(i) = rest.find("const ") {
                rest = &rest[i + "const ".len()..];
                let Some((decl, after)) = rest.split_once('=') else {
                    break;
                };
                if !decl.contains("&str") {
                    continue;
                }
                let Some(name) = decl.split(':').next().map(str::trim) else {
                    continue;
                };
                let after = after.trim_start();
                if let Some(lit) = after.strip_prefix('"').and_then(|r| r.split('"').next()) {
                    consts.push((name.to_owned(), lit.to_owned()));
                }
            }
        }

        let mut found: Vec<String> = Vec::new();
        for text in &sources {
            for pat in ["env::var(", "env::var_os("] {
                let mut rest = text.as_str();
                while let Some(i) = rest.find(pat) {
                    rest = &rest[i + pat.len()..];
                    let Some(end) = rest.find(')') else { break };
                    let arg = rest[..end].trim();
                    let name = match arg.strip_prefix('"').and_then(|r| r.split('"').next()) {
                        Some(lit) => Some(lit.to_owned()),
                        // A constant: resolve it, or fail loudly. Silently ignoring
                        // an unresolvable read is how this test would go quiet the
                        // next time the spelling changes again.
                        None => {
                            let ident = arg.rsplit("::").next().unwrap_or(arg);
                            let hit = consts
                                .iter()
                                .find(|(n, _)| n == ident)
                                .map(|(_, v)| v.clone());
                            assert!(
                                hit.is_some()
                                    || !ident.chars().all(|c| c.is_ascii_uppercase()
                                        || c.is_ascii_digit()
                                        || c == '_'),
                                "an env read spelled `{arg}` could not be resolved to a name; \
                                 this test cannot see what it forwards"
                            );
                            hit
                        }
                    };
                    // Two names are handled elsewhere and must not be demanded
                    // of `PASSTHROUGH_VARS`:
                    //
                    // - IDORIS_API_KEY: never persist the data key in a plist.
                    //   Configured gateway startup without its key fails closed.
                    // - HOME: launchd sets it itself.
                    // - PATH: captured separately in `snapshot_env` because it
                    //   needs the LOGIN shell's value rather than whatever the
                    //   daemon happens to have. It IS forwarded — just not
                    //   through this list. A scanner that did not know that
                    //   reported it the moment ME-3b-3's `which()` began reading
                    //   PATH on the daemon side: the READING was right, the
                    //   conclusion would have been wrong.
                    // - LOCALAPPDATA: read only by the Windows branch of
                    //   `data_dir()` (ADR-037); launchd/LaunchAgents exist on
                    //   macOS only. There is currently no Windows service; when
                    //   one is added, check whether LOCALAPPDATA must be passed
                    //   through.
                    if let Some(name) = name {
                        let shouty = !name.is_empty()
                            && name
                                .chars()
                                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                        if shouty
                            && !matches!(
                                name.as_str(),
                                "HOME" | "PATH" | "LOCALAPPDATA" | "IDORIS_API_KEY"
                                // opt-in #[ignore] real-filesystem test switch
                                // (agent24-comm export.rs); the daemon never reads it
                                    | "A24_FS_TEST_DIRS"
                                // opt-in #[ignore] real-oMLX eval switch
                                // (agent24-memory eval_m1.rs, VR-6); the daemon never reads it
                                    | "REWRITE_MODEL"
                                // debug-only seam behind `--features test-enrollment`
                                // (a compile_error in release); never set in a LaunchAgent
                                    | "AGENT24_TEST_MIGRATION_GUARD"
                                // debug-only black-box fixture signatures, never persisted
                                // into a service environment or compiled into release.
                                    | "A24_TEST_ACCEPT_ADHOC_SIGNATURES"
                                // development-only wechat inbound switches (X11-2g):
                                // they must not reach a LaunchAgent-started daemon,
                                // the same rule `daemonChildEnv` enforces for the desktop.
                                    | "A24_DEV_TOOL"
                                    | "A24_INBOUND_DEV_ALLOWLIST"
                                // Debug-only (`debug_assertions`) delay of the
                                // startup skill scan in the `serve` spawn.
                                // HTTP rescan does not read it. A LaunchAgent
                                // must not keep this.
                                    | "AGENT24_SKILL_SCAN_DELAY_MS"
                                // IC-2 dev switch. Points one process at an
                                // external iDoris and must not be copied into
                                // a LaunchAgent plist (the key is a secret).
                                    | "AGENT24_DEV_IDORIS_URL"
                                    | "AGENT24_DEV_IDORIS_KEY"
                            )
                        {
                            found.push(name);
                        }
                    }
                }
            }
        }

        // Positive control #2: a variable known to be read must come out of the
        // scan. This is what caught the literal-only version above.
        assert!(
            found.iter().any(|v| v == "A24_OS_PACKAGES"),
            "the scan did not find a variable known to be read: {found:?}"
        );
        found.sort();
        found.dedup();
        for v in &found {
            if ["IDORIS_URL", "OMLX_URL", "OMLX_API_KEY"].contains(&v.as_str()) {
                continue; // IC-1 B9: upstream endpoints and credentials never enter LaunchAgent plists.
            }
            assert!(
                PASSTHROUGH_VARS.contains(&v.as_str()),
                "{v} is read by the daemon but is not in PASSTHROUGH_VARS; a \
                 LaunchAgent-started daemon would never see it"
            );
        }
    }

    fn walk_rs(dir: &Path, f: &mut impl FnMut(&Path)) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                // Cargo's `tests/` directories hold integration-test binaries, never
                // daemon production code; the daemon (a LaunchAgent) can't run
                // anything under them. A test fixture's own config knob (e.g.
                // `HYPHAE_TEST_BIN`, which points an opt-in test at a local binary)
                // reads an env var there without the daemon ever needing it
                // forwarded — scanning `tests/` would demand `PASSTHROUGH_VARS`
                // carry test-only knobs the real LaunchAgent never touches.
                // Positive control: `A24_OS_PACKAGES` (read from
                // `agent24-os-packages/src/lib.rs`, not under any `tests/` dir)
                // still gets caught below, so skipping `tests/` doesn't blind the
                // scanner to a real daemon read.
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk_rs(&p, f);
            } else if p.file_name().is_some_and(|n| n == "tests.rs") {
                // A `tests.rs` file is a unit-test module pulled in by
                // `#[cfg(test)] mod tests;`; it never ships in the daemon. The
                // same reasoning as `tests/` above: opt-in real-binary knobs such
                // as `IDORIS_TEST_BINARY` live there and are never forwarded.
                continue;
            } else if p.extension().is_some_and(|x| x == "rs") {
                f(&p);
            }
        }
    }

    #[test]
    fn xml_escape_covers_all_five_entities() {
        assert_eq!(
            xml_escape(r#"&<>"'"#),
            "&amp;&lt;&gt;&quot;&apos;".to_owned()
        );
        assert_eq!(xml_escape("plain/path"), "plain/path");
    }

    #[test]
    fn plist_path_is_a_user_launch_agent() {
        // Must be a per-user LaunchAgent (no sudo, runs in the login session),
        // not a system-wide LaunchDaemon.
        let p = plist_path_in(Path::new("/Users/tester"));
        assert_eq!(
            p,
            PathBuf::from("/Users/tester/Library/LaunchAgents/ai.idoris.agent24.plist")
        );
    }

    #[test]
    fn install_enables_the_label_before_bootstrap() {
        let plist = Path::new("/Users/tester/Library/LaunchAgents/ai.idoris.agent24.plist");
        let steps = install_launchctl_args(501, LABEL, plist);
        assert_eq!(
            steps[0],
            vec!["enable".to_owned(), format!("gui/501/{LABEL}")]
        );
        assert_eq!(
            steps[1],
            vec![
                "bootstrap".to_owned(),
                "gui/501".to_owned(),
                plist.to_string_lossy().into_owned(),
            ]
        );
    }

    #[test]
    fn restart_command_kickstarts_an_installed_launch_agent() {
        let cmd = restart_command(true);
        assert_eq!(cmd, "launchctl kickstart -k gui/$(id -u)/ai.idoris.agent24");
        assert!(
            !cmd.contains("daemon stop"),
            "an installed service must not be told to stop and start by hand: {cmd}"
        );
        assert_eq!(
            restart_command(false),
            "agent24 daemon stop && agent24 daemon start"
        );
    }

    #[test]
    fn install_refuses_a_missing_binary_with_actionable_advice() {
        let err = install(Path::new("/definitely/not/here/agent24d")).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        assert!(
            err.contains("AGENT24D_BIN") || err.contains("cargo build"),
            "{err}"
        );
    }
}
