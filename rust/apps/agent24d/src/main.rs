//! agent24d — the Agent24 Rust daemon (SPEC-002).
//!
//! B2 scope: serve skeleton — `/api/v1/health`, bearer-token handshake via a
//! ready pipe, dynamic port, CancellationToken-driven graceful shutdown.

#[cfg(all(feature = "test-support", not(debug_assertions)))]
compile_error!("test-support must not be enabled in release builds");

mod approval_callback;
mod approvals;
mod attach_commands;
mod attach_grant;
mod attached_routes;
mod authz;
mod first_party_packages;
mod first_party_reads;
mod package_permissions;
// Remaining public capability primitives are staged for the next endpoints.
mod bundled_install;
#[allow(
    dead_code,
    unused_imports,
    reason = "capability API is intentionally staged beyond route policy"
)]
mod capabilities;
mod comm_routes;
mod component_activation;
mod component_lifecycle;
mod component_manifest;
mod component_routes;
mod consent_routes;
mod decide_routes;
mod docked_router;
mod docked_startup;
mod domain;
mod elevation_summaries;
mod embed_backfill;
mod embedding_routes;
#[allow(dead_code, reason = "frozen CORE-2 slice seam; wired by S1/S2")]
mod enroll_api;
mod enroll_endpoint;
// The feature trusts unsigned binaries and auto-answers presence: it must
// never reach a release build (#1446 F2). The e2e builds it in debug.
#[cfg(all(feature = "test-enrollment", not(debug_assertions)))]
compile_error!("the `test-enrollment` feature is for debug test builds only");
#[cfg(feature = "test-enrollment")]
#[path = "../tests/support/enroll.rs"]
mod enroll_test_support;
mod events;
mod events_emit;
mod gateway_source;
mod grant_expiry;
mod hardware;
#[cfg(unix)]
mod host_bootstrap;
mod hyphae_install;
mod inbound;
mod kernel_consent;
mod kernel_consent_routes;
mod knowledge_backend;
mod knowledge_routes;
mod knowledge_tools;
mod late_adopt;
#[cfg(not(unix))]
mod host_bootstrap {
    #![allow(
        dead_code,
        reason = "capability bootstrap is unavailable without Unix descriptor validation"
    )]

    use std::io;

    pub struct ReadyWriter(std::convert::Infallible);
    pub struct ParentLiveness(std::convert::Infallible);

    /// Capability bootstrap is unavailable without Unix descriptor validation.
    pub fn open_stdio() -> io::Result<(ReadyWriter, ParentLiveness)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "capability bootstrap requires Unix IPC descriptor validation",
        ))
    }

    impl ReadyWriter {
        pub async fn send(&mut self, _: &serde_json::Value) -> io::Result<()> {
            match self.0 {}
        }
    }

    impl ParentLiveness {
        pub async fn closed(self) {
            match self.0 {}
        }
    }
}
mod assistant_callback;
mod default_model;
mod lifecycle;
mod mcp;
mod memory_callback;
mod memory_maintenance;
mod memory_routes;
#[allow(
    dead_code,
    reason = "CORE-5b coordinator stays unwired; production startup still uses Store::open"
)]
mod migration_coordinator;
#[allow(dead_code, reason = "CORE-5c building blocks stay unwired until 5d-5f")]
mod migration_guard;
mod model_callback;
mod model_routes;
mod module_approval_broker;
mod module_approvals;
mod module_notify;
mod module_read_dir;
mod module_tool_runtime;
mod net_callback;
mod os_config;
mod os_memory;
mod os_memory_page;
mod os_routes;
mod overrides;
mod peer_runs;
mod presence_desktop;
mod presence_service;
#[cfg(target_os = "macos")]
mod presence_system_auth;
mod request_timing;
mod routes;
mod runs;
mod scheduler_callback;
mod scheduler_deliver;
mod schedules;
mod server;
mod session_import;
mod skill_routes;
mod source_floor;

const _: () = assert!(!migration_coordinator::ENABLED);
mod timing_recorder;
mod trajectory;
mod usage_recorder;

