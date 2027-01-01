//! The legacy shell lifecycle routes stay mounted until HY-6.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent24_comm::{
    CommError, Provider, Transport, TransportError, UpstreamAnswer, UpstreamRequest,
};
use agent24_components::resident::{CallError, Endpoint, RESTARTING};
use agent24_components::{ComponentState, ResidentComponent, ResidentError, ResidentRegistry};
use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const MESSAGING: &str = "nostr-dm";
type Registry = Arc<ResidentRegistry>;
type ResultBody = Result<Json<Value>, CommError>;

struct ResidentTransport {
    component: Arc<ResidentComponent>,
    endpoint: Endpoint,
}

pub(crate) fn transport(component: &Arc<ResidentComponent>) -> Option<Arc<dyn Transport>> {
    let endpoint = component.endpoint()?;
    endpoint.secret()?;
    Some(Arc::new(ResidentTransport {
        component: component.clone(),
        endpoint,
    }))
}

#[async_trait::async_trait]
impl Transport for ResidentTransport {
    async fn send(&self, r: UpstreamRequest) -> Result<UpstreamAnswer, TransportError> {
        // A multi-call operation must never send its credentials to a stale port
        // or continue against the next generation after a restart.
        let endpoint = self.component.endpoint().filter(|current| {
            current.port == self.endpoint.port && current.secret() == self.endpoint.secret()
        });
        let endpoint =
            endpoint.ok_or_else(|| TransportError::Unreachable("service restarted".into()))?;
        endpoint
            .call(
                r.method,
                &r.path_and_query,
                r.body.map(|mut b| std::mem::take(&mut *b)),
                r.timeout,
            )
            .await
            .map(|a| UpstreamAnswer {
                status: a.status,
                body: a.body,
            })
            .map_err(|e| match e {
                CallError::Unreachable(m) => TransportError::Unreachable(m),
                CallError::Timeout => TransportError::Timeout,
                CallError::Failed(m) => TransportError::Failed(m),
            })
    }
}

fn provider(registry: &ResidentRegistry) -> Provider {
    let Some(component) = registry.provider(MESSAGING) else {
        return Provider::Absent;
    };
    if let Some(transport) = transport(component) {
        return Provider::Ready {
            transport,
            data_dir: component.data_dir(),
        };
    }
    let status = component.status();
    match status.state {
        ComponentState::Installing | ComponentState::Starting => Provider::Starting,
        ComponentState::Absent => Provider::Absent,
        _ => Provider::Unavailable(status.reason.unwrap_or_else(|| "service is stopped".into())),
    }
}

pub(crate) fn build(registry: &Registry) -> Router {
    let providers = registry.clone();
    let routes = agent24_comm::http_router(move || provider(&providers))
        .merge(runtime_router(registry.clone()));
    Router::new().nest("/api/v1/comm", routes)
}

fn runtime_router(registry: Registry) -> Router {
    Router::new()
        .route("/install", post(install))
        .route("/daemon", get(status))
        .route("/daemon/start", post(start))
        .route("/daemon/stop", post(stop))
        .with_state(registry)
}

fn failure(error: ResidentError) -> CommError {
    match error {
        ResidentError::InvalidState(_) => CommError::Conflict(error.to_string(), None),
        _ => {
            tracing::warn!("messaging component lifecycle failed: {error}");
            CommError::Upstream("messaging component operation failed".into())
        }
    }
}

async fn install(State(registry): State<Registry>) -> ResultBody {
    let component = registry
        .provider(MESSAGING)
        .ok_or(CommError::UnsupportedPlatform)?;
    let installed = component.install().await.map_err(failure)?;
    // The background scheduler may already have started it after installation.
    if component.endpoint().is_none()
        && let Err(err) = component.start().await
        && component.endpoint().is_none()
    {
        return Err(failure(err));
    }
    let path = component
        .installed_binary()
        .ok_or_else(|| CommError::Upstream("missing executable".into()))?;
    Ok(Json(json!({"ok": true, "data": {
        "installed_version": installed.version, "path": path, "restart_required": false, "reason": null
    }})))
}

async fn start(State(registry): State<Registry>) -> ResultBody {
    let component = registry
        .provider(MESSAGING)
        .ok_or(CommError::UnsupportedPlatform)?;
    if component.endpoint().is_none() {
        component.start().await.map_err(failure)?;
    }
    status(State(registry)).await
}

