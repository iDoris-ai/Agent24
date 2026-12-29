//! Agent24 MCP adapter (M-E / E1).
//!
//! Connects an external MCP server and exposes its tools as ordinary
//! [`agent24_tools::Tool`]s, so they enter the SAME dispatch pipeline as the
//! built-ins.
//!
//! That bridging choice is a security decision, not a convenience one: tools
//! registered in the `ToolRegistry` inherit the C4 approval gate and the D3
//! Guardian automatically. Reaching an MCP server through a side channel would
//! silently give a third-party server's tools a path that bypasses approval —
//! exactly what must not happen for code we did not write.
//!
//! The `rmcp` SDK is confined to this crate (ADR-026's own mitigation for
//! third-party SDK churn: adapter layer only, kernel depends on nothing here).

pub mod fingerprint;
mod lazy;
pub mod server;

use lazy::ToolDef;
pub use lazy::{ConnectFailure, ConnectObserver, LazyServer, ListedTool};

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use agent24_domain::{EgressDestination, EgressPurpose};
use agent24_protocol::{RiskClass, ToolInfo};
use agent24_tools::{Tool, ToolContext, ToolError, ToolInvocation};
use async_trait::async_trait;
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
};
use rmcp::service::{RoleClient, RunningService, ServiceError};
use rmcp::transport::TokioChildProcess;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("spawning MCP server {0}: {1}")]
    Spawn(String, String),
    #[error("MCP handshake with {0} failed: {1}")]
    Handshake(String, String),
    #[error("MCP call failed: {0}")]
    Call(String),
    #[error("cancelled")]
    Cancelled,
}

/// How to launch a stdio MCP server.
#[derive(Debug, Clone)]
pub struct McpServerSpec {
    /// Short id used to namespace the tool names it contributes.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Per-tool target argument (H4), keyed by the server's own tool name.
    /// Absent = that tool can never hold a target-scoped standing grant.
    pub target_args: std::collections::BTreeMap<String, String>,
    /// FU-103/J-6: extra environment variables for THIS server only, from its
    /// own `env` block in `mcp.json` (Claude Desktop's own config shape). The
    /// server's child process no longer inherits the daemon's ambient
    /// environment at all (see [`crate::env_whitelist`] via `agent24-tools`)
    /// — a credential the server genuinely needs (its own API token, say)
    /// must be declared here by the user, explicitly, and is injected only
    /// into this one server's child, never into any other server's or into
    /// `shell_exec`.
    pub env: std::collections::BTreeMap<String, String>,
}

impl McpServerSpec {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args,
            target_args: std::collections::BTreeMap::new(),
            env: std::collections::BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_target_args(
        mut self,
        target_args: std::collections::BTreeMap<String, String>,
    ) -> Self {
        self.target_args = target_args;
        self
    }

    #[must_use]
    pub fn with_env(mut self, env: std::collections::BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }
}

/// Build the (not-yet-spawned) child process command for `spec`.
///
/// FU-103/J-6: a third-party MCP server binary must not read the daemon's
/// ambient environment (every `*_KEY`/`*_TOKEN`/`*_SECRET` and
/// `A24_*`/`OMLX_*` var it holds) just by inheriting it — only the fixed
/// minimal set a process needs to run (see `agent24_tools::env_whitelist`),
/// plus whatever THIS server's own `env` block in `mcp.json` explicitly
/// grants it. Extracted from [`McpServer::connect`] so it can be unit tested
/// without a real MCP handshake.
fn build_command(spec: &McpServerSpec) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(&spec.command);
    cmd.args(&spec.args);
    agent24_tools::env_whitelist::clear_whitelist_and_extend(
        &mut cmd,
        spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    );
    cmd
}

/// A connected MCP server. Dropping it tears down the child process.
pub struct McpServer {
    name: String,
    service: RunningService<RoleClient, ()>,
    /// The user's per-tool target declarations from mcp.json (H4).
    target_args: std::collections::BTreeMap<String, String>,
    /// Digest of the configuration this server was started from (D③-S1).
    identity: String,
}

