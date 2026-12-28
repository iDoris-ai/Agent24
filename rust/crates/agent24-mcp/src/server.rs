//! E4: agent24d exposed as an MCP server.
//!
//! An rmcp stdio server that lets an external MCP client (Claude Desktop, another
//! agent) use this machine's agent24d as a tool — WITHOUT any path that bypasses
//! the host's approval gate. It proxies a CURATED, safe surface to the running
//! daemon over its v1 HTTP API:
//!
//! - `agent24_run` — start an agent run and return its output. Goes through the
//!   FULL gated loop, so a risky action surfaces as an approval on the HOST and
//!   never runs silently for a remote caller.
//! - `agent24_list_tools`, `agent24_list_runs` — read-only introspection.
//!
//! Run content reaches the caller only through the kernel's peer views
//! (`/api/v1/peer/runs`, K1-6b.5c-2): a run whose sources are not all Ordinary,
//! that made a tool call without its own result tag (K1-6b.5f-3), or that may
//! have taken in an earlier run's tool results (it recalled a memory, was
//! started by a self-wake, or has session context), comes back as its status
//! and a fixed notice, never its prompt, output or error. A failed daemon
//! call relays only its HTTP status, never the error body.
//!
//! It deliberately does NOT expose raw `shell_exec`/`fs_write` as MCP tools:
//! that would hand a third party an un-gated execution path. Every side effect
//! happens inside the run `agent24_run` triggers, under the existing
//! C4/D3/H1–H4 gate. Safety is inherited, not re-implemented here.
//!
//! rmcp stays confined to this adapter crate (ADR-026): the kernel proxies HTTP,
//! it does not link the SDK.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use agent24_protocol::{PeerRun, Run, RunStatus};
use rmcp::ErrorData as McpError;
use rmcp::ServiceExt;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, MetaObject, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, transport::stdio};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

/// How long `agent24_run` waits for a run to reach a terminal state before
/// giving up (the run itself keeps going on the daemon; only this proxy call
/// returns). Generous — a gated run may sit in `awaiting_approval` for a while.
const RUN_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
/// Poll cadence while waiting for a run to finish.
const RUN_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Env override (whole seconds) for the total `agent24_run` time limit. Read
/// by the `agent24 mcp` command (the CLI), which hands the result to
/// [`Agent24Server::with_run_timeout`] — this crate itself reads no env.
pub const RUN_TIMEOUT_ENV: &str = "AGENT24_MCP_RUN_TIMEOUT_SECS";
/// The `_meta` key a 2026-07-28 result carries the server identity under.
const SERVER_INFO_META_KEY: &str = "io.modelcontextprotocol/serverInfo";
/// What a caller that cancelled a call would be told. rmcp drops the response
/// to a cancelled request, so this normally never reaches the wire.
const CANCELLED_BY_CALLER: &str = "cancelled by the caller: stopped waiting, and asked the \
     daemon to cancel a run this call had started (best effort; check in Agent24)";

/// Parse the override: a positive integer number of seconds; anything else
/// (absent, zero, negative, junk) falls back to the 600s default.
#[must_use]
pub fn parse_run_timeout(raw: Option<&str>) -> Duration {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map_or(RUN_WAIT_TIMEOUT, Duration::from_secs)
}

#[derive(Debug, thiserror::Error)]
pub enum McpServerError {
    #[error("serving MCP over stdio: {0}")]
    Serve(String),
}

/// A thin, authenticated MCP-server proxy to a running agent24d.
#[derive(Clone)]
pub struct Agent24Server {
    base: String,
    token: Arc<dyn Fn() -> String + Send + Sync>,
    enrolled: bool,
    http: reqwest::Client,
    run_timeout: Duration,
}

impl Agent24Server {
    /// Legacy and ephemeral daemons share a host bearer. Only the ID returned
    /// by our own POST is safe to poll. Never fetch the shared run list.
    pub fn new(base: String, token: String) -> Self {
        Self {
            enrolled: false,
            ..Self::with_token_provider(base, move || token.clone())
        }
    }

