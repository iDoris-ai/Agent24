//! COMPONENT-SPEC-v1 甲.9: `ensure`, the `starting` answer, use leases and the idle stop
//! of `on_demand` components, with fixture components only.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{
    ComponentState,
    lock::Localized,
    resident::{CallRefused, ContentCatalog, ContentItem, EnsureState, IDLE_STOPPED, UsageTiming},
};
use std::time::{Duration, Instant};

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/python.rs"]
mod python;

use fixture::{Fixture, Spec, answers, fixture, fixture_with, server, slow, stubborn, wait_state};

/// Short enough to watch an idle stop, long enough that a renewing holder never
/// misses a beat on a loaded machine.
const FAST: UsageTiming = UsageTiming {
    idle_after: Duration::from_millis(600),
    lease_ttl: Duration::from_millis(1500),
};

/// Run the idle pass until it stops `id`, for at most `within`.
async fn stops_within(fixture: &Fixture, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if fixture.registry.stop_idle().await > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Run the idle pass for `during` and report whether it ever stopped something.
async fn stops_during(fixture: &Fixture, during: Duration, mut each: impl FnMut()) -> bool {
    let deadline = Instant::now() + during;
    while Instant::now() < deadline {
        each();
        if fixture.registry.stop_idle().await > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn ensure_answers_not_installed_starting_and_ready_without_waiting() {
    let fixture = fixture(
        &[
            Spec {
                ui: Some("/reader/"),
                ..Spec::new("demo", slow(2))
            },
            Spec {
                install: false,
                ..Spec::new("absent", server())
            },
        ],
        None,
    )
    .await;

    // Not installed: said so, no lease, and nothing was installed or started.
    let absent = fixture.get("absent");
    let answer = absent.ensure(None).unwrap();
    assert_eq!(answer.state, EnsureState::NotInstalled);
    assert_eq!(
        (answer.started, &answer.lease, &answer.ui),
        (false, &None, &None)
    );
    assert_eq!(absent.status().state, ComponentState::Absent);
    assert_eq!(absent.begin_call().err(), Some(CallRefused::NotRunning));

    // Installed and not running: the start is triggered and the answer is immediate.
    let demo = fixture.get("demo");
    let began = Instant::now();
    let first = demo.ensure(None).unwrap();
    assert!(
        began.elapsed() < Duration::from_millis(500),
        "{:?}",
        began.elapsed()
    );
    assert_eq!((first.state, first.started), (EnsureState::Starting, true));
    assert_eq!(first.ui, None);
    assert_eq!(first.lease_ttl_seconds, Some(150));
    let lease = first.lease.unwrap();

    // Already starting: the same answer, and no second start.
    wait_state(&demo, ComponentState::Starting).await;
    let second = demo.ensure(Some(&lease)).unwrap();
    assert_eq!(
        (second.state, second.started),
        (EnsureState::Starting, false)
    );
    assert_eq!(second.lease.as_deref(), Some(lease.as_str()));
    let status = demo.status();
    assert_eq!(
        (status.state, &status.ui),
        (ComponentState::Starting, &None)
    );
    // A forwarded call is refused as `starting` at once, not held until a timeout.
    let asked = Instant::now();
    let refused = demo.begin_call().err();
    assert!(
        asked.elapsed() < Duration::from_millis(200),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(refused, Some(CallRefused::Starting));
    assert_eq!(CallRefused::Starting.code(), "starting");

    // Ready: said so, with the interface address built from the lock and the port.
    wait_state(&demo, ComponentState::Ready).await;
    let ready = demo.ensure(Some(&lease)).unwrap();
    assert_eq!((ready.state, ready.started), (EnsureState::Ready, false));
    let port = demo.status().port.unwrap();
    let url = format!("http://127.0.0.1:{port}/reader/");
    assert_eq!(ready.ui.unwrap().url, url);
    assert_eq!(demo.status().ui.unwrap().url, url);
    assert_eq!(demo.begin_call().unwrap().port(), port);
    assert_eq!(fixture.pids("demo").len(), 1);

    // Stopped: the address is gone again.
    demo.stop().await.unwrap();
    assert_eq!(demo.status().ui, None);
    assert_eq!(demo.release_lease(&lease).state, EnsureState::NotRunning);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_lease_keeps_it_running_and_releasing_it_lets_it_stop() {
    // The lease outlives the whole test by far: only the release can end it.
    let timing = UsageTiming {
        idle_after: FAST.idle_after,
        lease_ttl: Duration::from_secs(600),
    };
    let fixture = fixture(&[Spec::new("demo", server())], Some(timing)).await;
    let demo = fixture.get("demo");
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;
    let port = demo.status().port.unwrap();

    // Held and renewed for four idle times: never stopped.
    let renewed = stops_during(&fixture, FAST.idle_after * 4, || {
        assert_eq!(demo.ensure(Some(&lease)).unwrap().state, EnsureState::Ready);
    })
    .await;
    assert!(!renewed, "stopped under a renewed lease");
    assert_eq!(demo.status().state, ComponentState::Ready);

    // Released: stopped once the idle time has passed, not before.
    let released = Instant::now();
    assert_eq!(demo.release_lease(&lease).state, EnsureState::Ready);
    assert_eq!(fixture.registry.stop_idle().await, 0);
    assert!(stops_within(&fixture, Duration::from_secs(10)).await);
    assert!(
        released.elapsed() >= FAST.idle_after,
        "{:?}",
        released.elapsed()
    );
    let status = demo.status();
    assert_eq!(status.state, ComponentState::Stopped);
    assert_eq!(status.reason.as_deref(), Some(IDLE_STOPPED));
    assert_eq!((status.port, status.ui), (None, None));
    assert!(fixture.alive("demo").is_empty());
    assert!(!answers(port).await);

    // Control: a second lease that is never released keeps it up, however long the
    // idle pass runs, so it was the release above that let it stop.
    let kept = demo.ensure(None).unwrap();
    assert_eq!((kept.state, kept.started), (EnsureState::Starting, true));
    wait_state(&demo, ComponentState::Ready).await;
    assert!(!stops_during(&fixture, FAST.idle_after * 4, || {}).await);
    assert_eq!(demo.status().state, ComponentState::Ready);
    demo.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_nobody_renews_expires_and_then_the_idle_time_runs() {
    let fixture = fixture(&[Spec::new("demo", server())], Some(FAST)).await;
    let demo = fixture.get("demo");
    let asked = Instant::now();
    let first = demo.ensure(None).unwrap();
    assert_eq!((first.state, first.started), (EnsureState::Starting, true));
    wait_state(&demo, ComponentState::Ready).await;
    assert!(stops_within(&fixture, Duration::from_secs(15)).await);
    assert!(
        asked.elapsed() >= FAST.lease_ttl + FAST.idle_after,
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(demo.status().reason.as_deref(), Some(IDLE_STOPPED));
    assert!(fixture.alive("demo").is_empty());
}

/// M6: one start, one `started`. The restart waits two seconds behind an idle stop;
/// every poll in between is told `starting` and did not start anything.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_call_that_triggers_a_start_reports_started() {
    let timing = UsageTiming {
        idle_after: Duration::from_millis(50),
        lease_ttl: Duration::from_secs(60),
    };
    let fixture = fixture(&[Spec::new("demo", stubborn())], Some(timing)).await;
    let demo = fixture.get("demo");
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;
    demo.release_lease(&lease);
    tokio::time::sleep(timing.idle_after + Duration::from_millis(20)).await;
    let stopping = {
        let registry = fixture.registry.clone();
        tokio::spawn(async move { registry.stop_idle().await })
    };
    wait_state(&demo, ComponentState::Stopping).await;

    let mut started = Vec::new();
    for _ in 0..4 {
        let answer = demo.ensure(Some("poller")).unwrap();
        assert_eq!(answer.state, EnsureState::Starting);
        started.push(answer.started);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // Still behind the stop after four polls 300 ms apart.
    assert_eq!(demo.status().state, ComponentState::Stopping);
    assert_eq!(started, [true, false, false, false]);

    assert_eq!(stopping.await.unwrap(), 1);
    wait_state(&demo, ComponentState::Ready).await;
    let ready = demo.ensure(Some("poller")).unwrap();
    assert_eq!((ready.state, ready.started), (EnsureState::Ready, false));
    assert_eq!(fixture.pids("demo").len(), 2);
    assert_eq!(fixture.alive("demo").len(), 1);
    demo.stop().await.unwrap();
}

/// An explicit stop is not undone by `ensure` (everyday assurance): only an explicit
/// `start` brings it back, and from then on `ensure` starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn ensure_never_restarts_what_an_explicit_stop_stopped() {
    let fixture = fixture(&[Spec::new("demo", server())], None).await;
    let demo = fixture.get("demo");
    // A refused stop before the first start must leave ensure usable.
    assert!(demo.stop().await.is_err());
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;
    demo.stop().await.unwrap();
    // A second, refused stop must preserve the first stop.
    assert!(demo.stop().await.is_err());

    let refused = demo.ensure(Some(&lease)).unwrap();
    assert_eq!(
        (refused.state, refused.started, &refused.lease),
        (EnsureState::NotRunning, false, &None)
    );
    let fresh = demo.ensure(None).unwrap();
    assert_eq!(
        (fresh.state, fresh.started),
        (EnsureState::NotRunning, false)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(demo.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("demo").len(), 1);

    assert_eq!(demo.start().await.unwrap().state, ComponentState::Ready);
    assert_eq!(fixture.pids("demo").len(), 2);
    // The explicit start cleared the mark.
    let again = demo.ensure(None).unwrap();
    assert_eq!((again.state, again.started), (EnsureState::Ready, false));
    demo.stop().await.unwrap();
}

/// A renewal during an explicit stop must not queue a start behind it.
#[tokio::test(flavor = "multi_thread")]
async fn an_ensure_during_a_slow_explicit_stop_leaves_it_stopped() {
    let fixture = fixture(&[Spec::new("demo", stubborn())], None).await;
    let demo = fixture.get("demo");
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;

    // The fixture ignores SIGTERM and stays in Stopping for the 2 s grace.
    let stopping = {
        let demo = demo.clone();
        tokio::spawn(async move { demo.stop().await })
    };
    wait_state(&demo, ComponentState::Stopping).await;

    let during = demo.ensure(Some(&lease)).unwrap();
    assert_eq!(
        stopping.await.unwrap().unwrap().state,
        ComponentState::Stopped
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = demo.status().state;
    if after != ComponentState::Stopped {
        // Clean up the unexpected process before failing the regression test.
        let _ = demo.stop().await;
    }
    assert_eq!(after, ComponentState::Stopped);
    assert_eq!(
        (during.state, during.started, &during.lease),
        (EnsureState::NotRunning, false, &None)
    );
    assert_eq!(fixture.pids("demo").len(), 1);
    assert!(fixture.alive("demo").is_empty());
}

/// M5: a renewal that arrives after its lease was released does not bring it back.
#[tokio::test(flavor = "multi_thread")]
async fn renewing_a_released_lease_grants_nothing_and_starts_nothing() {
    let timing = UsageTiming {
        idle_after: FAST.idle_after,
        lease_ttl: Duration::from_secs(600),
    };
    let fixture = fixture(&[Spec::new("demo", server())], Some(timing)).await;
    let demo = fixture.get("demo");
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;
    demo.release_lease(&lease);

    // The late renewal: answered with the state, no lease.
    let late = demo.ensure(Some(&lease)).unwrap();
    assert_eq!(
        (late.state, late.started, &late.lease),
        (EnsureState::Ready, false, &None)
    );
    // With a ten-minute lease time, only a lease that stayed released lets it stop.
    assert!(stops_within(&fixture, Duration::from_secs(10)).await);
    assert_eq!(demo.status().reason.as_deref(), Some(IDLE_STOPPED));

    // And it does not start a stopped component either.
    let stale = demo.ensure(Some(&lease)).unwrap();
    assert_eq!(
        (stale.state, stale.started, &stale.lease),
        (EnsureState::NotRunning, false, &None)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(demo.status().state, ComponentState::Stopped);
    assert_eq!(fixture.pids("demo").len(), 1);
    // Control: an id that was never released is taken as a lease and does start it.
    let fresh = demo.ensure(Some("another-holder")).unwrap();
    assert_eq!(
        (fresh.started, fresh.lease.as_deref()),
        (true, Some("another-holder"))
    );
    wait_state(&demo, ComponentState::Ready).await;
    demo.stop().await.unwrap();
}

fn text(value: &str) -> Localized {
    Localized {
        zh: value.into(),
        en: value.into(),
        th: value.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_call_or_a_download_in_progress_keeps_it_running() {
    // The download source accepts the connection and never answers, so the transfer
    // stays in progress until it is cancelled.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = silent.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });
    let fixture = fixture_with(&[Spec::new("demo", server())], Some(FAST), |registry| {
        registry
            .declare_content(
                "demo",
                ContentCatalog {
                    dir: "files".into(),
                    items: vec![ContentItem {
                        id: "item-1".into(),
                        file: "item-1.bin".into(),
                        lang: None,
                        default: true,
                        name: text("one"),
                        summary: text("one"),
                        bytes: 16,
                        url: format!("https://127.0.0.1:{source}/item-1.bin"),
                        sha256: "0".repeat(64),
                    }],
                },
            )
            .unwrap();
    })
    .await;
    let demo = fixture.get("demo");
    let lease = demo.ensure(None).unwrap().lease.unwrap();
    wait_state(&demo, ComponentState::Ready).await;

    // A call in flight, and no lease.
    let call = demo.begin_call().unwrap();
    demo.release_lease(&lease);
    assert!(!stops_during(&fixture, FAST.idle_after * 3, || {}).await);
    assert_eq!(demo.status().state, ComponentState::Ready);

    // The call ends as a download begins: still in use.
    let status = demo.start_content_download("item-1").unwrap();
    assert!(status.download.is_some());
    drop(call);
    assert!(!stops_during(&fixture, FAST.idle_after * 3, || {}).await);
    assert!(demo.content_status().unwrap().download.is_some());
    assert_eq!(demo.status().state, ComponentState::Ready);

    // The download ends. The component was in use until that moment, so the idle
    // time starts here: not stopped at once, although the last call ended long ago.
    demo.cancel_content_download("item-1").unwrap();
    while demo.content_status().unwrap().download.is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let ended = Instant::now();
    assert_eq!(fixture.registry.stop_idle().await, 0);
    assert!(ended.elapsed() < FAST.idle_after, "{:?}", ended.elapsed());
    assert!(stops_within(&fixture, Duration::from_secs(10)).await);
    assert!(
        ended.elapsed() >= FAST.idle_after / 2,
        "{:?}",
        ended.elapsed()
    );
    assert_eq!(demo.status().reason.as_deref(), Some(IDLE_STOPPED));
    assert!(fixture.alive("demo").is_empty());
    held.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn background_components_are_never_stopped_for_being_idle() {
    let timing = UsageTiming {
        idle_after: Duration::from_millis(100),
        lease_ttl: Duration::from_millis(100),
    };
    let fixture = fixture(
        &[
            Spec {
                start: Some("background"),
                ..Spec::new("always", server())
            },
            // Control: the same fixture and timing, on demand, does stop.
            Spec::new("demo", server()),
        ],
        Some(timing),
    )
    .await;
    for handle in fixture.registry.start_background() {
        handle.await.unwrap();
    }
    let (always, demo) = (fixture.get("always"), fixture.get("demo"));
    assert_eq!(always.status().state, ComponentState::Ready);
    assert_eq!(demo.status().state, ComponentState::Installed);
    demo.start().await.unwrap();

    // The monitor the kernel runs, not a hand-driven pass.
    let cancel = tokio_util::sync::CancellationToken::new();
    let monitor = fixture.registry.spawn_idle_monitor(cancel.clone());
    wait_state(&demo, ComponentState::Stopped).await;
    tokio::time::sleep(timing.idle_after * 10).await;
    cancel.cancel();
    monitor.await.unwrap();

    assert_eq!(demo.status().reason.as_deref(), Some(IDLE_STOPPED));
    assert_eq!(always.status().state, ComponentState::Ready);
    assert_eq!(fixture.alive("always").len(), 1);
    assert!(!always.stop_if_idle().await);
    always.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_stop_racing_ensure_never_leaves_two_processes() {
    let timing = UsageTiming {
        idle_after: Duration::from_millis(50),
        lease_ttl: Duration::from_secs(60),
    };
    let fixture = fixture(&[Spec::new("demo", server())], Some(timing)).await;
    let demo = fixture.get("demo");
    let mut lease = demo.ensure(None).unwrap().lease.unwrap();
    let mut restarts = 0;
    for round in 0..12 {
        wait_state(&demo, ComponentState::Ready).await;
        demo.release_lease(&lease);
        tokio::time::sleep(timing.idle_after + Duration::from_millis(20)).await;
        // The stop and the next use arrive together, a little apart on odd rounds.
        let user = {
            let demo = demo.clone();
            tokio::spawn(async move {
                if round % 2 == 1 {
                    tokio::time::sleep(Duration::from_millis(3)).await;
                }
                demo.ensure(None).unwrap()
            })
        };
        let stopped = fixture.registry.stop_idle().await;
        let ensured = user.await.unwrap();
        restarts += stopped;
        lease = ensured.lease.unwrap();
        // Whoever won, the holder ends up with exactly one live process.
        wait_state(&demo, ComponentState::Ready).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(demo.status().state, ComponentState::Ready, "round {round}");
        assert_eq!(fixture.alive("demo").len(), 1, "round {round}");
        assert!(answers(demo.status().port.unwrap()).await, "round {round}");
    }
    // Every start is accounted for: the first one and one per stop that won.
    assert_eq!(fixture.pids("demo").len(), 1 + restarts);
    demo.release_lease(&lease);
    demo.stop().await.unwrap();
    assert!(fixture.alive("demo").is_empty());
}
