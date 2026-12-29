//! COMPONENT-SPEC-v1 甲.7 J-10: restart after a crash, and the process a previous kernel
//! left behind, with fixture components only. Processes are signalled by pid only.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{
    ComponentState, ResidentComponent,
    resident::{IDLE_STOPPED, RESTART_GAVE_UP, RESTARTING, RestartPolicy, UsageTiming},
};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/python.rs"]
mod python;

use fixture::{
    Fixture, Spec, alive, answers, crash_after, fixture_with, registry_at, server, wait_state,
};

/// Short waits so a test sees several restarts; the limit is three failures in a row.
const FAST_RESTART: RestartPolicy = RestartPolicy {
    backoff_first: Duration::from_millis(100),
    backoff_max: Duration::from_millis(400),
    max_failures: 3,
    stable_after: Duration::from_secs(60),
};

const FAST_IDLE: UsageTiming = UsageTiming {
    idle_after: Duration::from_millis(600),
    lease_ttl: Duration::from_secs(30),
};

async fn restarting_fixture(specs: &[Spec], timing: Option<UsageTiming>) -> Fixture {
    fixture_with(specs, timing, |registry| {
        registry.set_restart_policy(FAST_RESTART);
    })
    .await
}

fn kill9(pid: i32) {
    kill_process(Pid::from_raw(pid).unwrap(), Signal::KILL).unwrap();
}