    /// Read the enrolled bridge's current bearer for every request, including polls.
    pub fn with_token_provider(
        base: String,
        token: impl Fn() -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            base,
            token: Arc::new(token),
            enrolled: true,
            http: agent24_protocol::client::loopback_client(Duration::from_secs(2)),
            run_timeout: RUN_WAIT_TIMEOUT,
        }
    }

    /// Total time limit for one `agent24_run` call (default 600s).
    #[must_use]
    pub fn with_run_timeout(mut self, limit: Duration) -> Self {
        self.run_timeout = limit;
        self
    }

    /// Serve this proxy over stdio until the client disconnects.
    pub async fn serve_stdio(self) -> Result<(), McpServerError> {
        let running = self
            .serve(stdio())
            .await
            .map_err(|e| McpServerError::Serve(e.to_string()))?;
        running
            .waiting()
            .await
            .map_err(|e| McpServerError::Serve(e.to_string()))?;
        Ok(())
    }

    fn tool_defs() -> Vec<Tool> {
        let empty_obj: Arc<JsonObject> = Arc::new(
            json!({ "type": "object", "properties": {} })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let run_schema: Arc<JsonObject> = Arc::new(
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "The task for the agent to run." },
                    "session_id": { "type": "string", "description": "Optional session to continue." }
                },
                "required": ["prompt"]
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );
        vec![
            Tool::new(
                Cow::Borrowed("agent24_run"),
                Cow::Borrowed(
                    "Run a task on this machine's agent24d and return its final output. \
                     Risky actions are approved by the host, not the caller. Cancelling \
                     this call stops waiting and asks the host to cancel the run it \
                     started (best effort; work already done is not undone).",
                ),
                run_schema,
            ),
            Tool::new(
                Cow::Borrowed("agent24_list_tools"),
                Cow::Borrowed("List the tools this agent24d can use (read-only)."),
                Arc::clone(&empty_obj),
            ),
            Tool::new(
                Cow::Borrowed("agent24_list_runs"),
                Cow::Borrowed(
                    "List only runs started by this bridge, including before token renewal. \
                     Legacy and ephemeral connections return an empty list. Each run includes \
                     its status. Content appears only for finished runs the host can share.",
                ),
                empty_obj,
            ),
        ]
    }

    /// Authenticated GET returning the response body as a pretty string.
    async fn get(&self, path: &str) -> Result<String, String> {
        let res = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth((self.token)())
            .send()
            .await
            .map_err(|e| format!("daemon unreachable: {e}"))?;
        let status = res.status();
        if !status.is_success() {
            // Status only, as for a failed run create: an error body is not a
            // peer view (K1-6b.5c-2).
            return Err(format!("daemon returned {status}; see the agent24d log"));
        }
        res.text().await.map_err(|e| e.to_string())
    }

    /// [`Self::run`] under a hard total time limit: a daemon that accepts the
    /// connection but never answers must not hang the MCP caller forever.
    async fn run_bounded(
        &self,
        args: &Map<String, Value>,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        tokio::time::timeout(limit, self.run(args, cancel))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "agent24_run did not complete within {limit:?} (the run may still be \
                     going on the daemon; check in Agent24)"
                ))
            })
    }

    /// Start a run and wait (bounded) for it to finish, returning its output.
    ///
    /// When the caller cancels (`cancel`), stop waiting and ask the daemon,
    /// once, to cancel the run this call created. The create request itself
    /// is never abandoned half-way: it is short (the HTTP client's own
    /// timeout bounds it), and dropping it could leave a run nobody holds the
    /// id of. A cancel that lands while it is in flight is honoured as soon
    /// as it answers.
    async fn run(
        &self,
        args: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let Some(prompt) = args.get("prompt").and_then(Value::as_str) else {
            return Err("`prompt` (string) is required".to_owned());
        };
        let mut body = json!({ "prompt": prompt });
        if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
            body["session_id"] = json!(sid);
        }
        let created = self
            .http
            .post(format!("{}/api/v1/runs", self.base))
            .bearer_auth((self.token)())
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("daemon unreachable: {e}"))?;
        if !created.status().is_success() {
            // Status only: the error body is not a peer view, so it is not
            // relayed (K1-6b.5c-2).
            return Err(format!(
                "run create failed ({}); see the agent24d log",
                created.status()
            ));
        }
        let run: Run = created
            .json()
            .await
            .map_err(|e| format!("bad run response: {e}"))?;
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.cancel_run(&run.id);
                Err(CANCELLED_BY_CALLER.to_owned())
            }
            outcome = self.await_run(&run.id) => outcome,
        }
    }

    /// Ask the daemon to cancel a run this proxy created. Best effort and in
    /// the background: the caller has already gone, so a failure is only
    /// logged. The daemon refuses (404) any run this bridge did not start.
    fn cancel_run(&self, run_id: &str) {
        let request = self
            .http
            .post(format!("{}/api/v1/runs/{run_id}/cancel", self.base))
            .bearer_auth((self.token)());
        let run_id = run_id.to_owned();
        tokio::spawn(async move {
            match request.send().await {
                Ok(res) if res.status().is_success() => {}
                Ok(res) => {
                    tracing::warn!(run_id, status = %res.status(), "cancelling the run failed");
                }
                Err(error) => tracing::warn!(run_id, %error, "cancelling the run failed"),
            }
        });
    }

    /// Poll a run's peer view to a terminal state (bounded by
    /// RUN_WAIT_TIMEOUT). A withheld run ends as its notice, not its content.
    async fn await_run(&self, run_id: &str) -> Result<String, String> {
        let max_polls = (RUN_WAIT_TIMEOUT.as_secs() / RUN_POLL_INTERVAL.as_secs().max(1)).max(1);
        for _ in 0..max_polls {
            let res = self
                .http
                .get(format!("{}/api/v1/peer/runs/{run_id}", self.base))
                .bearer_auth((self.token)())
                .send()
                .await
                .map_err(|e| format!("daemon unreachable: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("run poll failed: {}", res.status()));
            }
            let run: PeerRun = res.json().await.map_err(|e| e.to_string())?;
            match run.status {
                RunStatus::Completed if run.withheld => {
                    return Err(format!("run completed: {}", run.notice.unwrap_or_default()));
                }
                RunStatus::Failed if run.withheld => {
                    return Err(format!("run failed: {}", run.notice.unwrap_or_default()));
                }
                RunStatus::Completed => {
                    return Ok(run.output.map(|o| o.text).unwrap_or_default());
                }
                RunStatus::Failed => {
                    let msg = run
                        .error
                        .map(|e| format!("{}: {}", e.code, e.message))
                        .unwrap_or_else(|| "run failed".to_owned());
                    return Err(msg);
                }
                RunStatus::Cancelled => return Err("run was cancelled".to_owned()),
                // queued | running | awaiting_approval → keep waiting
                _ => tokio::time::sleep(RUN_POLL_INTERVAL).await,
            }
        }
        Err(format!(
            "run {run_id} did not finish within {RUN_WAIT_TIMEOUT:?} \
             (it is still running on the daemon; check in Agent24)"
        ))
    }
}