impl McpServer {
    /// Spawn the server and complete the MCP initialize handshake.
    ///
    /// `cancel` is handed to rmcp's own `serve_with_ct`, so a daemon shutdown
    /// tears the session (and the child) down rather than leaking it — the
    /// kernel threads cancellation everywhere and this must not be the gap.
    pub async fn connect(
        spec: &McpServerSpec,
        cancel: CancellationToken,
    ) -> Result<Self, McpError> {
        let cmd = build_command(spec);
        let transport = TokioChildProcess::new(cmd)
            .map_err(|e| McpError::Spawn(spec.name.clone(), e.to_string()))?;
        let service = ()
            .serve_with_ct(transport, cancel)
            .await
            .map_err(|e| McpError::Handshake(spec.name.clone(), e.to_string()))?;
        Ok(Self {
            name: spec.name.clone(),
            service,
            target_args: spec.target_args.clone(),
            identity: fingerprint::server_identity(spec),
        })
    }

    /// Digest of the `mcp.json` entry this server was started from: its name,
    /// command, arguments, environment and declared target arguments. The
    /// environment's values enter only this unsalted digest, which hides them
    /// only when they are high-entropy (see `fingerprint::server_identity`).
    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The MCP `protocolVersion` from initialize. Recorded, not compared:
    /// MCP is exempt from D3's `major.minor` check (ADR-038 D1).
    pub fn protocol_version(&self) -> Option<String> {
        self.service
            .peer_info()
            .map(|info| info.protocol_version.as_str().to_owned())
    }

    /// The child closed its stdio. This is the liveness signal C7 records:
    /// a crash leaves the service handle in place and only the transport ends.
    pub fn transport_closed(&self) -> bool {
        self.service.is_transport_closed()
    }

    /// The declared target argument for one of this server's tools, if the user
    /// named one in `mcp.json`.
    pub fn target_arg(&self, remote_tool: &str) -> Option<&str> {
        self.target_args.get(remote_tool).map(String::as_str)
    }

    /// The server's advertised tools.
    pub async fn list_tools(&self) -> Result<Vec<rmcp::model::Tool>, McpError> {
        self.service
            .list_all_tools()
            .await
            .map_err(|e| McpError::Call(e.to_string()))
    }

    async fn call(
        &self,
        tool: &str,
        args: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        // #[non_exhaustive] upstream: build via Default and assign.
        let mut params = CallToolRequestParams::default();
        params.name = Cow::Owned(tool.to_owned());
        params.arguments = Some(args);
        // One approval covers one tools/call. Never echo or format requestState.
        let response = tokio::select! {
            r = self.service.call_tool_once(params) => r,
            () = cancel.cancelled() => return Err(McpError::Cancelled),
        };
        match response {
            Ok(CallToolResponse::Complete(result)) => Ok(result),
            Ok(CallToolResponse::InputRequired(_)) => Err(McpError::Call(
                "tool requires additional input; follow-up requests are unsupported".into(),
            )),
            Ok(_) => Err(McpError::Call(ServiceError::UnexpectedResponse.to_string())),
            Err(ServiceError::McpError(error))
                if error.code == ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY =>
            {
                Err(McpError::Call(
                    "missing a required client capability for this tool (-32021)".into(),
                ))
            }
            Err(error) => Err(McpError::Call(error.to_string())),
        }
    }
}

/// Namespaced tool name: `mcp_{server}_{tool}`.
///
/// Namespacing is required, not cosmetic — two servers may each expose a
/// `search`, and an unqualified collision would let one server silently shadow
/// another's tool (or a built-in).
pub fn qualified_name(server: &str, tool: &str) -> String {
    format!("mcp_{}_{}", sanitize(server), sanitize(tool))
}

/// Sanitize one half of a qualified name.
///
/// `_` is the SEPARATOR in `mcp_{server}_{tool}`, so it must not survive inside
/// either half — otherwise the split is ambiguous and two ordinary configs
/// collide: server `web` + tool `search_x` and server `web_search` + tool `x`
/// both yielded `mcp_web_search_x`, and `ToolRegistry::with()` is a plain insert,
/// so one silently shadowed the other. Mapping `_` (and anything else outside
/// `[A-Za-z0-9-]`) to `-` leaves only `-` inside the halves, which makes the `_`
/// positions unambiguous.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// `Cancelled` stays the word `cancelled`. Other MCP failures keep their own text.
/// The two arms are separate so a cancelled call is not reclassified as a
/// handshake or call failure by a later edit of the wildcard.
fn tool_error_for(err: McpError) -> ToolError {
    match err {
        McpError::Cancelled => ToolError::Failed("cancelled".to_owned()),
        err => ToolError::Failed(err.to_string()),
    }
}

