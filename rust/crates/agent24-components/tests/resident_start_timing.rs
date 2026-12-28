//! COMPONENT-SPEC-v1 甲.9: when a lock-run component's process exists is decided by the
//! lock's `start` and nothing else. These tests read this test process's own child
//! table, so they run one at a time.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::ComponentState;
use std::time::{Duration, Instant};

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/python.rs"]
mod python;

use fixture::{Spec, failing, fixture, server, slow, wait_state};

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Direct children of this test process that are still alive (`pgrep` itself has
/// exited by the time its output is read).
fn children() -> Vec<i32> {
    let output = std::process::Command::new("pgrep")
        .args(["-P", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.trim().parse().unwrap())
        .filter(|pid| fixture::alive(*pid))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_background_components_start_and_nobody_waits_for_them() {
    let _one = ONE_AT_A_TIME.lock().await;
    let before = children();
    let fixture = fixture(
        &[
            // Declares nothing: on demand.
            Spec::new("lazy", server()),
            Spec {
                start: Some("on_demand"),
                ..Spec::new("asked", server())
            },
            // Ready only after 30 seconds.
            Spec {
                start: Some("background"),
                ..Spec::new("eager", slow(30))
            },
        ],
        None,
    )
    .await;
    // Installed, registered, and still no process: what a ready kernel looks like
    // before the scheduling step.
    assert_eq!(children(), before);

    let began = Instant::now();
    let handles = fixture.registry.start_background();
    // The step the kernel runs after its ready line returns at once.
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(handles.len(), 1);

    let eager = fixture.get("eager");
    wait_state(&eager, ComponentState::Starting).await;
    while fixture.pids("eager").is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Well inside the 30 seconds: the background one is running and not ready, and it
    // is the only new child.
    assert!(
        began.elapsed() < Duration::from_secs(20),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(eager.status().state, ComponentState::Starting);
    let started: Vec<i32> = children()
        .into_iter()
        .filter(|pid| !before.contains(pid))
        .collect();
    assert_eq!(started, fixture.pids("eager"));
    for id in ["lazy", "asked"] {
        assert!(fixture.pids(id).is_empty(), "{id} was started");
        assert_eq!(fixture.get(id).status().state, ComponentState::Installed);
    }

    // End the slow start by its own pid instead of waiting 30 seconds for it.
    let leader = rustix::process::Pid::from_raw(fixture.pids("eager")[0]).unwrap();
    rustix::process::kill_process_group(leader, rustix::process::Signal::KILL).unwrap();
    for handle in handles {
        handle.await.unwrap();
    }
    assert_eq!(eager.status().state, ComponentState::Failed);
    assert_eq!(children(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_background_start_failing_does_not_stop_another() {
    let _one = ONE_AT_A_TIME.lock().await;
    let background = |id, script| Spec {
        start: Some("background"),
        ..Spec::new(id, script)
    };
    let fixture = fixture(
        &[
            background("broken", failing()),
            background("sound", server()),
            // Background, and not installed: nothing to start, and no install either.
            Spec {
                install: false,
                ..background("missing", server())
            },
        ],
        None,
    )
    .await;
    for handle in fixture.registry.start_background() {
        handle.await.unwrap();
    }
    assert_eq!(fixture.get("broken").status().state, ComponentState::Failed);
    let sound = fixture.get("sound").status();
    assert_eq!(sound.state, ComponentState::Ready);
    assert!(fixture::answers(sound.port.unwrap()).await);
    assert_eq!(
        fixture.get("missing").status().state,
        ComponentState::Absent
    );

    fixture
        .registry
        .shutdown(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    assert!(fixture.alive("sound").is_empty());
}