impl Agent24Server {
    /// `cancel` is the caller's cancellation of this one request. Only
    /// `agent24_run` needs it; the read-only tools are simply dropped.
    async fn dispatch(
        &self,
        tool: &str,
        args: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        match tool {
            "agent24_run" => self.run_bounded(args, self.run_timeout, cancel).await,
            "agent24_list_tools" => self.get("/api/v1/tools").await,
            "agent24_list_runs" if self.enrolled => self.get("/api/v1/peer/runs").await,
            "agent24_list_runs" => Ok(r#"{"runs":[]}"#.into()),
            other => Err(format!("unknown tool: {other}")),
        }
    }
}

/// This server's self-reported identity. Without it rmcp reports its own
/// crate name and version. Display and logging only: never an authority.
fn server_identity() -> Implementation {
    Implementation::new("agent24", env!("CARGO_PKG_VERSION")).with_title("Agent24")
}

/// The `_meta` a result carries: the server identity on 2026-07-28 and later
/// (every result should name the server there, since no handshake did), and
/// nothing on an older negotiated version, whose result shape stays as it was.
/// Same version test rmcp uses for `resultType`.
fn result_meta(context: &RequestContext<RoleServer>) -> Option<MetaObject> {
    let modern = context
        .protocol_version()
        .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
    if !modern {
        return None;
    }
    let identity = serde_json::to_value(server_identity()).ok()?;
    let mut meta = MetaObject::default();
    meta.0.insert(SERVER_INFO_META_KEY.to_owned(), identity);
    Some(meta)
}

impl ServerHandler for Agent24Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(server_identity())
            .with_instructions(
                "agent24: run tasks on a personal agent24d (gated on the host) and \
                 inspect its tools and this bridge's runs.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut result = ListToolsResult::with_all_items(Self::tool_defs());
        result.meta = result_meta(&context);
        Ok(result)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        // rmcp only cancels the request's token when the caller cancels; the
        // handler has to stop itself. `agent24_run` watches the token on its
        // own, so it can finish creating the run and then cancel it; the
        // read-only tools are dropped here.
        let outcome = if request.name == "agent24_run" {
            self.dispatch("agent24_run", &args, &context.ct).await
        } else {
            tokio::select! {
                biased;
                () = context.ct.cancelled() => Err(CANCELLED_BY_CALLER.to_owned()),
                outcome = self.dispatch(request.name.as_ref(), &args, &context.ct) => outcome,
            }
        };
        // Tool-level failures are returned as caller-visible error results, not
        // protocol errors (which MCP clients render opaquely).
        let mut result = match outcome {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(err) => CallToolResult::error(vec![ContentBlock::text(err)]),
        };
        result.meta = result_meta(&context);
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn advertises_the_curated_surface_only() {
        let names: Vec<String> = Agent24Server::tool_defs()
            .iter()
            .map(|t| t.name.to_string())
            .collect();
        assert_eq!(
            names,
            ["agent24_run", "agent24_list_tools", "agent24_list_runs"]
        );
        // The dangerous builtins must NOT be exposed as MCP tools — the only way
        // to run them is inside a gated `agent24_run`.
        assert!(!names.iter().any(|n| n == "shell_exec" || n == "fs_write"));
    }

    #[test]
    fn run_timeout_defaults_to_600s_and_is_overridable() {
        assert_eq!(parse_run_timeout(None), Duration::from_secs(600));
        assert_eq!(parse_run_timeout(Some("30")), Duration::from_secs(30));
        assert_eq!(parse_run_timeout(Some(" 7 ")), Duration::from_secs(7));
        for bad in ["0", "-1", "abc", ""] {
            assert_eq!(
                parse_run_timeout(Some(bad)),
                Duration::from_secs(600),
                "{bad}"
            );
        }
    }

    /// C-04: a daemon that accepts the connection and never answers must not
    /// hang `agent24_run` — the total limit fires.
    #[tokio::test]
    async fn run_is_bounded_when_the_daemon_never_answers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock); // accept, then say nothing
            }
        });
        let server = Agent24Server::new(format!("http://127.0.0.1:{port}"), "t".to_owned());
        let args = json!({ "prompt": "hi" }).as_object().cloned().unwrap();
        let err = server
            .run_bounded(&args, Duration::from_millis(300), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("did not complete within"), "{err}");
    }

    #[test]
    fn run_tool_declares_prompt_required() {
        let run = Agent24Server::tool_defs()
            .into_iter()
            .find(|t| t.name == "agent24_run")
            .unwrap();
        let required = run.input_schema.get("required").unwrap();
        assert_eq!(required, &json!(["prompt"]));
    }

    /// A one-shot mock daemon that captures the request line + Authorization
    /// header and replies with a canned body — enough to prove the proxy really
    /// makes an authenticated HTTP call (exercising the real `get` path, not a
    /// hand-stubbed value).
    async fn mock_daemon(
        body: &'static str,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = std::sync::Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let cap = std::sync::Arc::clone(&cap);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if let Ok(mut v) = cap.lock() {
                        v.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test]
    async fn get_proxies_to_the_daemon_with_bearer_auth() {
        let (base, seen) = mock_daemon(r#"{"tools":[]}"#).await;
        let server = Agent24Server::new(base, "secret-token".to_owned());
        let body = server.get("/api/v1/tools").await.unwrap();
        assert_eq!(body, r#"{"tools":[]}"#);
        // The request actually went out, hit the right path, and carried the token.
        let req = seen.lock().unwrap().first().cloned().unwrap_or_default();
        assert!(req.contains("GET /api/v1/tools"), "{req}");
        assert!(req.contains("authorization: Bearer secret-token"), "{req}");
    }

    #[tokio::test]
    async fn a_non_2xx_daemon_response_is_surfaced_as_an_error() {
        // Point at a closed port so the request fails at the transport — the
        // proxy must translate it to a caller-visible error, not panic.
        let server = Agent24Server::new("http://127.0.0.1:1".to_owned(), String::new());
        let err = server.get("/api/v1/runs").await.unwrap_err();
        assert!(err.contains("daemon unreachable"), "{err}");
    }

    // ── K1-6b.5c-2: run content only through the peer views ─────────────────

    /// Marks every piece of run content a withheld run must not leak.
    const SECRET: &str = "SECRET-7f3a";

    /// A mock daemon that answers by request line: the first route whose
    /// `"METHOD /path"` prefix matches gets `(status, body)`, anything else
    /// 404. Captures each request line so tests can see which paths were read.
    async fn routed_daemon(
        routes: Vec<(&'static str, u16, String)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        slow_create_daemon(routes, Duration::ZERO).await
    }

    /// [`routed_daemon`], but `POST /api/v1/runs` answers only after
    /// `create_delay` (its request line is recorded on arrival).
    async fn slow_create_daemon(
        routes: Vec<(&'static str, u16, String)>,
        create_delay: Duration,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = std::sync::Arc::clone(&seen);
        let routes = std::sync::Arc::new(routes);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let cap = std::sync::Arc::clone(&cap);
                let routes = std::sync::Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let line = request.lines().next().unwrap_or_default().to_owned();
                    if let Ok(mut v) = cap.lock() {
                        v.push(line.clone());
                    }
                    if line.starts_with("POST /api/v1/runs ") {
                        tokio::time::sleep(create_delay).await;
                    }
                    let (status, body) = routes
                        .iter()
                        .find(|(prefix, _, _)| line.starts_with(&format!("{prefix} ")))
                        .map_or((404, String::new()), |(_, status, body)| {
                            (*status, body.clone())
                        });
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    /// The `POST /api/v1/runs` answer: a queued run whose prompt is secret.
    fn created_run() -> String {
        json!({
            "id": "run_1", "session_id": null, "workspace_id": null, "status": "queued",
            "input": { "prompt": format!("prompt {SECRET}"), "workspace_id": null },
            "output": null, "error": null,
            "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0, "cost_usd": 0.0 },
            "schedule_id": null, "created_at": "2026-10-25T00:00:00Z",
            "started_at": null, "ended_at": null
        })
        .to_string()
    }

    fn peer_run(status: &str, withheld: bool) -> String {
        json!({
            "id": "run_1", "status": status, "withheld": withheld,
            "prompt": (!withheld).then(|| format!("prompt {SECRET}")),
            "output": (!withheld && status == "completed").then(|| json!({ "text": format!("output {SECRET}") })),
            "error": (!withheld && status == "failed")
                .then(|| json!({ "code": "internal", "message": format!("error {SECRET}") })),
            "notice": withheld.then_some("withheld by agent24d"),
        })
        .to_string()
    }

    /// The full run, as `/api/v1/runs/{id}` would give it. The proxy must
    /// never read it: every route answers with content here.
    fn full_routes(peer: String) -> Vec<(&'static str, u16, String)> {
        vec![
            ("POST /api/v1/runs", 202, created_run()),
            ("GET /api/v1/peer/runs/run_1", 200, peer),
            (
                "GET /api/v1/runs/run_1",
                200,
                format!(r#"{{"leak":"{SECRET}"}}"#),
            ),
            ("GET /api/v1/runs", 200, format!(r#"{{"leak":"{SECRET}"}}"#)),
            ("GET /api/v1/peer/runs", 200, r#"{"runs":[]}"#.to_owned()),
        ]
    }

    fn run_args() -> Map<String, Value> {
        json!({ "prompt": "do it" }).as_object().cloned().unwrap()
    }

    fn read_paths(seen: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        seen.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn an_ordinary_run_returns_its_output_from_the_peer_view() {
        let (base, seen) = routed_daemon(full_routes(peer_run("completed", false))).await;
        let server = Agent24Server::new(base, "tok".to_owned());
        let text = server
            .dispatch("agent24_run", &run_args(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(text, format!("output {SECRET}"));
        let paths = read_paths(&seen);
        assert!(
            paths
                .iter()
                .any(|p| p.starts_with("GET /api/v1/peer/runs/run_1 ")),
            "{paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.starts_with("GET /api/v1/runs/")),
            "{paths:?}"
        );

        let (base, _) = routed_daemon(full_routes(peer_run("failed", false))).await;
        let server = Agent24Server::new(base, "tok".to_owned());
        let err = server
            .dispatch("agent24_run", &run_args(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err, format!("internal: error {SECRET}"));
    }

    #[tokio::test]
    async fn a_withheld_run_ends_as_its_notice_and_never_its_content() {
        for status in ["completed", "failed"] {
            let (base, seen) = routed_daemon(full_routes(peer_run(status, true))).await;
            let server = Agent24Server::new(base, "tok".to_owned());
            let err = server
                .dispatch("agent24_run", &run_args(), &CancellationToken::new())
                .await
                .unwrap_err();
            assert_eq!(err, format!("run {status}: withheld by agent24d"));
            assert!(!err.contains(SECRET), "{err}");
            let paths = read_paths(&seen);
            assert!(
                !paths.iter().any(|p| p.starts_with("GET /api/v1/runs/")),
                "{paths:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_run_create_relays_only_its_status() {
        let (base, _) = routed_daemon(vec![(
            "POST /api/v1/runs",
            409,
            format!(r#"{{"error":{{"code":"conflict","message":"{SECRET}"}}}}"#),
        )])
        .await;
        let server = Agent24Server::new(base, "tok".to_owned());
        let err = server
            .dispatch("agent24_run", &run_args(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("409"), "{err}");
        assert!(!err.contains(SECRET), "{err}");
    }

    #[tokio::test]
    async fn legacy_and_ephemeral_bridges_never_fetch_the_shared_run_list() {
        let (base, seen) = routed_daemon(vec![(
            "GET /api/v1/peer/runs",
            200,
            r#"{"runs":[{"id":"host"}]}"#.into(),
        )])
        .await;
        let server = Agent24Server::new(base, "shared".to_owned());
        let text = server
            .dispatch("agent24_list_runs", &Map::new(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(text, r#"{"runs":[]}"#);
        assert!(read_paths(&seen).is_empty());
    }

    #[tokio::test]
    async fn listing_runs_reads_the_peer_list_only() {
        let (base, seen) = routed_daemon(full_routes(peer_run("completed", true))).await;
        let server = Agent24Server::with_token_provider(base, || "tok".to_owned());
        let text = server
            .dispatch("agent24_list_runs", &Map::new(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(text, r#"{"runs":[]}"#);
        assert_eq!(read_paths(&seen), ["GET /api/v1/peer/runs HTTP/1.1"]);
    }

    #[tokio::test]
    async fn a_failed_listing_relays_only_its_status() {
        for (tool, route) in [
            ("agent24_list_runs", "GET /api/v1/peer/runs"),
            ("agent24_list_tools", "GET /api/v1/tools"),
        ] {
            let (base, _) =
                routed_daemon(vec![(route, 500, format!(r#"{{"leak":"{SECRET}"}}"#))]).await;
            let server = Agent24Server::with_token_provider(base, || "tok".to_owned());
            let err = server
                .dispatch(tool, &Map::new(), &CancellationToken::new())
                .await
                .unwrap_err();
            assert!(err.contains("500"), "{tool}: {err}");
            assert!(!err.contains(SECRET), "{tool}: {err}");
        }
    }

    /// A mock daemon that creates run_1 and answers successive polls of its
    /// peer view with `views` in order, repeating the last one.
    async fn polled_daemon(views: Vec<String>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let views = std::sync::Arc::new(std::sync::Mutex::new(views));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let views = std::sync::Arc::clone(&views);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let (status, body) = if request.starts_with("POST /api/v1/runs ") {
                        (202, created_run())
                    } else if request.starts_with("GET /api/v1/peer/runs/run_1 ") {
                        let mut views = views.lock().unwrap();
                        let view = if views.len() > 1 {
                            views.remove(0)
                        } else {
                            views[0].clone()
                        };
                        (200, view)
                    } else {
                        (404, String::new())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_run_withheld_only_when_it_ends_still_ends_as_its_notice() {
        for status in ["completed", "failed"] {
            let base =
                polled_daemon(vec![peer_run("running", false), peer_run(status, true)]).await;
            let server = Agent24Server::new(base, "tok".to_owned());
            let err = server
                .dispatch("agent24_run", &run_args(), &CancellationToken::new())
                .await
                .unwrap_err();
            assert_eq!(err, format!("run {status}: withheld by agent24d"));
        }
    }

    // ── D②: raw JSON-RPC peer (no rmcp client on the other end) ─────────────

    /// The other end of the server's stdio, driven by hand-written JSON-RPC
    /// lines, so the wire shape is checked against literals rather than
    /// against whatever the same rmcp version happens to parse.
    struct RawPeer {
        lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        out: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        server: tokio::task::JoinHandle<()>,
    }

    impl RawPeer {
        fn start(server: Agent24Server) -> Self {
            use tokio::io::AsyncBufReadExt;
            let (server_io, client_io) = tokio::io::duplex(65536);
            let (sr, sw) = tokio::io::split(server_io);
            let (cr, cw) = tokio::io::split(client_io);
            let server = tokio::spawn(async move {
                if let Ok(running) = server.serve((sr, sw)).await {
                    let _ = running.waiting().await;
                }
            });
            Self {
                lines: tokio::io::BufReader::new(cr).lines(),
                out: cw,
                server,
            }
        }

        async fn send(&mut self, message: Value) {
            use tokio::io::AsyncWriteExt;
            let line = format!("{message}\n");
            self.out.write_all(line.as_bytes()).await.unwrap();
        }

        /// The next message from the server, or `None` if it stays silent
        /// for `within`.
        async fn next(&mut self, within: Duration) -> Option<Value> {
            let line = tokio::time::timeout(within, self.lines.next_line())
                .await
                .ok()?
                .unwrap()?;
            Some(serde_json::from_str(&line).unwrap())
        }

        /// Send a request and return its `result`.
        async fn request(&mut self, message: Value) -> Value {
            let id = message["id"].clone();
            self.send(message).await;
            let reply = self.next(Duration::from_secs(5)).await.expect("a reply");
            assert_eq!(reply["id"], id, "{reply}");
            assert!(reply.get("error").is_none(), "{reply}");
            reply["result"].clone()
        }

        /// The initialize handshake of a pre-2026-07-28 client.
        async fn legacy_handshake(&mut self) -> Value {
            let result = self
                .request(json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25", "capabilities": {},
                        "clientInfo": { "name": "raw-fixture", "version": "0" }
                    }
                }))
                .await;
            self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .await;
            result
        }
    }

    impl Drop for RawPeer {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    fn keys(value: &Value) -> Vec<&str> {
        value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    }

    /// The per-request `_meta` a 2026-07-28 client sends in place of a handshake.
    fn modern_meta() -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "raw-fixture", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {}
        })
    }

    fn identity() -> Value {
        json!({ "name": "agent24", "title": "Agent24", "version": env!("CARGO_PKG_VERSION") })
    }

    /// The old handshake keeps its result shape across the SDK upgrade: no
    /// `resultType`, no `_meta`, no cache hints. This test passes unchanged
    /// on rmcp 3.12.1 and 3.17.0. The one intended difference from before
    /// D② is `serverInfo`, which used to name the SDK itself.
    #[tokio::test]
    async fn the_legacy_handshake_keeps_its_wire_shape() {
        let (base, _seen) = mock_daemon(r#"{"tools":["fs_read"]}"#).await;
        let mut peer = RawPeer::start(Agent24Server::new(base, "tok".to_owned()));

        let init = peer.legacy_handshake().await;
        assert_eq!(
            init,
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {} },
                "serverInfo": identity(),
                "instructions": "agent24: run tasks on a personal agent24d (gated on the host) and inspect its tools and this bridge's runs."
            })
        );

        let listed = peer
            .request(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await;
        assert_eq!(keys(&listed), ["tools"], "{listed}");
        let tools = listed["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        for tool in tools {
            assert_eq!(keys(tool), ["description", "inputSchema", "name"], "{tool}");
        }
        assert_eq!(tools[1]["name"], "agent24_list_tools");
        assert_eq!(
            tools[1]["inputSchema"],
            json!({ "type": "object", "properties": {} })
        );

        let called = peer
            .request(json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "agent24_list_tools", "arguments": {} }
            }))
            .await;
        assert_eq!(
            called,
            json!({
                "content": [{ "type": "text", "text": r#"{"tools":["fs_read"]}"# }],
                "isError": false
            })
        );

        let failed = peer
            .request(json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "nope", "arguments": {} }
            }))
            .await;
        assert_eq!(
            failed,
            json!({
                "content": [{ "type": "text", "text": "unknown tool: nope" }],
                "isError": true
            })
        );
    }

    /// A 2026-07-28 client that never sends `initialize`: discovery works, and
    /// every result names this server in `_meta` and carries `resultType`.
    #[tokio::test]
    async fn a_modern_client_gets_identity_and_result_type_on_every_result() {
        let (base, _seen) = mock_daemon(r#"{"tools":["fs_read"]}"#).await;
        let mut peer = RawPeer::start(Agent24Server::new(base, "tok".to_owned()));

        let discovered = peer
            .request(json!({
                "jsonrpc": "2.0", "id": "d1", "method": "server/discover",
                "params": { "_meta": modern_meta() }
            }))
            .await;
        assert_eq!(discovered["resultType"], "complete", "{discovered}");
        assert_eq!(discovered["capabilities"], json!({ "tools": {} }));
        assert_eq!(discovered["_meta"][SERVER_INFO_META_KEY], identity());
        let versions = discovered["supportedVersions"].as_array().unwrap();
        for version in ["2025-11-25", "2026-07-28"] {
            assert!(versions.contains(&json!(version)), "{versions:?}");
        }

        let listed = peer
            .request(json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/list",
                "params": { "_meta": modern_meta() }
            }))
            .await;
        assert_eq!(listed["resultType"], "complete", "{listed}");
        assert_eq!(listed["_meta"][SERVER_INFO_META_KEY], identity());
        assert_eq!(listed["tools"].as_array().unwrap().len(), 3);

        for (id, tool, is_error) in [(3, "agent24_list_tools", false), (4, "nope", true)] {
            let called = peer
                .request(json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": tool, "arguments": {}, "_meta": modern_meta() }
                }))
                .await;
            assert_eq!(called["resultType"], "complete", "{called}");
            assert_eq!(called["isError"], is_error, "{called}");
            assert_eq!(called["_meta"][SERVER_INFO_META_KEY], identity());
        }
    }

    fn polls(seen: &std::sync::Mutex<Vec<String>>) -> usize {
        read_paths(seen)
            .iter()
            .filter(|line| line.starts_with("GET /api/v1/peer/runs/run_1 "))
            .count()
    }

    /// A daemon whose run_1 never leaves `running`, and a raw peer that has
    /// called `agent24_run` (request id 7) and seen the first poll go out.
    async fn waiting_on_a_run() -> (RawPeer, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let (base, seen) = routed_daemon(full_routes(peer_run("running", false))).await;
        let mut peer = RawPeer::start(Agent24Server::new(base, "tok".to_owned()));
        peer.legacy_handshake().await;
        peer.send(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "agent24_run", "arguments": { "prompt": "do it" } }
        }))
        .await;
        for _ in 0..100 {
            if polls(&seen) > 0 {
                return (peer, seen);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("agent24_run never polled: {:?}", read_paths(&seen));
    }

    fn cancels(seen: &std::sync::Mutex<Vec<String>>) -> usize {
        read_paths(seen)
            .iter()
            .filter(|line| line.starts_with("POST /api/v1/runs/run_1/cancel "))
            .count()
    }

    async fn cancel_request_7(peer: &mut RawPeer) {
        peer.send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": { "requestId": 7, "reason": "caller gave up" }
        }))
        .await;
    }

    /// D②: when the caller cancels `agent24_run`, the proxy stops polling at
    /// once, asks the daemon exactly once to cancel the run that call
    /// created, and sends nothing more for the cancelled request.
    #[tokio::test]
    async fn a_cancelled_run_call_stops_polling_and_cancels_its_run_once() {
        let (mut peer, seen) = waiting_on_a_run().await;
        assert_eq!(cancels(&seen), 0);
        cancel_request_7(&mut peer).await;
        // Let a poll already on the wire land, then watch three intervals.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let at_cancel = polls(&seen);
        assert!(peer.next(RUN_POLL_INTERVAL * 3).await.is_none());
        assert_eq!(polls(&seen), at_cancel, "{:?}", read_paths(&seen));
        assert_eq!(cancels(&seen), 1, "{:?}", read_paths(&seen));
        // Only the run this call created:
        // no other write went out.
        let writes = read_paths(&seen)
            .iter()
            .filter(|line| line.starts_with("POST "))
            .count();
        assert_eq!(writes, 2, "{:?}", read_paths(&seen));

        // The connection is still usable after the cancel.
        let listed = peer
            .request(json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/list" }))
            .await;
        assert_eq!(listed["tools"].as_array().unwrap().len(), 3);
    }

    /// The cancel lands while `POST /api/v1/runs` is still in flight: the
    /// proxy lets the create answer, then cancels that run, and never polls.
    #[tokio::test]
    async fn a_cancel_during_run_create_still_cancels_the_created_run() {
        let (base, seen) = slow_create_daemon(
            full_routes(peer_run("running", false)),
            Duration::from_millis(500),
        )
        .await;
        let mut peer = RawPeer::start(Agent24Server::new(base, "tok".to_owned()));
        peer.legacy_handshake().await;
        peer.send(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "agent24_run", "arguments": { "prompt": "do it" } }
        }))
        .await;
        for _ in 0..100 {
            if !read_paths(&seen).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(read_paths(&seen).len(), 1, "{:?}", read_paths(&seen));
        cancel_request_7(&mut peer).await;
        // Still inside the create: nothing may be cancelled yet (no id).
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(cancels(&seen), 0, "{:?}", read_paths(&seen));
        assert!(peer.next(Duration::from_millis(1500)).await.is_none());
        assert_eq!(cancels(&seen), 1, "{:?}", read_paths(&seen));
        assert_eq!(polls(&seen), 0, "{:?}", read_paths(&seen));
    }

    /// A run that was never created (the daemon refused it) leaves nothing
    /// to cancel, cancelled call or not.
    #[tokio::test]
    async fn a_cancelled_call_whose_run_was_never_created_sends_no_cancel() {
        let (base, seen) = slow_create_daemon(
            vec![("POST /api/v1/runs", 503, String::new())],
            Duration::from_millis(300),
        )
        .await;
        let server = Agent24Server::new(base, "tok".to_owned());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = server
            .dispatch("agent24_run", &run_args(), &cancel)
            .await
            .unwrap_err();
        assert!(err.contains("run create failed"), "{err}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(read_paths(&seen).len(), 1, "{:?}", read_paths(&seen));
    }

    /// Control for the test above: with no cancel the proxy keeps polling
    /// over the same window.
    #[tokio::test]
    async fn an_uncancelled_run_call_keeps_polling() {
        let (mut peer, seen) = waiting_on_a_run().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = polls(&seen);
        assert!(peer.next(RUN_POLL_INTERVAL * 3).await.is_none());
        assert!(polls(&seen) >= before + 2, "{:?}", read_paths(&seen));
        assert_eq!(cancels(&seen), 0, "{:?}", read_paths(&seen));
    }

    /// End-to-end through the ACTUAL MCP protocol: a real rmcp client, connected
    /// to our server over an in-process duplex transport, does initialize →
    /// tools/list → tools/call. This exercises the ServerHandler wiring itself
    /// (not just the proxy helpers), and proves a read-only call round-trips to
    /// the daemon and back as MCP content.
    #[tokio::test]
    async fn a_real_mcp_client_lists_and_calls_over_the_protocol() {
        let (base, _seen) = mock_daemon(r#"{"tools":["fs_read"]}"#).await;

        // In-process client ↔ server transport.
        let (server_io, client_io) = tokio::io::duplex(8192);
        let (sr, sw) = tokio::io::split(server_io);
        let (cr, cw) = tokio::io::split(client_io);

        let server = Agent24Server::new(base, "tok".to_owned());
        let server_task = tokio::spawn(async move {
            if let Ok(running) = server.serve((sr, sw)).await {
                let _ = running.waiting().await;
            }
        });
        let client = ().serve((cr, cw)).await.unwrap();

        // tools/list surfaces the curated surface over the wire.
        let tools = client.list_all_tools().await.unwrap();
        let names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
        assert!(names.contains(&"agent24_run".to_owned()), "{names:?}");
        assert!(
            names.contains(&"agent24_list_tools".to_owned()),
            "{names:?}"
        );

        // tools/call for a read-only tool proxies to the mock daemon and returns
        // its body as MCP text content.
        let mut params = CallToolRequestParams::default();
        params.name = Cow::Borrowed("agent24_list_tools");
        let result = client.call_tool(params).await.unwrap();
        let text = result
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        assert!(text.contains("fs_read"), "{text}");
        assert_ne!(result.is_error, Some(true));

        client.cancel().await.unwrap();
        server_task.abort();
    }
}
