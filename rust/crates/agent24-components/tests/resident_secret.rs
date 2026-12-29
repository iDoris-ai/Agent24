//! COMPONENT-SPEC-v1 甲.7 J-12 (launch secret) and J-13 (contract at ready), with
//! fixture components only. Processes are signalled by pid only.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use agent24_components::{
    ComponentLock, ComponentState, ResidentError,
    resident::{CONTRACT_MISMATCH, Endpoint, RestartPolicy, SERVICE_MISMATCH},
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    fs,
    time::{Duration, Instant},
};

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/python.rs"]
mod python;

use fixture::{Fixture, LockContract, Spec, fixture_with, recording, wait_state};

/// A restart is due 200 ms after a crash; the tests wait well past that.
const FAST_RESTART: RestartPolicy = RestartPolicy {
    backoff_first: Duration::from_millis(200),
    backoff_max: Duration::from_millis(400),
    max_failures: 5,
    stable_after: Duration::from_secs(60),
};

fn answer(service: &str, version: &str) -> String {
    serde_json::json!({ "service": service, "contract_version": version }).to_string()
}

fn keyed(id: &'static str) -> Spec {
    let ok = answer(id, "1.2.0");
    let mut spec = Spec::new(id, recording(&ok, &ok));
    spec.secret = true;
    spec
}

async fn fast(specs: &[Spec]) -> Fixture {
    fixture_with(specs, None, |registry| {
        registry.set_restart_policy(FAST_RESTART);
    })
    .await
}

fn data_lines(f: &Fixture, id: &str, file: &str) -> Vec<String> {
    fs::read_to_string(f.root.join(id).join("data").join(file))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `(secret, how stdin ended)` for every start, oldest first.
fn stdin_reads(f: &Fixture, id: &str) -> Vec<(String, String)> {
    data_lines(f, id, "stdin")
        .into_iter()
        .map(|line| {
            let (secret, end) = line.rsplit_once('|').unwrap();
            (secret.to_owned(), end.to_owned())
        })
        .collect()
}

/// `(path, Authorization or "-")` for every request the fixture saw.
fn requests(f: &Fixture, id: &str) -> Vec<(String, String)> {
    data_lines(f, id, "requests")
        .into_iter()
        .map(|line| {
            let (path, auth) = line.split_once('\t').unwrap();
            (path.to_owned(), auth.to_owned())
        })
        .collect()
}

fn authorization_of(f: &Fixture, id: &str, path: &str) -> Vec<String> {
    requests(f, id)
        .into_iter()
        .filter(|(p, _)| p == path)
        .map(|(_, auth)| auth)
        .collect()
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A request the kernel makes: the client's headers (if any), then `authorize`.
async fn send(port: u16, path: &str, mut headers: HeaderMap) {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}{path}"))
        .headers(std::mem::take(&mut headers))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
}

fn client_headers(authorization: Option<&'static str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(value) = authorization {
        headers.insert(AUTHORIZATION, HeaderValue::from_static(value));
    }
    headers
}

async fn kernel_get(endpoint: &Endpoint, path: &str, client: Option<&'static str>) {
    let mut headers = client_headers(client);
    endpoint.authorize(&mut headers);
    send(endpoint.port, path, headers).await;
}

fn kill9(pid: i32) {
    kill_process(Pid::from_raw(pid).unwrap(), Signal::KILL).unwrap();
}