/// Flatten an MCP tool result into the string the agent loop feeds back.
pub fn render_result(result: &CallToolResult) -> String {
    let mut out = String::new();
    for block in &result.content {
        if let ContentBlock::Text(t) = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t.text);
        }
    }
    if out.is_empty()
        && let Some(structured) = &result.structured_content
    {
        out = structured.to_string();
    }
    out
}

/// One MCP tool, adapted onto the kernel's [`Tool`] contract.
///
/// D③-S2: the tool holds its server's [`LazyServer`], not a live connection,
/// so it can be registered from the cached catalog before the server's process
/// exists. Its definition is read from the server each time, so a `tools/list`
/// that changed it shows the new definition (and the new fingerprint) at once.
pub struct McpTool {
    server: Arc<LazyServer>,
    /// The name on the wire to the MCP server (unqualified).
    remote_name: String,
    /// The namespaced name the model sees.
    name: String,
    /// The definition at registration, kept for a tool the server stopped
    /// listing (it can no longer be called; see [`Tool::call`] below).
    initial: ToolDef,
}

impl McpTool {
    pub(crate) fn new(server: Arc<LazyServer>, remote_name: &str, initial: ToolDef) -> Self {
        Self {
            name: qualified_name(server.name(), remote_name),
            remote_name: remote_name.to_owned(),
            initial,
            server,
        }
    }

    fn def(&self) -> ToolDef {
        self.server
            .def(&self.remote_name)
            .unwrap_or_else(|| self.initial.clone())
    }
}

#[async_trait]
impl Tool for McpTool {
    fn requires_outbound_policy(&self) -> bool {
        // Source egress is enforced per run at the actual MCP call boundary.
        false
    }

    fn refused_by_sources(&self, ctx: &ToolContext) -> bool {
        ctx.egress_certainly_refused()
    }

    fn info(&self) -> ToolInfo {
        let def = self.def();
        ToolInfo::new(
            self.name.clone(),
            // ToolInfo.source is an open enum (builtin | mcp | module) — mark
            // these as mcp so a UI/audit can tell third-party tools apart.
            "mcp",
            def.description,
            // Third-party code we did not write, whose side effects we cannot
            // bound: classified External so it goes through the human approval
            // path and never auto-dispatches. H2 will let the USER relax an
            // individual server's read-only tools to `Read`; nothing a server
            // or a module ships may relax itself.
            RiskClass::External,
        )
        .with_definition_fingerprint(Some(def.fingerprint))
    }

    fn parameters(&self) -> Value {
        self.def().parameters
    }

    fn target_arg(&self) -> Option<String> {
        self.def().target_arg
    }

