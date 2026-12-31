//! Where the model gateway is (SW-4): the resident component whose lock provides
//! [`MODEL_GATEWAY`], found by capability and never by name. Every call asks
//! again — a restart changes the port and the launch secret — and nothing is
//! cached here.
//!
//! The component's state decides the answer. Ready and degraded both serve: a
//! degraded gateway answers its own "starting" 503 for a role it cannot serve
//! yet, which the model client maps to `starting`.

use std::sync::{Arc, OnceLock};

use agent24_components::{ComponentState, ResidentComponent, ResidentRegistry};
use agent24_models::{GatewaySource, GatewayTarget, MODEL_GATEWAY};
use reqwest::header::{AUTHORIZATION, HeaderMap};

/// The registry is built after the model router, so the source holds a cell
/// `serve` fills once.
pub(crate) type RegistryCell = Arc<OnceLock<Arc<ResidentRegistry>>>;

pub(crate) struct ComponentGateway {
    registry: RegistryCell,
}

impl ComponentGateway {
    pub(crate) fn new(registry: RegistryCell) -> Self {
        Self { registry }
    }
}

impl GatewaySource for ComponentGateway {
    fn current(&self) -> GatewayTarget {
        match self.registry.get() {
            Some(registry) => target_of(registry),
            None => GatewayTarget::Starting("kernel_starting".into()),
        }
    }
}

/// The model gateway's provider in `registry`, if any lock provides it.
pub(crate) fn provider(registry: &ResidentRegistry) -> Option<&Arc<ResidentComponent>> {
    registry.provider(MODEL_GATEWAY)
}

/// Where the provider stands now, as the model client wants it.
pub(crate) fn target_of(registry: &ResidentRegistry) -> GatewayTarget {
    let Some(component) = provider(registry) else {
        return GatewayTarget::Unavailable("no_provider".into());
    };
    let status = component.status();
    match status.state {
        ComponentState::Ready | ComponentState::Degraded => match component.endpoint() {
            Some(endpoint) => {
                let mut headers = HeaderMap::new();
                endpoint.authorize(&mut headers);
                let authorization = headers.remove(AUTHORIZATION).map(|mut value| {
                    value.set_sensitive(true);
                    value
                });
                GatewayTarget::Ready {
                    base_url: endpoint.base_url(),
                    authorization,
                    label: component.lock().id.clone(),
                }
            }
            None => GatewayTarget::Starting("starting".into()),
        },
        state => match not_serving(
            state,
            status.reason.as_deref(),
            component.starts_in_background(),
        ) {
            NotServing::Starting(reason) => GatewayTarget::Starting(reason),
            NotServing::Unavailable(reason) => GatewayTarget::Unavailable(reason),
        },
    }
}

/// Why a component that is neither ready nor degraded does not serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotServing {
    /// On its way: installing, starting, restarting after a crash, or not yet
    /// installed but installed from the app's archive and started once the kernel
    /// is ready.
    Starting(String),
    /// Will not answer until someone acts: `not_installed`, `stopped`, `failed`,
    /// `incompatible`.
    Unavailable(String),
}

pub(crate) fn not_serving(
    state: ComponentState,
    reason: Option<&str>,
    background: bool,
) -> NotServing {
    use ComponentState as S;
    let restarting = reason == Some(agent24_components::resident::RESTARTING);
    match state {
        S::Installing | S::Installed | S::Starting => {
            NotServing::Starting(reason.unwrap_or(state_name(state)).to_owned())
        }
        S::Failed if restarting => NotServing::Starting("restarting".into()),
        S::Absent if background => NotServing::Starting("not_installed".into()),
        S::Absent => NotServing::Unavailable("not_installed".into()),
        S::Stopping | S::Stopped => NotServing::Unavailable("stopped".into()),
        S::Failed => NotServing::Unavailable("failed".into()),
        S::Incompatible => NotServing::Unavailable("incompatible".into()),
        // Not reached: the caller handles both.
        S::Ready | S::Degraded => NotServing::Starting("starting".into()),
    }
}

fn state_name(state: ComponentState) -> &'static str {
    match state {
        ComponentState::Installing => "installing",
        ComponentState::Installed => "installed",
        _ => "starting",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn states_map_to_starting_or_unavailable() {
        use ComponentState as S;
        use agent24_components::resident::RESTARTING;
        let bg = true;
        let st = |reason: &str| NotServing::Starting(reason.into());
        let un = |reason: &str| NotServing::Unavailable(reason.into());
        let cases = [
            (S::Installing, None, bg, st("installing")),
            (S::Starting, None, bg, st("starting")),
            (S::Failed, Some(RESTARTING), bg, st("restarting")),
            (S::Failed, Some("exited"), bg, un("failed")),
            (S::Absent, None, bg, st("not_installed")),
            (S::Absent, None, false, un("not_installed")),
            (S::Stopped, None, bg, un("stopped")),
        ];
        for (state, reason, start, want) in cases {
            assert_eq!(not_serving(state, reason, start), want, "{state:?}");
        }
    }

    #[test]
    fn an_empty_cell_is_starting_and_no_provider_is_unavailable() {
        let cell = RegistryCell::default();
        let source = ComponentGateway::new(Arc::clone(&cell));
        assert!(matches!(source.current(), GatewayTarget::Starting(r) if r == "kernel_starting"));
        cell.set(Arc::new(ResidentRegistry::default()))
            .ok()
            .unwrap();
        assert!(matches!(source.current(), GatewayTarget::Unavailable(r) if r == "no_provider"));
    }
}
