//! The model gateway found by capability (COMPONENT-SPEC-v1; SW-2).
//!
//! The kernel does not name the component that serves models. It asks for the
//! provider of [`MODEL_GATEWAY`] through a [`GatewaySource`], again for every
//! request, and keeps no secret of it. What the provider says about its roles is
//! read here over its admin API: the alias each role answers to (cached per
//! provider origin, so a restart on a new port reads them again) and the model
//! each role is bound to. Changing the daily model, the chat recommendation and
//! the local model list are read the same way.
//!
//! Error mapping follows SW-PLAN §2. A provider that is starting, or that answers
//! its own "starting" 503, is [`starting`]; one that is absent, stopped or failed
//! is [`unavailable`]. Neither waits.

use std::sync::Mutex;
use std::time::Duration;

use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::ModelError;
use crate::gateway::{GatewayError, ModelGateway, Target, error_fields, read_gateway_json};

/// The capability that model calls go through. Locks list it in `provides`.
pub const MODEL_GATEWAY: &str = "model-gateway";

/// Reads of the admin and data APIs (roles, recommendation, local models).
pub const GATEWAY_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Client side of a role switch. The provider gives up loading after 190 s.
pub const ROLE_SWITCH_TIMEOUT: Duration = Duration::from_secs(200);

/// The error code a provider answers while it is still starting.
pub const UPSTREAM_STARTING: &str = "idoris_starting";

/// Prefix of a [`ModelError::Unavailable`] message for a provider on its way to ready.
pub const STARTING: &str = "starting";
/// Prefix of a [`ModelError::Unavailable`] message for a provider that will not answer.
pub const UNAVAILABLE: &str = "unavailable";

const ROLES_MAX_BYTES: usize = 256 * 1024;
const DATA_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Where the provider of [`MODEL_GATEWAY`] stands right now.
#[derive(Debug, Clone)]
pub enum GatewayTarget {
    /// Answering at `base_url` (`http://127.0.0.1:<port>`). `authorization` is the
    /// whole `Authorization` header value for this start (`Bearer <secret>`), or
    /// `None` when the provider takes none. `label` names the provider in
    /// [`crate::router::Served::provider`] and in messages.
    Ready {
        base_url: String,
        authorization: Option<HeaderValue>,
        label: String,
    },
    /// Being installed, started or restarted. The reason is shown.
    Starting(String),
    /// No provider, or one that is stopped or failed. The reason is shown.
    Unavailable(String),
}

/// Finds the provider of [`MODEL_GATEWAY`]. Called for every request: a restart
/// changes the port and the secret, so nothing returned here may be cached.
pub trait GatewaySource: Send + Sync {
    fn current(&self) -> GatewayTarget;
}

/// `starting: <reason>`.
pub fn starting(reason: &str) -> ModelError {
    ModelError::Unavailable(format!("{STARTING}: {reason}"))
}

/// `unavailable: <reason>`.
pub fn unavailable(reason: &str) -> ModelError {
    ModelError::Unavailable(format!("{UNAVAILABLE}: {reason}"))
}

/// The provider is on its way to ready: ask again later.
pub fn is_starting(error: &ModelError) -> bool {
    matches!(error, ModelError::Unavailable(message) if starting_message(message))
}

fn starting_message(message: &str) -> bool {
    message
        .strip_prefix(STARTING)
        .is_some_and(|rest| rest.starts_with(':'))
}

pub(crate) fn is_upstream_starting(fields: &GatewayError) -> bool {
    fields.error_type.as_deref() == Some(UPSTREAM_STARTING)
        || fields.reason_code.as_deref() == Some(UPSTREAM_STARTING)
}

/// One item of `GET /admin/api/v1/roles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayRole {
    pub role: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The model the role resolves to now; `None` when nothing is bound.
    #[serde(default)]
    pub bound_model: Option<String>,
}

/// `role`'s bound model in a roles answer.
pub fn bound_model<'a>(roles: &'a [GatewayRole], role: &str) -> Option<&'a str> {
    roles
        .iter()
        .find(|r| r.role == role)
        .and_then(|r| r.bound_model.as_deref())
}