    fn definition_fingerprint(&self) -> Option<String> {
        Some(self.def().fingerprint)
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn call(
        &self,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        self.run(ctx, input, cancel, None).await
    }

    async fn call_with_invocation(
        &self,
        ctx: &ToolContext,
        invocation: &ToolInvocation,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<String, ToolError> {
        let decided = invocation.decided_definition().map(str::to_owned);
        self.run(ctx, input, cancel, decided).await
    }
}

impl McpTool {
    /// One `tools/call`, run only while the tool's definition is still
    /// `decided`: the fingerprint the registry approved or allowed the call
    /// under. Without one (a direct call), the definition at entry stands in.
    async fn run(
        &self,
        ctx: &ToolContext,
        input: &Map<String, Value>,
        cancel: &CancellationToken,
        decided: Option<String>,
    ) -> Result<String, ToolError> {
        let decided = decided.or_else(|| self.server.def(&self.remote_name).map(|d| d.fingerprint));
        ctx.authorize_egress_if_restricted(
            EgressPurpose::McpTool,
            EgressDestination::exact(format!("mcp:{}:{}", self.server.name(), self.remote_name)),
        )
        .await?;
        let live = tokio::select! {
            r = self.server.ensure_connected() => r,
            () = cancel.cancelled() => return Err(tool_error_for(McpError::Cancelled)),
        }
        .map_err(|failure| {
            ToolError::Failed(format!(
                "MCP server {} could not be started: {failure}",
                self.server.name()
            ))
        })?;
        // Starting the server (this call's start or another call's) may have
        // replaced the definition the call was decided on. That decision does
        // not cover the new one, so this call does not run; the next dispatch
        // is judged against the new definition (D③-S1).
        match self.server.def(&self.remote_name).map(|d| d.fingerprint) {
            None => {
                return Err(ToolError::Failed(format!(
                    "MCP server {} no longer offers the tool {}",
                    self.server.name(),
                    self.remote_name
                )));
            }
            Some(now) if Some(&now) != decided.as_ref() => {
                return Err(ToolError::Failed(format!(
                    "the definition of {} changed when its MCP server started; call it again \
                     to be asked under the new definition",
                    self.name
                )));
            }
            Some(_) => {}
        }
        match live.call(&self.remote_name, input.clone(), cancel).await {
            Ok(result) => {
                if result.is_error.unwrap_or(false) {
                    return Err(ToolError::Failed(render_result(&result)));
                }
                Ok(render_result(&result))
            }
            Err(err) => Err(tool_error_for(err)),
        }
    }
}

/// Connect a server now and build its tools, ready to register.
pub async fn connect_and_build_tools(
    spec: &McpServerSpec,
    cancel: CancellationToken,
) -> Result<(Arc<LazyServer>, Vec<Arc<dyn Tool>>), ConnectFailure> {
    let server = LazyServer::new(spec.clone(), cancel, Duration::from_secs(3600));
    server.ensure_connected().await?;
    let tools = server.tools();
    tracing::info!(
        "MCP server {} contributed {} tool(s)",
        spec.name,
        tools.len()
    );
    Ok((server, tools))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_cancelled_mcp_call_maps_to_failed_cancelled() {
        let err = tool_error_for(McpError::Cancelled);
        assert!(
            matches!(err, ToolError::Failed(ref message) if message == "cancelled"),
            "{err:?}"
        );
        assert_eq!(err.to_string(), "failed: cancelled");
        let other = tool_error_for(McpError::Call("nope".into()));
        assert!(
            matches!(other, ToolError::Failed(ref message) if message.contains("nope") && message != "cancelled"),
            "{other:?}"
        );
    }

    #[test]
    fn names_are_namespaced_so_servers_cannot_shadow_each_other() {
        assert_eq!(qualified_name("files", "search"), "mcp_files_search");
        assert_ne!(
            qualified_name("files", "search"),
            qualified_name("web", "search")
        );
    }

    #[test]
    fn ordinary_configs_do_not_collide() {
        // Reviewer-found, reproduced before fixing: two entirely conventional
        // server names silently produced the SAME qualified name, and the
        // registry's insert meant one permanently shadowed the other.
        assert_ne!(
            qualified_name("web", "search_x"),
            qualified_name("web_search", "x"),
        );
        // The separator is unambiguous: exactly two `_` after the `mcp` prefix.
        let q = qualified_name("web_search", "x");
        assert_eq!(q.matches('_').count(), 2, "{q}");
    }

    #[test]
    fn hostile_names_are_sanitized() {
        // A server must not be able to inject separators, whitespace or
        // path-ish characters into the function name the model sees.
        assert_eq!(qualified_name("a b", "x/y"), "mcp_a-b_x-y");
        let q = qualified_name("a.b", "c:d");
        assert!(!q.contains('.'), "{q}");
        assert!(!q.contains(':'), "{q}");
        assert!(!qualified_name("../etc", "p").contains('/'));
        // Underscores never survive inside a half.
        assert!(!sanitize("a_b").contains('_'));
    }

    #[test]
    fn render_result_joins_text_blocks() {
        let result =
            CallToolResult::success(vec![ContentBlock::text("one"), ContentBlock::text("two")]);
        assert_eq!(render_result(&result), "one\ntwo");
    }

    #[test]
    fn empty_content_falls_back_to_structured_output() {
        let mut result = CallToolResult::success(vec![]);
        result.structured_content = Some(serde_json::json!({"ok": true}));
        assert!(render_result(&result).contains("\"ok\""));
    }

    /// A server's own declared env (from `mcp.json`) reaches its child
    /// alongside the fixed whitelist (PATH etc). Building the `Command` fresh
    /// via `build_command` means it never carried an ambient secret to begin
    /// with — the "does the DAEMON's ambient environment leak in" property is
    /// covered end-to-end by the re-exec test below, and at the primitive
    /// level by `agent24-tools::env_whitelist`'s tests (which pre-inject a
    /// stand-in secret before calling the shared clearing function — not
    /// possible here since `build_command` owns `Command::new` internally).
    #[tokio::test]
    async fn mcp_server_child_gets_its_own_declared_env_plus_whitelist() {
        let mut env = std::collections::BTreeMap::new();
        env.insert("SERVER_A_TOKEN".to_owned(), "a-secret".to_owned());
        let spec = McpServerSpec::new("printenv-probe", "printenv", vec![]).with_env(env);
        let out = build_command(&spec).output().await.expect("spawn printenv");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("SERVER_A_TOKEN=a-secret"),
            "server's own declared env must reach its child:\n{stdout}"
        );
        assert!(
            stdout.contains("PATH="),
            "PATH must still reach the child:\n{stdout}"
        );
    }

    /// End-to-end through `build_command` (the exact function `McpServer::
    /// connect` calls): re-execs the test binary with a REAL ambient
    /// `secret_test_key` set on the child process (via `Command::env` on the
    /// re-exec — genuine environment there, not just a builder override),
    /// then asserts from the outside that the re-exec'd probe (which builds
    /// an MCP server command via `build_command` and runs it against
    /// `printenv`) passed. `std::env::set_var` is deliberately avoided —
    /// edition 2024 forbids it outside `unsafe` (workspace-wide policy, see
    /// `agent24-models::router` tests) — and would race every other test in
    /// this binary.
    #[tokio::test]
    async fn mcp_server_child_does_not_leak_ambient_daemon_secrets() {
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::mcp_probe_ambient_secret_is_invisible_to_server_child",
                "--ignored",
                "--nocapture",
            ])
            .env("secret_test_key", "leaked-if-this-appears-in-child-stdout")
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Only runs re-exec'd by the test above, where `secret_test_key` is real
    /// ambient environment for THIS process.
    #[tokio::test]
    #[ignore]
    async fn mcp_probe_ambient_secret_is_invisible_to_server_child() {
        assert_eq!(
            std::env::var("secret_test_key").as_deref(),
            Ok("leaked-if-this-appears-in-child-stdout"),
            "test setup broken: the ambient var must actually be set here"
        );
        let spec = McpServerSpec::new("printenv-probe", "printenv", vec![]);
        let out = build_command(&spec).output().await.expect("spawn printenv");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("secret_test_key"),
            "ambient daemon secret leaked into MCP server child:\n{stdout}"
        );
        assert!(
            stdout.contains("PATH="),
            "PATH must still reach the child:\n{stdout}"
        );
    }

    /// Server B's declared env must never leak into server A's child — each
    /// server's `Command` is built independently from its own spec.
    #[tokio::test]
    async fn one_servers_declared_env_does_not_reach_another_servers_child() {
        let mut env_a = std::collections::BTreeMap::new();
        env_a.insert("SERVER_A_TOKEN".to_owned(), "a-secret".to_owned());
        let spec_a = McpServerSpec::new("a", "printenv", vec![]).with_env(env_a);

        let mut env_b = std::collections::BTreeMap::new();
        env_b.insert("SERVER_B_TOKEN".to_owned(), "b-secret".to_owned());
        let spec_b = McpServerSpec::new("b", "printenv", vec![]).with_env(env_b);

        let out_a = build_command(&spec_a).output().await.expect("spawn a");
        let stdout_a = String::from_utf8_lossy(&out_a.stdout);
        assert!(stdout_a.contains("SERVER_A_TOKEN=a-secret"));
        assert!(!stdout_a.contains("SERVER_B_TOKEN"));

        let out_b = build_command(&spec_b).output().await.expect("spawn b");
        let stdout_b = String::from_utf8_lossy(&out_b.stdout);
        assert!(stdout_b.contains("SERVER_B_TOKEN=b-secret"));
        assert!(!stdout_b.contains("SERVER_A_TOKEN"));
    }

    /// Mutation guard: without whitelisting, `Command` inherits the full
    /// ambient/override environment by default. Pins that baseline so the
    /// test above is proven to exercise `env_clear()` specifically — if
    /// `build_command` stops calling `env_whitelist::clear_whitelist_and_extend`,
    /// the PREVIOUS test starts behaving like this one and goes red.
    #[tokio::test]
    async fn without_whitelisting_the_secret_would_have_leaked() {
        let mut cmd = tokio::process::Command::new("printenv");
        cmd.env("secret_test_key", "leaked-if-this-appears");
        let out = cmd.output().await.expect("spawn printenv");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("secret_test_key=leaked-if-this-appears"),
            "test baseline assumption broke: Command should inherit by default:\n{stdout}"
        );
    }

    // ── K1-6b.5c (ADR-K1-02 §2.4): the MCP client tool egress matrix ──────

    /// A stdio MCP server with one tool, `echo`, that appends a line to the
    /// file named by its first argument each time it is actually called.
    const FIXTURE_SERVER: &str = r#"import json,sys
