//! Exclusive local gateway transport. Inference locality comes from the response.
//!
//! The gateway is found by capability ([`crate::gateway_roles::MODEL_GATEWAY`]):
//! every request asks the [`GatewaySource`] where the provider is now and keeps
//! nothing of it but the role aliases, cached per provider origin.
use super::*;
use crate::gateway_roles::{AliasCache, ChatAliases, GatewaySource, GatewayTarget};
use crate::router::{Complexity, Served, TaskProfile, Tier};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEvidence {
    pub record_id: String,
    pub served_locality: String,
    pub cached: bool,
    pub origin_record_id: Option<String>,
}

/// Memory-only transport to the loopback provider of the model gateway capability.
pub struct ModelGateway {
    source: Arc<dyn GatewaySource>,
    aliases: AliasCache,
    client: reqwest::Client,
    request_timeout: Duration,
}

/// One request's destination, resolved from the source. `aliases` is set only
/// for calls that name a role.
pub(crate) struct Target {
    base: reqwest::Url,
    key: Option<HeaderValue>,
    label: String,
    aliases: Option<ChatAliases>,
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

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    /// The authorization this start uses, for the alias cache key only.
    pub(crate) fn key_bytes(&self) -> &[u8] {
        self.key.as_ref().map_or(&[], HeaderValue::as_bytes)
    }

    /// `Served::provider` and model inventory entries.
    fn provider_name(&self) -> String {
        format!("{}-local", self.label)
    }
}

