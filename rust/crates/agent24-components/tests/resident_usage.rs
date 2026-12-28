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

use fixture::{Fixture, Spec, answers, fixture, fixture_with, server, slow, wait_state};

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
async fn a_held_lease_keeps_it_running_and_release_or_expiry_lets_it_stop() {
    let fixture = fixture(&[Spec::new("demo", server())], Some(FAST)).await;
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

    // The next ensure starts it again; this holder never renews.
    let asked = Instant::now();
    let again = demo.ensure(None).unwrap();
    assert_eq!((again.state, again.started), (EnsureState::Starting, true));
    wait_state(&demo, ComponentState::Ready).await;
    assert_eq!(fixture.pids("demo").len(), 2);
    assert_eq!(fixture.alive("demo").len(), 1);
    // The lease expires on its own, and the idle time counts from that expiry.
    assert!(stops_within(&fixture, Duration::from_secs(15)).await);
    assert!(
        asked.elapsed() >= FAST.lease_ttl + FAST.idle_after,
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(demo.status().reason.as_deref(), Some(IDLE_STOPPED));
    assert!(fixture.alive("demo").is_empty());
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

    // Nothing left: it stops.
    demo.cancel_content_download("item-1").unwrap();
    assert!(stops_within(&fixture, Duration::from_secs(10)).await);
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