use clap::{Parser, Subcommand, ValueEnum};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::prelude::*;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AuthModeArg {
    LegacySingleToken,
    Capabilities,
}

impl From<AuthModeArg> for agent24_protocol::state_file::AuthMode {
    fn from(value: AuthModeArg) -> Self {
        match value {
            AuthModeArg::LegacySingleToken => Self::LegacySingleToken,
            AuthModeArg::Capabilities => Self::Capabilities,
        }
    }
}

#[derive(Parser)]
#[command(name = "agent24d", version, about = "Agent24 daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon (127.0.0.1 only; --port 0 picks a free port)
    Serve {
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Ephemeral instance (CLI standalone mode): skip the singleton lock
        /// and the discovery state file
        #[arg(long, default_value_t = false)]
        ephemeral: bool,
        /// Authentication authority. Capability mode keeps host authority out
        /// of daemon.json and emits it only on the trusted ready pipe. Left
        /// out, it is capability mode with the enrolment endpoint (service
        /// mode) unless --host-bootstrap-stdio is given; the legacy single
        /// token must be asked for and is for testing only. An --ephemeral
        /// daemon must name it (it cannot open the endpoint).
        #[arg(long, value_enum)]
        auth_mode: Option<AuthModeArg>,
        /// Confirm that stdin/stdout are private pipes owned by the host.
        /// Required for capability mode and hidden from ordinary CLI help.
        #[arg(long, hide = true, default_value_t = false)]
        host_bootstrap_stdio: bool,
        /// Service mode: capability daemon with no parent pipes that opens
        /// the enrolment endpoint `<data_dir>/enroll.sock`. Exclusive with
        /// --host-bootstrap-stdio (which opens the endpoint by itself).
        #[arg(long, default_value_t = false)]
        enroll_endpoint: bool,
        /// Leave the bearer token out of the legacy `ready` line (it still goes
        /// to the 0600 `daemon.json`). Passed by the LaunchAgent plist, whose
        /// `StandardOutPath` would otherwise persist the token in a log file.
        #[arg(long, default_value_t = false)]
        ready_omit_token: bool,
    },
}

/// No core dump from this process or anything it spawns (the limit is
/// inherited): the daemon holds the keystore password, the backup password and
/// restore secrets in memory, and a core file would put them on disk. On Linux
/// the process is also made non-dumpable (which blocks ptrace by a same-user
/// process). Best effort: failure is not fatal.
fn harden_process() {
    use rustix::process::{Resource, Rlimit, setrlimit};
    let _ = setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    );
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable);
}

fn main() -> std::process::ExitCode {
    harden_process();
    // Before anything else — logging, the runtime — can start a thread: when
    // this process is a module's trampoline it becomes the module here, and
    // flagging its fds close-on-exec is race-free only while it has one thread.
    // An ordinary daemon start returns at once.
    if std::env::args().nth(1).as_deref() == Some(component_lifecycle::INSTALL_CHILD_ARG) {
        return agent24_components::run_install_child();
    }
    agent24_os_proto::launch::run_as_trampoline_if_asked();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr) // stdout is reserved for the private ready line
        .finish()
        // rmcp traces raw peer events, including opaque requestState, before
        // call_tool_once can discard them. Keep these out even with RUST_LOG=trace.
        .with(tracing_subscriber::filter::filter_fn(|meta| {
            !(meta.target() == "rmcp::service" && meta.fields().field("evt").is_some())
        }))
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Serve {
            port,
            ephemeral,
            auth_mode,
            host_bootstrap_stdio,
            enroll_endpoint,
            ready_omit_token,
        } => {
            let (auth_mode, enroll_endpoint) = match resolve_auth_mode(
                auth_mode,
                host_bootstrap_stdio,
                enroll_endpoint,
                ephemeral,
            ) {
                Ok(resolved) => resolved,
                Err(error) => {
                    tracing::error!("{error}");
                    say_start_failed("start_failed", error);
                    return std::process::ExitCode::FAILURE;
                }
            };
            if auth_mode == agent24_protocol::state_file::AuthMode::LegacySingleToken {
                eprintln!("{LEGACY_MODE_NOTICE}");
            }
            run_serve(
                port,
                ephemeral,
                auth_mode,
                host_bootstrap_stdio,
                enroll_endpoint,
                ready_omit_token,
            )
        }
    }
}

