//! Ready breakdown (COMPONENT-SPEC-v1 甲.5, J-20): for a lock that declares
//! `run.ready_flag`, the `ready_http_path` answer says whether a running component is
//! `ready` or `degraded`, and why. Asked once at start (the first 2xx answer) and then
//! every [`HEALTH_POLL`] while the process runs, without credentials. A sample judges
//! only a 2xx body. A status that is not 2xx, or an answer that cannot be had or read,
//! changes nothing: a crash is the process exiting, not this.
//! `degraded` is still running: [`super::ResidentComponent::endpoint`] and calls are
//! not affected, and it never leads to a restart.

use super::{ComponentState, Shared};
use crate::lock::Run;
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// How often a running component's ready answer is asked again. A kernel constant.
pub(super) const HEALTH_POLL: Duration = Duration::from_secs(5);
/// How long one ask may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
/// `reason` of a `degraded` component whose answer names no usable reason.
pub const NOT_READY: &str = "not_ready";

/// What one ready answer says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Health {
    Ready,
    Degraded(String),
}

/// A reason as the kernel shows it: 1 to 64 of `a-z`, `0-9`, `_`.
fn reason_ok(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// What `body` says under the lock's `run.ready_flag`. `None`: the lock declares no
/// flag, or the body is not a JSON object with that flag as a boolean.
pub(super) fn verdict(run: &Run, body: &[u8]) -> Option<Health> {
    let flag = run.ready_flag.as_deref()?;
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    if object.get(flag)?.as_bool()? {
        return Some(Health::Ready);
    }
    let reason = run
        .ready_reasons
        .iter()
        .find_map(|key| object.get(key)?.as_str().filter(|v| reason_ok(v)))
        .unwrap_or(NOT_READY);
    Some(Health::Degraded(reason.to_owned()))
}

/// Move a running component between `ready` and `degraded`. Any other state (a stop or
/// a crash under way) is left alone.
pub(super) fn apply(shared: &Mutex<Shared>, health: Health) {
    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
    if !matches!(
        shared.state,
        ComponentState::Ready | ComponentState::Degraded
    ) {
        return;
    }
    match health {
        Health::Ready => {
            shared.state = ComponentState::Ready;
            shared.reason = None;
        }
        Health::Degraded(reason) => {
            shared.state = ComponentState::Degraded;
            shared.reason = Some(reason);
        }
    }
}

/// Ask the ready answer every `every` for as long as the process runs; never ends by
/// itself (the running task drops it when the process stops or exits). Without
/// `run.ready_flag` it does nothing at all.
pub(super) async fn sample(shared: Arc<Mutex<Shared>>, run: Run, port: u16, every: Duration) {
    if run.ready_flag.is_none() {
        return std::future::pending().await;
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HEALTH_TIMEOUT)
        .build()
    else {
        return std::future::pending().await;
    };
    let url = format!("http://127.0.0.1:{port}{}", run.ready_http_path);
    loop {
        tokio::time::sleep(every).await;
        let Ok(response) = client.get(&url).send().await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Some(body) = super::secret::read_capped(response).await else {
            continue;
        };
        if let Some(health) = verdict(&run, &body) {
            apply(&shared, health);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn run(flag: Option<&str>, reasons: &[&str]) -> Run {
        let mut value = serde_json::json!({ "form": "resident", "ready_http_path": "/health" });
        if let Some(flag) = flag {
            value["ready_flag"] = flag.into();
        }
        value["ready_reasons"] = reasons.into();
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn the_flag_and_the_first_usable_reason_decide() {
        let r = run(Some("ready"), &["first", "second"]);
        let v = |body: &str| verdict(&r, body.as_bytes());
        assert_eq!(v(r#"{"ready":true,"first":"x"}"#), Some(Health::Ready));
        assert_eq!(
            v(r#"{"ready":false,"first":"engine_not_installed","second":"degraded"}"#),
            Some(Health::Degraded("engine_not_installed".into()))
        );
        // Missing, not a string, or not a reason the kernel shows: the next one.
        for body in [
            r#"{"ready":false,"second":"degraded"}"#,
            r#"{"ready":false,"first":null,"second":"degraded"}"#,
            r#"{"ready":false,"first":"Has Spaces","second":"degraded"}"#,
        ] {
            assert_eq!(v(body), Some(Health::Degraded("degraded".into())), "{body}");
        }
        let long = format!(r#"{{"ready":false,"first":"{}"}}"#, "a".repeat(65));
        assert_eq!(v(&long), Some(Health::Degraded(NOT_READY.into())));
        assert_eq!(
            v(r#"{"ready":false}"#),
            Some(Health::Degraded(NOT_READY.into()))
        );
        // Unreadable: no verdict, no change.
        for body in [
            "",
            "not json",
            "[]",
            r#"{"ready":"false"}"#,
            r#"{"other":1}"#,
        ] {
            assert_eq!(v(body), None, "{body}");
        }
    }

    #[test]
    fn without_a_flag_there_is_no_verdict() {
        assert_eq!(verdict(&run(None, &[]), br#"{"ready":false}"#), None);
    }

    fn shared(state: ComponentState) -> Mutex<Shared> {
        Mutex::new(Shared {
            state,
            reason: None,
            port: Some(1),
            secret: None,
            restarts: super::super::supervise::Restarts::default(),
            bring_up: super::super::supervise::BringUp::default(),
            progress: None,
        })
    }

    #[test]
    fn only_a_running_component_moves() {
        let s = shared(ComponentState::Ready);
        apply(&s, Health::Degraded("x".into()));
        {
            let g = s.lock().unwrap();
            assert_eq!(
                (g.state, g.reason.as_deref()),
                (ComponentState::Degraded, Some("x"))
            );
        }
        apply(&s, Health::Ready);
        {
            let g = s.lock().unwrap();
            assert_eq!(
                (g.state, g.reason.as_deref()),
                (ComponentState::Ready, None)
            );
        }
        for state in [ComponentState::Stopping, ComponentState::Failed] {
            let s = shared(state);
            apply(&s, Health::Degraded("x".into()));
            assert_eq!(s.lock().unwrap().state, state);
        }
    }
}