/// Poll until the component's reason is `reason`, for at most 30 seconds.
async fn wait_reason(component: &ResidentComponent, reason: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while component.status().reason.as_deref() != Some(reason) {
        assert!(
            Instant::now() < deadline,
            "still {:?}, wanted reason {reason}",
            component.status()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Poll until `id` has run `count` times, for at most 30 seconds.
async fn wait_runs(fixture: &Fixture, id: &str, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while fixture.pids(id).len() < count {
        assert!(
            Instant::now() < deadline,
            "{id} ran {} times, wanted {count}",
            fixture.pids(id).len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Longer than every backoff of [`FAST_RESTART`] together.
const QUIET: Duration = Duration::from_millis(1500);

async fn shutdown(fixture: &Fixture) {
    fixture
        .registry
        .shutdown(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_component_killed_after_ready_is_restarted() {
    let fixture = restarting_fixture(
        &[Spec {
            start: Some("background"),
            ..Spec::new("bg", server())
        }],
        None,
    )
    .await;
    let component = fixture.get("bg");
    for handle in fixture.registry.start_background() {
        handle.await.unwrap();
    }
    assert_eq!(component.status().state, ComponentState::Ready);
    let first = fixture.pids("bg")[0];

    kill9(first);
    wait_runs(&fixture, "bg", 2).await;
    wait_state(&component, ComponentState::Ready).await;
    let status = component.status();
    assert_eq!(status.reason, None);
    assert!(answers(status.port.unwrap()).await);
    assert!(!alive(first));
    assert_eq!(fixture.alive("bg").len(), 1);

    shutdown(&fixture).await;
    assert!(fixture.alive("bg").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_in_a_row_end_in_failed_until_the_next_explicit_start() {
    let fixture = restarting_fixture(
        &[Spec {
            start: Some("background"),
            ..Spec::new("loop", crash_after(2))
        }],
        None,
    )
    .await;
    let component = fixture.get("loop");
    component.start().await.unwrap();

    // Crash 1 and 2 are restarted; crash 3 is the limit.
    wait_reason(&component, RESTART_GAVE_UP).await;
    assert_eq!(component.status().state, ComponentState::Failed);
    assert_eq!(fixture.pids("loop").len(), 3);
    tokio::time::sleep(QUIET).await;
    assert_eq!(fixture.pids("loop").len(), 3, "restarted after giving up");
    assert_eq!(component.status().reason.as_deref(), Some(RESTART_GAVE_UP));

    // An explicit start runs it again, and the count starts over.
    let status = component.start().await.unwrap();
    assert_eq!(status.state, ComponentState::Ready);
    assert_eq!(fixture.pids("loop").len(), 4);
    wait_runs(&fixture, "loop", 5).await;

    shutdown(&fixture).await;
    assert!(fixture.alive("loop").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_stop_is_not_restarted() {
    let fixture = restarting_fixture(&[Spec::new("idle", server())], Some(FAST_IDLE)).await;
    let component = fixture.get("idle");
    let lease = component.ensure(None).unwrap().lease.unwrap();
    wait_state(&component, ComponentState::Ready).await;
    component.release_lease(&lease);

    let deadline = Instant::now() + Duration::from_secs(10);
    while fixture.registry.stop_idle().await == 0 {
        assert!(Instant::now() < deadline, "never idle-stopped");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(component.status().state, ComponentState::Stopped);
    tokio::time::sleep(QUIET).await;
    let status = component.status();
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Stopped, Some(IDLE_STOPPED))
    );
    assert_eq!(fixture.pids("idle").len(), 1);
    assert!(fixture.alive("idle").is_empty());
    shutdown(&fixture).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_on_demand_crash_restarts_only_while_someone_holds_a_lease() {
    let fixture = restarting_fixture(&[Spec::new("od", server())], None).await;
    let component = fixture.get("od");
    let lease = component.ensure(None).unwrap().lease.unwrap();
    wait_state(&component, ComponentState::Ready).await;

    // Held: restarted.
    kill9(fixture.pids("od")[0]);
    wait_runs(&fixture, "od", 2).await;
    wait_state(&component, ComponentState::Ready).await;

    // Released: left for the next ensure.
    component.release_lease(&lease);
    kill9(fixture.pids("od")[1]);
    wait_state(&component, ComponentState::Failed).await;
    tokio::time::sleep(QUIET).await;
    let status = component.status();
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Failed, Some("the process exited"))
    );
    assert_eq!(fixture.pids("od").len(), 2);
    assert!(fixture.alive("od").is_empty());
    shutdown(&fixture).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_the_kernel_asked_for_is_not_restarted() {
    let fixture = restarting_fixture(
        &[Spec {
            start: Some("background"),
            ..Spec::new("bg", server())
        }],
        None,
    )
    .await;
    let component = fixture.get("bg");
    component.start().await.unwrap();
    let status = component.stop().await.unwrap();
    assert_eq!(status.state, ComponentState::Stopped);
    tokio::time::sleep(QUIET).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("bg").len(), 1);
    assert!(fixture.alive("bg").is_empty());
    assert!(!fixture.root.join("bg/process.json").exists());

    // Shutdown with a running background component: stopped, not restarted.
    component.start().await.unwrap();
    shutdown(&fixture).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("bg").len(), 2);
    assert!(fixture.alive("bg").is_empty());
}

/// A process group leader that blocks until its stdin closes, started from `exe`.
struct Leftover {
    pid: i32,
    _stdin: std::process::ChildStdin,
}

fn spawn_leftover(exe: &Path) -> Leftover {
    // Linux refuses to exec a file some process still holds open for writing
    // (ETXTBSY). A test running in parallel that forks while this test's copy of
    // `exe` was being written inherits that descriptor until its own exec, so
    // the first attempts here can fail; the window is a few milliseconds.
    let mut attempt = 0;
    let mut child = loop {
        match Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => break child,
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 50 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => panic!("spawn {}: {err}", exe.display()),
        }
    };
    let stdin = child.stdin.take().unwrap();
    let pid = i32::try_from(child.id()).unwrap();
    // Reaped here once it exits, the way init reaps an orphan.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Leftover { pid, _stdin: stdin }
}

fn write_record(base: &Path, pid: i32, start: (u64, u64), exe: &Path) {
    let record = serde_json::json!({
        "pid": pid, "pgid": pid,
        "start_sec": start.0, "start_usec": start.1,
        "exe": fs::canonicalize(exe).unwrap(),
    });
    fs::write(base.join("process.json"), record.to_string()).unwrap();
}

fn start_of(pid: i32) -> (u64, u64) {
    let start = agent24_os_proc::start_time(pid).unwrap();
    (start.sec, start.usec)
}

async fn wait_gone(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while agent24_os_proc::is_alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_registry_ends_the_process_the_previous_kernel_left() {
    let specs = [Spec::new("left", server())];
    let fixture = fixture_with(&specs, None, |_| {}).await;
    let base = fixture.root.join("left");
    // An earlier version's executable in this component's releases/, still running.
    let old = base.join("releases/0.9.0");
    fs::create_dir_all(&old).unwrap();
    let exe = old.join("fake-server");
    fs::copy(env!("CARGO_BIN_EXE_component-install-child"), &exe).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let leftover = spawn_leftover(&exe);
    write_record(&base, leftover.pid, start_of(leftover.pid), &exe);
    assert!(agent24_os_proc::is_alive(leftover.pid));

    let registry = registry_at(&fixture.root, &specs);
    assert!(wait_gone(leftover.pid).await, "the leftover still runs");
    assert!(!base.join("process.json").exists());

    // Started again: one copy, and it has its own record.
    let component = registry.get("left").unwrap().clone();
    component.start().await.unwrap();
    assert_eq!(fixture.alive("left").len(), 1);
    assert!(!agent24_os_proc::is_alive(leftover.pid));
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(base.join("process.json")).unwrap()).unwrap();
    assert_eq!(record["pid"], fixture.alive("left")[0]);
    registry
        .shutdown(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    assert!(fixture.alive("left").is_empty());
    assert!(!base.join("process.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_whose_pid_is_someone_else_only_loses_the_record() {
    let specs = [Spec::new("reuse", server())];
    let fixture = fixture_with(&specs, None, |_| {}).await;
    let base = fixture.root.join("reuse");
    let ours = base.join("releases/1.0.0/fake-server");
    let stranger = spawn_leftover(Path::new("/bin/cat"));

    // The start time does not match.
    let (sec, usec) = start_of(stranger.pid);
    write_record(&base, stranger.pid, (sec.saturating_sub(7), usec), &ours);
    drop(registry_at(&fixture.root, &specs));
    assert!(!base.join("process.json").exists());
    assert!(
        agent24_os_proc::is_alive(stranger.pid),
        "killed on a start-time mismatch"
    );

    // Start time and group match, the executable does not.
    write_record(&base, stranger.pid, (sec, usec), &ours);
    drop(registry_at(&fixture.root, &specs));
    assert!(!base.join("process.json").exists());
    assert!(
        agent24_os_proc::is_alive(stranger.pid),
        "killed on an executable mismatch"
    );

    // Everything matches but the executable is outside releases/: not ours either.
    write_record(&base, stranger.pid, (sec, usec), Path::new("/bin/cat"));
    drop(registry_at(&fixture.root, &specs));
    assert!(!base.join("process.json").exists());
    assert!(
        agent24_os_proc::is_alive(stranger.pid),
        "killed outside releases/"
    );

    kill9(stranger.pid);
    assert!(wait_gone(stranger.pid).await);
}

/// A wait long enough to stop the component inside it.
const SLOW_RESTART: RestartPolicy = RestartPolicy {
    backoff_first: Duration::from_secs(2),
    backoff_max: Duration::from_secs(2),
    max_failures: 3,
    stable_after: Duration::from_secs(60),
};

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_a_restart_is_due_calls_it_off() {
    let fixture = fixture_with(
        &[Spec {
            start: Some("background"),
            ..Spec::new("bg", server())
        }],
        None,
        |registry| registry.set_restart_policy(SLOW_RESTART),
    )
    .await;
    let component = fixture.get("bg");

    // By hand.
    component.start().await.unwrap();
    kill9(fixture.pids("bg")[0]);
    wait_reason(&component, RESTARTING).await;
    let status = component.stop().await.unwrap();
    assert_eq!(
        (status.state, status.reason),
        (ComponentState::Stopped, None)
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("bg").len(), 1, "a process came back");
    assert!(fixture.alive("bg").is_empty());

    // At shutdown.
    component.start().await.unwrap();
    kill9(fixture.pids("bg")[1]);
    wait_reason(&component, RESTARTING).await;
    shutdown(&fixture).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("bg").len(), 2, "a process came back");
    assert!(fixture.alive("bg").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_while_a_stop_waits_for_the_lock_is_not_restarted() {
    let fixture = restarting_fixture(
        &[Spec {
            start: Some("background"),
            ..Spec::new("bg", server())
        }],
        None,
    )
    .await;
    let component = fixture.get("bg");
    component.start().await.unwrap();

    // The stop queues on the lifecycle lock first; the restart, which needs the same
    // lock, queues behind it (the lock is first come, first served).
    let hold = component.hold_lifecycle_for_test().await;
    let stopping = {
        let component = component.clone();
        tokio::spawn(async move { component.stop().await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    kill9(fixture.pids("bg")[0]);
    wait_reason(&component, RESTARTING).await;
    // Past the backoff: the restart is waiting for the lock too.
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(hold);

    let status = stopping.await.unwrap().unwrap();
    assert_eq!(status.state, ComponentState::Stopped);
    tokio::time::sleep(QUIET).await;
    assert_eq!(component.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("bg").len(), 1, "a process came back");
    assert!(fixture.alive("bg").is_empty());
    shutdown(&fixture).await;
}

/// Review of #2408, item 1 (J-18): the restart after a crash is the kernel's own start
/// and never downloads. With the verified archive gone it ends at once as `failed` +
/// `download_failed` (no further tries: none would find an archive), with the log line
/// saying why, and the address is never dialled.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_after_a_crash_does_not_download_a_lost_archive() {
    let fixture = restarting_fixture(
        &[Spec {
            start: Some("background"),
            contract: fixture::LockContract::Absent,
            ..Spec::new("bg", server())
        }],
        None,
    )
    .await;
    let component = fixture.get("bg");
    component.start().await.unwrap();
    let first = fixture.pids("bg")[0];
    fs::remove_dir_all(fixture.root.join("bg/cache")).unwrap();

    kill9(first);
    wait_reason(&component, "download_failed").await;
    tokio::time::sleep(QUIET).await;
    let status = component.status();
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Failed, Some("download_failed"))
    );
    let log = fs::read_to_string(fixture.root.join("bg/component.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("start failed"))
            .count(),
        1,
        "tried again without an archive: {log}"
    );
    println!(
        "restart without the archive: {:?}",
        log.lines()
            .filter(|line| line.contains("start failed"))
            .collect::<Vec<_>>()
    );
    assert!(log.contains("not downloaded: nobody asked"), "{log}");
    assert_eq!(fixture.pids("bg").len(), 1, "restarted without its archive");
    assert!(
        !fixture
            .root
            .join("bg/cache")
            .join("bg-v1.0.0.tar.gz.part")
            .exists()
    );

    shutdown(&fixture).await;
}