/// Printed on stderr whenever the daemon runs with the legacy single token.
const LEGACY_MODE_NOTICE: &str = "agent24d: legacy single-token mode: write operations need no \
     delegation; for testing only";

const EPHEMERAL_NEEDS_MODE: &str = "an --ephemeral daemon cannot open the enrolment endpoint; \
     pass --auth-mode legacy-single-token explicitly";

/// The auth mode and enrolment flag `serve` runs with. Without `--auth-mode`
/// the daemon is a capability daemon: owned by a host over stdio when
/// `--host-bootstrap-stdio` is given, otherwise a service with the enrolment
/// endpoint open. The legacy single token is never a silent fallback.
fn resolve_auth_mode(
    auth_mode: Option<AuthModeArg>,
    host_bootstrap_stdio: bool,
    enroll_endpoint: bool,
    ephemeral: bool,
) -> Result<(agent24_protocol::state_file::AuthMode, bool), &'static str> {
    use agent24_protocol::state_file::AuthMode;
    match auth_mode {
        Some(mode) => Ok((mode.into(), enroll_endpoint)),
        None if host_bootstrap_stdio => Ok((AuthMode::Capabilities, enroll_endpoint)),
        None if ephemeral => Err(EPHEMERAL_NEEDS_MODE),
        None => Ok((AuthMode::Capabilities, true)),
    }
}

fn run_serve(
    port: u16,
    ephemeral: bool,
    auth_mode: agent24_protocol::state_file::AuthMode,
    host_bootstrap_stdio: bool,
    enroll_endpoint: bool,
    ready_omit_token: bool,
) -> std::process::ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            let error = format!("failed to start tokio runtime: {err}");
            tracing::error!("{error}");
            say_start_failed("start_failed", &error);
            return std::process::ExitCode::FAILURE;
        }
    };

    let cancel = CancellationToken::new();
    let result = runtime.block_on(server::serve(
        port,
        ephemeral,
        auth_mode,
        host_bootstrap_stdio,
        enroll_endpoint,
        ready_omit_token,
        cancel,
    ));
    // Bounded, not the default `Drop`, which waits for every blocking task:
    // a supervisor walking a large package tree in `spawn_blocking` when the
    // shutdown came would otherwise hold the exit past `serve`'s own bound
    // (TASKS B2; review of SUP-4, round 1).
    runtime.shutdown_timeout(lifecycle::RUNTIME_TEARDOWN);
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("serve failed: {err}");
            let already_running = err
                .get_ref()
                .is_some_and(|inner| inner.is::<server::AlreadyRunning>());
            let code = if already_running {
                "already_running"
            } else {
                "start_failed"
            };
            say_start_failed(code, &err.to_string());
            std::process::ExitCode::FAILURE
        }
    }
}