/// The marker a transport failure carries until [`ModelGateway::settle`] turns
/// it into `starting` or `unavailable` by the provider's state.
pub(crate) const CONNECTION_LOST: &str = "connection_lost";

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
        if connection_lost || error.is_connect() {
            CONNECTION_LOST
        } else {
            "model gateway unavailable"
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
            return Err(invalid("model gateway response exceeds size limit"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| invalid("invalid model gateway response"))
}

/// The gateway rejects a trace id that is blank (`trim` empty), longer than 128
/// UTF-16 code units, or contains a control character. Omit the header instead
/// of sending one.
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
        ModelError::Unavailable(reason) if reason == CONNECTION_LOST => {
            ModelError::Unavailable(reason)
        }
        ModelError::Unavailable(_) => ModelError::Unavailable("model gateway unavailable".into()),
        _ => invalid("invalid model gateway response"),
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
    // The gateway sends these inside `error` or at the top level; read both.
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

/// The development gateway named by `AGENT24_DEV_IDORIS_URL` and `_KEY`: one
/// fixed loopback origin, used in place of the component registry.
struct DevSource {
    base_url: String,
    authorization: HeaderValue,
}

impl GatewaySource for DevSource {
    fn current(&self) -> GatewayTarget {
        GatewayTarget::Ready {
            base_url: self.base_url.clone(),
            authorization: Some(self.authorization.clone()),
            label: "dev".into(),
        }
    }
}

/// `base_url` is a loopback HTTP(S) origin with nothing after the port.
fn loopback_origin(base_url: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(base_url).ok().filter(|base| {
        crate::router::is_loopback_url(base.as_str())
            && base.username().is_empty()
            && base.password().is_none()
            && base.query().is_none()
            && base.fragment().is_none()
            && base.path() == "/"
    })
}

impl ModelGateway {
    /// Development switch. `None` when `AGENT24_DEV_IDORIS_URL` is unset.
    /// A set URL with a missing or rejected key is `Some(Err)` so the slot
    /// blocks instead of opening a second, direct model path.
    pub(crate) fn from_dev_env() -> Option<Result<Self, String>> {
        let raw = match std::env::var("AGENT24_DEV_IDORIS_URL") {
            Ok(raw) => raw,
            Err(std::env::VarError::NotPresent) => return None,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Some(Err("invalid development gateway URL".into()));
            }
        };
        if raw.trim().is_empty() {
            return None;
        }
        let Some(base) = loopback_origin(raw.trim()) else {
            return Some(Err(
                "the development gateway URL must be a loopback HTTP(S) origin".into(),
            ));
        };
        let secret = match std::env::var("AGENT24_DEV_IDORIS_KEY") {
            Ok(secret) if !secret.trim().is_empty() => secret,
            _ => return Some(Err("missing development gateway key".into())),
        };
        let Ok(mut authorization) = HeaderValue::from_str(&format!("Bearer {}", secret.trim()))
        else {
            return Some(Err("invalid development gateway key".into()));
        };
        authorization.set_sensitive(true);
        Some(Self::from_source(Arc::new(DevSource {
            base_url: base.as_str().trim_end_matches('/').to_owned(),
            authorization,
        })))
    }

    /// A gateway whose provider is found by capability: `source` is asked again
    /// for every request and nothing it returns is kept but the role aliases,
    /// cached per provider origin. Any authorization the provider takes is
    /// accepted (no key format).
    pub fn from_source(source: Arc<dyn GatewaySource>) -> Result<Self, String> {
        let client = base_client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(BUFFERED_REQUEST_TIMEOUT)
            .build()
            .map_err(|_| "cannot build the model gateway client")?;
        Ok(Self {
            source,
            aliases: AliasCache::default(),
            client,
            request_timeout: BUFFERED_REQUEST_TIMEOUT,
        })
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Where this request goes. The provider is asked now; one that is starting
    /// or unavailable fails at once, with no wait.
    pub(crate) fn target(&self) -> Result<Target, ModelError> {
        match self.source.current() {
            GatewayTarget::Ready {
                base_url,
                authorization,
                label,
            } => {
                let base = loopback_origin(&base_url).ok_or_else(|| {
                    crate::gateway_roles::unavailable("provider_address_rejected")
                })?;
                Ok(Target {
                    base,
                    key: authorization,
                    label,
                    aliases: None,
                })
            }
            GatewayTarget::Starting(reason) => Err(crate::gateway_roles::starting(&reason)),
            GatewayTarget::Unavailable(reason) => Err(crate::gateway_roles::unavailable(&reason)),
        }
    }

    /// [`Self::target`], with the role aliases.
    async fn chat_target(&self, cancel: &CancellationToken) -> Result<Target, ModelError> {
        let mut target = self.target()?;
        target.aliases = Some(self.aliases.resolve(self, &target, cancel).await?);
        Ok(target)
    }

    /// Where an embedding goes and the embed role's alias. A provider whose embed
    /// role has no model bound is "embeddings unavailable".
    pub(crate) async fn embed_target(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(Target, String), ModelError> {
        let target = self.chat_target(cancel).await.map_err(|e| self.settle(e))?;
        let embed = target
            .aliases
            .as_ref()
            .and_then(|aliases| aliases.embed.clone())
            .ok_or_else(|| crate::gateway_roles::unavailable(EMBEDDING_UNBOUND))?;
        Ok((target, embed))
    }

    /// A connection that failed is reported by what the provider's state says now:
    /// `starting` while it is on its way back (or still listed ready, about to be
    /// noticed as gone), `unavailable` when it is stopped or absent.
    pub(crate) fn settle(&self, error: ModelError) -> ModelError {
        match error {
            ModelError::Unavailable(reason) if reason == CONNECTION_LOST => {
                match self.source.current() {
                    GatewayTarget::Ready { .. } => crate::gateway_roles::starting(CONNECTION_LOST),
                    GatewayTarget::Starting(reason) => crate::gateway_roles::starting(&reason),
                    GatewayTarget::Unavailable(reason) => {
                        crate::gateway_roles::unavailable(&reason)
                    }
                }
            }
            other => other,
        }
    }

    pub(crate) async fn send_for(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
        role: &str,
    ) -> Result<reqwest::Response, ModelError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ModelError::Cancelled),
            response = request.send() =>
                response.map_err(transport_error)?,
        };
        Self::finish_response_for(response, cancel, role).await
    }

    /// The provider's own "starting" 503 becomes [`crate::gateway_roles::starting`],
    /// and a 401 (the kernel's launch secret refused) is an internal fault
    /// reported as unavailable.
    async fn finish_response_for(
        response: reqwest::Response,
        cancel: &CancellationToken,
        role: &str,
    ) -> Result<reqwest::Response, ModelError> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let code = status.as_u16();
        let mut reason = None;
        if code == 401 {
            tracing::error!(
                status = code,
                "the model gateway refused the kernel's authorization"
            );
            return Err(crate::gateway_roles::unavailable("unauthorized"));
        }
        if code == 503 || code == 502 {
            let fields = error_fields(response, cancel).await?;
            if code == 503 && crate::gateway_roles::is_upstream_starting(&fields) {
                return Err(crate::gateway_roles::starting(
                    crate::gateway_roles::UPSTREAM_STARTING,
                ));
            }
            // Reads pass no role; only a refused model call is logged.
            if !role.is_empty() {
                tracing::warn!(
                    status = code,
                    error_type = fields.error_type.as_deref(),
                    reason_code = fields.reason_code.as_deref(),
                    remediation = fields.remediation.as_deref(),
                    "the model gateway refused a model call"
                );
            }
            // Wire contract §2.8: confirmation is a type; lifecycle contention
            // is a reason. Remediation is display guidance only.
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
                    return Err(crate::gateway_roles::unavailable("local_only_unavailable"));
                }
                // A degraded gateway names the failed upstream's reason (e.g. engine_not_found).
                (503, Some("local_only_unavailable"), Some(reason)) => {
                    return Err(crate::gateway_roles::unavailable(reason));
                }
                // Terminal: the gateway's own upstream credential or access was
                // refused. Retrying or switching provider cannot fix it.
                (502, _, Some("upstream_auth_failed")) => {
                    return Err(ModelError::Rejected {
                        status: 502,
                        message: "the model gateway's upstream provider rejected authentication or access (upstream_auth_failed): check its upstream key or the provider's permissions".into(),
                    });
                }
                _ => {}
            }
            reason = fields.reason_code;
        }
        if status.is_server_error() || code == 429 {
            // Keep the gateway's reason: "HTTP 503" alone cannot be diagnosed.
            return Err(ModelError::Unavailable(match reason {
                Some(reason) => format!("model gateway unavailable (HTTP {code}: {reason})"),
                None => format!("model gateway unavailable (HTTP {code})"),
            }));
        }
        let message = match code {
            403 => "the model gateway refused this role (HTTP 403)".to_string(),
            _ => format!("the model gateway refused the request (HTTP {code})"),
        };
        Err(ModelError::Rejected {
            status: code,
            message,
        })
    }

    /// The provider is ready by its state and its `/health` answers 2xx now
    /// (unauthenticated, 2 s), so a dead port is noticed.
    pub async fn check_health(&self, cancel: &CancellationToken) -> Result<(), ModelError> {
        let target = self.target()?;
        self.send_for(
            self.client
                .get(target.url("/health", None))
                .timeout(Duration::from_secs(2)),
            cancel,
            "",
        )
        .await
        .map(|_| ())
        .map_err(|e| self.settle(e))
    }

    pub(crate) async fn complete(
        &self,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
    ) -> Result<Served, ModelError> {
        let target = self.chat_target(cancel).await.map_err(|e| self.settle(e))?;
        tokio::time::timeout(
            self.request_timeout,
            self.complete_inner(
                target,
                profile,
                req,
                cancel,
                request_id,
                inference_id,
                ChatDelivery::Buffered,
            ),
        )
        .await
        .map_err(|_| ModelError::Unavailable("model gateway request timed out".into()))?
        .map_err(|e| self.settle(e))
    }

    /// One answer, with each content piece sent on `deltas` as it arrives.
    /// A request with tools stays on [`Self::complete`] and emits the finished
    /// text once.
    pub(crate) async fn complete_streamed(
        &self,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
        deltas: &tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Served, ModelError> {
        if req.tools.is_empty() {
            let target = self.chat_target(cancel).await.map_err(|e| self.settle(e))?;
            return self
                .complete_inner(
                    target,
                    profile,
                    req,
                    cancel,
                    request_id,
                    inference_id,
                    ChatDelivery::Incremental(deltas),
                )
                .await
                .map_err(|e| self.settle(e));
        }
        let served = self
            .complete(profile, req, cancel, request_id, inference_id)
            .await?;
        if let Some(text) = served.response.message.content.as_deref() {
            crate::stream::push_delta(deltas, text);
        }
        Ok(served)
    }

    /// The chat request for `target`: role alias, body and headers.
    fn chat_call(
        &self,
        target: &Target,
        profile: TaskProfile,
        req: &CompletionRequest,
        request_id: Option<&str>,
        inference_id: &str,
        streaming: bool,
    ) -> Result<(reqwest::RequestBuilder, String), ModelError> {
        let Some(aliases) = &target.aliases else {
            return Err(invalid("model gateway roles were not read"));
        };
        // The role is named by the alias its provider lists.
        let (complexity, role) = match profile.complexity {
            Complexity::Simple => ("simple", aliases.daily.as_str()),
            Complexity::Complex => ("complex", aliases.deep.as_str()),
        };
        // This first consumer supports local-only execution; Any may tighten to local.
        let mut body = gateway_body(req, role);
        if streaming {
            let Some(obj) = body.as_object_mut() else {
                return Err(invalid("model gateway request body is not an object"));
            };
            obj.insert("stream".into(), serde_json::Value::Bool(true));
            obj.insert(
                "stream_options".into(),
                serde_json::json!({ "include_usage": true }),
            );
        }
        // Request-Id is the gateway's idempotency key: the same id with a
        // different payload is 409 `request_id_conflict`. One admitted kernel id
        // may bind many calls, so it travels on Trace-Id. The router mints a
        // separate key for each call and reuses it when retrying that same payload.
        let mut call = target
            .authorize(self.client.post(target.url("/v1/chat/completions", None)))
            .header("X-iDoris-Privacy", "local_only")
            .header("X-iDoris-Complexity", complexity)
            .header("X-iDoris-Request-Id", inference_id);
        if let Some(trace_id) = request_id.and_then(correlation_trace_id) {
            call = call.header("X-iDoris-Trace-Id", trace_id);
        }
        if req.headroom_confirmed {
            call = call.header("X-iDoris-Headroom-Breach", "confirmed");
        }
        // The client timeout (BUFFERED_REQUEST_TIMEOUT) is for a whole answer. A stream is bounded
        // by Progress instead (first chunk 120s, stall 60s, deadline 600s),
        // so this request must outlive that deadline.
        if streaming {
            call = call.timeout(Duration::from_secs(601));
        }
        Ok((call.json(&body), role.to_owned()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_inner(
        &self,
        first: Target,
        profile: TaskProfile,
        req: &CompletionRequest,
        cancel: &CancellationToken,
        request_id: Option<&str>,
        inference_id: &str,
        delivery: ChatDelivery<'_>,
    ) -> Result<Served, ModelError> {
        let streaming = matches!(delivery, ChatDelivery::Incremental(_));
        let started = std::time::Instant::now();
        let progress = if streaming {
            let deadline = started
                .checked_add(Duration::from_secs(600))
                .ok_or_else(|| {
                    ModelError::Unavailable("model gateway: past the call's deadline".into())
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
        let mut target = first;
        let response = loop {
            let (attempt, role) =
                self.chat_call(&target, profile, req, request_id, inference_id, streaming)?;
            let result = if let Some(p) = progress {
                let (at, what) = crate::stream::due(&p, started, None);
                match crate::stream::until(attempt.send(), at, cancel).await? {
                    None => {
                        return Err(ModelError::Unavailable(format!("model gateway: {what}")));
                    }
                    Some(Ok(response)) => Self::finish_response_for(response, cancel, &role).await,
                    Some(Err(error)) => Err(transport_error(error)),
                }
            } else {
                self.send_for(attempt, cancel, &role).await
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
                    // The provider may have restarted meanwhile: ask where it is now.
                    target = self.chat_target(cancel).await?;
                }
                // A refused request may be an alias the provider no longer lists
                // (restarted on the same port with other roles): read them again next time.
                Err(
                    error @ ModelError::Rejected {
                        status: 400..=499, ..
                    },
                ) => {
                    self.aliases.forget();
                    return Err(error);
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
                completion_response(parsed, &target.label).map_err(response_error)?
            }
            ChatDelivery::Incremental(deltas) => {
                let Some(p) = progress else {
                    return Err(invalid("model gateway stream has no progress budget"));
                };
                let streamed = crate::stream::read(
                    response,
                    &p,
                    started,
                    cancel,
                    &target.label,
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
            return Err(invalid(
                "model gateway response has no actual model identity",
            ));
        }
        tracing::info!(gateway_record_id = %evidence.record_id, served_locality = "loopback", actual_model_id = ?response.model_id, cached = evidence.cached, origin_record_id = ?evidence.origin_record_id, "model gateway completion");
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
            )
            .await
            .map_err(|e| self.settle(e))?;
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

    /// Test seam: aliases as if `GET /admin/api/v1/roles` had been read at
    /// `origin`, so a stub can answer chat alone.
    #[cfg(test)]
    pub(crate) fn preset_aliases(
        &self,
        origin: &str,
        daily: &str,
        deep: &str,
        embed: Option<&str>,
    ) {
        self.aliases.preset(
            origin.trim_end_matches('/'),
            ChatAliases {
                daily: daily.into(),
                deep: deep.into(),
                embed: embed.map(str::to_owned),
            },
        );
    }
}

/// The reason embeddings are unavailable while the provider's embed role has no model.
pub const EMBEDDING_UNBOUND: &str = "embedding_unbound";

/// Buffered is today's whole answer. Incremental emits each content piece.
enum ChatDelivery<'a> {
    Buffered,
    Incremental(&'a tokio::sync::mpsc::UnboundedSender<String>),
}

/// Evidence headers must be unambiguous: absent, or exactly one valid UTF-8
/// value. Repeated or non-UTF-8 values are contradictory evidence and fail closed.
pub(crate) fn attested(response: &reqwest::Response) -> Result<GatewayEvidence, ModelError> {
    let header = |name: &str| -> Result<Option<&str>, ModelError> {
        let mut values = response.headers().get_all(name).iter();
        let Some(first) = values.next() else {
            return Ok(None);
        };
        if values.next().is_some() {
            return Err(invalid(
                "the model gateway sent a duplicated evidence header",
            ));
        }
        first
            .to_str()
            .map(Some)
            .map_err(|_| invalid("model gateway evidence header is not valid UTF-8"))
    };
    if header("x-idoris-served-locality")? != Some("loopback") {
        return Err(invalid(
            "the model gateway did not attest loopback inference",
        ));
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
        .ok_or_else(|| invalid("model gateway response has no valid record ID"))?
        .to_owned();
    let cached = match header("x-idoris-cached")? {
        None | Some("false") => false,
        Some("true") => true,
        _ => return Err(invalid("invalid model gateway cache evidence")),
    };
    let origin_record_id = if cached {
        Some(
            header("x-idoris-origin-record-id")?
                .filter(|id| record_ok(id))
                .ok_or_else(|| {
                    invalid("cached model gateway response has no valid origin record ID")
                })?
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

/// Request body for the gateway. The lifecycle path whitelists request fields
/// (`model, messages, stream, max_tokens, tools, response_format,
/// chat_template_kwargs, disable_thinking`) and answers 400
/// `unsupported_parameter` to anything else, so `temperature` is never
/// forwarded here even when the caller set it (other providers send it).
/// `disable_thinking: true` is added only when this call asked to skip native
/// thinking. A false flag adds nothing, so an omitted choice stays today's body.
fn gateway_body(req: &CompletionRequest, role: &str) -> serde_json::Value {
    let mut body = completion_body(req, role, true, false);
    if let Some(obj) = body.as_object_mut() {
        obj.remove("temperature");
        // The wire always names the role alias, whatever model a caller asked
        // for: the model behind a role is the gateway's binding.
        obj.insert("model".into(), serde_json::Value::String(role.to_owned()));
        if req.disable_thinking {
            obj.insert("disable_thinking".into(), serde_json::Value::Bool(true));
        }
    }
    body
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::router::Privacy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A provider whose state a test can change between calls.
    pub(crate) struct FixtureSource(pub(crate) std::sync::Mutex<GatewayTarget>);

    impl GatewaySource for FixtureSource {
        fn current(&self) -> GatewayTarget {
            self.0.lock().unwrap().clone()
        }
    }

    /// Ready at `url` with `Authorization: Bearer x`, labelled `fx`.
    pub(crate) fn ready(url: &str) -> GatewayTarget {
        GatewayTarget::Ready {
            base_url: url.trim_end_matches('/').to_owned(),
            authorization: Some(HeaderValue::from_static("Bearer x")),
            label: "fx".into(),
        }
    }

    /// A gateway at `url` whose roles are preset (`fx/daily`, `fx/deep`, and
    /// `embed` when given), so a stub needs to answer only the call itself.
    pub(crate) fn fixture_gateway(url: &str, embed: Option<&str>) -> ModelGateway {
        let gateway =
            ModelGateway::from_source(Arc::new(FixtureSource(std::sync::Mutex::new(ready(url)))))
                .unwrap();
        gateway.preset_aliases(url, "fx/daily", "fx/deep", embed);
        gateway
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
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
        data
    }

    #[test]
    fn buffered_calls_outlive_a_cold_model_load() {
        // 2026-12：简报首次生成要先把 27B 装回内存，总在 120 s 被切；整段回答的上限不能再是 2 分钟。
        let gateway = fixture_gateway("http://127.0.0.1:9", None);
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
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sent, received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut sent = Some(sent);
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let data = read_request(&mut socket).await;
                if data.starts_with(b"POST ") {
                    if busy {
                        let body = r#"{"error":{"type":"local_only_unavailable","reason_code":"supervisor_busy"}}"#;
                        socket.write_all(format!("HTTP/1.1 503 X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                        if let Some(sent) = sent.take() {
                            sent.send(()).unwrap();
                        }
                        continue;
                    }
                    sent.take().unwrap().send(()).unwrap();
                    std::future::pending::<()>().await;
                }
                socket
                    .write_all(b"HTTP/1.1 404 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        let mut gateway = fixture_gateway(&url, None);
        gateway.request_timeout = Duration::from_secs(1);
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
            headroom_confirmed: false,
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
    fn direct_thinking_sends_native_disable_without_truncation_or_substitution() {
        let mut request = CompletionRequest {
            messages: vec![Msg::user("你现在用的什么模型")],
            model: Some("must-not-replace".into()),
            tools: vec![],
            response_format: None,
            max_tokens: None,
            disable_thinking: true,
            headroom_confirmed: false,
            progress: None,
            temperature: None,
        };
        let body = gateway_body(&request, "fx/daily");
        assert_eq!(body["messages"][0]["content"], "你现在用的什么模型");
        assert_eq!(body["model"], "fx/daily");
        assert_eq!(body["disable_thinking"], true);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert!(body.get("max_tokens").is_none(), "{body}");
        assert!(body.get("thinking_budget").is_none(), "{body}");
        assert!(body.get("reasoning_effort").is_none(), "{body}");

        request.disable_thinking = false;
        let legacy = gateway_body(&request, "fx/daily");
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
            headroom_confirmed: false,
            progress: None,
            temperature: Some(0.7),
        };
        let gateway = gateway_body(&request, "fx/daily");
        assert!(gateway.get("temperature").is_none(), "{gateway}");
        assert_eq!(gateway["model"], "fx/daily");
        // Control: the shared builder (used by every other provider) still sends it.
        let other = completion_body(&request, "m", false, false);
        assert_eq!(other["temperature"].as_f64(), Some(0.7));
    }

    #[test]
    fn correlation_trace_id_keeps_sendable_ids_and_omits_rejected_ones() {
        assert_eq!(correlation_trace_id("req_ok"), Some("req_ok"));
        // The gateway preserves surrounding spaces; only a trim-empty value is blank.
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
        let gateway = fixture_gateway(&url, None);
        let request = gateway.client.get(&url);
        gateway
            .send_for(request, &CancellationToken::new(), "fx/daily")
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn status_401_is_an_internal_fault_reported_unavailable() {
        match error_for(401, "{}").await {
            ModelError::Unavailable(message) => assert_eq!(message, "unavailable: unauthorized"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn status_403_points_at_the_role() {
        match error_for(403, r#"{"error":{"code":"VIRTUAL_KEY_ROLE_FORBIDDEN"}}"#).await {
            ModelError::Rejected { status, message } => {
                assert_eq!(status, 403);
                assert!(message.contains("role"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn status_503_starting_is_starting() {
        let error = error_for(
            503,
            r#"{"error":{"type":"idoris_starting","reason_code":"idoris_starting"}}"#,
        )
        .await;
        assert!(crate::gateway_roles::is_starting(&error), "{error:?}");
        assert_eq!(
            error.to_string(),
            "provider unavailable: starting: idoris_starting"
        );
    }

    #[tokio::test]
    async fn status_503_local_only_unavailable_names_missing_local_model() {
        for body in [
            r#"{"error":{"reason_code":"local_only_unavailable","detail":"LEAK"}}"#,
            r#"{"reason_code":"local_only_unavailable"}"#,
        ] {
            match error_for(503, body).await {
                ModelError::Unavailable(message) => {
                    assert_eq!(message, "unavailable: local_only_unavailable");
                }
                other => panic!("{other:?}"),
            }
        }
        for (body, expected) in [
            (
                r#"{"error":{"reason_code":"other","detail":"LEAK"}}"#,
                "model gateway unavailable (HTTP 503: other)",
            ),
            // A contentless upstream reply is answered like this.
            (
                r#"{"type":"upstream_error","reason_code":"upstream_error","detail":"LEAK"}"#,
                "model gateway unavailable (HTTP 503: upstream_error)",
            ),
            // A reason that is not a wire code is body text and is not copied.
            (
                r#"{"reason_code":"LEAK secret_fixture_key"}"#,
                "model gateway unavailable (HTTP 503)",
            ),
            ("not json", "model gateway unavailable (HTTP 503)"),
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
                    assert_eq!(message, "unavailable: eviction_impossible")
                }
                other => panic!("{other:?}"),
            }
        }
    }

    async fn stalled_body_is_cancellable(status: u16) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: 100\r\nconnection: close\r\n\r\n123456789"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let gateway = fixture_gateway(&url, None);
        let cancel = CancellationToken::new();
        let request = gateway.client.get(&url);
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                gateway
                    .send_for(request, &cancel, "fx/daily")
                    .await
                    .unwrap_err()
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("cancel must interrupt the error body read")
            .unwrap();
        server.abort();
        assert!(matches!(result, ModelError::Cancelled), "{result:?}");
    }

    #[tokio::test]
    async fn status_503_stalled_body_is_cancellable() {
        stalled_body_is_cancellable(503).await;
    }

    #[tokio::test]
    async fn status_502_stalled_body_is_cancellable() {
        stalled_body_is_cancellable(502).await;
    }

    #[tokio::test]
    async fn status_502_upstream_auth_failed_is_terminal_rejected() {
        for body in [
            r#"{"error":{"type":"upstream_auth_failed","reason_code":"upstream_auth_failed","detail":"LEAK secret_fixture_key"}}"#,
            r#"{"error":{"type":"upstream_auth_failed"}}"#,
        ] {
            match error_for(502, body).await {
                ModelError::Rejected { status, message } => {
                    assert_eq!(status, 502);
                    assert!(message.contains("upstream_auth_failed"), "{message}");
                    assert!(!message.contains("LEAK"), "{message}");
                    assert!(!message.contains("secret_fixture_key"), "{message}");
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
                "model gateway unavailable (HTTP 502: other)",
            ),
            ("not json", "model gateway unavailable (HTTP 502)"),
            ("{}", "model gateway unavailable (HTTP 502)"),
        ] {
            match error_for(502, body).await {
                ModelError::Unavailable(message) => assert_eq!(message, expected),
                other => panic!("{other:?}"),
            }
        }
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
            matches!(&result, Err(ModelError::Unavailable(message)) if message == "model gateway request timed out"),
            "{result:?}"
        );
    }

    /// G5: a provider still listed ready whose port is dead is noticed by
    /// `check_health`, which then answers `starting: connection_lost`.
    #[tokio::test]
    async fn check_health_notices_a_dead_port_behind_a_ready_state() {
        let healthy = status_server(200, "{}").await;
        fixture_gateway(&healthy, None)
            .check_health(&CancellationToken::new())
            .await
            .unwrap();

        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", socket.local_addr().unwrap());
        drop(socket);
        let error = fixture_gateway(&dead, None)
            .check_health(&CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, ModelError::Unavailable(message) if message == "starting: connection_lost"),
            "{error:?}"
        );

        // A health answer that is not 2xx is not healthy either.
        let failing = status_server(500, "{}").await;
        assert!(
            fixture_gateway(&failing, None)
                .check_health(&CancellationToken::new())
                .await
                .is_err()
        );
    }

    #[derive(Clone, Copy)]
    enum ChatScript {
        Json(&'static str),
        Sse(&'static str),
        Hang,
    }

    async fn streaming_gateway(
        chat: ChatScript,
    ) -> (ModelGateway, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let posts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let saved = posts.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let saved = saved.clone();
                tokio::spawn(async move {
                    let data = read_request(&mut socket).await;
                    let text = String::from_utf8_lossy(&data);
                    if !text.starts_with("POST ") {
                        return;
                    }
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
                });
            }
        });
        let mut gateway = fixture_gateway(&url, None);
        gateway.request_timeout = Duration::from_secs(5);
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
            headroom_confirmed: false,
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
    async fn streams_each_content_piece() {
        let sse = concat!(
            "data: {\"model\":\"served-model\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"secret\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n",
            "data: [DONE]\n\n",
        );
        let (gateway, posts) = streaming_gateway(ChatScript::Sse(sse)).await;
        let (result, deltas) = take_stream(&gateway, &chat_req(vec![])).await;
        let served = result.unwrap();
        let body: serde_json::Value =
            serde_json::from_str(posts.lock().unwrap().last().unwrap()).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["model"], "fx/daily");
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
        assert_eq!(served.provider, "fx-local");
        assert_eq!(served.gateway.unwrap().record_id, "rec-1");
    }

    #[tokio::test]
    async fn tools_stay_on_the_buffered_request() {
        let (gateway, posts) = streaming_gateway(ChatScript::Json(
            r#"{"model":"tool-model","choices":[{"message":{"role":"assistant","content":"no tools"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ))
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
        let (gateway, _) = streaming_gateway(ChatScript::Hang).await;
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
