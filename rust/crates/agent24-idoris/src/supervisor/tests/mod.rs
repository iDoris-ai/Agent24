#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::IdorisLock;
use crate::test_launcher::Launchers;

const FIXTURE_FILES: [&str; 3] = [
    "idoris",
    "config/catalog.yaml",
    "config/routing-policy.yaml",
];

fn healthy() -> serde_json::Value {
    serde_json::json!({
        "status": "ok", "service": "idoris", "version": "0.7.3",
        "contract_version": IdorisLock::embedded().tested_contract_version,
        "instance_id": "fixture-instance", "dev_no_key_enabled": false
    })
}

#[test]
fn health_missing_or_invalid_fields_fail_closed() {
    let lock = crate::IdorisLock::embedded();
    let body = healthy();
    assert!(validate_health(&serde_json::to_vec(&body).unwrap(), lock).is_ok());
    for field in body.as_object().unwrap().keys() {
        let mut missing = body.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            validate_health(&serde_json::to_vec(&missing).unwrap(), lock).is_err(),
            "missing {field}"
        );
    }
    for (field, value) in [
        ("status", serde_json::json!("starting")),
        ("service", serde_json::json!("other")),
        ("version", serde_json::json!("0.3.0")),
        ("contract_version", serde_json::json!("2.0.0")),
        ("contract_version", serde_json::json!("invalid")),
        ("instance_id", serde_json::json!("")),
        ("dev_no_key_enabled", serde_json::json!(true)),
        ("dev_no_key_enabled", serde_json::json!("false")),
    ] {
        let mut bad = body.clone();
        bad[field] = value;
        assert!(
            validate_health(&serde_json::to_vec(&bad).unwrap(), lock).is_err(),
            "invalid {field}"
        );
    }
}

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture {
    _launchers: Launchers,
    _root: tempfile::TempDir,
    root: PathBuf,
}