async fn stop(State(registry): State<Registry>) -> ResultBody {
    let component = registry
        .provider(MESSAGING)
        .ok_or(CommError::UnsupportedPlatform)?;
    component.stop().await.map_err(failure)?;
    status(State(registry)).await
}

async fn locked(service: &dyn Transport) -> Option<bool> {
    let answer = service
        .send(UpstreamRequest {
            method: "GET",
            path_and_query: "/health".into(),
            body: None,
            timeout: Duration::from_secs(2),
        })
        .await
        .ok()?;
    if answer.status != 200 {
        return None;
    }
    serde_json::from_slice::<Value>(&answer.body).ok()?["locked"].as_bool()
}

async fn status(State(registry): State<Registry>) -> ResultBody {
    use ComponentState as S;
    let component = registry.provider(MESSAGING);
    let current = component.map(|c| c.status());
    let reason = current.as_ref().and_then(|s| s.reason.as_deref());
    let state = match current.as_ref().map(|s| s.state) {
        None | Some(S::Absent) => "not_configured",
        Some(S::Installing | S::Starting) => "starting",
        Some(S::Ready | S::Degraded) => {
            let Some(service) = component.and_then(transport) else {
                return Err(CommError::Upstream("no ready messaging endpoint".into()));
            };
            match locked(&*service).await {
                Some(true) => "locked",
                Some(false) => "running",
                None => return Err(CommError::Upstream("messaging health unavailable".into())),
            }
        }
        Some(S::Failed) if reason == Some(RESTARTING) => "backoff",
        Some(S::Failed | S::Incompatible) => "gave_up",
        Some(S::Stopped | S::Stopping | S::Installed) => "stopped",
    };
    let version = component
        .filter(|c| c.installed_binary().is_some())
        .map(|c| &c.lock().version);
    let (generation, failures) = component.map_or((0, 0), |c| c.restart_counts());
    let rejection = reason.filter(|r| matches!(*r, "hash_mismatch" | "signature_rejected"));
    Ok(Json(json!({"ok": true, "data": {
        "installable": component.is_some(), "installed_version": version, "rejection": rejection,
        "process": {"state":state, "generation":generation, "consecutive_failures":failures, "reason":reason},
        "relay_probe": null, "catch_up": {"state":"unknown", "last_incomplete_at_ms":null}
    }})))
}

// FU HY-4: delete next version. The prior account hashes the salt's literal
// text and stores the password as unpadded base64url. Never change that entry.
pub(crate) fn spawn_handover(root: &Path, registry: &Registry, cancel: CancellationToken) {
    let Some(component) = registry.provider(MESSAGING).cloned() else {
        return;
    };
    let legacy = root.join("comm/hyphae-home/.hyphae/keystore.json");
    let done = root.join("comm/password-handed-over");
    tokio::spawn(async move {
        if !legacy.is_file() || done.exists() {
            return;
        }
        let restarting = component.clone();
        // A first start that copied the old data stays "migration pending"
        // (unlock answers 423) until the service restarts; restart it once,
        // never more, so a provider that keeps answering 423 cannot loop.
        let mut restart = Some(move || async move {
            if let Err(err) = restarting.stop().await {
                tracing::warn!("messaging restart for the password handover: stop failed: {err}");
            }
            if let Err(err) = restarting.start().await {
                tracing::warn!("messaging restart for the password handover: start failed: {err}");
            }
        });
        let mut previous = None;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            let generation = component.restart_counts().0;
            if previous == Some(generation) {
                continue;
            }
            if transport(&component).is_none() {
                continue;
            }
            previous = Some(generation);
            if attempt_handover(
                &legacy,
                &done,
                || transport(&component),
                &mut restart,
                legacy_keychain_password,
            )
            .await
            {
                tracing::info!("legacy messaging password handover completed");
                return;
            }
        }
    });
}

fn legacy_keychain_password(account: &str) -> Option<String> {
    let entry = match keyring::Entry::new("ai.idoris.agent24.comm", account) {
        Ok(entry) => entry,
        Err(err) => {
            tracing::warn!("legacy messaging password handover: keychain entry unusable: {err}");
            return None;
        }
    };
    match entry.get_password() {
        Ok(password) => Some(password),
        Err(err) => {
            tracing::warn!("legacy messaging password handover: keychain read failed: {err}");
            None
        }
    }
}