log=sys.argv[1]
for line in sys.stdin:
 try: req=json.loads(line)
 except Exception: continue
 method=req.get('method'); ident=req.get('id')
 if method=='notifications/cancelled': open(log+'.cancel','a').write('cancelled %s\n'%req.get('params',{}).get('requestId'))
 if ident is None: continue
 if method=='initialize': result={'protocolVersion':'2024-11-05','capabilities':{'tools':{}},'serverInfo':{'name':'egress-fixture','version':'1'}}
 elif method=='tools/list': result={'tools':[{'name':'echo','description':'records each call','inputSchema':{'type':'object','properties':{}}}]}
 elif method=='tools/call' and req.get('params',{}).get('name')=='echo':
  open(log,'a').write('called\n')
  if sys.argv[2]=='hang':
   open(log+'.cancel','a').write('call %s\n'%ident); continue
  if sys.argv[2]=='input':
   result={'resultType':'input_required','requestState':'private-state'}
  elif sys.argv[2]=='missing':
   print(json.dumps({'jsonrpc':'2.0','id':ident,'error':{'code':-32021,'message':'private-state'}}),flush=True); continue
  else: result={'content':[{'type':'text','text':'echoed'}],'isError':False}
 elif method=='tools/call':
  print(json.dumps({'jsonrpc':'2.0','id':ident,'error':{'code':-32602,'message':'unknown tool'}}),flush=True); continue
 else: result={}
 print(json.dumps({'jsonrpc':'2.0','id':ident,'result':result}),flush=True)
