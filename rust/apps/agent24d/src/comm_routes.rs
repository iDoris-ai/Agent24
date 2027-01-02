use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent24_comm::{Provider, Transport, TransportError, UpstreamAnswer, UpstreamRequest};
use agent24_components::resident::{CallError, Endpoint};
use agent24_components::{ComponentState, ResidentComponent, ResidentRegistry};
use axum::Router;
use base64::Engine;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const MESSAGING: &str = "nostr-dm";
type Registry = Arc<ResidentRegistry>;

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
    let routes = agent24_comm::http_router(move || provider(&providers));
    Router::new().nest("/api/v1/comm", routes)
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
            // A stop that fails means the service is not running (the user may
            // have stopped it): starting it here would undo that.
            if let Err(err) = restarting.stop().await {
                tracing::warn!("messaging restart for the password handover: stop failed: {err}");
                return;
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

/// Restart at most once for migration. Without a usable saved password,
/// leave the new generation ready for manual unlock.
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
    let retry = match handover(legacy, done, &*service, get_password.clone()).await {
        Handover::Done => return true,
        Handover::Failed => return false,
        Handover::MigrationPending => true,
        Handover::ManualUnlock => false,
    };
    let Some(restart) = restart.take() else {
        return false;
    };
    tracing::info!("legacy messaging password handover: restarting the locked service once");
    restart().await;
    if !retry {
        return false;
    }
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
        Handover::ManualUnlock | Handover::Failed => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Handover {
    Done,
    /// The provider refused the unlock with 423: its first-start migration
    /// waits for a restart.
    MigrationPending,
    /// The old password is unavailable, so we cannot probe for 423.
    ManualUnlock,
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
    if !legacy.is_file() || agent24_comm::client::locked(service).await != Some(true) {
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
        return Handover::ManualUnlock;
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