async fn wait_runs(f: &Fixture, id: &str, runs: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while f.pids(id).len() < runs {
        assert!(Instant::now() < deadline, "{:?}", f.get(id).status());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// ① and ④: one line of 64 lowercase hex on stdin, then end of file; the kernel's own
/// requests (the internal entry and a forwarded call) carry it as a Bearer, a client's
/// `Authorization` never arrives, and the readiness probe carries nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_secret_arrives_on_stdin_and_comes_back_only_on_kernel_requests() {
    let f = fixture_with(&[keyed("keyed")], None, |_| {}).await;
    let component = f.get("keyed");
    component.start().await.unwrap();

    let reads = stdin_reads(&f, "keyed");
    assert_eq!(reads.len(), 1, "{reads:?}");
    let (secret, end) = &reads[0];
    assert!(hex64(secret), "{secret:?}");
    assert_eq!(end, "eof");

    let endpoint = f.registry.endpoint("keyed").unwrap();
    assert_eq!(endpoint.secret().unwrap().expose(), secret);
    assert_eq!(Some(endpoint.port), component.status().port);
    kernel_get(&endpoint, "/call", None).await;
    kernel_get(&endpoint, "/forged", Some("Bearer forged-by-client")).await;
    let call = component.begin_call().unwrap();
    let mut headers = client_headers(Some("Bearer forged-by-client"));
    call.authorize(&mut headers);
    send(call.port(), "/forwarded", headers).await;
    drop(call);

    let bearer = format!("Bearer {secret}");
    for path in ["/call", "/forged", "/forwarded"] {
        assert_eq!(
            authorization_of(&f, "keyed", path),
            [bearer.as_str()],
            "{path}"
        );
    }
    let probes = authorization_of(&f, "keyed", "/");
    assert!(!probes.is_empty());
    assert!(probes.iter().all(|auth| auth == "-"), "{probes:?}");
    assert!(
        requests(&f, "keyed")
            .iter()
            .all(|(_, auth)| !auth.contains("forged")),
        "{:?}",
        requests(&f, "keyed")
    );
    component.stop().await.unwrap();
    assert!(f.registry.endpoint("keyed").is_none());
}

/// ②: the restart after a crash hands the new process a new secret, and from then on
/// the kernel sends the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_after_a_crash_gets_a_new_secret_and_the_kernel_sends_it() {
    // `background`: restarted whether or not anything holds it.
    let mut spec = keyed("keyed");
    spec.start = Some("background");
    let f = fast(&[spec]).await;
    let component = f.get("keyed");
    component.start().await.unwrap();
    let before = f.registry.endpoint("keyed").unwrap();

    kill9(f.pids("keyed")[0]);
    wait_runs(&f, "keyed", 2).await;
    wait_state(&component, ComponentState::Ready).await;

    let reads = stdin_reads(&f, "keyed");
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert!(
        reads.iter().all(|(s, end)| hex64(s) && end == "eof"),
        "{reads:?}"
    );
    assert_ne!(reads[0].0, reads[1].0);
    assert_eq!(before.secret().unwrap().expose(), reads[0].0);

    let after = f.registry.endpoint("keyed").unwrap();
    assert_eq!(after.secret().unwrap().expose(), reads[1].0);
    kernel_get(&after, "/after", None).await;
    assert_eq!(
        authorization_of(&f, "keyed", "/after"),
        [format!("Bearer {}", reads[1].0)]
    );
    component.stop().await.unwrap();
}

/// ③: no `run.secret`: stdin is at end of file from the start, and the kernel leaves a
/// request's headers as they are.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_declared_secret_stdin_is_closed_and_requests_are_left_alone() {
    let ok = answer("plain", "1.2.0");
    let f = fixture_with(&[Spec::new("plain", recording(&ok, &ok))], None, |_| {}).await;
    let component = f.get("plain");
    component.start().await.unwrap();

    assert_eq!(
        stdin_reads(&f, "plain"),
        [(String::new(), "eof".to_owned())]
    );
    let endpoint = f.registry.endpoint("plain").unwrap();
    assert!(endpoint.secret().is_none());
    kernel_get(&endpoint, "/plain", None).await;
    kernel_get(&endpoint, "/client", Some("Bearer client-own")).await;
    assert_eq!(authorization_of(&f, "plain", "/plain"), ["-"]);
    assert_eq!(
        authorization_of(&f, "plain", "/client"),
        ["Bearer client-own"]
    );
    component.stop().await.unwrap();
}

/// ⑤ (this crate's part): not in the status, the `ensure` answer, the run record, or
/// a debug print of the endpoint. The crate has no logging at all; the daemon's logs
/// are checked in `agent24d`.
#[tokio::test(flavor = "multi_thread")]
async fn the_secret_is_not_in_the_status_or_the_run_record() {
    let f = fixture_with(&[keyed("keyed")], None, |_| {}).await;
    let component = f.get("keyed");
    component.start().await.unwrap();
    let secret = stdin_reads(&f, "keyed")[0].0.clone();
    assert!(hex64(&secret));

    let status = serde_json::to_string(&component.status()).unwrap();
    let ensured = serde_json::to_string(&component.ensure(None).unwrap()).unwrap();
    let record = fs::read_to_string(f.root.join("keyed/process.json")).unwrap();
    let endpoint = format!("{:?}", f.registry.endpoint("keyed").unwrap());
    // Controls: each one is about this running process.
    let port = component.status().port.unwrap().to_string();
    assert!(status.contains(&port), "{status}");
    assert!(ensured.contains("\"ready\""), "{ensured}");
    assert!(record.contains(&f.pids("keyed")[0].to_string()), "{record}");
    assert!(endpoint.contains(&port), "{endpoint}");
    for (what, text) in [
        ("status", &status),
        ("ensure", &ensured),
        ("process.json", &record),
        ("endpoint", &endpoint),
    ] {
        assert!(!text.contains(&secret), "{what}: {text}");
    }
    component.stop().await.unwrap();
}

/// ⑥: `stdin` is the only value `run.secret` takes.
#[test]
fn a_secret_other_than_stdin_is_refused_when_the_lock_is_parsed() {
    let with = |secret: serde_json::Value| {
        let mut value: serde_json::Value =
            serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
        value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
        if !secret.is_null() {
            value["run"]["secret"] = secret;
        }
        ComponentLock::parse(&value.to_string())
    };
    assert!(
        with(serde_json::Value::Null)
            .unwrap()
            .run
            .unwrap()
            .secret
            .is_none()
    );
    assert!(with("stdin".into()).unwrap().run.unwrap().secret.is_some());
    for bad in ["env", "STDIN", ""] {
        let error = with(bad.into()).unwrap_err().to_string();
        println!("run.secret = {bad:?}: {error}");
        assert!(error.contains("expected `stdin`"), "{bad}: {error}");
    }
    let error = with(true.into()).unwrap_err().to_string();
    println!("run.secret = true: {error}");
}