/// The answer to a successful `PUT /admin/api/v1/roles/daily`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSwitched {
    pub role: String,
    pub model: String,
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub already_loaded: bool,
    #[serde(default)]
    pub load_ms: u64,
}

/// Why a role switch did not happen, already mapped to the kernel's answer
/// ([`Self::status`], [`Self::code`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    /// 400 `model_not_installed`.
    ModelNotInstalled,
    /// 409 `role_switch_in_progress` → 409 `busy`.
    Busy,
    /// 503 `supervisor_busy`: retry.
    SupervisorBusy,
    /// Loading the model failed (503 / 504 / 404): status and code as the provider gave them.
    LoadFailed {
        status: u16,
        code: String,
    },
    /// 500 `role_persist_failed`: the binding is unchanged.
    PersistFailed,
    /// No answer within [`ROLE_SWITCH_TIMEOUT`] → 504. The switch may still have
    /// happened: read the roles again to learn the binding.
    Timeout,
    /// The PUT was sent but its answer was lost (connection reset, or a 2xx
    /// whose body did not arrive whole) → 502 `interrupted`. Read the roles again.
    Interrupted,
    /// The provider is starting → 503 `starting`.
    Starting(String),
    /// No provider, or it cannot be reached → 503 `unavailable`.
    Unavailable(String),
    /// Anything the kernel should not have caused (400 `unsupported_field`, 401,
    /// an unexpected status or body) → 500 `internal`.
    Internal(String),
    Cancelled,
}

impl SwitchError {
    pub fn status(&self) -> u16 {
        match self {
            Self::ModelNotInstalled => 400,
            Self::Busy => 409,
            Self::LoadFailed { status, .. } => *status,
            Self::PersistFailed | Self::Internal(_) => 500,
            Self::Timeout => 504,
            Self::Interrupted => 502,
            Self::SupervisorBusy | Self::Starting(_) | Self::Unavailable(_) | Self::Cancelled => {
                503
            }
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::ModelNotInstalled => "model_not_installed",
            Self::Busy => "busy",
            Self::SupervisorBusy => "supervisor_busy",
            Self::LoadFailed { code, .. } => code,
            Self::PersistFailed => "role_persist_failed",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::Starting(_) => STARTING,
            Self::Unavailable(_) => UNAVAILABLE,
            Self::Internal(_) => "internal",
            Self::Cancelled => "cancelled",
        }
    }