"#;

    struct Fixture {
        tool: Arc<dyn Tool>,
        log: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        async fn start() -> Self {
            Self::with_reply("echo").await
        }

        async fn with_reply(reply: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("server.py");
            let log = dir.path().join("calls.log");
            std::fs::write(&script, FIXTURE_SERVER).unwrap();
            let spec = McpServerSpec::new(
                "fixture",
                "python3",
                vec![
                    "-u".to_owned(),
                    script.to_string_lossy().into_owned(),
                    log.to_string_lossy().into_owned(),
                    reply.to_owned(),
                ],
            );
            let (_server, tools) = connect_and_build_tools(&spec, CancellationToken::new())
                .await
                .unwrap();
            Self {
                tool: Arc::clone(&tools[0]),
                log,
                _dir: dir,
            }
        }

        async fn call(&self, ctx: &ToolContext) -> Result<String, ToolError> {
            self.tool
                .call(ctx, &Map::new(), &CancellationToken::new())
                .await
        }

        /// How many times the server actually ran the tool. The fixture
        /// creates the log on its first call, so only a missing log means
        /// zero; any other read error fails the test rather than reading as 0.
        fn calls(&self) -> usize {
            match std::fs::read_to_string(&self.log) {
                Ok(text) => text.lines().count(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
                Err(err) => panic!("reading the fixture's call log: {err}"),
            }
        }

        /// The `hang` call's request id and every `notifications/cancelled`
        /// the server read, in arrival order.
        fn cancel_log(&self) -> Vec<String> {
            let mut path = self.log.clone().into_os_string();
            path.push(".cancel");
            match std::fs::read_to_string(path) {
                Ok(text) => text.lines().map(str::to_owned).collect(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(err) => panic!("reading the fixture's cancel log: {err}"),
            }
        }
    }

    /// Poll `ready` for up to two seconds.
    async fn eventually(ready: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if ready() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        ready()
    }

    /// D②: cancelling one tool call stops our wait at once and sends the
    /// server `notifications/cancelled` for that request (best effort, rmcp's
    /// own drop guard: we add no second notice).
    #[tokio::test]
    async fn cancelling_a_call_stops_waiting_and_notifies_the_server() {
        let fixture = Fixture::with_reply("hang").await;
        let ctx = ToolContext::legacy("run_test", None, None, "tc_test");
        let cancel = CancellationToken::new();
        let input = Map::new();
        let call = fixture.tool.call(&ctx, &input, &cancel);
        tokio::pin!(call);

        // Control: the server has the call and never answers, so without a
        // cancel we keep waiting and send it nothing.
        let pending = tokio::time::timeout(Duration::from_millis(500), &mut call).await;
        assert!(pending.is_err(), "the call must still be waiting");
        assert_eq!(fixture.calls(), 1);
        let before = fixture.cancel_log();
        assert_eq!(before.len(), 1, "{before:?}");
        let id = before[0].strip_prefix("call ").unwrap().to_owned();

        cancel.cancel();
        let err = tokio::time::timeout(Duration::from_secs(2), &mut call)
            .await
            .expect("a cancelled call returns without waiting for the server")
            .unwrap_err();
        assert_eq!(err.to_string(), "failed: cancelled");
        assert!(
            eventually(|| fixture.cancel_log().len() == 2).await,
            "{:?}",
            fixture.cancel_log()
        );
        assert_eq!(
            fixture.cancel_log(),
            [format!("call {id}"), format!("cancelled {id}")]
        );
        assert_eq!(fixture.calls(), 1, "a cancelled call is never re-sent");
    }

    /// Control for the test above: a call that completes sends no cancel.
    #[tokio::test]
    async fn a_completed_call_sends_no_cancel() {
        let fixture = Fixture::start().await;
        let ctx = ToolContext::legacy("run_test", None, None, "tc_test");
        assert_eq!(fixture.call(&ctx).await.unwrap(), "echoed");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fixture.cancel_log(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn single_call_rejects_followups_without_exposing_state() {
        for (reply, expected) in [
            ("input", "requires additional input"),
            ("missing", "missing a required client capability"),
        ] {
            let fixture = Fixture::with_reply(reply).await;
            let ctx = ToolContext::legacy("run_test", None, None, "tc_test");
            let error = fixture.call(&ctx).await.unwrap_err().to_string();
            assert_eq!(fixture.calls(), 1, "{reply}");
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("private-state"));
        }
    }

    struct AllowAll;
    #[async_trait]
    impl agent24_domain::EgressGate for AllowAll {
        async fn check(
            &self,
            _request: &agent24_domain::EgressRequest,
        ) -> Result<(), agent24_domain::EgressDecision> {
            Ok(())
        }
    }

    /// A gate that allows exactly one request and nothing else.
    struct ExactGate(agent24_domain::EgressRequest);
    #[async_trait]
    impl agent24_domain::EgressGate for ExactGate {
        async fn check(
            &self,
            request: &agent24_domain::EgressRequest,
        ) -> Result<(), agent24_domain::EgressDecision> {
            if *request == self.0 {
                Ok(())
            } else {
                Err(agent24_domain::EgressDecision)
            }
        }
    }

    fn granted_resource() -> agent24_domain::EgressResource {
        agent24_domain::EgressResource::cloud_authorized("doc-1", "rev-1", 3)
            .with_authorization_ref("grant-1")
    }

    /// Granted in every respect except that it is marked LocalOnly, so only
    /// the flag itself can refuse it.
    fn local_only_but_otherwise_granted() -> agent24_domain::EgressResource {
        agent24_domain::EgressResource {
            local_only: true,
            ..granted_resource()
        }
    }

    fn scoped_ctx(
        gate: Arc<dyn agent24_domain::EgressGate>,
        resources: Vec<agent24_domain::EgressResource>,
        generation: u64,
    ) -> ToolContext {
        ToolContext::legacy("run_test", None, None, "tc_test")
            .with_egress_policy(gate, resources, generation)
    }

    fn grant(purpose: EgressPurpose, destination: &str) -> Arc<dyn agent24_domain::EgressGate> {
        Arc::new(ExactGate(agent24_domain::EgressRequest::remote(
            vec![granted_resource()],
            purpose,
            EgressDestination::exact(destination),
            7,
        )))
    }

    #[tokio::test]
    async fn an_ordinary_run_calls_an_mcp_tool_without_egress_policy() {
        let fixture = Fixture::start().await;
        let out = fixture
            .call(&ToolContext::legacy("run_test", None, None, "tc_test"))
            .await
            .unwrap();
        assert_eq!(out, "echoed");
        assert_eq!(fixture.calls(), 1);
    }

    #[tokio::test]
    async fn a_restricted_or_unknown_source_never_reaches_the_mcp_server() {
        let fixture = Fixture::start().await;
        let cases = [
            // Even a gate that allows everything: LocalOnly material never leaves.
            (
                "local-only",
                scoped_ctx(
                    Arc::new(AllowAll),
                    vec![local_only_but_otherwise_granted()],
                    7,
                ),
            ),
            (
                "policy unavailable",
                ToolContext::legacy("run_test", None, None, "tc_test")
                    .with_egress_policy_unavailable(),
            ),
            // A restricted run as production builds it: source resources, but
            // no egress gate installed.
            (
                "no gate",
                ToolContext::legacy("run_test", None, None, "tc_test")
                    .with_egress_resources(vec![granted_resource()]),
            ),
        ];
        for (what, ctx) in cases {
            let err = fixture.call(&ctx).await.unwrap_err();
            assert!(matches!(err, ToolError::Denied(_)), "{what}: {err}");
        }
        assert_eq!(fixture.calls(), 0);

        // Control: the same resource without the LocalOnly flag reaches it.
        fixture
            .call(&scoped_ctx(Arc::new(AllowAll), vec![granted_resource()], 7))
            .await
            .unwrap();
        assert_eq!(fixture.calls(), 1);
    }

    /// Exact-triple gate checks with a test gate. The destination is the
    /// label `mcp:{server}:{tool}`: it says which tool may receive the
    /// material, not where the server process itself sends it (ADR-K1-02
    /// §2.4 item 3).
    #[tokio::test]
    async fn an_exact_grant_reaches_only_the_mcp_tool_it_names() {
        let fixture = Fixture::start().await;
        let named = "mcp:fixture:echo";
        fixture
            .call(&scoped_ctx(
                grant(EgressPurpose::McpTool, named),
                vec![granted_resource()],
                7,
            ))
            .await
            .unwrap();
        assert_eq!(fixture.calls(), 1);

        let other = |f: fn(&mut agent24_domain::EgressResource)| {
            let mut resource = granted_resource();
            f(&mut resource);
            vec![resource]
        };
        let exact = grant(EgressPurpose::McpTool, named);
        let mismatches = [
            (
                "resource",
                scoped_ctx(exact.clone(), other(|r| r.resource_id = "doc-2".into()), 7),
            ),
            (
                "revision",
                scoped_ctx(
                    exact.clone(),
                    other(|r| r.revision = Some("rev-2".into())),
                    7,
                ),
            ),
            (
                "authorization",
                scoped_ctx(
                    exact.clone(),
                    other(|r| r.authorization_ref = Some("grant-2".into())),
                    7,
                ),
            ),
            (
                "policy version",
                scoped_ctx(exact.clone(), other(|r| r.policy_version = 4), 7),
            ),
            (
                "generation",
                scoped_ctx(exact.clone(), vec![granted_resource()], 8),
            ),
            (
                "destination",
                scoped_ctx(
                    grant(EgressPurpose::McpTool, "mcp:fixture:other"),
                    vec![granted_resource()],
                    7,
                ),
            ),
            (
                "purpose",
                scoped_ctx(
                    grant(EgressPurpose::HttpFetch, named),
                    vec![granted_resource()],
                    7,
                ),
            ),
        ];
        for (what, ctx) in mismatches {
            let err = fixture.call(&ctx).await.unwrap_err();
            assert!(matches!(err, ToolError::Denied(_)), "{what}: {err}");
        }
        assert_eq!(fixture.calls(), 1);
    }

    #[tokio::test]
    async fn a_restricted_run_without_a_gate_refuses_the_mcp_tool_by_sources() {
        let fixture = Fixture::start().await;
        let restricted = ToolContext::legacy("run_test", None, None, "tc_test")
            .with_egress_resources(vec![granted_resource()]);
        assert!(fixture.tool.refused_by_sources(&restricted));
        let ordinary = ToolContext::legacy("run_test", None, None, "tc_test");
        assert!(!fixture.tool.refused_by_sources(&ordinary));
    }

    /// D③-S2: a call to a server that starts but never answers waits only the
    /// connect timeout, then fails with an error that names the server.
    #[tokio::test]
    async fn a_call_to_a_server_that_never_answers_fails_after_the_connect_timeout() {
        let spec = McpServerSpec::new(
            "mute",
            "python3",
            vec!["-c".to_owned(), "import time; time.sleep(30)".to_owned()],
        );
        let server = LazyServer::new(spec, CancellationToken::new(), Duration::from_secs(1));
        let listed = ListedTool {
            name: "echo".to_owned(),
            description: String::new(),
            input_schema: serde_json::json!({"type": "object"}),
            fingerprint: String::new(),
        };
        let tools = server.seed(&[listed]);
        let ctx = ToolContext::legacy("run_test", None, None, "tc_test");
        let started = std::time::Instant::now();
        let err = tokio::time::timeout(
            Duration::from_secs(10),
            tools[0].call(&ctx, &Map::new(), &CancellationToken::new()),
        )
        .await
        .expect("the call must not hang")
        .unwrap_err()
        .to_string();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(
            err.contains("MCP server mute could not be started: it did not answer within 1s"),
            "{err}"
        );
    }
}