/// ⑦: the ready answer checked against `contract` (fixture: `fake-http` 1, minor ≥ 0;
/// `minor` declares minor ≥ 3). A mismatch is `failed` with its fixed reason, the group
/// is gone, and nothing starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_ready_answer_that_does_not_match_the_contract_fails_without_a_restart() {
    let at_least_minor_3 = serde_json::json!({
        "name": "fake-http", "major": 1, "min_minor": 3, "tested": "1.3"
    });
    let cases: Vec<(&'static str, String, Option<&str>)> = vec![
        ("matches", answer("matches", "1.2.0"), None),
        ("two-part", answer("two-part", "1.0"), None),
        ("service", answer("other", "1.2.0"), Some(SERVICE_MISMATCH)),
        (
            "no-service",
            r#"{"contract_version":"1.2.0"}"#.into(),
            Some(SERVICE_MISMATCH),
        ),
        ("major", answer("major", "2.0"), Some(CONTRACT_MISMATCH)),
        ("minor", answer("minor", "1.2.0"), Some(CONTRACT_MISMATCH)),
        ("not-json", "ok".into(), Some(CONTRACT_MISMATCH)),
        (
            "no-version",
            r#"{"service":"no-version"}"#.into(),
            Some(CONTRACT_MISMATCH),
        ),
    ];
    let specs: Vec<Spec> = cases
        .iter()
        .map(|(id, body, _)| {
            let mut spec = Spec::new(id, recording(body, body));
            if *id == "minor" {
                spec.contract = LockContract::Is(at_least_minor_3.clone());
            }
            spec
        })
        .collect();
    let f = fast(&specs).await;

    for (id, _, reason) in &cases {
        let component = f.get(id);
        let result = component.start().await;
        let status = component.status();
        match reason {
            None => {
                assert!(result.is_ok(), "{id}: {result:?}");
                assert_eq!(status.state, ComponentState::Ready, "{id}");
            }
            Some(reason) => {
                assert!(
                    matches!(&result, Err(ResidentError::Contract(code)) if *code == *reason),
                    "{id}: {result:?}"
                );
                assert_eq!(status.state, ComponentState::Failed, "{id}");
                assert_eq!(status.reason.as_deref(), Some(*reason), "{id}");
                assert!(f.alive(id).is_empty(), "{id}: {:?}", f.alive(id));
            }
        }
    }
    // Several restart waits later: still one start each, still failed.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for (id, _, reason) in &cases {
        assert_eq!(f.pids(id).len(), 1, "{id}");
        if let Some(reason) = reason {
            let status = f.get(id).status();
            assert_eq!(
                (status.state, status.reason.as_deref()),
                (ComponentState::Failed, Some(*reason)),
                "{id}"
            );
        }
    }
    for id in ["matches", "two-part"] {
        f.get(id).stop().await.unwrap();
    }
}

/// ⑦, restart path: a process that crashed and comes back speaking another contract is
/// not started a third time.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_whose_answer_no_longer_matches_is_not_retried() {
    let mut spec = Spec::new(
        "drifts",
        recording(&answer("drifts", "1.2.0"), &answer("drifts", "2.0")),
    );
    spec.start = Some("background");
    let f = fast(&[spec]).await;
    let component = f.get("drifts");
    component.start().await.unwrap();

    kill9(f.pids("drifts")[0]);
    wait_runs(&f, "drifts", 2).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while component.status().reason.as_deref() != Some(CONTRACT_MISMATCH) {
        assert!(Instant::now() < deadline, "{:?}", component.status());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let status = component.status();
    assert_eq!(f.pids("drifts").len(), 2);
    assert_eq!(
        (status.state, status.reason.as_deref()),
        (ComponentState::Failed, Some(CONTRACT_MISMATCH))
    );
    assert!(f.alive("drifts").is_empty(), "{:?}", f.alive("drifts"));
    // A stop now is an ordinary stop of a failed component (nothing is due).
    assert!(component.stop().await.is_err());
}

/// ⑦, control: a lock without `contract` does not have its ready answer read.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_without_contract_is_ready_on_any_2xx() {
    let mut spec = Spec::new("uncontracted", recording("not json", "not json"));
    spec.contract = LockContract::Absent;
    let f = fixture_with(&[spec], None, |_| {}).await;
    let component = f.get("uncontracted");
    assert!(component.lock().contract.is_none());
    component.start().await.unwrap();
    assert_eq!(component.status().state, ComponentState::Ready);
    component.stop().await.unwrap();
}
