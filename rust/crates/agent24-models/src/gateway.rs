//! Exclusive local gateway transport. Inference locality comes from the response.
use super::*;
use crate::router::{Complexity, Served, TaskProfile, Tier};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use zeroize::Zeroizing;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEvidence {
    pub record_id: String,
    pub served_locality: String,
    pub cached: bool,
    pub origin_record_id: Option<String>,
}

/// Validated, memory-only credentials and transport for a loopback iDoris origin.
pub struct ModelGateway {
    origin: Origin,
    client: reqwest::Client,
    request_timeout: Duration,
    embedding_enabled: std::sync::atomic::AtomicBool,
}

/// Where requests go. `Fixed` is one origin and key given at construction.
/// `Source` asks the capability provider again for every request and keeps no
/// secret of its own; only the role aliases are cached, per provider origin.
enum Origin {
    Fixed {
        base: reqwest::Url,
        key: HeaderValue,
    },
    Source {
        source: std::sync::Arc<dyn crate::gateway_roles::GatewaySource>,
        aliases: crate::gateway_roles::AliasCache,
    },
}

/// One request's destination, resolved from [`Origin`]. `label` and `aliases`
/// are set only on the capability path.
pub(crate) struct Target {
    base: reqwest::Url,
    key: Option<HeaderValue>,
    label: Option<String>,
    aliases: Option<crate::gateway_roles::ChatAliases>,
}

impl Target {
    pub(crate) fn url(&self, path: &str, query: Option<&str>) -> reqwest::Url {
        let mut url = self.base.clone();
        url.set_path(path);
        url.set_query(query);
        url
    }