/// The fixture child must own its listeners (F3), so a test proxy cannot hold
/// them. Ports come from 20000-29999, below every kernel ephemeral range, so
/// no concurrent `bind(0)` can be handed one; each port is issued once per
/// test process, and a per-process offset separates parallel worktrees.
impl Fixture {
    fn new(scenario: serde_json::Value) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        for part in ["release/config", "components", "state", "logs"] {
            fs::create_dir_all(root.join(part)).unwrap();
        }
        // /usr/bin/python3 is an xcrun shim on macOS and adds SDK env vars.
        // Resolve the interpreter once so the fixture observes our environment.
        static PYTHON: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let python = PYTHON.get_or_init(|| {
            let result = std::process::Command::new("/usr/bin/python3")
                .env_clear()
                .args(["-c", "import sys; print(sys.executable)"])
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        });
        let script = include_str!("../../../tests/fixtures/idoris.py").replacen(
            "#!/usr/bin/python3",
            &format!("#!{python}"),
            1,
        );
        fs::write(root.join("release/idoris"), script).unwrap();
        for name in ["catalog.yaml", "routing-policy.yaml"] {
            fs::write(root.join("release/config").join(name), "fixture: true\n").unwrap();
        }
        fs::set_permissions(
            root.join("release/idoris"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(root.join("components/scenario.json"), scenario.to_string()).unwrap();
        Self {
            _launchers: Launchers(root.join("state")),
            _root: temp,
            root,
        }
    }
    fn scenario(&self, scenario: serde_json::Value) {
        fs::write(
            self.root.join("components/scenario.json"),
            scenario.to_string(),
        )
        .unwrap();
    }
    async fn config(&self) -> StartConfig {
        let components = ComponentsDir::new(&self.root, &self.root.join("components")).unwrap();
        let installed =
            InstalledVersion::fixture(self.root.join("release"), &FIXTURE_FILES).unwrap();
        let data = DataPaths {
            db: self.root.join("db.sqlite3"),
            state: self.root.join("state"),
        };
        let mut config = StartConfig::new(installed, components, data).unwrap();
        config.log_dir = self.root.join("logs");
        // Tests that expect readiness must not depend on scheduling: a fresh
        // fixture executable can take seconds to start on a loaded host (the
        // F8 reproductions saw load average 51 with XProtect scanning). Tests
        // about the deadline itself set their own short bound.
        config.timings.ready = Duration::from_secs(20);
        config.timings.half_open = Duration::from_millis(50);
        config.timings.poll = Duration::from_millis(10);
        config.timings.terminate = Duration::from_millis(70);
        config.timings.restart_delays = [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(40),
        ];
        config
    }
    fn attempts(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(self.root.join("state/attempts.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn record(&self) -> PathBuf {
        self.root.join("state/managed-process.json")
    }
}
impl Fixture {
    fn release_exit(&self) {
        fs::write(self.root.join("state/release-exit"), "exit").unwrap();
    }
}
async fn inputs() -> Result<LaunchInputs, SupervisorError> {
    Ok(LaunchInputs {
        budget: Budget { allocated_bytes: 0 },
    })
}

// Check the error and cleanup of one generation before the watchdog retries.
async fn start_once(config: StartConfig) -> Result<ManagedProcess, SupervisorError> {
    let lease = Lease::acquire(&config.data.state)?;
    ManagedProcess::start(Arc::new(config), inputs().await?, &lease).await
}

#[tokio::test]
async fn launcher_frame_environment_readiness_and_stop() {
    let fixture = Fixture::new(serde_json::json!({"mode": "flood"}));
    let config = fixture.config().await;
    let supervisor = Supervisor::start(config, inputs, || async {})
        .await
        .unwrap();
    let accepting = supervisor.accepting_requests();
    assert!(*accepting.borrow());
    let discovery_path = fixture.root.join("run/idoris.json");
    let discovered = discovery::read_any(&discovery_path).unwrap();
    let status = supervisor.runtime_status().borrow().clone();
    assert_eq!(
        status.instance_id.as_deref(),
        Some(discovered.instance_id.as_str())
    );
    assert_eq!(status.ports.unwrap().data, discovered.data_port);
    assert_eq!(status.ports.unwrap().admin, discovered.admin_port);
    let attempts = fixture.attempts();
    assert_eq!(attempts.len(), 1);
    let report = &attempts[0];
    assert_eq!(
        report["argv"],
        serde_json::json!(["serve", "--launcher-stdin"])
    );
    assert!(report["length"].as_u64().unwrap() <= 4096);
    assert_eq!(report["valid_frame"], true);
    assert_eq!(report["token_in_env"], false);
    assert_eq!(report["pid"], report["group"]);
    assert_eq!(report["pid"], report["session"]);
    assert_eq!(report["budget"], "0");
    let allowed = [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
        "__CF_USER_TEXT_ENCODING",
        "IDORIS_COMPONENTS_DIR",
        "IDORIS_DB_PATH",
        "IDORIS_STATE_DIR",
        "IDORIS_CATALOG",
        "IDORIS_ROUTING_POLICY",
        "IDORIS_ALLOCATED_BUDGET_BYTES",
        "IDORIS_PORT",
        "IDORIS_ADMIN_PORT",
        "IDORIS_BIND_HOST",
        "IDORIS_DEPLOY_MODE",
    ];
    for name in report["env_names"].as_array().unwrap() {
        assert!(
            allowed.contains(&name.as_str().unwrap()),
            "unexpected env {name}"
        );
    }
    let record = fs::read_to_string(fixture.record()).unwrap();
    assert!(!record.contains("token"));
    assert_eq!(
        fs::metadata(fixture.record()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let supervisor_token = supervisor.initial_admin.clone();
    let drained_flag = accepting.clone();
    // A separate lifecycle below verifies the drain callback ordering.
    let stopped = supervisor.stop().await.unwrap();
    assert!(!stopped.forced);
    assert!(!*drained_flag.borrow());
    assert!(!fixture.record().exists());
    assert!(!discovery_path.exists());
    let logs = fs::read_to_string(fixture.root.join("logs/idoris.log")).unwrap();
    assert!(logs.contains("idoris: ready"));
    assert!(logs.contains("idoris: stopped"));
    assert!(!logs.contains("idk_"));
    assert!(!logs.contains(&"x".repeat(100)));
    let child = fs::read_to_string(fixture.root.join("logs/idoris-stderr.log")).unwrap();
    assert!(child.contains("fixture stdout"));
    assert!(child.contains("fixture stderr"));
    assert!(!child.contains("idk_"));
    assert!(!child.contains(supervisor_token.as_str()));
    for line in logs.lines() {
        let timestamp = line.split_once(" idoris: ").unwrap().0;
        assert!(timestamp.ends_with('Z'));
        chrono::DateTime::parse_from_rfc3339(timestamp).unwrap();
    }
}

#[tokio::test]
async fn sigterm_timeout_kills_and_reaps_own_group_after_drain() {
    let fixture = Fixture::new(serde_json::json!({"mode": "ignore_term"}));
    let config = fixture.config().await;
    let called = Arc::new(AtomicUsize::new(0));
    let callback = called.clone();
    let supervisor = Supervisor::start(config, inputs, move || async move {
        callback.fetch_add(1, Ordering::SeqCst);
    })
    .await
    .unwrap();
    let pid = fixture.attempts()[0]["pid"].as_u64().unwrap() as u32;
    let accepting = supervisor.accepting_requests();
    let began = Instant::now();
    let report = supervisor.stop().await.unwrap();
    assert!(report.forced);
    assert!(began.elapsed() >= Duration::from_millis(70));
    assert!(!*accepting.borrow());
    assert_eq!(called.load(Ordering::SeqCst), 1);
    assert!(ProcessRecord::capture(pid).is_err());
}

#[tokio::test]
async fn exit_three_is_l4_other_exit_codes_are_failed() {
    for code in [3, 2] {
        let fixture = Fixture::new(serde_json::json!({"mode": "exit", "code": code}));
        let result = Supervisor::start(fixture.config().await, inputs, || async {}).await;
        let error = match result {
            Ok(_) => panic!("unexpected readiness"),
            Err(error) => error,
        };
        if code == 3 {
            assert!(
                matches!(error, SupervisorError::InstanceConflict),
                "{error:?}"
            );
        } else {
            assert!(
                matches!(error, SupervisorError::Failed { code: Some(value) } if value == code),
                "{error:?}"
            );
        }
        assert!(!fixture.record().exists());
    }
}

#[tokio::test]
async fn unread_stdin_and_no_health_fail_start_and_reap() {
    let fixture = Fixture::new(serde_json::json!({"mode": "no_read"}));
    let mut config = fixture.config().await;
    // A small launcher frame can succeed before its reader consumes anything.
    // The externally observable failure is absence of /health readiness.
    config.timings.ready = Duration::from_millis(100);
    let result = start_once(config).await;
    assert!(matches!(result, Err(SupervisorError::StartupTimeout)));
    assert!(!fixture.record().exists());
}

#[tokio::test]
async fn health_invalid_or_missing_fields_stop_child_and_never_retry() {
    let fixture = Fixture::new(serde_json::json!({}));
    let baseline = healthy();
    for field in baseline.as_object().unwrap().keys() {
        fixture.scenario(serde_json::json!({"missing": [field]}));
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let result = Supervisor::start(
            fixture.config().await,
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
                inputs()
            },
            || async {},
        )
        .await;
        assert!(
            matches!(result, Err(SupervisorError::Contract)),
            "missing {field}: {:?}",
            result.as_ref().err()
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(!fixture.record().exists());
    }
    for (field, value) in [
        ("status", serde_json::json!("bad")),
        ("service", serde_json::json!("alien")),
        ("version", serde_json::json!("0.3.0")),
        ("contract_version", serde_json::json!("99.0.0")),
        ("instance_id", serde_json::json!("")),
        ("dev_no_key_enabled", serde_json::json!(true)),
    ] {
        let mut changes = serde_json::Map::new();
        changes.insert(field.into(), value);
        fixture.scenario(serde_json::json!({"health": changes}));
        let result = Supervisor::start(fixture.config().await, inputs, || async {}).await;
        assert!(
            matches!(result, Err(SupervisorError::Contract)),
            "invalid {field}: {:?}",
            result.as_ref().err()
        );
        assert!(!fixture.record().exists());
    }
}

#[test]
fn restart_delays_limit_window_and_stability_reset() {
    let timings = Timings::default();
    assert_eq!(timings.terminate, Duration::from_secs(17));
    assert_eq!(timings.token_write, Duration::from_secs(10));
    assert_eq!(timings.liveness, Duration::from_secs(5));
    assert_eq!(timings.health_request, Duration::from_secs(5));
    assert_eq!(timings.startup_grace, Duration::from_secs(30));
    assert_eq!(timings.ready, Duration::from_secs(120));
    assert_eq!(timings.poll, Duration::from_millis(250));
    let initial = Instant::now();
    let mut policy = RestartPolicy {
        open: false,
        attempts: VecDeque::new(),
    };
    for delay in [1, 2, 4, 8, 16, 60] {
        assert_eq!(
            policy.delay(initial, initial, &timings).unwrap(),
            Duration::from_secs(delay)
        );
    }
    assert_eq!(
        policy.delay(initial, initial, &timings).unwrap(),
        Duration::from_secs(60)
    );
    policy.open = false; // A successful generation closes the circuit.
    assert_eq!(
        policy
            .delay(initial + Duration::from_secs(300), initial, &timings)
            .unwrap(),
        Duration::from_secs(1)
    );
}

#[tokio::test]
async fn crash_restarts_three_times_with_fresh_inputs_and_tokens() {
    let fixture = Fixture::new(serde_json::json!({"mode": "crash"}));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let supervisor = Supervisor::start(
        fixture.config().await,
        move || {
            let number = count.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(LaunchInputs {
                    budget: Budget {
                        allocated_bytes: number as u64,
                    },
                })
            }
        },
        || async {},
    )
    .await
    .unwrap();
    let accepting = supervisor.accepting_requests();
    timeout(Duration::from_secs(20), async {
        while fixture.attempts().len() < 7 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    supervisor.stop().await.unwrap();
    assert!(!*accepting.borrow());
    let attempts = fixture.attempts();
    assert_eq!(attempts.len(), 7);
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    let hashes: std::collections::BTreeSet<_> = attempts
        .iter()
        .map(|item| item["token_hash"].as_str().unwrap())
        .collect();
    assert_eq!(hashes.len(), 7);
    for (number, item) in attempts.iter().enumerate() {
        assert_eq!(item["budget"], number.to_string());
    }
}

#[tokio::test]
async fn no_restart_for_l4_config_auth_budget_contract_or_user_stop() {
    {
        let error_code = 3;
        let fixture = Fixture::new(
            serde_json::json!({"mode": "exit_after_ready", "code": error_code, "wait_for_exit": true, "after": 0.0}),
        );
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let supervisor = Supervisor::start(
            fixture.config().await,
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
                inputs()
            },
            || async {},
        )
        .await
        .unwrap();
        fixture.release_exit();
        assert!(supervisor.wait().await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
    for error in [
        SupervisorError::Authentication,
        SupervisorError::Configuration,
        SupervisorError::Budget,
        SupervisorError::Contract,
        SupervisorError::InstanceConflict,
    ] {
        let fixture =
            Fixture::new(serde_json::json!({"mode": "crash", "wait_for_exit": true, "after": 0.0}));
        let mut next_error = Some(error);
        let mut called = false;
        let supervisor = Supervisor::start(
            fixture.config().await,
            move || {
                let value = if called {
                    Err(next_error.take().unwrap())
                } else {
                    called = true;
                    Ok(LaunchInputs {
                        budget: Budget { allocated_bytes: 0 },
                    })
                };
                async move { value }
            },
            || async {},
        )
        .await
        .unwrap();
        fixture.release_exit();
        assert!(supervisor.wait().await.is_err());
        assert_eq!(fixture.attempts().len(), 1);
    }
    let fixture = Fixture::new(serde_json::json!({}));
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    supervisor.stop().await.unwrap();
    sleep(Duration::from_millis(70)).await;
    assert_eq!(fixture.attempts().len(), 1);
}

#[test]
fn components_reject_relative_paths_and_symlink_escape() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    assert!(ComponentsDir::new(root.path(), Path::new("relative")).is_err());
    std::os::unix::fs::symlink(external.path(), root.path().join("escape")).unwrap();
    assert!(matches!(
        ComponentsDir::new(root.path(), &root.path().join("escape")),
        Err(SupervisorError::Configuration)
    ));
}

#[tokio::test]
async fn leftover_four_fields_must_match_before_any_signal() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    let lease = Lease::acquire(&fixture.root.join("state")).unwrap();
    let timings = Timings {
        terminate: Duration::from_millis(100),
        ..Timings::default()
    };
    for field in ["pid", "start_time", "executable", "uid"] {
        let mut bad = record.clone();
        match field {
            "pid" => {
                bad.pid = std::process::id();
                bad.start_time = ProcessRecord::capture(bad.pid).unwrap().start_time;
            }
            "start_time" => bad.start_time += 1,
            "executable" => bad.executable = PathBuf::from("/different-program"),
            "uid" => bad.uid += 1,
            _ => unreachable!(),
        }
        lease.write(&bad).unwrap();
        let result = lease
            .recover(&timings, &CancellationToken::new(), &record.executable)
            .await;
        if field == "start_time" {
            // A reused PID belongs to a new process. The recorded process is
            // gone, so clear the stale record without signalling its new owner.
            assert!(result.is_ok(), "{result:?}");
            assert!(!fixture.record().exists());
        } else {
            assert!(
                matches!(result, Err(SupervisorError::InstanceConflict)),
                "{field}"
            );
            assert!(fixture.record().exists());
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "sent a signal on {field} mismatch"
        );
    }
    lease.write(&record).unwrap();
    let reaper = tokio::spawn(async move { child.wait().await.unwrap() });
    lease
        .recover(&timings, &CancellationToken::new(), &record.executable)
        .await
        .unwrap();
    reaper.await.unwrap();
    assert!(!fixture.record().exists());
}

#[tokio::test]
#[ignore = "requires IDORIS_REAL_V060_DIR with the verified v0.6.0 release; runs real serve"]
async fn real_v060_ready_then_stop() {
    let release =
        PathBuf::from(std::env::var_os("IDORIS_REAL_V060_DIR").expect("set release directory"));
    let fixture = Fixture::new(serde_json::json!({}));
    // Use the upstream oMLX card without probing or modifying a user's setup.
    // Readiness needs no model inference or data key with a personal loopback bind.
    fs::copy(
        release.join("config/components/omlx.yaml"),
        fixture.root.join("components/omlx.yaml"),
    )
    .unwrap();
    fs::remove_file(fixture.root.join("components/scenario.json")).unwrap();
    let mut config = fixture.config().await;
    config.installed =
        InstalledVersion::fixture(fs::canonicalize(release).unwrap(), &FIXTURE_FILES).unwrap();
    config.ports = Ports::default();
    config.timings = Timings::default();
    let supervisor = Supervisor::start(
        config,
        || async {
            Ok(LaunchInputs {
                budget: Budget {
                    allocated_bytes: 8_000_000_000,
                },
            })
        },
        || async {},
    )
    .await
    .unwrap();
    assert!(*supervisor.accepting_requests().borrow());
    let report = supervisor.stop().await.unwrap();
    assert!(!report.forced);
    assert!(!fixture.record().exists());
}

#[tokio::test]
async fn stop_closes_gateway_before_drain_and_bounds_pending_drain() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut config = fixture.config().await;
    config.timings.drain = Duration::from_millis(30);
    let shared = Arc::new(std::sync::Mutex::new(None::<watch::Receiver<bool>>));
    let callback = shared.clone();
    let supervisor = Supervisor::start(config, inputs, move || async move {
        assert!(!*callback.lock().unwrap().as_ref().unwrap().borrow());
        std::future::pending::<()>().await;
    })
    .await
    .unwrap();
    *shared.lock().unwrap() = Some(supervisor.accepting_requests());
    let result = supervisor.stop().await.unwrap();
    assert!(result.drain_timed_out);
    assert!(!result.forced);
}

#[tokio::test]
async fn shutdown_during_backoff_does_not_refresh_or_restart() {
    let fixture = Fixture::new(serde_json::json!({"mode": "crash"}));
    let mut config = fixture.config().await;
    config.timings.restart_delays = [Duration::from_secs(3); 3];
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let supervisor = Supervisor::start(
        config,
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            inputs()
        },
        || async {},
    )
    .await
    .unwrap();
    let mut status = supervisor.runtime_status();
    timeout(
        Duration::from_secs(10),
        status.wait_for(|s| s.next_retry_at.is_some()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!*supervisor.accepting_requests().borrow());
    supervisor.stop().await.unwrap();
    assert!(status.borrow().next_retry_at.is_none());
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.attempts().len(), 1);
}

#[tokio::test]
async fn pre_cancel_and_token_deadline_fail_without_downgrade() {
    let fixture = Fixture::new(serde_json::json!({}));
    let config = fixture.config().await;
    config.shutdown.cancel();
    let result = Supervisor::start(
        config,
        || async { panic!("must not refresh after stop") },
        || async {},
    )
    .await;
    assert!(matches!(result, Err(SupervisorError::Stopped)));
    let mut config = fixture.config().await;
    config.timings.token_write = Duration::ZERO;
    let result = start_once(config).await;
    assert!(matches!(result, Err(SupervisorError::TokenHandoff)));
    // The child is already spawned when the handoff deadline fails, and the
    // 50 ms early-exit wait (kept for exit-code fidelity) lets a fast
    // interpreter read EOF before SIGTERM lands. That attempt is legitimate;
    // the invariant is that no attempt ever received a token.
    for attempt in fixture.attempts() {
        assert_eq!(attempt["length"], 0, "token reached the child: {attempt}");
        assert_eq!(attempt["valid_frame"], false);
    }
    assert!(!fixture.record().exists());
}

#[test]
fn health_uses_lock_minimum_minor_and_allows_newer_minor() {
    let mut lock =
        IdorisLock::parse(include_str!("../../../../../../locks/idoris.lock.json")).unwrap();
    lock.min_contract_minor = 3;
    let mut body = healthy();
    body["contract_version"] = serde_json::json!("1.2.99");
    assert!(validate_health(&serde_json::to_vec(&body).unwrap(), &lock).is_err());
    for contract in ["1.3.0", "1.9.1"] {
        body["contract_version"] = serde_json::json!(contract);
        assert!(validate_health(&serde_json::to_vec(&body).unwrap(), &lock).is_ok());
    }
}

#[tokio::test]
async fn crash_before_first_health_recovers_on_half_open_retry() {
    let fixture = Fixture::new(serde_json::json!({"mode": "crash_before_ready"}));
    let supervisor = fixture.recover_after(fixture.config().await, 6).await;
    assert!(!supervisor.runtime_status().borrow().circuit_open);
    supervisor.stop().await.unwrap();
    assert!(!fixture.record().exists());
}

#[tokio::test]
async fn early_leader_exit_still_reclaims_stubborn_descendants() {
    let fixture = Fixture::new(serde_json::json!({"mode": "stubborn_descendant"}));
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    let descendant: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(fixture.root.join("state/descendant.json")).unwrap(),
    )
    .unwrap();
    let record = ProcessRecord::capture(descendant["pid"].as_u64().unwrap() as u32).unwrap();
    let result = supervisor.stop().await.unwrap();
    assert!(result.forced);
    timeout(Duration::from_secs(2), async {
        while record.alive().unwrap() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn blocked_or_closed_stdin_fails_handoff_within_deadline() {
    let token = mint_token().unwrap();
    let (mut writer, _unread) = tokio::io::duplex(1);
    let began = Instant::now();
    let error = write_token(
        &mut writer,
        &token,
        began + Duration::from_millis(20),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(error, Err(SupervisorError::TokenHandoff)));
    assert!(began.elapsed() >= Duration::from_millis(20));
    let (mut writer, reader) = tokio::io::duplex(65);
    drop(reader);
    let error = write_token(
        &mut writer,
        &token,
        Instant::now() + Duration::from_millis(20),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(error, Err(SupervisorError::TokenHandoff)));
}

#[tokio::test]
async fn dead_leftover_is_cleared_on_repeated_recovery() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    child.kill().await.unwrap();
    let lease = Lease::acquire(&fixture.root.join("state")).unwrap();
    lease.write(&record).unwrap();
    for _ in 0..2 {
        let result = lease
            .recover(
                &Timings::default(),
                &CancellationToken::new(),
                &record.executable,
            )
            .await;
        assert!(result.is_ok(), "dead record blocks recovery: {result:?}");
        assert!(!fixture.record().exists());
    }
}

#[tokio::test]
async fn reused_pid_is_cleared_without_signalling_new_owner() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    record.start_time += 1;
    let lease = Lease::acquire(&fixture.root.join("state")).unwrap();
    lease.write(&record).unwrap();
    let result = lease
        .recover(
            &Timings::default(),
            &CancellationToken::new(),
            &record.executable,
        )
        .await;
    let untouched = child.try_wait().unwrap().is_none();
    child.kill().await.unwrap();
    assert!(result.is_ok(), "reused PID blocks recovery: {result:?}");
    assert!(!fixture.record().exists());
    assert!(untouched, "signalled the new PID owner");
}

#[tokio::test]
async fn modified_installed_files_are_rejected_before_spawn() {
    for name in [
        "idoris",
        "config/catalog.yaml",
        "config/routing-policy.yaml",
    ] {
        let fixture = Fixture::new(serde_json::json!({}));
        let config = fixture.config().await;
        let path = fixture.root.join("release").join(name);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(
            serve_command(&config, &Budget { allocated_bytes: 0 }).is_err(),
            "accepted changed {name}"
        );
        assert!(fixture.attempts().is_empty());
    }
}

#[tokio::test]
async fn reaped_leader_does_not_signal_recycled_group() {
    let fixture = Fixture::new(serde_json::json!({}));
    let config = Arc::new(fixture.config().await);
    let lease = Lease::acquire(&config.data.state).unwrap();
    let mut process = ManagedProcess::start(config, inputs().await.unwrap(), &lease)
        .await
        .unwrap();
    // Reap through the production path: observe the exit, then snapshot.
    process.child.start_kill().unwrap();
    process.child.wait().await.unwrap();
    process.adopt_survivors().unwrap();
    let mut foreign = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // Model a cached PGID that now names an unrelated process group.
    process.group = Some(Pid::from_raw(foreign.id().unwrap() as i32));
    // An unproven group is neither signalled nor restarted beside.
    assert!(matches!(
        process.finish().await,
        Err(SupervisorError::InstanceConflict)
    ));
    sleep(Duration::from_millis(20)).await;
    let untouched = foreign.try_wait().unwrap().is_none();
    if untouched {
        foreign.kill().await.unwrap();
    }
    assert!(
        untouched,
        "signalled a cached PGID after reaping its leader"
    );
}

#[tokio::test]
async fn symlinked_installed_files_are_rejected_before_spawn() {
    for name in [
        "idoris",
        "config/catalog.yaml",
        "config/routing-policy.yaml",
    ] {
        let fixture = Fixture::new(serde_json::json!({}));
        let config = fixture.config().await;
        let path = fixture.root.join("release").join(name);
        let target = path.with_extension("original");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
        assert!(
            serve_command(&config, &Budget { allocated_bytes: 0 }).is_err(),
            "followed {name} symlink"
        );
        assert!(fixture.attempts().is_empty());
    }
}

#[tokio::test]
async fn modified_binary_is_rejected_on_crash_restart() {
    let fixture =
        Fixture::new(serde_json::json!({"mode": "crash", "wait_for_exit": true, "after": 0.0}));
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    let path = fixture.root.join("release/idoris");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"\n# changed after first readiness\n");
    fs::write(path, bytes).unwrap();
    fixture.release_exit();
    let result = timeout(Duration::from_secs(3), supervisor.wait())
        .await
        .unwrap();
    assert!(
        matches!(result, Err(SupervisorError::Installation(crate::install::InstallError::HashMismatch(ref name))) if name == "idoris"),
        "{result:?}"
    );
    assert_eq!(fixture.attempts().len(), 1);
    assert!(!fixture.record().exists());
}

#[tokio::test]
async fn admin_rejects_unexpected_success_redirect_and_auth_errors() {
    for status in [204, 302, 401, 403] {
        let fixture = Fixture::new(serde_json::json!({"admin_status": status}));
        let result = Supervisor::start(fixture.config().await, inputs, || async {}).await;
        if matches!(status, 401 | 403) {
            assert!(matches!(result, Err(SupervisorError::Authentication)));
        } else {
            assert!(matches!(result, Err(SupervisorError::Contract)));
        }
        assert_eq!(fixture.attempts().len(), 1);
        assert!(!fixture.record().exists());
    }
}

#[tokio::test]
async fn concurrent_starts_admit_only_one_owner() {
    let fixture = Fixture::new(serde_json::json!({}));
    let first = fixture.config().await;
    let second = fixture.config().await;
    let (a, b) = tokio::join!(
        Supervisor::start(first, inputs, || async {}),
        Supervisor::start(second, inputs, || async {})
    );
    let owner = match (a, b) {
        (Ok(owner), Err(SupervisorError::InstanceConflict))
        | (Err(SupervisorError::InstanceConflict), Ok(owner)) => owner,
        _ => panic!("concurrent starts did not elect exactly one owner"),
    };
    assert_eq!(fixture.attempts().len(), 1);
    owner.stop().await.unwrap();
    assert!(!fixture.record().exists());
}

#[tokio::test]
async fn recovery_waits_for_reaping_before_checking_group() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    let lease = Lease::acquire(&fixture.root.join("state")).unwrap();
    lease.write(&record).unwrap();
    let reaper = tokio::spawn(async move {
        sleep(Duration::from_millis(60)).await;
        child.wait().await.unwrap()
    });
    let result = lease
        .recover(
            &Timings::default(),
            &CancellationToken::new(),
            &record.executable,
        )
        .await;
    reaper.await.unwrap();
    assert!(result.is_ok(), "zombie group blocked recovery: {result:?}");
    assert!(!fixture.record().exists());
}

fn workers(fixture: &Fixture) -> Vec<u32> {
    fs::read_to_string(fixture.root.join("state/workers.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["pid"].as_u64().unwrap() as u32
        })
        .collect()
}

/// A reclaimed worker is gone (or an unreaped zombie) within the bound.
async fn all_dead(pids: &[u32]) -> bool {
    let live =
        |pid: u32| ProcessRecord::capture(pid).is_ok_and(|record| record.alive().unwrap_or(true));
    timeout(Duration::from_secs(2), async {
        while pids.iter().any(|pid| live(*pid)) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}

fn kill_leftovers(pids: &[u32]) {
    for pid in pids {
        if ProcessRecord::capture(*pid).is_ok_and(|record| record.alive().unwrap_or(false)) {
            let _ = nix::sys::signal::kill(Pid::from_raw(*pid as i32), Signal::SIGKILL);
        }
    }
}

#[tokio::test]
async fn worker_forked_after_ready_is_reclaimed_when_leader_crashes() {
    let fixture = Fixture::new(
        serde_json::json!({"mode": "late_worker", "wait_for_exit": true, "after": 0.0}),
    );
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    fixture.release_exit();
    // The crash restarts; the next generation waits for a fresh release.
    timeout(Duration::from_secs(5), async {
        while fixture.attempts().len() < 2 && !supervisor_done(&supervisor) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let late = workers(&fixture);
    assert_eq!(late.len(), 1);
    let reclaimed = all_dead(&late).await;
    kill_leftovers(&late);
    let _ = supervisor.stop().await;
    assert!(
        reclaimed,
        "worker forked after ready survived the leader crash"
    );
}

fn supervisor_done(supervisor: &Supervisor) -> bool {
    supervisor.task.as_ref().is_none_or(JoinHandle::is_finished)
}

#[tokio::test]
async fn readiness_crash_reclaims_worker_before_any_retry() {
    let fixture = Fixture::new(serde_json::json!({"mode": "worker_then_crash_before_ready"}));
    let config = Arc::new(fixture.config().await);
    let lease = Lease::acquire(&config.data.state).unwrap();
    let result = ManagedProcess::start(config, inputs().await.unwrap(), &lease).await;
    assert!(
        matches!(result, Err(SupervisorError::Failed { code: None })),
        "{:?}",
        result.as_ref().err()
    );
    let survivors = workers(&fixture);
    assert_eq!(survivors.len(), 1);
    let reclaimed = all_dead(&survivors).await;
    kill_leftovers(&survivors);
    assert!(reclaimed, "readiness-phase stop left the worker running");
}

#[tokio::test]
async fn stop_reports_forced_only_after_killing_survivors() {
    let fixture = Fixture::new(
        serde_json::json!({"mode": "late_worker", "wait_for_exit": true, "after": 0.0}),
    );
    let config = Arc::new(fixture.config().await);
    let lease = Lease::acquire(&config.data.state).unwrap();
    let mut process = ManagedProcess::start(config, inputs().await.unwrap(), &lease)
        .await
        .unwrap();
    fixture.release_exit();
    timeout(Duration::from_secs(3), async {
        while workers(&fixture).is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let survivors = workers(&fixture);
    let forced = process.stop().await;
    let reclaimed = all_dead(&survivors).await;
    kill_leftovers(&survivors);
    assert!(matches!(forced, Ok(true)), "{forced:?}");
    assert!(reclaimed, "stop reported forced=true but killed nothing");
}

#[tokio::test]
async fn dead_leader_with_live_group_keeps_record() {
    let fixture = Fixture::new(serde_json::json!({}));
    // sh leads the group; its background sleep stays in it after sh exits.
    let mut leader = Command::new("/bin/sh")
        .args(["-c", "sleep 60 & read line"])
        .process_group(0)
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = leader.id().unwrap();
    let group = Pid::from_raw(pid as i32);
    timeout(Duration::from_secs(2), async {
        while ProcessRecord::group_members(group).unwrap().len() < 2 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let record = ProcessRecord::capture(pid).unwrap();
    drop(leader.stdin.take());
    leader.wait().await.unwrap();
    let lease = Lease::acquire(&fixture.root.join("state")).unwrap();
    lease.write(&record).unwrap();
    let timings = Timings {
        terminate: Duration::from_millis(100),
        ..Timings::default()
    };
    let result = lease
        .recover(&timings, &CancellationToken::new(), &record.executable)
        .await;
    let survived = group_exists(group).unwrap();
    let _ = killpg(group, Signal::SIGKILL);
    assert!(survived, "fixture group vanished early");
    assert!(
        matches!(result, Err(SupervisorError::InstanceConflict)),
        "{result:?}"
    );
    assert!(
        fixture.record().exists(),
        "cleared a record whose group lives"
    );
}

#[test]
fn zombie_only_group_is_signalled_and_gone() {
    use std::os::unix::process::CommandExt;
    // An exited, unreaped leader leaves a group that holds only a zombie.
    let mut child = std::process::Command::new("/usr/bin/true")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = Pid::from_raw(child.id() as i32);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while identity::group_has_live_member(group).unwrap() {
        assert!(std::time::Instant::now() < deadline, "leader never exited");
        std::thread::sleep(Duration::from_millis(5));
    }
    // This is the state F7 hit: macOS refuses even signal 0 with EPERM.
    // Linux delivers signals to zombies, so killpg succeeds there and the
    // group reads as existing until it is reaped; EPERM is never reached.
    #[cfg(target_os = "macos")]
    assert_eq!(killpg(group, None), Err(nix::errno::Errno::EPERM));
    let signalled = signal_group(group, Signal::SIGKILL);
    let before_reap = group_exists(group);
    child.wait().unwrap();
    let after_reap = group_exists(group);
    assert!(signalled.is_ok(), "{signalled:?}");
    #[cfg(target_os = "macos")]
    assert!(matches!(before_reap, Ok(false)), "{before_reap:?}");
    #[cfg(target_os = "linux")]
    assert!(matches!(before_reap, Ok(true)), "{before_reap:?}");
    assert!(matches!(after_reap, Ok(false)), "{after_reap:?}");
}

#[test]
fn eperm_is_harmless_only_without_a_live_member() {
    use nix::errno::Errno;
    let unreachable = || -> io::Result<bool> { panic!("only EPERM consults membership") };
    assert_eq!(
        killpg_outcome(Ok(()), unreachable).unwrap(),
        KillOutcome::Delivered
    );
    assert_eq!(
        killpg_outcome(Err(Errno::ESRCH), unreachable).unwrap(),
        KillOutcome::NoGroup
    );
    assert_eq!(
        killpg_outcome(Err(Errno::EPERM), || Ok(false)).unwrap(),
        KillOutcome::ZombieOnly
    );
    // A live member we may not signal (e.g. another UID) stays an error at
    // both call sites, which share this classification.
    let live = killpg_outcome(Err(Errno::EPERM), || Ok(true));
    assert_eq!(live.unwrap_err().raw_os_error(), Some(Errno::EPERM as i32));
    assert!(killpg_outcome(Err(Errno::EPERM), || Err(io::Error::other("scan failed"))).is_err());
    assert!(killpg_outcome(Err(Errno::EINVAL), unreachable).is_err());
}

#[test]
fn live_member_keeps_eperm_an_error() {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = Pid::from_raw(child.id() as i32);
    let live = identity::group_has_live_member(group);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(live, Ok(true)), "{live:?}");
}

#[test]
fn s1_4_health_contract_uses_only_lock_threshold() {
    let mut lock = IdorisLock::embedded().clone();
    for major in [1, 2] {
        lock.contract_major = major;
        for version in [
            "1.0.0",
            "1.0.1",
            "1.0.99",
            "1.1.0",
            "1.5.0",
            "1.9.3",
            "2.1.0",
            "1.1.0-rc1",
            "1.1.0+build",
            "invalid",
        ] {
            let mut body = healthy();
            body["contract_version"] = serde_json::json!(version);
            assert_eq!(
                validate_health(&serde_json::to_vec(&body).unwrap(), &lock).is_ok(),
                lock.check_contract(version).is_ok(),
                "major {major}, version {version}"
            );
        }
    }
}

#[test]
fn ic3a_sixth_failure_opens_circuit_without_giving_up() {
    let timings = Timings::default();
    let now = Instant::now();
    let mut policy = RestartPolicy {
        open: false,
        attempts: VecDeque::new(),
    };
    for expected in [1, 2, 4, 8, 16, 60, 60] {
        assert_eq!(
            policy.delay(now, now, &timings).unwrap(),
            Duration::from_secs(expected)
        );
    }
    assert_eq!(
        policy
            .delay(now + Duration::from_secs(600), now, &timings)
            .unwrap(),
        Duration::from_secs(60)
    );
}

#[test]
fn ic3a_exit_classification() {
    for code in [Some(0), Some(3), Some(4)] {
        assert!(!retry_exit(code));
    }
    for code in [Some(1), Some(5), None] {
        assert!(retry_exit(code));
    }
    assert!(!expected_exit(Some(1), true));
    assert!(!expected_exit(Some(5), true));
    assert!(expected_exit(Some(0), false));
}

#[tokio::test]
#[ignore = "requires AGENT24_IDORIS_S1_BIN; real unsigned iDoris v0.6.0 binary"]
async fn real_v060_launcher_discovery() {
    let binary = PathBuf::from(std::env::var_os("AGENT24_IDORIS_S1_BIN").unwrap());
    let fixture = Fixture::new(serde_json::json!({"mode":"normal"}));
    let mut config = fixture.config().await;
    config.installed =
        InstalledVersion::fixture(binary.parent().unwrap().to_path_buf(), &FIXTURE_FILES).unwrap();
    let path = discovery::path(&config.data).unwrap();
    config.data = config.data.canonical().unwrap();
    let lease = Lease::acquire(&config.data.state).unwrap();
    let mut process = ManagedProcess::start(Arc::new(config), inputs().await.unwrap(), &lease)
        .await
        .unwrap();
    println!("S1: launcher spawned; discovery accepted (0600, owner, child pid, nonce)");
    let ports = process.ports;
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let response = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/health", ports.data))
        .send()
        .await
        .unwrap();
    let health: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(health["instance_id"], record["instance_id"]);
    assert!(health.get("instance_nonce").is_none());
    println!(
        "S1: /health instance_id matches; phase={}, ready={}",
        health["phase"], health["ready"]
    );
    let config = process.config.clone();
    process.signal_owned_group(Signal::SIGKILL).unwrap();
    assert!(!process.child.wait().await.unwrap().success());
    process.adopt_survivors().unwrap();
    process.finish().await.unwrap();
    lease.clear().unwrap();
    assert!(path.exists());
    let mut process = ManagedProcess::start(config, inputs().await.unwrap(), &lease)
        .await
        .unwrap();
    assert_ne!(
        process.instance_id.as_deref(),
        record["instance_id"].as_str()
    );
    println!("S1: SIGKILL stale discovery replaced; new generation verified");
    assert!(!process.stop().await.unwrap());
    let status = process.child.try_wait().unwrap().unwrap();
    assert_eq!(status.code(), Some(0));
    lease.clear().unwrap();
    assert!(!path.exists());
    println!("S1: SIGTERM exit code=0; discovery removed");
}

#[tokio::test]
async fn startup_grace_then_only_the_sixth_failed_probe_stops_the_child() {
    let fixture = Fixture::new(serde_json::json!({"mode":"fail_probes"}));
    let mut config = fixture.config().await;
    config.timings.startup_grace = Duration::from_secs(1);
    config.timings.liveness = Duration::from_millis(30);
    config.timings.restart_delays = [Duration::from_secs(3); 3];
    let supervisor = Supervisor::start(config, inputs, || async {})
        .await
        .unwrap();
    let mut status = supervisor.runtime_status();
    let probes = fixture.root.join("state/failed-probes");
    sleep(Duration::from_millis(400)).await;
    assert!(!probes.exists());
    assert!(*supervisor.accepting_requests().borrow());
    timeout(
        Duration::from_secs(10),
        status.wait_for(|s| s.next_retry_at.is_some()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fs::read(probes).unwrap(), b"xxxxxx");
    assert_eq!(status.borrow().hangs, 1);
    assert_eq!(status.borrow().crashes, 0);
    assert!(!*supervisor.accepting_requests().borrow());
    supervisor.stop().await.unwrap();
    assert_eq!(fixture.attempts().len(), 1);
}

impl Fixture {
    async fn recover_after(&self, config: StartConfig, failures: usize) -> Supervisor {
        let scenario = self.root.join("components/scenario.json");
        let mut launches = 0;
        let supervisor = timeout(
            Duration::from_secs(30),
            Supervisor::start(
                config,
                move || {
                    if launches == failures {
                        fs::write(&scenario, "{}").unwrap();
                    }
                    launches += 1;
                    inputs()
                },
                || async {},
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(*supervisor.accepting_requests().borrow());
        assert_eq!(self.attempts().len(), failures + 1);
        supervisor
    }
}

#[tokio::test]
async fn watchdog_initial_missing_components_returns_io_error() {
    let fixture = Fixture::new(serde_json::json!({}));
    let config = fixture.config().await;
    fs::rename(fixture.root.join("components"), fixture.root.join("moved")).unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let result = Supervisor::start(
        config,
        move || {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    inputs().await
                } else {
                    Err(SupervisorError::Configuration)
                }
            }
        },
        || async {},
    )
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(matches!(result, Err(SupervisorError::Io(e)) if e.kind() == io::ErrorKind::NotFound));
}

#[tokio::test]
async fn initial_timeout_retries_until_ready() {
    let fixture = Fixture::new(serde_json::json!({"http_status": 503}));
    let mut config = fixture.config().await;
    config.timings.ready = Duration::from_secs(3);
    let supervisor = fixture.recover_after(config, 1).await;
    assert!(
        fs::read_to_string(fixture.root.join("logs/idoris.log"))
            .unwrap()
            .contains("readiness timeout")
    );
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn initial_health_and_admin_5xx_wait_for_the_same_child() {
    let fixture = Fixture::new(serde_json::json!({
        "mode": "warming_up", "first_health": 503, "first_admin": 500
    }));
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    assert!(*supervisor.accepting_requests().borrow());
    assert_eq!(fixture.attempts().len(), 1);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn restart_timeout_retries_until_ready() {
    let fixture = Fixture::new(serde_json::json!({"mode":"crash", "wait_for_exit":true}));
    let mut config = fixture.config().await;
    config.timings.ready = Duration::from_secs(3);
    let supervisor = Supervisor::start(config, inputs, || async {})
        .await
        .unwrap();
    let mut accepting = supervisor.accepting_requests();
    fixture.scenario(serde_json::json!({"http_status":503}));
    fixture.release_exit();
    timeout(Duration::from_secs(20), async {
        accepting.wait_for(|ready| !*ready).await.unwrap();
        while fixture.attempts().len() < 2 {
            sleep(Duration::from_millis(10)).await;
        }
        fixture.scenario(serde_json::json!({}));
        accepting.wait_for(|ready| *ready).await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(fixture.attempts().len(), 3);
    let status = supervisor.runtime_status();
    assert!(status.borrow().next_retry_at.is_none());
    assert_eq!(status.borrow().crashes, 1);
    assert!(
        fs::read_to_string(fixture.root.join("logs/idoris.log"))
            .unwrap()
            .contains("readiness timeout")
    );
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn ic3a_hung_health_restarts_and_counts_separately() {
    let fixture = Fixture::new(serde_json::json!({}));
    let mut config = fixture.config().await;
    config.timings.startup_grace = Duration::ZERO;
    config.timings.liveness = Duration::from_millis(30);
    config.timings.health_request = Duration::from_millis(500);
    let supervisor = Supervisor::start(config, inputs, || async {})
        .await
        .unwrap();
    let status = supervisor.runtime_status();
    fs::write(fixture.root.join("state/hang-health"), "hang").unwrap();
    timeout(Duration::from_secs(5), async {
        while status.borrow().hangs == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    fs::remove_file(fixture.root.join("state/hang-health")).unwrap();
    timeout(Duration::from_secs(20), async {
        while fixture.attempts().len() < 2 || status.borrow().ports.is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status.borrow().crashes, 0);
    assert_eq!(status.borrow().hangs, 1);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn ic3a_orphan_expiry_stops_without_crash_accounting() {
    let fixture = Fixture::new(
        serde_json::json!({"mode":"exit_after_ready", "code":4, "wait_for_exit":true, "after":0.0}),
    );
    let supervisor = Supervisor::start(fixture.config().await, inputs, || async {})
        .await
        .unwrap();
    let status = supervisor.runtime_status();
    fixture.release_exit();
    timeout(Duration::from_secs(5), supervisor.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.borrow().crashes, 0);
    assert_eq!(fixture.attempts().len(), 1);
}

#[tokio::test]
#[ignore = "requires AGENT24_IDORIS_S2_BIN and AGENT24_DEV_ALLOW_UNSIGNED_IDORIS=1 for iDoris v0.6.0"]
async fn real_v060_register_and_adopt() {
    let binary = PathBuf::from(std::env::var_os("AGENT24_IDORIS_S2_BIN").unwrap());
    assert_eq!(
        std::env::var("AGENT24_DEV_ALLOW_UNSIGNED_IDORIS").as_deref(),
        Ok("1")
    );
    // Keep canonical paths below HOME: macOS /tmp and /var are symlinks.
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let temp = tempfile::Builder::new()
        .prefix("ic3b-")
        .tempdir_in(repository)
        .unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    assert!(root.starts_with(fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap()));
    fs::create_dir_all(root.join("components")).unwrap();
    let config = || {
        let installed =
            InstalledVersion::fixture(binary.parent().unwrap().to_path_buf(), &FIXTURE_FILES)
                .unwrap();
        let components = ComponentsDir::new(&root, &root.join("components")).unwrap();
        let mut config = StartConfig::new(
            installed,
            components,
            DataPaths {
                db: root.join("idoris.sqlite3"),
                state: root.join("state"),
            },
        )
        .unwrap();
        config.log_dir = root.join("logs");
        config
    };
    let mut first = Supervisor::start(config(), inputs, || async {})
        .await
        .unwrap();
    let path = root.join("run/idoris.json");
    let discovered = discovery::read_any(&path).unwrap();
    let pid = discovered.pid;
    println!(
        "S2 discovery: version={}, contract={}",
        discovered.version, discovered.contract_version
    );
    struct Cleanup(u32);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = nix::sys::signal::kill(Pid::from_raw(self.0 as i32), Signal::SIGKILL);
        }
    }
    let cleanup = Cleanup(pid);
    timeout(Duration::from_secs(10), async {
        let mut updates = first.runtime_status();
        while !updates.borrow_and_update().registered {
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let instance = first.runtime_status().borrow().instance_id.clone().unwrap();
    let old_token = first.initial_admin.clone();
    println!("S2: registered pid={pid}");
    // Abort the host task to simulate agent24d death, rather than graceful stop.
    let task = first.task.take().unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(first);
    let adopted = Supervisor::start(config(), inputs, || async {})
        .await
        .unwrap();
    assert_eq!(discovery::read_any(&path).unwrap().pid, pid);
    let status = adopted.runtime_status().borrow().clone();
    assert!(status.registered);
    assert_eq!(status.instance_id.as_deref(), Some(instance.as_str()));
    assert_ne!(adopted.initial_admin.as_str(), old_token.as_str());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!(
        "http://127.0.0.1:{}/admin/api/v1/status",
        status.ports.unwrap().admin
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(old_token.as_str())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(adopted.initial_admin.as_str())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    println!("S2: same pid adopted; old Admin token rejected; rotated token works");
    adopted.stop().await.unwrap();
    std::mem::forget(cleanup);
}

#[tokio::test]
async fn admin_token_is_never_sent_to_an_unowned_discovered_listener() {
    use std::sync::atomic::AtomicBool;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture = Fixture::new(serde_json::json!({
        "discovery_admin_port": listener.local_addr().unwrap().port()
    }));
    let saw_request = Arc::new(AtomicBool::new(false));
    let observed = saw_request.clone();
    let foreign = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(move || {
                let observed = observed.clone();
                async move {
                    observed.store(true, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        )
        .await
        .unwrap();
    });
    let mut config = fixture.config().await;
    // Platforms without port ownership support still exercise the rejection.
    #[cfg(not(target_os = "macos"))]
    {
        config.port_ownership = Some(false);
    }
    config.timings.ready = Duration::from_secs(5);
    let started = start_once(config).await;
    foreign.abort();
    assert!(matches!(started, Err(SupervisorError::StartupTimeout)));
    assert_eq!(fixture.attempts().len(), 1);
    assert!(!saw_request.load(Ordering::SeqCst));
}

async fn check_drop(register_socket: bool, survives: bool) {
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::new(serde_json::json!({}));
    let mut config = fixture.config().await;
    if register_socket {
        config.register_socket = Some(fixture.root.join("register.sock"));
    }
    let token = Arc::new(Zeroizing::new("a".repeat(64)));
    let output = logs::Output::new(&config.log_dir, None, token.clone()).unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    let process = ManagedProcess {
        ports: config.ports,
        discovery: discovery::path(&config.data).unwrap(),
        instance_id: None,
        group: Some(Pid::from_raw(record.pid as i32)),
        child: ProcessHandle::Orphan {
            record,
            exited: false,
        },
        members: Vec::new(),
        adopted: false,
        config: Arc::new(config),
        output,
        _admin: token,
    };
    drop(process);
    let exited = timeout(Duration::from_millis(200), child.wait()).await;
    if survives {
        let alive = exited.is_err();
        if alive {
            child.kill().await.unwrap();
        }
        assert!(alive, "Drop killed a launcher with an armed orphan timer");
    } else {
        assert_eq!(
            exited
                .expect("Drop left the process alive")
                .unwrap()
                .signal(),
            Some(libc::SIGKILL)
        );
    }
}

#[tokio::test]
async fn ic3b_drop_preserves_registered_launcher() {
    check_drop(true, true).await;
}

#[tokio::test]
async fn ic3b_drop_kills_launcher_without_register_socket() {
    check_drop(false, false).await;
}

/// Child process for `ic3b_adoption_requires_launch`; never runs on its own.
#[test]
#[ignore]
fn ic3b_sleeper() {
    std::thread::sleep(Duration::from_secs(60));
}

#[tokio::test]
async fn ic3b_adoption_requires_launch() {
    let fixture = Fixture::new(serde_json::json!({}));
    // macOS kills a system binary copied off the system volume; the linker-signed
    // test executable runs from anywhere.
    fs::copy(
        std::env::current_exe().unwrap(),
        fixture.root.join("release/idoris"),
    )
    .unwrap();
    let config = Arc::new(fixture.config().await);
    let mut child = Command::new(config.installed.binary())
        .args(["--ignored", "--exact", "supervisor::tests::ic3b_sleeper"])
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = ProcessRecord::capture(child.id().unwrap()).unwrap();
    let lease = Lease::acquire(&config.data.state).unwrap();
    lease.write(&record).unwrap();
    assert!(
        lease
            .adoptable(&config.installed.binary(), record.pid)
            .is_some()
    );
    let path = discovery::path(&config.data).unwrap();
    let mut discovery = serde_json::json!({"schema":1,"service":"idoris","pid":record.pid,"instance_nonce":"a".repeat(64),"instance_id":"missing-launch","data_port":1234,"admin_port":1235,"started_at_ms":record.start_time / 1000});
    for has_launch in [false, true] {
        if has_launch {
            discovery["launch"] = serde_json::json!({});
        }
        fs::write(&path, discovery.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // A present launch reaches refresh; a missing launch must fail closed first.
        let result = try_adopt(&config, &lease, &mut || async {
            Err(SupervisorError::Configuration)
        })
        .await;
        assert!(if has_launch {
            matches!(result, Err(SupervisorError::Configuration))
        } else {
            matches!(result, Ok(None))
        });
    }
    child.kill().await.unwrap();
}

#[test]
fn ic3b_unsupported_ownership_fails_closed_outside_tests() {
    let unsupported = || Err(io::Error::from(io::ErrorKind::Unsupported));
    assert!(!ownership_verdict(unsupported(), false));
    assert!(ownership_verdict(unsupported(), true));
    assert!(ownership_verdict(Ok(true), false));
    assert!(!ownership_verdict(Ok(false), true));
    assert!(!ownership_verdict(Err(io::Error::other("x")), true));
}