    /// The same request may succeed later.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::SupervisorBusy | Self::Starting(_))
    }

    /// The outcome is unknown: read the roles again before telling the user.
    pub fn reread_roles(&self) -> bool {
        matches!(self, Self::Timeout | Self::Interrupted)
    }

    fn from_model(error: ModelError) -> Self {
        match error {
            ModelError::Cancelled => Self::Cancelled,
            ModelError::Unavailable(message) if starting_message(&message) => {
                Self::Starting(message)
            }
            ModelError::Unavailable(message) => Self::Unavailable(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

/// The aliases calls name their role by. `embed` is set only while the embed
/// role has a model bound (`bound_model` not null): an alias alone is no model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatAliases {
    pub(crate) daily: String,
    pub(crate) deep: String,
    pub(crate) embed: Option<String>,
}

/// What the cached aliases were read from: the provider origin, its label and
/// a hash of the authorization this start uses. A restart on the same port
/// comes with a new secret, so its roles are read again.
fn cache_key(target: &Target) -> CacheKey {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    target.key_bytes().hash(&mut hasher);
    (
        target.origin_key(),
        target.label().to_owned(),
        hasher.finish(),
    )
}

/// Origin, label and authorization hash (see [`cache_key`]).
type CacheKey = (String, String, u64);

/// Aliases of the last provider they were read from (see [`cache_key`]).
#[derive(Default)]
pub(crate) struct AliasCache(Mutex<Option<(CacheKey, ChatAliases)>>);

impl AliasCache {
    fn guard(&self) -> std::sync::MutexGuard<'_, Option<(CacheKey, ChatAliases)>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn cached(&self, key: &CacheKey) -> Option<ChatAliases> {
        self.guard()
            .as_ref()
            .filter(|(at, _)| at == key)
            .map(|(_, aliases)| aliases.clone())
    }

    fn store(&self, key: CacheKey, aliases: ChatAliases) {
        *self.guard() = Some((key, aliases));
    }

    /// Read the roles again on the next call.
    pub(crate) fn forget(&self) {
        *self.guard() = None;
    }

    /// Test seam for [`ModelGateway::preset_aliases`]: any label and authorization
    /// at `origin` use these aliases.
    #[cfg(test)]
    pub(crate) fn preset(&self, origin: &str, aliases: ChatAliases) {
        *self.guard() = Some(((origin.to_owned(), String::new(), 0), aliases));
    }

    #[cfg(test)]
    fn preset_matches(&self, origin: &str) -> Option<ChatAliases> {
        self.guard()
            .as_ref()
            .filter(|((at, label, hash), _)| at == origin && label.is_empty() && *hash == 0)
            .map(|(_, aliases)| aliases.clone())
    }

    /// The aliases for `target`, read once per provider start. A roles read
    /// that the provider refuses or cannot answer is reported as what it is:
    /// `starting` only when the provider says so.
    pub(crate) async fn resolve(
        &self,
        gateway: &ModelGateway,
        target: &Target,
        cancel: &CancellationToken,
    ) -> Result<ChatAliases, ModelError> {
        let key = cache_key(target);
        if let Some(aliases) = self.cached(&key) {
            return Ok(aliases);
        }
        #[cfg(test)]
        if let Some(aliases) = self.preset_matches(&key.0) {
            return Ok(aliases);
        }
        let roles = match gateway.roles_at(target, cancel).await {
            Ok(roles) => roles,
            Err(ModelError::Cancelled) => return Err(ModelError::Cancelled),
            // `starting: …`, `unavailable: unauthorized` and a lost connection
            // (settled by the caller) keep their meaning.
            Err(ModelError::Unavailable(message))
                if starting_message(&message)
                    || message.starts_with(UNAVAILABLE)
                    || message == crate::gateway::CONNECTION_LOST =>
            {
                return Err(ModelError::Unavailable(message));
            }
            Err(error) => {
                tracing::warn!(%error, "model gateway roles could not be read");
                return Err(unavailable("roles_unreadable"));
            }
        };
        let alias = |role: &str| {
            roles
                .iter()
                .find(|r| r.role == role)
                .and_then(|r| r.aliases.first())
                .filter(|alias| !alias.is_empty())
                .cloned()
        };
        let (Some(daily), Some(deep)) = (alias("daily"), alias("deep")) else {
            return Err(unavailable("role_alias_missing"));
        };
        let embed = bound_model(&roles, "embed").and(alias("embed"));
        let aliases = ChatAliases { daily, deep, embed };
        self.store(key, aliases.clone());
        Ok(aliases)
    }
}

fn bad_answer(error: ModelError) -> ModelError {
    match error {
        ModelError::Cancelled | ModelError::Unavailable(_) => error,
        _ => ModelError::Provider("invalid model gateway answer".into()),
    }
}

impl ModelGateway {
    pub(crate) async fn roles_at(
        &self,
        target: &Target,
        cancel: &CancellationToken,
    ) -> Result<Vec<GatewayRole>, ModelError> {
        self.read_json(target, "/admin/api/v1/roles", None, ROLES_MAX_BYTES, cancel)
            .await
    }

    async fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        target: &Target,
        path: &str,
        query: Option<&str>,
        cap: usize,
        cancel: &CancellationToken,
    ) -> Result<T, ModelError> {
        let request = target.authorize(
            self.client()
                .get(target.url(path, query))
                .timeout(GATEWAY_READ_TIMEOUT),
        );
        let response = self
            .send_for(request, cancel, "")
            .await
            .map_err(|e| self.settle(e))?;
        read_gateway_json(response, cap, cancel)
            .await
            .map_err(|e| bad_answer(self.settle(e)))
    }

    /// `GET /admin/api/v1/roles`: every role with its aliases and bound model.
    /// Not cached: a bound model changes with every switch.
    pub async fn roles(&self, cancel: &CancellationToken) -> Result<Vec<GatewayRole>, ModelError> {
        let target = self.target()?;
        self.roles_at(&target, cancel).await
    }

    /// `GET /v1/recommendation?role=chat`, passed through untouched.
    pub async fn chat_recommendation(
        &self,
        cancel: &CancellationToken,
    ) -> Result<serde_json::Value, ModelError> {
        let target = self.target()?;
        self.read_json(
            &target,
            "/v1/recommendation",
            Some("role=chat"),
            DATA_MAX_BYTES,
            cancel,
        )
        .await
    }

    /// `GET /v1/models/local`, passed through untouched.
    pub async fn local_models(
        &self,
        cancel: &CancellationToken,
    ) -> Result<serde_json::Value, ModelError> {
        let target = self.target()?;
        self.read_json(&target, "/v1/models/local", None, DATA_MAX_BYTES, cancel)
            .await
    }

    /// `PUT /admin/api/v1/roles/daily` with `{"model"}`: bind the daily role to
    /// `model`, loading it first. Waits up to [`ROLE_SWITCH_TIMEOUT`].
    pub async fn switch_daily(
        &self,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<RoleSwitched, SwitchError> {
        self.switch_role_within("daily", model, ROLE_SWITCH_TIMEOUT, cancel)
            .await
    }

    pub(crate) async fn switch_role_within(
        &self,
        role: &str,
        model: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RoleSwitched, SwitchError> {
        let target = self.target().map_err(SwitchError::from_model)?;
        let request = target.authorize(
            self.client()
                .put(target.url(&format!("/admin/api/v1/roles/{role}"), None))
                .timeout(timeout)
                .json(&serde_json::json!({ "model": model })),
        );
        // Whether the PUT reached the provider decides what a failure means: one
        // that never connected changed nothing; one sent and then lost (timeout,
        // reset, an unreadable answer) may have switched, so the caller rereads.
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SwitchError::Cancelled),
            response = request.send() => match response {
                Ok(response) => response,
                Err(error) if error.is_connect() => {
                    return Err(SwitchError::Unavailable(format!("{UNAVAILABLE}: connection_failed")));
                }
                Err(error) if error.is_timeout() => return Err(SwitchError::Timeout),
                Err(_) => return Err(SwitchError::Interrupted),
            },
        };
        let status = response.status().as_u16();
        if response.status().is_success() {
            return read_gateway_json(response, ROLES_MAX_BYTES, cancel)
                .await
                .map_err(|error| match error {
                    ModelError::Cancelled => SwitchError::Cancelled,
                    // Accepted, but the answer did not arrive whole.
                    _ => SwitchError::Interrupted,
                });
        }
        let fields = match error_fields(response, cancel).await {
            Ok(fields) => fields,
            Err(ModelError::Cancelled) => return Err(SwitchError::Cancelled),
            Err(_) => GatewayError::default(),
        };
        Err(switch_failure(status, &fields))
    }
}