/// One handover attempt against the current generation; a pending migration
/// uses up `restart` (when still available) and tries once more on the new
/// generation.
async fn attempt_handover<C, R, F, P>(
    legacy: &Path,
    done: &Path,
    current: C,
    restart: &mut Option<R>,
    get_password: P,
) -> bool
where
    C: Fn() -> Option<Arc<dyn Transport>>,
    R: FnOnce() -> F,
    F: std::future::Future<Output = ()>,
    P: Fn(&str) -> Option<String> + Clone + Send + 'static,
{
    let Some(service) = current() else {
        return false;
    };
    match handover(legacy, done, &*service, get_password.clone()).await {
        Handover::Done => return true,
        Handover::Failed => return false,
        Handover::MigrationPending => {}
    }
    let Some(restart) = restart.take() else {
        tracing::warn!(
            "legacy messaging password handover: migration still pending after the one restart; not restarting again"
        );
        return false;
    };
    tracing::info!(
        "legacy messaging password handover: migration pending, restarting the service once"
    );
    restart().await;
    let Some(service) = current() else {
        tracing::warn!("legacy messaging password handover: service not ready after the restart");
        return false;
    };
    match handover(legacy, done, &*service, get_password).await {
        Handover::Done => true,
        Handover::MigrationPending => {
            tracing::warn!(
                "legacy messaging password handover: migration still pending after the restart; not restarting again"
            );
            false
        }
        Handover::Failed => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Handover {
    Done,
    /// The provider refused the unlock with 423: its first-start migration
    /// waits for a restart.
    MigrationPending,
    Failed,
}

async fn handover(
    legacy: &Path,
    done: &Path,
    service: &dyn Transport,
    get_password: impl FnOnce(&str) -> Option<String> + Send + 'static,
) -> Handover {
    if done.exists() {
        return Handover::Done;
    }
    if locked(service).await != Some(true) {
        return Handover::Failed;
    }
    let path = legacy.to_owned();
    let password = tokio::task::spawn_blocking(move || {
        #[derive(serde::Deserialize)]
        struct Header {
            salt: String,
        }
        let header: Header = match std::fs::File::open(path)
            .map_err(|e| e.to_string())
            .and_then(|f| serde_json::from_reader(f).map_err(|e| e.to_string()))
        {
            Ok(header) => header,
            Err(err) => {
                tracing::warn!(
                    "legacy messaging password handover: old keystore unreadable: {err}"
                );
                return None;
            }
        };
        if header.salt.is_empty() {
            tracing::warn!("legacy messaging password handover: old keystore has no salt");
            return None;
        }
        let account = format!("{:x}", Sha256::digest(header.salt.as_bytes()));
        let stored = Zeroizing::new(get_password(&account)?);
        let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(stored.trim()) else {
            tracing::warn!("legacy messaging password handover: stored password is not base64url");
            return None;
        };
        let Ok(text) = String::from_utf8(raw) else {
            tracing::warn!("legacy messaging password handover: stored password is not UTF-8");
            return None;
        };
        Some(Zeroizing::new(text))
    })
    .await;
    let Ok(Some(password)) = password else {
        return Handover::Failed;
    };
    #[derive(serde::Serialize)]
    struct Unlock<'a> {
        password: &'a str,
    }
    let Ok(body) = serde_json::to_vec(&Unlock {
        password: &password,
    }) else {
        return Handover::Failed;
    };
    let result = service
        .send(UpstreamRequest {
            method: "POST",
            path_and_query: "/v1/unlock".into(),
            body: Some(Zeroizing::new(body)),
            timeout: agent24_comm::WRITE_TIMEOUT,
        })
        .await;
    match result {
        Ok(a) if matches!(a.status, 200 | 409) => {
            if let Err(err) = tokio::fs::write(done, b"").await {
                tracing::warn!("legacy messaging password handover: marker not written: {err}");
                return Handover::Failed;
            }
            Handover::Done
        }
        Ok(a) if a.status == 423 => {
            tracing::warn!(
                "legacy messaging password handover: unlock refused with 423 (migration pending)"
            );
            Handover::MigrationPending
        }
        Ok(a) => {
            tracing::warn!(
                "legacy messaging password handover: unlock answered status {}",
                a.status
            );
            Handover::Failed
        }
        Err(err) => {
            tracing::warn!("legacy messaging password handover: unlock not delivered: {err:?}");
            Handover::Failed
        }
    }
}

#[cfg(test)]
mod tests;