    pub(crate) fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.key {
            Some(key) => request.header(AUTHORIZATION, key.clone()),
            None => request,
        }
    }

    /// The provider origin (scheme, host, port): what cached aliases are keyed by.
    pub(crate) fn origin_key(&self) -> String {
        self.base.as_str().trim_end_matches('/').to_owned()
    }

    fn capability(&self) -> bool {
        self.label.is_some()
    }

    /// `Served::provider` and model inventory entries.
    fn provider_name(&self) -> String {
        match &self.label {
            Some(label) => format!("{label}-local"),
            None => "idoris-local".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionVerification {
    pub model_id: String,
    pub record_id: String,
    pub locality: String,
}

#[derive(Deserialize)]
struct Identity {
    service: String,
    version: String,
    contract_version: String,
    instance_id: String,
    dev_no_key_enabled: bool,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    ready: Option<bool>,
    #[serde(default)]
    upstreams: Vec<UpstreamHealth>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct UpstreamHealth {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub engine_kind: String,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub owned: bool,
}

impl Identity {
    fn model_ready(&self) -> Result<bool, ModelError> {
        match self.phase.as_deref() {
            None if self.ready.is_none() => Ok(true), // Legacy health without readiness fields.
            Some("ready") if self.ready == Some(true) => Ok(true),
            Some("starting") => Ok(false),
            // Degraded with a working upstream still serves; a request routed to a
            // failed card gets iDoris's own 503 with the reason.
            Some("degraded") if self.upstreams.iter().any(|u| u.state == "ready") => Ok(true),
            // iDoris retries signature checks and slow starts in the background
            // without publishing `starting`. Keep the same bounded readiness wait.
            Some("degraded")
                if self.upstreams.iter().any(|u| {
                    matches!(u.state.as_str(), "starting" | "restarting")
                        || matches!(
                            u.reason.as_deref(),
                            Some("engine_verify_timeout" | "startup_timeout")
                        )
                }) =>
            {
                Ok(false)
            }
            _ => Err(ModelError::Unavailable(format!(
                "idoris_unavailable: {}",
                self.upstreams
                    .iter()
                    .find_map(|u| u.reason.as_deref())
                    .unwrap_or("not_ready")
            ))),
        }
    }
}

fn invalid(message: &str) -> ModelError {
    ModelError::Provider(message.into())
}

fn transport_error(error: reqwest::Error) -> ModelError {
    use std::error::Error;
    let mut source: Option<&(dyn Error + 'static)> = Some(&error);
    let mut connection_lost = hung_up(&error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            connection_lost |= io.kind() == std::io::ErrorKind::ConnectionRefused;
        }
        source = cause.source();
    }
    ModelError::Unavailable(
        if connection_lost {
            "idoris_connection_lost"
        } else {
            "iDoris unavailable"
        }
        .into(),
    )
}

pub(crate) async fn read_gateway_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    cap: usize,
    cancel: &CancellationToken,
) -> Result<T, ModelError> {
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            chunk = response.chunk() => chunk.map_err(transport_error)?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if body.len() + chunk.len() > cap {
            return Err(invalid("iDoris response exceeds size limit"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| invalid("invalid iDoris response"))
}

/// iDoris `correlation.rs` rejects a trace id that is blank (`trim` empty),
/// longer than 128 UTF-16 code units, or contains a control character
/// (`INVALID_CORRELATION_TRACE_ID`). Omit the header instead of sending one.
const GATEWAY_TRACE_ID_MAX_UTF16_UNITS: usize = 128;

/// 一次性取回整段回答（非流式）的上限。模块回调（如 Sin90 生成简报）走这里：
/// 27B 模型冷启动要先装回内存，加上生成常常超过 2 分钟（2026-12 实测首次总在 120 s 被切）。
/// 和 agent24d 那一层的 30 分钟兜底一致；流式请求另有 Progress 预算，不受这里影响。
const BUFFERED_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

fn correlation_trace_id(raw: &str) -> Option<&str> {
    if raw.trim().is_empty()
        || raw.encode_utf16().count() > GATEWAY_TRACE_ID_MAX_UTF16_UNITS
        || raw.chars().any(char::is_control)
    {
        None
    } else {
        Some(raw)
    }
}

fn response_error(error: ModelError) -> ModelError {
    match error {
        ModelError::Cancelled => ModelError::Cancelled,
        ModelError::Unavailable(reason) if reason == "idoris_connection_lost" => {
            ModelError::Unavailable(reason)
        }
        ModelError::Unavailable(_) => ModelError::Unavailable("iDoris unavailable".into()),
        _ => invalid("invalid iDoris response"),
    }
}

#[derive(Default)]
pub(crate) struct GatewayError {
    pub(crate) error_type: Option<String>,
    pub(crate) reason_code: Option<String>,
    pub(crate) remediation: Option<String>,
}

/// Read the wire type, reason and guidance from a capped, cancellable body.
pub(crate) async fn error_fields(
    mut response: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<GatewayError, ModelError> {
    let read = async {
        let mut body = Vec::new();
        while body.len() < 4096 {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    body.extend_from_slice(&chunk[..chunk.len().min(4096 - body.len())])
                }
                _ => break,
            }
        }
        body
    };
    let body = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ModelError::Cancelled),
        body = read => body,
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return Ok(GatewayError::default());
    };
    // iDoris sends these inside `error` or at the top level; read both.
    let field = |name: &str| {
        value
            .get("error")
            .and_then(|error| error.get(name))
            .or_else(|| value.get(name))
            .and_then(serde_json::Value::as_str)
    };
    Ok(GatewayError {
        error_type: field("type").and_then(wire_code),
        reason_code: field("reason_code")
            .or_else(|| field("type"))
            .and_then(wire_code),
        remediation: field("remediation")
            .map(|text| text.chars().filter(|c| !c.is_control()).take(200).collect()),
    })
}

/// A wire code is a short identifier. Anything else is body text and is dropped,
/// because codes are copied into error messages and logs.
fn wire_code(raw: &str) -> Option<String> {
    (!raw.is_empty()
        && raw.len() <= 64
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then(|| raw.to_owned())
}

impl ModelGateway {
    pub fn set_embedding_enabled(&self, enabled: bool) {
        self.embedding_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn embedding_available(&self) -> Result<(), ModelError> {
        if self
            .embedding_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Ok(())
        } else {
            Err(ModelError::Unavailable(
                "missing embedding model bge-m3".into(),
            ))
        }
    }

    /// Development switch. `None` when `AGENT24_DEV_IDORIS_URL` is unset.
    /// A set URL with a missing or rejected key is `Some(Err)` so the slot
    /// blocks instead of opening a second, direct model path.
    pub(crate) fn from_dev_env() -> Option<Result<Self, String>> {
        let raw = match std::env::var("AGENT24_DEV_IDORIS_URL") {
            Ok(raw) => raw,
            Err(std::env::VarError::NotPresent) => return None,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Some(Err("invalid iDoris gateway URL".into()));
            }
        };
        if raw.trim().is_empty() {
            return None;
        }
        let secret = match std::env::var("AGENT24_DEV_IDORIS_KEY") {
            Ok(secret) if !secret.trim().is_empty() => secret,
            _ => return Some(Err("missing iDoris data key".into())),
        };
        Some(Self::from_credentials(&raw, Zeroizing::new(secret)))
    }

    /// Construct an exclusive loopback gateway without modifying process state.
    pub fn from_credentials(url: &str, secret: Zeroizing<String>) -> Result<Self, String> {
        let base = reqwest::Url::parse(url).map_err(|_| "invalid iDoris gateway URL")?;
        if !crate::router::is_loopback_url(base.as_str())
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.path() != "/"
        {
            return Err("iDoris gateway URL must be a loopback HTTP(S) origin".into());
        }
        if !secret.starts_with("idk_") || secret.len() <= 4 {
            return Err("iDoris requires a virtual data key, not an Admin token".into());
        }
        let bearer = Zeroizing::new(format!("Bearer {}", secret.as_str()));
        let mut key =
            HeaderValue::from_str(bearer.as_str()).map_err(|_| "invalid iDoris data key")?;
        key.set_sensitive(true);
        let client = base_client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(BUFFERED_REQUEST_TIMEOUT)
            .build()
            .map_err(|_| "cannot build iDoris client")?;
        Ok(Self {
            origin: Origin::Fixed { base, key },
            client,
            request_timeout: BUFFERED_REQUEST_TIMEOUT,
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        })
    }

    /// A gateway whose provider is found by capability: `source` is asked again
    /// for every request and nothing it returns is kept but the role aliases,
    /// cached per provider origin. Any authorization the provider takes is
    /// accepted (no key format). Embeddings stay off on this path.
    pub fn from_source(
        source: std::sync::Arc<dyn crate::gateway_roles::GatewaySource>,
    ) -> Result<Self, String> {
        let client = base_client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(BUFFERED_REQUEST_TIMEOUT)
            .build()
            .map_err(|_| "cannot build the model gateway client")?;
        Ok(Self {
            origin: Origin::Source {
                source,
                aliases: crate::gateway_roles::AliasCache::default(),
            },
            client,
            request_timeout: BUFFERED_REQUEST_TIMEOUT,
            embedding_enabled: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Where this request goes. On the capability path the provider is asked
    /// now; a provider that is starting or unavailable fails at once, with no wait.
    pub(crate) fn target(&self) -> Result<Target, ModelError> {
        use crate::gateway_roles::GatewayTarget;
        match &self.origin {
            Origin::Fixed { base, key } => Ok(Target {
                base: base.clone(),
                key: Some(key.clone()),
                label: None,
                aliases: None,
            }),
            Origin::Source { source, .. } => match source.current() {
                GatewayTarget::Ready {
                    base_url,
                    authorization,
                    label,
                } => {
                    let base = reqwest::Url::parse(&base_url)
                        .ok()
                        .filter(|base| {
                            crate::router::is_loopback_url(base.as_str())
                                && base.username().is_empty()
                                && base.password().is_none()
                                && base.query().is_none()
                                && base.fragment().is_none()
                                && base.path() == "/"
                        })
                        .ok_or_else(|| {
                            crate::gateway_roles::unavailable("provider_address_rejected")
                        })?;
                    Ok(Target {
                        base,
                        key: authorization,
                        label: Some(label),
                        aliases: None,
                    })
                }
                GatewayTarget::Starting(reason) => Err(crate::gateway_roles::starting(&reason)),
                GatewayTarget::Unavailable(reason) => {
                    Err(crate::gateway_roles::unavailable(&reason))
                }
            },
        }
    }

    /// [`Self::target`], with the chat role aliases on the capability path.
    async fn chat_target(&self, cancel: &CancellationToken) -> Result<Target, ModelError> {
        let mut target = self.target()?;
        if let Origin::Source { aliases, .. } = &self.origin {
            target.aliases = Some(aliases.resolve(self, &target, cancel).await?);
        }
        Ok(target)
    }

    fn is_fixed(&self) -> bool {
        matches!(self.origin, Origin::Fixed { .. })
    }

    /// Origin without a trailing slash. Callers append `/v1/...`.
    /// Empty on the capability path, which has no embeddings.
    pub(crate) fn origin(&self) -> String {
        match &self.origin {
            Origin::Fixed { base, .. } => base.as_str().trim_end_matches('/').to_owned(),
            Origin::Source { .. } => String::new(),
        }
    }

    /// Virtual data key carried on the Authorization header.
    pub(crate) fn data_key(&self) -> Result<&str, ModelError> {
        let Origin::Fixed { key, .. } = &self.origin else {
            return Err(ModelError::Provider(
                "the capability path keeps no data key".into(),
            ));
        };
        let raw = key
            .to_str()
            .map_err(|_| ModelError::Provider("invalid iDoris data key".into()))?;
        raw.strip_prefix("Bearer ")
            .filter(|key| !key.is_empty())
            .ok_or_else(|| ModelError::Provider("invalid iDoris data key".into()))
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
        role: &str,
    ) -> Result<reqwest::Response, ModelError> {
        self.send_for(request, cancel, role, false).await
    }

    /// [`Self::send`]; `capability` selects the capability path's error mapping.
    pub(crate) async fn send_for(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
        role: &str,
        capability: bool,
    ) -> Result<reqwest::Response, ModelError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ModelError::Cancelled),
            response = request.send() =>
                response.map_err(transport_error)?,
        };
        Self::finish_response_for(response, cancel, role, capability).await
    }

    /// On the capability path two answers map differently: the provider's own
    /// "starting" 503 becomes [`crate::gateway_roles::starting`], and a 401 (the
    /// kernel's launch secret refused) is an internal fault reported as unavailable.
    async fn finish_response_for(
        response: reqwest::Response,
        cancel: &CancellationToken,
        role: &str,
        capability: bool,
    ) -> Result<reqwest::Response, ModelError> {
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let mut reason = None;
            if capability && code == 401 {
                tracing::error!(
                    status = code,
                    "the model gateway refused the kernel's authorization"
                );
                return Err(crate::gateway_roles::unavailable("unauthorized"));
            }
            if code == 503 || code == 502 {
                let fields = error_fields(response, cancel).await?;
                if capability && code == 503 && crate::gateway_roles::is_upstream_starting(&fields)
                {
                    return Err(crate::gateway_roles::starting(
                        crate::gateway_roles::UPSTREAM_STARTING,
                    ));
                }
                // Health polls pass no role; only a refused model call is logged.
                if !role.is_empty() {
                    tracing::warn!(
                        status = code,
                        error_type = fields.error_type.as_deref(),
                        reason_code = fields.reason_code.as_deref(),
                        remediation = fields.remediation.as_deref(),
                        "iDoris refused a model call"
                    );
                }
                // iDoris wire contract §2.8: confirmation is a type; lifecycle
                // contention is a reason. Remediation is display guidance only.
                match (
                    code,
                    fields.error_type.as_deref(),
                    fields.reason_code.as_deref(),
                ) {
                    (503, Some("headroom_confirmation_required"), _) => {
                        return Err(ModelError::GatewayHeadroomConfirmationRequired {
                            role: role.to_owned(),
                            remediation: fields.remediation,
                        });
                    }
                    (503, Some("local_only_unavailable"), Some("supervisor_busy")) => {
                        return Err(ModelError::GatewaySupervisorBusy);
                    }
                    (503, _, Some("local_only_unavailable")) => {
                        return Err(ModelError::Unavailable(
                            "no local model available in iDoris (local_only_unavailable)".into(),
                        ));
                    }
                    // A degraded iDoris names the failed upstream's reason (e.g. engine_not_found).
                    (503, Some("local_only_unavailable"), Some(reason)) => {
                        return Err(ModelError::Unavailable(format!(
                            "idoris_unavailable: {reason}"
                        )));
                    }
                    // Terminal: iDoris's own upstream credential or access was
                    // refused. Retrying or switching provider cannot fix it.
                    (502, _, Some("upstream_auth_failed")) => {
                        return Err(ModelError::Rejected {
                            status: 502,
                            message: "iDoris's upstream provider rejected authentication or access (upstream_auth_failed): check the iDoris operator's upstream key (e.g. IDORIS_OMLX_API_KEY) or the provider's permissions".into(),
                        });
                    }
                    _ => {}
                }
                reason = fields.reason_code;
            }
            if status.is_server_error() || code == 429 {
                // Keep the gateway's reason: "HTTP 503" alone cannot be diagnosed.
                return Err(ModelError::Unavailable(match reason {
                    Some(reason) => format!("iDoris unavailable (HTTP {code}: {reason})"),
                    None => format!("iDoris unavailable (HTTP {code})"),
                }));
            }
            let message = match code {
                401 => "iDoris rejected the data key (HTTP 401): check the data key".to_string(),
                403 => "iDoris refused this role for the data key (HTTP 403): check the key's role scope".to_string(),
                _ => format!("iDoris refused the request (HTTP {code})"),
            };
            return Err(ModelError::Rejected {
                status: code,
                message,
            });
        }
        Ok(response)
    }

    /// On the capability path readiness is the provider's state, read without a request.
    pub async fn check_health(&self, cancel: &CancellationToken) -> Result<(), ModelError> {
        if !self.is_fixed() {
            return self.target().map(|_| ());
        }
        self.health_identity(cancel).await.map(|_| ())
    }

    /// Read per-engine health, including engines that cannot serve inference.
    /// Not on the capability path: the component lifecycle reports that.
    pub async fn engines(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<UpstreamHealth>, ModelError> {
        if !self.is_fixed() {
            return Err(ModelError::Provider(
                "engine health is reported by the component state".into(),
            ));
        }
        self.health_identity(cancel)
            .await
            .map(|identity| identity.upstreams)
    }

    async fn health_identity(&self, cancel: &CancellationToken) -> Result<Identity, ModelError> {
        let target = self.target()?;
        let response = self
            .send(
                self.client
                    .get(target.url("/health", None))
                    .timeout(Duration::from_secs(2)),
                cancel,
                "",
            )
            .await?;
        let identity: Identity = read_gateway_json(response, 4096, cancel)
            .await
            .map_err(response_error)?;
        if identity.service == "idoris" && !contract_version_accepted(&identity.contract_version) {
            return Err(invalid(&format!(
                "iDoris contract_version {:?} not supported: expected major {}, minor >= {}",
                identity.contract_version,
                agent24_idoris::IdorisLock::embedded().contract_major,
                agent24_idoris::IdorisLock::embedded().min_contract_minor
            )));
        }
        if identity.service != "idoris"
            || identity.version.is_empty()
            || identity.instance_id.is_empty()
            || identity.dev_no_key_enabled
        {
            return Err(invalid("iDoris identity or security mode mismatch"));
        }
        Ok(identity)
    }

    async fn wait_model_ready(&self, cancel: &CancellationToken) -> Result<String, ModelError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let identity = tokio::time::timeout_at(deadline, self.health_identity(cancel))
                .await
                .map_err(|_| {
                    ModelError::Unavailable(
                        "idoris_unavailable: readiness_timeout; retry_after=5".into(),
                    )
                })??;
            if identity.model_ready()? {
                return Ok(identity.contract_version);
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => return Err(ModelError::Unavailable("idoris_unavailable: readiness_timeout; retry_after=5".into())),
                _ = tokio::time::sleep(Duration::from_millis(250)) => {},
            }
        }
    }

    /// Perform a real daily chat and return only validated inference evidence.
    /// Headroom confirmation applies to this probe only and is never retained.
    pub async fn verify_connection(
        &self,
        headroom_confirmed: bool,
        cancel: &CancellationToken,
    ) -> Result<ConnectionVerification, ModelError> {
        let request = CompletionRequest {
            messages: vec![Msg::user("Hi")],
            model: None,
            tools: vec![],
            response_format: None,
            // One token can come back with no content, which iDoris 0.6.1 reports as 503.
            max_tokens: std::num::NonZeroU32::new(16),
            disable_thinking: true,
            idoris_headroom_confirmed: headroom_confirmed,
            temperature: None,
            progress: None,
        };
        let served = self
            .complete(
                TaskProfile::default(),
                &request,
                cancel,
                None,
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let evidence = served
            .gateway
            .ok_or_else(|| invalid("missing iDoris evidence"))?;
        Ok(ConnectionVerification {
            model_id: served
                .response
                .model_id
                .ok_or_else(|| invalid("missing iDoris model"))?,
            record_id: evidence.record_id,
            locality: evidence.served_locality,
        })
    }

    pub(crate) async fn complete(
        &self,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
    ) -> Result<Served, ModelError> {
        if self.is_fixed() {
            self.wait_model_ready(cancel).await?;
        }
        let target = self.chat_target(cancel).await?;
        tokio::time::timeout(
            self.request_timeout,
            self.complete_inner(
                &target,
                profile,
                req,
                cancel,
                request_id,
                inference_id,
                ChatDelivery::Buffered,
            ),
        )
        .await
        .map_err(|_| ModelError::Unavailable("iDoris request timed out".into()))?
    }

    /// One answer, with each content piece sent on `deltas` as it arrives.
    /// Tools, or a contract older than 1.4.0 (or none we could read), stay on
    /// [`Self::complete`] and emit the finished text once.
    pub(crate) async fn complete_streamed(
        &self,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
        deltas: &tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Served, ModelError> {
        // Health is where the gateway's contract version is read. A failure
        // here is the same failure `complete` would return; an absent version
        // is "not 1.4.0", not a second error.
        // The capability path's provider declares its contract in its lock and
        // streams whenever there are no tools.
        let incremental = if self.is_fixed() {
            let version = if req.tools.is_empty() {
                Some(self.wait_model_ready(cancel).await?)
            } else {
                None
            };
            version
                .as_deref()
                .is_some_and(contract_supports_ondemand_stream)
        } else {
            req.tools.is_empty()
        };
        if incremental {
            let target = self.chat_target(cancel).await?;
            return self
                .complete_inner(
                    &target,
                    profile,
                    req,
                    cancel,
                    request_id,
                    inference_id,
                    ChatDelivery::Incremental(deltas),
                )
                .await;
        }
        let served = self
            .complete(profile, req, cancel, request_id, inference_id)
            .await?;
        if let Some(text) = served.response.message.content.as_deref() {
            crate::stream::push_delta(deltas, text);
        }
        Ok(served)
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_inner(
        &self,
        target: &Target,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
        delivery: ChatDelivery<'_>,
    ) -> Result<Served, ModelError> {
        let (complexity, role) = match profile.complexity {
            Complexity::Simple => ("simple", "idoris/daily"),
            Complexity::Complex => ("complex", "idoris/deep"),
        };
        // The capability path names the role by the alias its provider lists.
        let role = match (&target.aliases, profile.complexity) {
            (Some(aliases), Complexity::Simple) => aliases.daily.as_str(),
            (Some(aliases), Complexity::Complex) => aliases.deep.as_str(),
            (None, _) => role,
        };
        let capability = target.capability();
        let streaming = matches!(delivery, ChatDelivery::Incremental(_));
        // This first consumer supports local-only execution; Any may tighten to local.
        let mut body = gateway_body(req, role);
        if streaming {
            let Some(obj) = body.as_object_mut() else {
                return Err(invalid("iDoris request body is not an object"));
            };
            obj.insert("stream".into(), serde_json::Value::Bool(true));
            obj.insert(
                "stream_options".into(),
                serde_json::json!({ "include_usage": true }),
            );
        }
        // Request-Id is iDoris's idempotency key: the same id with a different
        // payload is 409 `request_id_conflict`. One admitted kernel id may bind
        // many calls, so it travels on Trace-Id. The router mints a separate key
        // for each call and reuses it when retrying that same payload.
        let mut call = target
            .authorize(self.client.post(target.url("/v1/chat/completions", None)))
            .header("X-iDoris-Privacy", "local_only")
            .header("X-iDoris-Complexity", complexity)
            .header("X-iDoris-Request-Id", inference_id);
        if let Some(trace_id) = request_id.and_then(correlation_trace_id) {
            call = call.header("X-iDoris-Trace-Id", trace_id);
        }
        if req.idoris_headroom_confirmed {
            call = call.header("X-iDoris-Headroom-Breach", "confirmed");
        }
        // The client timeout (BUFFERED_REQUEST_TIMEOUT) is for a whole answer. A stream is bounded
        // by Progress instead (first chunk 120s, stall 60s, deadline 600s),
        // so this request must outlive that deadline.
        if streaming {
            call = call.timeout(Duration::from_secs(601));
        }
        let call = call.json(&body);
        let started = std::time::Instant::now();
        let progress = if streaming {
            let deadline = started
                .checked_add(Duration::from_secs(600))
                .ok_or_else(|| {
                    ModelError::Unavailable("iDoris: past the call's deadline".into())
                })?;
            Some(Progress {
                deadline,
                first_chunk: Duration::from_secs(120),
                stall: Duration::from_secs(60),
            })
        } else {
            None
        };
        let mut retries = 0;
        let response = loop {
            let attempt = call
                .try_clone()
                .ok_or_else(|| invalid("cannot replay iDoris request"))?;
            let result = if let Some(p) = progress {
                let (at, what) = crate::stream::due(&p, started, None);
                match crate::stream::until(attempt.send(), at, cancel).await? {
                    None => {
                        return Err(ModelError::Unavailable(format!("iDoris: {what}")));
                    }
                    Some(Ok(response)) => {
                        Self::finish_response_for(response, cancel, role, capability).await
                    }
                    Some(Err(error)) => Err(transport_error(error)),
                }
            } else {
                self.send_for(attempt, cancel, role, capability).await
            };
            match result {
                Err(ModelError::GatewaySupervisorBusy) if retries < 3 => {
                    let delay = Duration::from_secs(1 << retries);
                    retries += 1;
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(ModelError::Cancelled),
                        () = tokio::time::sleep(delay) => {}
                    }
                }
                result => break result?,
            }
        };
        // Evidence arrives with the headers, before any event of the body.
        let evidence = attested(&response)?;
        let response = match delivery {
            ChatDelivery::Buffered => {
                let parsed = read_gateway_json(response, MAX_CHAT_RESPONSE_BYTES, cancel)
                    .await
                    .map_err(response_error)?;
                if let Some(label) = &target.label {
                    completion_response(parsed, label).map_err(response_error)?
                } else {
                    completion_response(parsed, "iDoris").map_err(response_error)?
                }
            }
            ChatDelivery::Incremental(deltas) => {
                let Some(p) = progress else {
                    return Err(invalid("iDoris stream has no progress budget"));
                };
                let name = target.label.as_deref().unwrap_or(
                    // The fixed origin keeps the name its messages always had.
                    "iDoris",
                );
                let streamed = crate::stream::read(
                    response,
                    &p,
                    started,
                    cancel,
                    name,
                    Some(deltas),
                    crate::stream::StreamEnd::Done,
                )
                .await
                .map_err(|error| match error {
                    ModelError::Unavailable(_) | ModelError::Cancelled => error,
                    other => response_error(other),
                })?;
                CompletionResponse {
                    message: Msg::assistant(Some(streamed.content), vec![]),
                    usage: usage_of(streamed.usage),
                    model_id: streamed.model,
                }
            }
        };
        if response.model_id.is_none() {
            return Err(invalid("iDoris response has no actual model identity"));
        }
        tracing::info!(idoris_record_id = %evidence.record_id, served_locality = "loopback", actual_model_id = ?response.model_id, cached = evidence.cached, origin_record_id = ?evidence.origin_record_id, "iDoris completion");
        Ok(Served {
            provider: target.provider_name(),
            tier: Tier::Local,
            response,
            gateway: Some(evidence),
        })
    }

    pub(crate) async fn models(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<Model>, ModelError> {
        self.check_health(cancel).await?;
        let target = self.target()?;
        let response = self
            .send_for(
                target.authorize(
                    self.client
                        .get(target.url("/v1/models", None))
                        .timeout(Duration::from_secs(2)),
                ),
                cancel,
                "",
                target.capability(),
            )
            .await?;
        #[derive(Deserialize)]
        struct Inventory {
            data: Vec<OaModelEntry>,
        }
        let parsed: Inventory = read_gateway_json(response, MAX_MODELS_RESPONSE_BYTES, cancel)
            .await
            .map_err(response_error)?;
        Ok(parsed
            .data
            .into_iter()
            .map(|model| Model {
                id: model.id,
                provider: target.provider_name(),
                tier: "local".into(),
                // An inventory entry is not evidence that the backend model is loaded.
                loaded: false,
            })
            .collect())
    }
}

/// Buffered is today's whole answer. Incremental emits each content piece.
enum ChatDelivery<'a> {
    Buffered,
    Incremental(&'a tokio::sync::mpsc::UnboundedSender<String>),
}

/// Evidence headers must be unambiguous: absent, or exactly one valid UTF-8
/// value. Repeated or non-UTF-8 values are contradictory evidence and fail closed.
fn attested(response: &reqwest::Response) -> Result<GatewayEvidence, ModelError> {
    let header = |name: &str| -> Result<Option<&str>, ModelError> {
        let mut values = response.headers().get_all(name).iter();
        let Some(first) = values.next() else {
            return Ok(None);
        };
        if values.next().is_some() {
            return Err(invalid("iDoris sent a duplicated evidence header"));
        }
        first
            .to_str()
            .map(Some)
            .map_err(|_| invalid("iDoris evidence header is not valid UTF-8"))
    };
    if header("x-idoris-served-locality")? != Some("loopback") {
        return Err(invalid("iDoris did not attest loopback inference"));
    }
    let record_ok = |id: &str| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let record_id = header("x-idoris-record-id")?
        .filter(|id| record_ok(id))
        .ok_or_else(|| invalid("iDoris response has no valid record ID"))?
        .to_owned();
    let cached = match header("x-idoris-cached")? {
        None | Some("false") => false,
        Some("true") => true,
        _ => return Err(invalid("invalid iDoris cache evidence")),
    };
    let origin_record_id = if cached {
        Some(
            header("x-idoris-origin-record-id")?
                .filter(|id| record_ok(id))
                .ok_or_else(|| invalid("cached iDoris response has no valid origin record ID"))?
                .to_owned(),
        )
    } else {
        None
    };
    Ok(GatewayEvidence {
        record_id,
        served_locality: "loopback".into(),
        cached,
        origin_record_id,
    })
}

/// Request body for the iDoris gateway. The lifecycle path whitelists request
/// fields (`model, messages, stream, max_tokens, tools, response_format,
/// chat_template_kwargs, disable_thinking`) and answers 400
/// `unsupported_parameter` to anything else, so `temperature` is never
/// forwarded here even when the caller set it (other providers send it).
/// `disable_thinking: true` is added only when this call asked to skip native
/// thinking. A false flag adds nothing, so an omitted choice stays today's body.
fn gateway_body(req: &CompletionRequest, role: &str) -> serde_json::Value {
    let mut body = completion_body(req, role, true, false);
    if let Some(obj) = body.as_object_mut() {
        obj.remove("temperature");
        // Agent24's data key is role-scoped (daily/deep/embed): a concrete model
        // name is a role-less request and iDoris answers 403. The model behind
        // a role is chosen by the iDoris binding, so the wire always names the
        // role, whatever model a caller asked for.
        obj.insert("model".into(), serde_json::Value::String(role.to_owned()));
        if req.disable_thinking {
            obj.insert("disable_thinking".into(), serde_json::Value::Bool(true));
        }
    }
    body
}

/// Managed and external iDoris use the same pinned contract requirements.
fn contract_version_accepted(v: &str) -> bool {
    agent24_idoris::IdorisLock::embedded()
        .check_contract(v)
        .is_ok()
}

/// On-demand `stream: true` starts at contract 1.4.0. A missing, unparseable,
/// or pre-release version does not have it.
fn contract_supports_ondemand_stream(version: &str) -> bool {
    let Some((major, minor, patch)) = parse_release(version) else {
        return false;
    };
    (major, minor, patch) >= (1, 4, 0)
}

fn parse_release(version: &str) -> Option<(u64, u64, u64)> {
    if version.split_once('-').is_some() {
        return None;
    }
    let version = match version.split_once('+') {
        Some((core, _)) => core,
        None => version,
    };
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::router::Privacy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn buffered_calls_outlive_a_cold_model_load() {
        // 2026-12：简报首次生成要先把 27B 装回内存，总在 120 s 被切；整段回答的上限不能再是 2 分钟。
        let gateway = ModelGateway::from_credentials(
            "http://127.0.0.1:9/",
            Zeroizing::new("idk_test".to_owned()),
        )
        .unwrap();
        assert_eq!(gateway.request_timeout, Duration::from_secs(30 * 60));
    }

    async fn hanging_gateway(
        busy: bool,
    ) -> (
        ModelGateway,
        tokio::sync::oneshot::Receiver<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base =
            reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let (sent, received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut sent = Some(sent);
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                let mut buf = [0_u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(end) = data.windows(4).position(|s| s == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]);
                        let len = headers
                            .lines()
                            .find_map(|s| {
                                s.split_once(':')
                                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                if data.starts_with(b"POST ") {
                    if busy {
                        let body = r#"{"error":{"type":"local_only_unavailable","reason_code":"supervisor_busy"}}"#;
                        socket.write_all(format!("HTTP/1.1 503 X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                        sent.take().unwrap().send(()).unwrap();
                        continue;
                    }
                    sent.take().unwrap().send(()).unwrap();
                    std::future::pending::<()>().await;
                }
                let body = serde_json::json!({"service":"idoris","version":"0.3.0","contract_version":agent24_idoris::IdorisLock::embedded().tested_contract_version,"instance_id":"fixture","dev_no_key_enabled":false}).to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let gateway = ModelGateway {
            origin: Origin::Fixed {
                base,
                key: HeaderValue::from_static("Bearer idk_fixture"),
            },
            client: base_client_builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            request_timeout: Duration::from_secs(1),
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        };
        (gateway, received, server)
    }

    async fn pending_call(
        cancel: CancellationToken,
        gateway: ModelGateway,
    ) -> Result<Served, ModelError> {
        let request = CompletionRequest {
            messages: vec![Msg::user("fixture")],
            model: None,
            tools: vec![],
            response_format: None,
            max_tokens: None,
            disable_thinking: false,
            idoris_headroom_confirmed: false,
            progress: None,
            temperature: None,
        };
        gateway
            .complete(
                TaskProfile {
                    privacy: Privacy::LocalOnly,
                    complexity: Complexity::Simple,
                },
                &request,
                &cancel,
                None,
                &uuid::Uuid::new_v4().to_string(),
            )
            .await
    }

    #[test]
    fn s1_4_gateway_contract_matches_managed_lock() {
        for version in [
            "1.0.0",
            "1.0.1",
            "1.0.99",
            "1.1.0",
            "1.9.3",
            "2.0.0",
            "1.1.0-rc1",
            "1.1.0+build",
            "invalid",
        ] {
            assert_eq!(
                contract_version_accepted(version),
                agent24_idoris::IdorisLock::embedded()
                    .check_contract(version)
                    .is_ok(),
                "{version}"
            );
        }
        for ok in ["1.1.0", "1.9.3"] {
            assert!(contract_version_accepted(ok), "should accept {ok:?}");
        }
        for bad in [
            "1.0.0",
            "1.0.1",
            "1.0.99",
            "0.9.9",
            "2.0.0",
            "1.1",
            "v1.1.0",
            "",
            "1.1.0-rc1",
        ] {
            assert!(!contract_version_accepted(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn direct_thinking_sends_native_disable_without_truncation_or_substitution() {
        let mut request = CompletionRequest {
            messages: vec![Msg::user("你现在用的什么模型")],
            model: Some("must-not-replace".into()),
            tools: vec![],
            response_format: None,
            max_tokens: None,
            disable_thinking: true,
            idoris_headroom_confirmed: false,
            progress: None,
            temperature: None,
        };
        let body = gateway_body(&request, "idoris/daily");
        assert_eq!(body["messages"][0]["content"], "你现在用的什么模型");
        assert_eq!(body["model"], "idoris/daily");
        assert_eq!(body["disable_thinking"], true);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert!(body.get("max_tokens").is_none(), "{body}");
        assert!(body.get("thinking_budget").is_none(), "{body}");
        assert!(body.get("reasoning_effort").is_none(), "{body}");

        request.disable_thinking = false;
        let legacy = gateway_body(&request, "idoris/daily");
        assert!(legacy.get("disable_thinking").is_none(), "{legacy}");
        assert!(legacy.get("chat_template_kwargs").is_none(), "{legacy}");
        assert!(legacy.get("max_tokens").is_none(), "{legacy}");
        assert_eq!(legacy["messages"][0]["content"], "你现在用的什么模型");
    }

    #[test]
    fn gateway_body_never_carries_temperature_while_other_providers_do() {
        let request = CompletionRequest {
            messages: vec![Msg::user("fixture")],
            model: None,
            tools: vec![],
            response_format: None,
            max_tokens: None,
            disable_thinking: false,
            idoris_headroom_confirmed: false,
            progress: None,
            temperature: Some(0.7),
        };
        let gateway = gateway_body(&request, "idoris/daily");
        assert!(gateway.get("temperature").is_none(), "{gateway}");
        assert_eq!(gateway["model"], "idoris/daily");
        // Control: the shared builder (used by every other provider) still sends it.
        let other = completion_body(&request, "m", false, false);
        assert_eq!(other["temperature"].as_f64(), Some(0.7));
    }

    #[test]
    fn correlation_trace_id_keeps_sendable_ids_and_omits_rejected_ones() {
        assert_eq!(correlation_trace_id("req_ok"), Some("req_ok"));
        // iDoris preserves surrounding spaces; only a trim-empty value is blank.
        assert_eq!(correlation_trace_id("  kept  "), Some("  kept  "));
        let ascii_max = "a".repeat(128);
        assert_eq!(correlation_trace_id(&ascii_max), Some(ascii_max.as_str()));
        assert_eq!(correlation_trace_id(&"a".repeat(129)), None);
        // U+1F600 is one scalar and two UTF-16 units. 64 of them is the limit.
        let emoji_max = "😀".repeat(64);
        assert_eq!(emoji_max.encode_utf16().count(), 128);
        assert_eq!(correlation_trace_id(&emoji_max), Some(emoji_max.as_str()));
        assert!(reqwest::header::HeaderValue::from_str(&emoji_max).is_ok());
        assert_eq!(correlation_trace_id(&format!("{emoji_max}a")), None);
        for blank in ["", " ", "\t", "\n", "\u{00A0}", "\u{2028}"] {
            assert_eq!(correlation_trace_id(blank), None, "{blank:?}");
        }
        for control in ["bad\u{0000}id", "bad\u{007F}id", "bad\u{0085}id", "a\nb"] {
            assert_eq!(correlation_trace_id(control), None, "{control:?}");
        }
    }

    async fn status_server(status: u16, body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        url
    }

    async fn error_for(status: u16, body: &'static str) -> ModelError {
        let url = status_server(status, body).await;
        let gateway = ModelGateway {
            origin: Origin::Fixed {
                base: reqwest::Url::parse(&url).unwrap(),
                key: HeaderValue::from_static("Bearer idk_secret_fixture_key"),
            },
            client: base_client_builder().no_proxy().build().unwrap(),
            request_timeout: Duration::from_secs(5),
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        };
        let request = gateway.client.get(&url);
        gateway
            .send(request, &CancellationToken::new(), "idoris/daily")
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn status_401_points_at_the_data_key() {
        match error_for(401, "{}").await {
            ModelError::Rejected { status, message } => {
                assert_eq!(status, 401);
                assert!(message.contains("data key"), "{message}");
                assert!(!message.contains("idk_"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn status_403_points_at_the_role() {
        match error_for(403, r#"{"error":{"code":"VIRTUAL_KEY_ROLE_FORBIDDEN"}}"#).await {
            ModelError::Rejected { status, message } => {
                assert_eq!(status, 403);
                assert!(message.contains("role"), "{message}");
                assert!(message.contains("data key"), "{message}");
                assert!(!message.contains("idk_"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn status_503_local_only_unavailable_names_missing_local_model() {
        match error_for(
            503,
            r#"{"error":{"reason_code":"local_only_unavailable","detail":"LEAK"}}"#,
        )
        .await
        {
            ModelError::Unavailable(message) => {
                assert!(message.contains("no local model"), "{message}");
                assert!(!message.contains("LEAK"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        match error_for(503, r#"{"reason_code":"local_only_unavailable"}"#).await {
            ModelError::Unavailable(message) => {
                assert!(message.contains("no local model"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        for (body, expected) in [
            (
                r#"{"error":{"reason_code":"other","detail":"LEAK"}}"#,
                "iDoris unavailable (HTTP 503: other)",
            ),
            // iDoris 0.6.1 answers a contentless upstream reply like this.
            (
                r#"{"type":"upstream_error","reason_code":"upstream_error","detail":"LEAK"}"#,
                "iDoris unavailable (HTTP 503: upstream_error)",
            ),
            // A reason that is not a wire code is body text and is not copied.
            (
                r#"{"reason_code":"LEAK idk_secret_fixture_key"}"#,
                "iDoris unavailable (HTTP 503)",
            ),
            ("not json", "iDoris unavailable (HTTP 503)"),
        ] {
            match error_for(503, body).await {
                ModelError::Unavailable(message) => assert_eq!(message, expected),
                other => panic!("{other:?}"),
            }
        }
    }

    /// The shared engine holds other models: the reason survives in both body shapes.
    #[tokio::test]
    async fn status_503_eviction_impossible_keeps_its_reason() {
        for body in [
            r#"{"type":"local_only_unavailable","reason_code":"eviction_impossible","remediation":"cannot admit m: no viable eviction plan"}"#,
            r#"{"error":{"type":"local_only_unavailable","reason_code":"eviction_impossible","remediation":"cannot admit m: no viable eviction plan"}}"#,
        ] {
            match error_for(503, body).await {
                ModelError::Unavailable(message) => {
                    assert_eq!(message, "idoris_unavailable: eviction_impossible")
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn status_503_stalled_body_is_cancellable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(
                    b"HTTP/1.1 503 X\r\ncontent-length: 100\r\nconnection: close\r\n\r\n123456789",
                )
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let gateway = ModelGateway {
            origin: Origin::Fixed {
                base: reqwest::Url::parse(&url).unwrap(),
                key: HeaderValue::from_static("Bearer idk_fixture"),
            },
            client: base_client_builder().no_proxy().build().unwrap(),
            request_timeout: Duration::from_secs(120),
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        };
        let cancel = CancellationToken::new();
        let request = gateway.client.get(&url);
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                gateway
                    .send(request, &cancel, "idoris/daily")
                    .await
                    .unwrap_err()
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("cancel must interrupt the 503 body read")
            .unwrap();
        server.abort();
        assert!(matches!(result, ModelError::Cancelled), "{result:?}");
    }

    #[tokio::test]
    async fn status_502_upstream_auth_failed_is_terminal_rejected() {
        for body in [
            r#"{"error":{"type":"upstream_auth_failed","reason_code":"upstream_auth_failed","detail":"LEAK idk_secret_fixture_key"}}"#,
            r#"{"error":{"type":"upstream_auth_failed"}}"#,
        ] {
            match error_for(502, body).await {
                ModelError::Rejected { status, message } => {
                    assert_eq!(status, 502);
                    assert!(message.contains("upstream_auth_failed"), "{message}");
                    assert!(message.contains("IDORIS_OMLX_API_KEY"), "{message}");
                    assert!(!message.contains("LEAK"), "{message}");
                    assert!(!message.contains("idk_"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn status_502_without_the_code_stays_unavailable() {
        for (body, expected) in [
            (
                r#"{"error":{"reason_code":"other","detail":"LEAK"}}"#,
                "iDoris unavailable (HTTP 502: other)",
            ),
            ("not json", "iDoris unavailable (HTTP 502)"),
            ("{}", "iDoris unavailable (HTTP 502)"),
        ] {
            match error_for(502, body).await {
                ModelError::Unavailable(message) => assert_eq!(message, expected),
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn status_502_stalled_body_is_cancellable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(
                    b"HTTP/1.1 502 X\r\ncontent-length: 100\r\nconnection: close\r\n\r\n123456789",
                )
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let gateway = ModelGateway {
            origin: Origin::Fixed {
                base: reqwest::Url::parse(&url).unwrap(),
                key: HeaderValue::from_static("Bearer idk_fixture"),
            },
            client: base_client_builder().no_proxy().build().unwrap(),
            request_timeout: Duration::from_secs(120),
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        };
        let cancel = CancellationToken::new();
        let request = gateway.client.get(&url);
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                gateway
                    .send(request, &cancel, "idoris/daily")
                    .await
                    .unwrap_err()
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("cancel must interrupt the 502 body read")
            .unwrap();
        server.abort();
        assert!(matches!(result, ModelError::Cancelled), "{result:?}");
    }

    #[tokio::test]
    async fn cancellation_after_real_post_terminates_pending_response() {
        let (gateway, received, server) = hanging_gateway(false).await;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(pending_call(cancel.clone(), gateway));
        received.await.unwrap();
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        server.abort();
        assert!(matches!(result, Err(ModelError::Cancelled)));
    }

    #[tokio::test]
    async fn supervisor_busy_backoff_is_cancellable() {
        let (gateway, received, server) = hanging_gateway(true).await;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(pending_call(cancel.clone(), gateway));
        received.await.unwrap();
        // Let the response reach the backoff, which must not wait out its timer.
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_millis(200), task)
            .await
            .unwrap()
            .unwrap();
        server.abort();
        assert!(matches!(result, Err(ModelError::Cancelled)), "{result:?}");
    }

    #[tokio::test]
    async fn full_request_deadline_terminates_after_real_post() {
        let (gateway, received, server) = hanging_gateway(false).await;
        let task = tokio::spawn(pending_call(CancellationToken::new(), gateway));
        received.await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        server.abort();
        assert!(
            matches!(result,Err(ModelError::Unavailable(message)) if message=="iDoris request timed out")
        );
    }
    #[test]
    fn ondemand_stream_starts_at_contract_1_4() {
        assert!(contract_supports_ondemand_stream("1.4.0"));
        assert!(contract_supports_ondemand_stream("1.4.0+build"));
        assert!(contract_supports_ondemand_stream("1.10.0"));
        assert!(!contract_supports_ondemand_stream("1.3.9"));
        assert!(!contract_supports_ondemand_stream("1.4.0-rc1"));
        assert!(!contract_supports_ondemand_stream(""));
        assert!(!contract_supports_ondemand_stream("1.4"));
    }

    #[derive(Clone, Copy)]
    enum ChatScript {
        Json(&'static str),
        Sse(&'static str),
        Hang,
    }

    async fn streaming_gateway(
        contract: &'static str,
        chat: ChatScript,
    ) -> (ModelGateway, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base =
            reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let posts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let saved = posts.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let saved = saved.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0_u8; 4096];
                    loop {
                        let n = socket.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                        if let Some(end) = data.windows(4).position(|s| s == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&data[..end]);
                            let len = headers
                                .lines()
                                .find_map(|s| {
                                    s.split_once(':')
                                        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if data.len() >= end + 4 + len {
                                break;
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&data);
                    if text.starts_with("POST ") {
                        let body = text
                            .split_once("\r\n\r\n")
                            .map(|(_, body)| body.to_owned())
                            .unwrap_or_default();
                        saved.lock().unwrap().push(body);
                        match chat {
                            ChatScript::Hang => {
                                socket
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                                    )
                                    .await
                                    .unwrap();
                                std::future::pending::<()>().await;
                            }
                            ChatScript::Json(body) | ChatScript::Sse(body) => {
                                let kind = if matches!(chat, ChatScript::Sse(_)) {
                                    "text/event-stream"
                                } else {
                                    "application/json"
                                };
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nx-idoris-served-locality: loopback\r\nx-idoris-record-id: rec-1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                    body.len()
                                );
                                socket.write_all(head.as_bytes()).await.unwrap();
                                socket.write_all(body.as_bytes()).await.unwrap();
                            }
                        }
                    } else {
                        let body = format!(
                            r#"{{"service":"idoris","version":"0.7.0","contract_version":"{contract}","instance_id":"fixture","dev_no_key_enabled":false}}"#
                        );
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                        socket.write_all(body.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        let gateway = ModelGateway {
            origin: Origin::Fixed {
                base,
                key: HeaderValue::from_static("Bearer idk_fixture"),
            },
            client: base_client_builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            request_timeout: Duration::from_secs(5),
            embedding_enabled: std::sync::atomic::AtomicBool::new(true),
        };
        (gateway, posts)
    }

    fn chat_req(tools: Vec<ToolSpec>) -> CompletionRequest {
        CompletionRequest {
            messages: vec![Msg::user("hi")],
            model: None,
            tools,
            response_format: None,
            max_tokens: None,
            disable_thinking: false,
            idoris_headroom_confirmed: false,
            progress: None,
            temperature: None,
        }
    }

    async fn take_stream(
        gateway: &ModelGateway,
        req: &CompletionRequest,
    ) -> (Result<Served, ModelError>, Vec<String>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let result = gateway
            .complete_streamed(
                TaskProfile::default(),
                req,
                &CancellationToken::new(),
                None,
                "inf-1",
                &tx,
            )
            .await;
        drop(tx);
        let mut deltas = Vec::new();
        while let Some(piece) = rx.recv().await {
            deltas.push(piece);
        }
        (result, deltas)
    }

    #[tokio::test]
    async fn contract_1_4_streams_each_content_piece() {
        let sse = concat!(
            "data: {\"model\":\"served-model\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"secret\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n",
            "data: [DONE]\n\n",
        );
        let (gateway, posts) = streaming_gateway("1.4.0", ChatScript::Sse(sse)).await;
        let (result, deltas) = take_stream(&gateway, &chat_req(vec![])).await;
        let served = result.unwrap();
        let body: serde_json::Value =
            serde_json::from_str(posts.lock().unwrap().last().unwrap()).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert!(body.get("tools").is_none());
        assert_eq!(deltas, vec!["Hel".to_owned(), "lo".to_owned()]);
        assert_eq!(served.response.message.content.as_deref(), Some("Hello"));
        assert!(!served.response.message.content.unwrap().contains("secret"));
        assert_eq!(served.response.model_id.as_deref(), Some("served-model"));
        assert_eq!(
            (
                served.response.usage.prompt_tokens,
                served.response.usage.completion_tokens,
                served.response.usage.total_tokens
            ),
            (4, 2, 6)
        );
        assert_eq!(served.gateway.unwrap().record_id, "rec-1");
    }

    #[tokio::test]
    async fn contract_1_3_emits_the_whole_answer_once() {
        let (gateway, posts) = streaming_gateway(
            "1.3.0",
            ChatScript::Json(
                r#"{"model":"legacy-model","choices":[{"message":{"role":"assistant","content":"whole answer"}}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#,
            ),
        )
        .await;
        let (result, deltas) = take_stream(&gateway, &chat_req(vec![])).await;
        let served = result.unwrap();
        let body: serde_json::Value = serde_json::from_str(&posts.lock().unwrap()[0]).unwrap();
        assert_eq!(body["stream"], false);
        assert!(body.get("stream_options").is_none());
        assert_eq!(deltas, vec!["whole answer".to_owned()]);
        assert_eq!(served.response.model_id.as_deref(), Some("legacy-model"));
        assert_eq!(served.response.usage.total_tokens, 5);
    }

    #[tokio::test]
    async fn tools_stay_on_the_buffered_request() {
        let (gateway, posts) = streaming_gateway(
            "1.4.0",
            ChatScript::Json(
                r#"{"model":"tool-model","choices":[{"message":{"role":"assistant","content":"no tools"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
            ),
        )
        .await;
        let req = chat_req(vec![ToolSpec {
            name: "lookup".into(),
            description: "lookup".into(),
            parameters: serde_json::json!({"type": "object"}),
        }]);
        let (result, deltas) = take_stream(&gateway, &req).await;
        result.unwrap();
        let body: serde_json::Value = serde_json::from_str(&posts.lock().unwrap()[0]).unwrap();
        assert_eq!(body["stream"], false);
        assert!(body.get("tools").is_some());
        assert_eq!(deltas, vec!["no tools".to_owned()]);
    }

    #[tokio::test]
    async fn missing_evidence_fails_before_the_body_is_read() {
        let (gateway, _) = streaming_gateway("1.4.0", ChatScript::Hang).await;
        let raced = tokio::time::timeout(
            Duration::from_secs(2),
            take_stream(&gateway, &chat_req(vec![])),
        )
        .await;
        let (result, _) = raced.expect("evidence check waited on the body");
        match result {
            Err(ModelError::Provider(message)) => {
                assert!(message.contains("loopback"), "{message}")
            }
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod ic3a_readiness_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn field_presence_drives_readiness_and_unknown_codes_are_not_parse_errors() {
        let base = serde_json::json!({"service":"idoris","version":"0.5.0","contract_version":"1.2.0","instance_id":"s1","dev_no_key_enabled":false});
        let identity: Identity = serde_json::from_value(base.clone()).unwrap();
        assert!(identity.model_ready().unwrap());
        for (phase, ready, upstreams, expected) in [
            ("ready", true, serde_json::json!([]), Some(true)),
            ("starting", false, serde_json::json!([]), Some(false)),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"restarting"}]),
                Some(false),
            ),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"absent","reason":"engine_verify_timeout"}]),
                Some(false),
            ),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"failed","reason":"startup_timeout"}]),
                Some(false),
            ),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"absent","reason":"engine_not_found"}]),
                None,
            ),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"failed","reason":"engine_exited"},{"state":"starting"}]),
                Some(false),
            ),
            (
                "degraded",
                false,
                serde_json::json!([{"state":"absent","reason":"engine_not_found"},{"state":"ready"}]),
                Some(true),
            ),
            (
                "future_phase",
                false,
                serde_json::json!([{"state":"future_state","reason":"future_reason"}]),
                None,
            ),
        ] {
            let mut body = base.clone();
            body["phase"] = phase.into();
            body["ready"] = ready.into();
            body["upstreams"] = upstreams;
            let identity: Identity = serde_json::from_value(body).unwrap();
            assert_eq!(identity.model_ready().ok(), expected);
        }
    }
}