/// SW-PLAN §2, `PUT /api/v1/models/default`, checked against the provider's source.
fn switch_failure(status: u16, fields: &GatewayError) -> SwitchError {
    let error_type = fields.error_type.as_deref();
    let reason = fields.reason_code.as_deref();
    match (status, error_type, reason) {
        (400, Some("model_not_installed"), _) => SwitchError::ModelNotInstalled,
        (409, _, Some("role_switch_in_progress")) | (409, Some("role_switch_in_progress"), _) => {
            SwitchError::Busy
        }
        (503, _, _) if is_upstream_starting(fields) => {
            SwitchError::Starting(format!("{STARTING}: {UPSTREAM_STARTING}"))
        }
        (503, _, Some("supervisor_busy")) => SwitchError::SupervisorBusy,
        (500, _, Some("role_persist_failed")) => SwitchError::PersistFailed,
        (503 | 504 | 404, _, _) => SwitchError::LoadFailed {
            status,
            code: reason.or(error_type).unwrap_or("load_failed").to_owned(),
        },
        _ => {
            tracing::error!(
                status,
                error_type,
                reason_code = reason,
                "the model gateway refused a role switch the kernel sent"
            );
            SwitchError::Internal(format!(
                "role switch refused (HTTP {status}: {})",
                reason.unwrap_or("no code")
            ))
        }
    }
}

#[cfg(test)]
mod tests;