/// SPEC-002 §4: a start that fails before its ready line says why on stdout
/// too, `{"type":"failed","code":…,"error":…}`, so a launcher that does not
/// keep stderr can still tell the user. Never after the ready line; a write
/// error is ignored, since the reader may be gone.
fn say_start_failed(code: &str, error: &str) {
    use std::io::Write;
    let ready_sent = server::READY_SENT.load(std::sync::atomic::Ordering::SeqCst);
    let Some(line) = start_failed_line(ready_sent, code, error) else {
        return;
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The `failed` line, or none once the ready line has gone out.
fn start_failed_line(ready_sent: bool, code: &str, error: &str) -> Option<String> {
    (!ready_sent)
        .then(|| serde_json::json!({ "type": "failed", "code": code, "error": error }).to_string())
}

#[cfg(test)]
mod auth_mode_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{Cli, Command, EPHEMERAL_NEEDS_MODE, LEGACY_MODE_NOTICE, resolve_auth_mode};
    use agent24_protocol::state_file::AuthMode;
    use clap::Parser;

    /// Parse `agent24d serve <args>` and resolve it as `main` does.
    fn resolve(args: &[&str]) -> Result<(AuthMode, bool), &'static str> {
        let argv = ["agent24d", "serve"].iter().chain(args).copied();
        let Command::Serve {
            auth_mode,
            host_bootstrap_stdio,
            enroll_endpoint,
            ephemeral,
            ..
        } = Cli::try_parse_from(argv).unwrap().command;
        resolve_auth_mode(auth_mode, host_bootstrap_stdio, enroll_endpoint, ephemeral)
    }

    #[test]
    fn no_flag_means_capabilities_with_the_enrolment_endpoint() {
        assert_eq!(resolve(&[]), Ok((AuthMode::Capabilities, true)));
        assert_eq!(
            resolve(&["--port", "0"]),
            Ok((AuthMode::Capabilities, true))
        );
        assert_eq!(
            resolve(&["--enroll-endpoint"]),
            Ok((AuthMode::Capabilities, true))
        );
    }

    #[test]
    fn host_bootstrap_without_a_flag_does_not_add_the_endpoint() {
        assert_eq!(
            resolve(&["--host-bootstrap-stdio"]),
            Ok((AuthMode::Capabilities, false))
        );
    }

    #[test]
    fn explicit_flags_are_kept_as_given() {
        assert_eq!(
            resolve(&["--auth-mode", "legacy-single-token"]),
            Ok((AuthMode::LegacySingleToken, false))
        );
        assert_eq!(
            resolve(&["--auth-mode", "legacy-single-token", "--ephemeral"]),
            Ok((AuthMode::LegacySingleToken, false))
        );
        assert_eq!(
            resolve(&["--auth-mode", "capabilities", "--enroll-endpoint"]),
            Ok((AuthMode::Capabilities, true))
        );
        assert_eq!(
            resolve(&["--auth-mode", "capabilities", "--host-bootstrap-stdio"]),
            Ok((AuthMode::Capabilities, false))
        );
    }

    #[test]
    fn ephemeral_without_a_flag_is_refused() {
        let err = resolve(&["--ephemeral"]).unwrap_err();
        assert_eq!(err, EPHEMERAL_NEEDS_MODE);
        assert!(err.contains("--auth-mode legacy-single-token"));
        // A host-owned ephemeral daemon needs no endpoint, so it is not refused.
        assert_eq!(
            resolve(&["--ephemeral", "--host-bootstrap-stdio"]),
            Ok((AuthMode::Capabilities, false))
        );
    }

    #[test]
    fn legacy_notice_says_test_only_and_no_delegation() {
        assert!(LEGACY_MODE_NOTICE.contains("legacy single-token"));
        assert!(LEGACY_MODE_NOTICE.contains("no delegation"));
        assert!(LEGACY_MODE_NOTICE.contains("testing only"));
        assert!(!LEGACY_MODE_NOTICE.contains('\n'));
    }
}

#[cfg(test)]
mod start_failed_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{harden_process, start_failed_line};

    #[test]
    fn nothing_follows_the_ready_line() {
        assert_eq!(start_failed_line(true, "start_failed", "x"), None);
        let line = start_failed_line(false, "already_running", "held").unwrap();
        let line: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            line,
            serde_json::json!({ "type": "failed", "code": "already_running", "error": "held" })
        );
    }

    #[test]
    fn hardening_forbids_core_dumps_for_this_process_and_its_children() {
        harden_process();
        let limit = rustix::process::getrlimit(rustix::process::Resource::Core);
        assert_eq!(limit.current, Some(0));
        assert_eq!(
            limit.maximum,
            Some(0),
            "the hard limit too, so nothing can raise it"
        );
        // children inherit it
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "ulimit -c"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
    }
}
