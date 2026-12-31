//! Mounting external MCP servers into the daemon (M-E / E1b).
//!
//! Config lives at `~/.agent24/mcp.json` and deliberately uses the SAME shape
//! the rest of the MCP ecosystem uses (Claude Desktop, Cursor, …):
//!
//! ```json
//! { "mcpServers": { "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"] } } }
//! ```
//!
//! Sharing the shape means an existing config can be copied over unchanged
//! instead of being re-authored in a bespoke format.
//!
//! D③-S2: the daemon never waits for an MCP server. A server whose last
//! `tools/list` is cached (and whose `mcp.json` entry has not changed since)
//! has its tools registered from the cache at startup and is started on the
//! first call of one of them. A server with nothing usable cached is shown as
//! `starting` and connected in the background once the daemon state exists.
//!
//! Two safety properties this module must preserve:
//! - a broken or hostile server must never stop the daemon from starting, so
//!   every connection is bounded by a timeout and failures are logged and
//!   recorded rather than propagated;
//! - the server handles must be kept alive for the daemon's lifetime —
//!   dropping the last handle kills its child process.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent24_components::ComponentState;
use agent24_mcp::{
    ConnectFailure, ConnectObserver, LazyServer, ListedTool, McpError, McpServer, McpServerSpec,
};
use agent24_store::Store;
use agent24_tools::Tool;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::component_manifest::capability_id_ok;

/// Per-server connect budget, for each start.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);

/// How often a mounted server is asked whether its child is still there.
const LIVENESS_POLL: Duration = Duration::from_millis(200);

#[derive(Debug, Deserialize, Default)]
pub struct McpConfig {
    /// File order, not `BTreeMap` order. A normalized-id collision gives the
    /// capability id to the server written first in `mcp.json`. The later
    /// server still connects.
    #[serde(
        rename = "mcpServers",
        default,
        deserialize_with = "servers_in_file_order"
    )]
    pub servers: Vec<(String, ServerEntry)>,
}

#[derive(Debug, Deserialize)]
pub struct ServerEntry {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Set false to keep an entry in the file without mounting it.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Which input field names *where a call sends things* (H4), per tool —
    /// `{"post_message": "channel"}`. A tool listed here becomes eligible for a
    /// target-scoped standing grant; one that is not stays "ask every time".
    ///
    /// Declared by the user rather than guessed from the schema. Guessing binds
    /// a lasting authorisation to whichever field a heuristic liked, and the
    /// cost of getting that wrong is a permission nobody meant to give. Tool
    /// names here are the server's own (unqualified) names.
    #[serde(default, rename = "targetArgs")]
    pub target_args: BTreeMap<String, String>,
    /// FU-103/J-6: this server's own environment variables (Claude Desktop's
    /// `env` shape: `{"command","args","env":{...}}`). The server's child
    /// process no longer inherits the daemon's ambient environment at all —
    /// a credential it genuinely needs (its own API token, say) must be
    /// given here, explicitly, by the user, and reaches ONLY this server's
    /// child process, never any other server's or `shell_exec`'s.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

pub fn config_path() -> Option<PathBuf> {
    agent24_protocol::state_file::state_dir().map(|d| d.join("mcp.json"))
}

/// `mcpServers` in the order the keys appear in the file.
///
/// `serde_json::Map` is a `BTreeMap` in this workspace (`preserve_order` is
/// off, and `indexmap` is not a dependency). A custom visitor still sees the
/// parser's order, so the first key written keeps a normalized capability id.
fn servers_in_file_order<'de, D>(deserializer: D) -> Result<Vec<(String, ServerEntry)>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct FileOrder;
    impl<'de> serde::de::Visitor<'de> for FileOrder {
        type Value = Vec<(String, ServerEntry)>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("an object of MCP servers in file order")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut servers = Vec::with_capacity(map.size_hint().unwrap_or(0));
            while let Some(entry) = map.next_entry()? {
                servers.push(entry);
            }
            Ok(servers)
        }
    }
    deserializer.deserialize_map(FileOrder)
}

/// Parse a config. A malformed file is an error the caller reports and skips —
/// never a reason to fail startup.
pub fn parse_config(raw: &str) -> Result<McpConfig, String> {
    serde_json::from_str(raw).map_err(|e| e.to_string())
}

/// Read the config file; absent means "no MCP servers", not an error.
pub fn load_config(path: &Path) -> Result<McpConfig, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => parse_config(&raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(McpConfig::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

impl McpConfig {
    /// Enabled entries as connection specs, in a stable order.
    /// Production mounting uses [`Self::targets`] so a disabled server still
    /// gets a component row. This view remains for the parser tests.
    #[cfg(test)]
    pub fn specs(&self) -> Vec<McpServerSpec> {
        self.targets()
            .into_iter()
            .filter(|t| t.enabled)
            .map(|t| t.spec)
            .collect()
    }

    /// Every configured server, including ones the user switched off.
    /// Order is the key order of `mcp.json`.
    pub fn targets(&self) -> Vec<McpTarget> {
        self.servers
            .iter()
            .map(|(name, e)| McpTarget {
                spec: McpServerSpec::new(name.clone(), e.command.clone(), e.args.clone())
                    .with_target_args(e.target_args.clone())
                    .with_env(e.env.clone()),
                enabled: e.enabled,
            })
            .collect()
    }
}

/// One configured MCP server, whether or not it should be connected.
pub struct McpTarget {
    pub spec: McpServerSpec,
    pub enabled: bool,
}

/// What `/components` needs for one MCP server. The live handle, when there is
/// one, stays in [`McpRoster`] so dropping the snapshot does not kill the child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpRecord {
    /// Server name as written in `mcp.json`.
    pub server: String,
    /// Component id. `mcp-<server>` when that id is free. `mcp-bad-<hash>` when
    /// the name is not a legal capability id, or a later server would reuse one.
    pub id: String,
    pub state: ComponentState,
    pub reason: Option<String>,
    /// Set when this server owns a legal capability id. Absent means `/components`
    /// writes no `provides` for it. Tools are still registered either way.
    pub capability_id: Option<String>,
    /// Qualified tool names from `tools/list`. Empty when the list never arrived.
    pub tools: Vec<String>,
    /// MCP `protocolVersion`, recorded and not compared (D3 does not apply).
    pub protocol_version: Option<String>,
}

impl McpRecord {
    /// Capability ids written into `/components` `provides`. Empty when this
    /// server has no legal id of its own.
    pub(crate) fn provide_ids(&self) -> Vec<String> {
        self.capability_id.iter().cloned().collect()
    }
}

struct McpSlot {
    record: McpRecord,
    /// The server, when it is enabled. The roster is what keeps it (and so
    /// its child process) alive between calls.
    server: Option<Arc<LazyServer>>,
    /// Nothing usable was cached: connect it in the background.
    uncached: bool,
}

/// Admits a tool to the running daemon's registry.
type Registrar = Box<dyn Fn(Arc<dyn Tool>) -> Result<(), String> + Send + Sync>;

/// Configured MCP servers and the D5 state C7 keeps for them.
///
/// Status is updated in place when a server starts, fails, exits, or this
/// daemon asks it to stop.
#[derive(Default)]
pub struct McpRoster {
    slots: Mutex<Vec<McpSlot>>,
    /// Where tools that a `tools/list` added at runtime are registered.
    registrar: std::sync::OnceLock<Registrar>,
}

impl McpRoster {
    #[cfg(test)]
    pub(crate) fn from_records(records: Vec<McpRecord>) -> Self {
        Self {
            slots: Mutex::new(
                records
                    .into_iter()
                    .map(|record| McpSlot {
                        record,
                        server: None,
                        uncached: false,
                    })
                    .collect(),
            ),
            registrar: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn records(&self) -> Vec<McpRecord> {
        self.lock().iter().map(|s| s.record.clone()).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<McpSlot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A child that was `starting` or `ready` ended.
    ///
    /// D5: a start that dies, or a crash we did not ask for, is `failed`. Our
    /// own stop (daemon shutdown, the server's cancel token) is `stopped`.
    /// MCP has no `stopping`. Anything already terminal is left alone.
    pub(crate) fn note_liveness(&self, id: &str, stopped_by_us: bool) {
        self.update(id, |record| {
            if !matches!(
                record.state,
                ComponentState::Starting | ComponentState::Ready
            ) {
                return;
            }
            if stopped_by_us {
                record.state = ComponentState::Stopped;
                record.reason = Some("stopped".to_owned());
            } else {
                record.state = ComponentState::Failed;
                record.reason = Some("process_exited".to_owned());
            }
        });
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut McpRecord)) {
        let mut slots = self.lock();
        if let Some(slot) = slots.iter_mut().find(|s| s.record.id == id) {
            f(&mut slot.record);
        }
    }

    fn push(&self, record: McpRecord, server: Option<Arc<LazyServer>>, uncached: bool) {
        self.lock().push(McpSlot {
            record,
            server,
            uncached,
        });
    }

    /// Install where runtime-added tools go, then connect every server that
    /// had nothing usable cached, each in its own task. Returns at once.
    pub(crate) fn start_uncached(&self, registrar: Registrar) {
        let _ = self.registrar.set(registrar);
        let uncached: Vec<Arc<LazyServer>> = self
            .lock()
            .iter()
            .filter(|s| s.uncached)
            .filter_map(|s| s.server.clone())
            .collect();
        for server in uncached {
            tokio::spawn(async move {
                if let Err(failure) = server.ensure_connected().await {
                    tracing::warn!("MCP server {} did not start: {failure}", server.name());
                }
            });
        }
    }

    /// D③-S3: ask the server behind component `id` to list its tools again.
    /// Returns at once; the row shows `starting` and then `ready` or `failed`.
    pub(crate) fn discover(&self, id: &str) -> DiscoverOutcome {
        let server = {
            let slots = self.lock();
            match slots.iter().find(|s| s.record.id == id) {
                None => return DiscoverOutcome::NotFound,
                Some(slot) => match &slot.server {
                    None => return DiscoverOutcome::Disabled,
                    Some(server) => Arc::clone(server),
                },
            }
        };
        if server.discover() {
            DiscoverOutcome::Started
        } else {
            DiscoverOutcome::AlreadyRunning
        }
    }

    fn register(&self, tool: Arc<dyn Tool>) {
        let name = tool.info().name;
        match self.registrar.get() {
            Some(registrar) => {
                if let Err(err) = registrar(tool) {
                    tracing::error!("MCP tool {name} was NOT registered: {err}");
                }
            }
            None => tracing::warn!("MCP tool {name} listed before the registry was ready"),
        }
    }
}

/// What [`McpRoster::discover`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscoverOutcome {
    /// A discovery was started.
    Started,
    /// A start or discovery of this server was already under way.
    AlreadyRunning,
    /// The server is configured with `enabled: false`.
    Disabled,
    /// No MCP server has this component id.
    NotFound,
}

/// The cached `tools/list` per server name: `(server identity, tools)`.
pub type Catalog = BTreeMap<String, (String, Vec<ListedTool>)>;

/// Read the catalog. A row that does not parse is left out (its server is
/// then connected as if nothing were cached); a read failure means no cache.
/// Rows of servers no longer in `targets` (removed from `mcp.json`) are
/// deleted; a disabled server keeps its row.
pub async fn load_catalog(store: &Store, targets: &[McpTarget]) -> Catalog {
    let rows = match store.list_mcp_tool_catalog().await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::error!("could not read the MCP tool catalog ({err}); connecting every server");
            return Catalog::new();
        }
    };
    let configured: BTreeSet<&str> = targets.iter().map(|t| t.spec.name.as_str()).collect();
    let mut kept = Vec::new();
    for row in rows {
        if configured.contains(row.server.as_str()) {
            kept.push(row);
        } else if let Err(err) = store.delete_mcp_tool_catalog(&row.server).await {
            tracing::warn!(
                "could not drop the cached tool list of removed MCP server {}: {err}",
                row.server
            );
        }
    }
    kept.into_iter()
        .filter_map(
            |row| match serde_json::from_str::<Vec<ListedTool>>(&row.tools) {
                Ok(tools) => Some((row.server, (row.server_identity, tools))),
                Err(err) => {
                    tracing::warn!(
                        "ignoring the cached tool list of MCP server {}: {err}",
                        row.server
                    );
                    None
                }
            },
        )
        .collect()
}

/// Capability id for one MCP server (ADR-038 D9): `mcp-<server>`, normalized
/// onto the capability-id alphabet. `None` when the result is not a legal id
/// (empty, or longer than 32). Those servers still connect; they are not given
/// a provides entry.
pub(crate) fn mcp_capability_id(server: &str) -> Option<String> {
    let mut body = String::new();
    for c in server.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
            body.push(c);
        } else {
            body.push('-');
        }
    }
    let body = body.trim_matches('-');
    if body.is_empty() || body.len() > 28 {
        return None;
    }
    let id = format!("mcp-{body}");
    capability_id_ok(&id).then_some(id)
}

pub(crate) fn fallback_component_id(server: &str) -> String {
    let mut hash: u32 = 2_166_136_261;
    for b in server.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16_777_619);
    }
    format!("mcp-bad-{hash:08x}")
}

/// An id of the `mcp-bad-<hash>` shape that is not already in `seen`.
/// `salt` is the server name, or a component id that collided with one.
pub(crate) fn claim_fallback_id(salt: &str, seen: &mut BTreeSet<String>) -> String {
    let mut n = 0u32;
    loop {
        let flavored = if n == 0 {
            salt.to_owned()
        } else {
            format!("{salt}#{n}")
        };
        let id = fallback_component_id(&flavored);
        n += 1;
        if seen.insert(id.clone()) {
            return id;
        }
    }
}

/// `(component id, capability id, duplicate)`.
///
/// A legal id that nobody has taken yet is both the component id and the
/// capability id. Anything else connects under `mcp-bad-<hash>` and provides
/// nothing. `duplicate` is the later server of a normalized-id pair.
fn assign_component_id(name: &str, seen: &mut BTreeSet<String>) -> (String, Option<String>, bool) {
    let legal = mcp_capability_id(name);
    let duplicate = match &legal {
        Some(id) => !seen.insert(id.clone()),
        None => false,
    };
    if !duplicate && let Some(id) = legal {
        return (id.clone(), Some(id), false);
    }
    (claim_fallback_id(name, seen), None, duplicate)
}

/// `None` means the connect ended because the daemon cancelled it, so the row
/// is `stopped` rather than a start failure. `Cancelled` is always that case.
/// A spawn, handshake, or `tools/list` error is too, once the token has fired.
fn connect_fail_reason(err: &McpError, shutdown: bool) -> Option<&'static str> {
    match err {
        McpError::Cancelled => None,
        McpError::Spawn(_, _) => {
            if shutdown {
                None
            } else {
                Some("spawn_failed")
            }
        }
        McpError::Handshake(_, _) | McpError::Call(_) => {
            if shutdown {
                None
            } else {
                Some("handshake_failed")
            }
        }
    }
}

/// What [`mount`] returns: the servers (keep them alive), the tools to
/// register now, and the roster.
pub type Mounted = (Vec<Arc<LazyServer>>, Vec<Arc<dyn Tool>>, Arc<McpRoster>);

/// Keeps one server's roster row, catalog row and registry entries in step
/// with its starts.
struct RosterObserver {
    id: String,
    duplicate: bool,
    roster: std::sync::Weak<McpRoster>,
    store: Option<Store>,
    cancel: CancellationToken,
}

#[async_trait::async_trait]
impl ConnectObserver for RosterObserver {
    fn starting(&self) {
        let Some(roster) = self.roster.upgrade() else {
            return;
        };
        roster.update(&self.id, |record| {
            record.state = ComponentState::Starting;
            record.reason = None;
        });
    }

    async fn connected(
        &self,
        server: &Arc<McpServer>,
        listed: &[ListedTool],
        added: Vec<Arc<dyn Tool>>,
        new_process: bool,
    ) {
        let Some(roster) = self.roster.upgrade() else {
            return;
        };
        for tool in added {
            roster.register(tool);
        }
        let mut tools: Vec<String> = listed
            .iter()
            .map(|t| agent24_mcp::qualified_name(server.name(), &t.name))
            .collect();
        tools.sort();
        tracing::info!(
            "MCP server {} started with {} tool(s)",
            server.name(),
            tools.len()
        );
        let protocol_version = server.protocol_version();
        let duplicate = self.duplicate;
        roster.update(&self.id, |record| {
            record.state = ComponentState::Ready;
            record.reason = duplicate.then(|| "duplicate_capability_id".to_owned());
            record.tools = tools;
            record.protocol_version = protocol_version;
        });
        if let Some(store) = &self.store {
            let written = match serde_json::to_string(listed) {
                Ok(json) => store
                    .put_mcp_tool_catalog(
                        server.name(),
                        server.identity(),
                        &json,
                        &agent24_core::util::now_iso8601(),
                    )
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            if let Err(err) = written {
                tracing::error!(
                    "could not cache the tool list of MCP server {}: {err}",
                    server.name()
                );
            }
        }
        if new_process {
            watch_liveness(
                self.id.clone(),
                Arc::clone(server),
                roster,
                self.cancel.clone(),
            );
        }
    }

    fn failed(&self, failure: &ConnectFailure) {
        let Some(roster) = self.roster.upgrade() else {
            return;
        };
        let reason = match failure {
            ConnectFailure::Cancelled => None,
            ConnectFailure::Timeout(_) => Some("start_timeout"),
            ConnectFailure::Error(err) => connect_fail_reason(err, self.cancel.is_cancelled()),
        };
        roster.update(&self.id, |record| match reason {
            Some(reason) => {
                record.state = ComponentState::Failed;
                record.reason = Some(reason.to_owned());
            }
            None => {
                record.state = ComponentState::Stopped;
                record.reason = Some("stopped".to_owned());
            }
        });
    }
}

/// Register every configured server without starting any of them.
///
/// A server whose catalog row matches its current configuration contributes
/// its cached tools at once and stays `installed` until a call starts it. Any
/// other enabled server is `starting` with no tools until
/// [`McpRoster::start_uncached`] connects it. Never blocks and never fails.
pub fn mount(
    targets: &[McpTarget],
    catalog: &Catalog,
    store: Option<Store>,
    cancel: &CancellationToken,
) -> Mounted {
    let roster = Arc::new(McpRoster::default());
    let mut servers = Vec::new();
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    let mut seen_tools: BTreeSet<String> = BTreeSet::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    for target in targets {
        let spec = &target.spec;
        let (id, capability_id, duplicate) = assign_component_id(&spec.name, &mut seen_ids);
        if !target.enabled {
            // A disabled duplicate still records why it has no provides. It does
            // not spawn: `enabled: false` means the user left it out.
            let reason = if duplicate {
                "duplicate_capability_id"
            } else {
                "disabled"
            };
            roster.push(
                outcome_record(spec, id, capability_id, ComponentState::Stopped, reason),
                None,
                false,
            );
            continue;
        }
        if duplicate {
            tracing::info!(
                "MCP server {} shares a capability id with an earlier server; mounting \
                 without provides",
                spec.name
            );
        } else if capability_id.is_none() {
            tracing::info!(
                "MCP server {} has no legal capability id; mounting without provides",
                spec.name
            );
        }
        // A child token so this server's own teardown does not cancel the daemon.
        let server_cancel = cancel.child_token();
        let server = LazyServer::new(spec.clone(), server_cancel.clone(), CONNECT_TIMEOUT);
        server.set_observer(Arc::new(RosterObserver {
            id: id.clone(),
            duplicate,
            roster: Arc::downgrade(&roster),
            store: store.clone(),
            cancel: server_cancel,
        }));
        let cached = catalog
            .get(&spec.name)
            .filter(|(identity, _)| identity == server.identity())
            .map(|(_, listed)| listed);
        let (state, reason, qualified) = match cached {
            Some(listed) => {
                // Belt-and-braces after the separator fix: distinct raw names can
                // still sanitize to the same string (e.g. `a.b` and `a-b`), and
                // ToolRegistry::with() is a plain insert that would silently
                // shadow. Refuse the duplicate loudly instead.
                let mut qualified = Vec::new();
                for tool in server.seed(listed) {
                    let name = tool.info().name;
                    if !seen_tools.insert(name.clone()) {
                        tracing::error!(
                            "MCP tool {name} from server {} collides with an already \
                             registered tool and was NOT registered — rename the server",
                            spec.name
                        );
                        continue;
                    }
                    qualified.push(name);
                    tools.push(tool);
                }
                qualified.sort();
                let reason = duplicate.then(|| "duplicate_capability_id".to_owned());
                (ComponentState::Installed, reason, qualified)
            }
            None => (ComponentState::Starting, None, Vec::new()),
        };
        let record = McpRecord {
            server: spec.name.clone(),
            id,
            state,
            reason,
            capability_id,
            tools: qualified,
            protocol_version: None,
        };
        roster.push(record, Some(Arc::clone(&server)), cached.is_none());
        servers.push(server);
    }
    (servers, tools, roster)
}

fn outcome_record(
    spec: &McpServerSpec,
    id: String,
    capability_id: Option<String>,
    state: ComponentState,
    reason: &str,
) -> McpRecord {
    McpRecord {
        server: spec.name.clone(),
        id,
        state,
        reason: Some(reason.to_owned()),
        capability_id,
        tools: Vec::new(),
        protocol_version: None,
    }
}

/// `stopped` when we cancelled the server, `failed` when the child died on its own.
fn watch_liveness(
    id: String,
    server: Arc<McpServer>,
    roster: Arc<McpRoster>,
    cancel: CancellationToken,
) {
    let roster = Arc::downgrade(&roster);
    tokio::spawn(async move {
        loop {
            let Some(roster) = roster.upgrade() else {
                return;
            };
            if cancel.is_cancelled() {
                roster.note_liveness(&id, true);
                return;
            }
            if server.transport_closed() {
                roster.note_liveness(&id, false);
                return;
            }
            drop(roster);
            tokio::time::sleep(LIVENESS_POLL).await;
        }
    });
}

/// Test-only: [`mount`] with nothing cached, then start every enabled server
/// in turn and wait for it. Returns the servers that started, every tool
/// they listed, and the roster.
#[cfg(test)]
pub(crate) async fn mount_now(targets: &[McpTarget], cancel: &CancellationToken) -> Mounted {
    let (servers, mut tools, roster) = mount(targets, &Catalog::new(), None, cancel);
    let added: Arc<Mutex<Vec<Arc<dyn Tool>>>> = Arc::default();
    let sink = Arc::clone(&added);
    let _ = roster.registrar.set(Box::new(move |tool| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(tool);
        Ok(())
    }));
    let mut up = Vec::new();
    for server in servers {
        if server.ensure_connected().await.is_ok() {
            up.push(server);
        }
    }
    tools.extend(
        added
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..),
    );
    (up, tools, roster)
}

#[cfg(test)]
mod tests {

    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn record(id: &str, state: ComponentState, reason: Option<&str>) -> McpRecord {
        McpRecord {
            server: id.to_owned(),
            id: id.to_owned(),
            state,
            reason: reason.map(str::to_owned),
            capability_id: None,
            tools: Vec::new(),
            protocol_version: None,
        }
    }

    /// `note_liveness` only moves `starting` and `ready`. A terminal row keeps the
    /// state and reason it already has: a late "the child ended" must not turn a
    /// `disabled` stop or a `start_timeout` failure into something else.
    #[test]
    fn note_liveness_leaves_terminal_rows_alone() {
        let roster = McpRoster::from_records(vec![
            record("a-disabled", ComponentState::Stopped, Some("disabled")),
            record("b-timeout", ComponentState::Failed, Some("start_timeout")),
            record("c-ready", ComponentState::Ready, None),
            record("d-starting", ComponentState::Starting, None),
        ]);
        for id in ["a-disabled", "b-timeout", "c-ready", "d-starting"] {
            roster.note_liveness(id, false);
            roster.note_liveness(id, true);
        }
        let by_id = |id: &str| roster.records().into_iter().find(|r| r.id == id).unwrap();
        let a = by_id("a-disabled");
        assert_eq!(
            (a.state, a.reason.as_deref()),
            (ComponentState::Stopped, Some("disabled"))
        );
        let b = by_id("b-timeout");
        assert_eq!(
            (b.state, b.reason.as_deref()),
            (ComponentState::Failed, Some("start_timeout"))
        );
        // Positive control: a live row does move (to failed first; the second,
        // stopped_by_us call then finds it terminal and leaves it failed).
        let c = by_id("c-ready");
        assert_eq!(
            (c.state, c.reason.as_deref()),
            (ComponentState::Failed, Some("process_exited"))
        );
        let d = by_id("d-starting");
        assert_eq!(
            (d.state, d.reason.as_deref()),
            (ComponentState::Failed, Some("process_exited"))
        );
    }

    #[test]
    fn parses_the_ecosystem_standard_shape() {
        // Same key layout as Claude Desktop / Cursor, so a config can be copied.
        let cfg = parse_config(
            r#"{"mcpServers":{"files":{"command":"npx","args":["-y","pkg","/tmp"]}}}"#,
        )
        .unwrap();
        let specs = cfg.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "files");
        assert_eq!(specs[0].command, "npx");
        assert_eq!(specs[0].args, vec!["-y", "pkg", "/tmp"]);
    }

    #[test]
    fn args_are_optional_and_entries_default_to_enabled() {
        let cfg = parse_config(r#"{"mcpServers":{"a":{"command":"x"}}}"#).unwrap();
        assert_eq!(cfg.specs().len(), 1);
        assert!(cfg.specs()[0].args.is_empty());
    }

    #[test]
    fn disabled_entries_stay_in_the_file_but_are_not_mounted() {
        let cfg = parse_config(
            r#"{"mcpServers":{"on":{"command":"a"},"off":{"command":"b","enabled":false}}}"#,
        )
        .unwrap();
        let specs = cfg.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["on"]);
    }

    #[test]
    fn empty_or_absent_config_yields_no_servers() {
        assert!(parse_config("{}").unwrap().specs().is_empty());
        assert!(
            parse_config(r#"{"mcpServers":{}}"#)
                .unwrap()
                .specs()
                .is_empty()
        );
        // A missing file is "no servers", not a startup failure.
        let missing = Path::new("/definitely/not/here/mcp.json");
        assert!(load_config(missing).unwrap().specs().is_empty());
    }

    #[test]
    fn malformed_config_is_an_error_not_a_panic() {
        assert!(parse_config("{ not json").is_err());
        assert!(parse_config(r#"{"mcpServers":{"a":{}}}"#).is_err()); // command required
    }

    #[tokio::test]
    async fn a_server_that_cannot_start_is_skipped_not_fatal() {
        // The daemon must still come up when a configured server is broken.
        let targets = vec![McpTarget {
            spec: McpServerSpec::new("broken", "/definitely/not/a/real/binary", vec![]),
            enabled: true,
        }];
        let (servers, tools, roster) = mount_now(&targets, &CancellationToken::new()).await;
        assert!(servers.is_empty());
        assert!(tools.is_empty());
        let record = &roster.records()[0];
        assert_eq!(record.state, ComponentState::Failed);
        assert_eq!(record.reason.as_deref(), Some("spawn_failed"));
        assert_eq!(record.id, "mcp-broken");
        assert!(record.capability_id.is_some());
        assert!(record.tools.is_empty());
    }

    /// H4: a tool is eligible for a target-scoped standing grant only if the
    /// USER named its target argument. Absent means "ask every time", which is
    /// the right default for a schema we cannot interpret.
    #[test]
    fn target_args_are_read_per_tool_and_default_to_none() {
        let cfg = parse_config(
            r#"{"mcpServers":{"slack":{"command":"x","targetArgs":{"post_message":"channel"}}}}"#,
        )
        .unwrap();
        let spec = &cfg.specs()[0];
        assert_eq!(
            spec.target_args.get("post_message").map(String::as_str),
            Some("channel")
        );
        assert_eq!(spec.target_args.get("list_channels"), None);
    }

    /// An entry with no targetArgs at all parses fine and grants nothing.
    #[test]
    fn a_server_without_target_args_is_never_grant_eligible() {
        let cfg = parse_config(r#"{"mcpServers":{"fs":{"command":"x"}}}"#).unwrap();
        assert!(cfg.specs()[0].target_args.is_empty());
    }

    /// FU-103/J-6: `mcp.json`'s Claude-Desktop-standard `env` block is parsed
    /// and reaches that server's own spec — it used to be silently dropped
    /// (no `env` field on `ServerEntry` at all), which meant a server that
    /// legitimately needed a token had no way to get one now that the daemon
    /// stopped handing child processes its own ambient environment.
    #[test]
    fn a_servers_env_block_is_parsed_onto_its_own_spec() {
        let cfg = parse_config(
            r#"{"mcpServers":{"slack":{"command":"x","env":{"SLACK_TOKEN":"xoxb-123"}}}}"#,
        )
        .unwrap();
        let spec = &cfg.specs()[0];
        assert_eq!(
            spec.env.get("SLACK_TOKEN").map(String::as_str),
            Some("xoxb-123")
        );
    }

    /// Server A's `env` block must never bleed into server B's spec — each
    /// server's env is scoped to its own entry in the config.
    #[test]
    fn each_servers_env_block_stays_scoped_to_that_server() {
        let cfg = parse_config(
            r#"{"mcpServers":{
                "a":{"command":"x","env":{"A_TOKEN":"a-secret"}},
                "b":{"command":"y","env":{"B_TOKEN":"b-secret"}}
            }}"#,
        )
        .unwrap();
        let specs = cfg.specs();
        let a = specs.iter().find(|s| s.name == "a").unwrap();
        let b = specs.iter().find(|s| s.name == "b").unwrap();
        assert_eq!(a.env.get("A_TOKEN").map(String::as_str), Some("a-secret"));
        assert!(!a.env.contains_key("B_TOKEN"));
        assert_eq!(b.env.get("B_TOKEN").map(String::as_str), Some("b-secret"));
        assert!(!b.env.contains_key("A_TOKEN"));
    }

    /// An entry with no `env` block at all parses fine and grants nothing
    /// beyond the fixed child-process whitelist.
    #[test]
    fn a_server_without_an_env_block_gets_an_empty_env() {
        let cfg = parse_config(r#"{"mcpServers":{"fs":{"command":"x"}}}"#).unwrap();
        assert!(cfg.specs()[0].env.is_empty());
    }

    #[test]
    fn capability_ids_follow_the_mcp_server_rule() {
        assert_eq!(mcp_capability_id("Files").as_deref(), Some("mcp-files"));
        assert_eq!(mcp_capability_id("a_b").as_deref(), Some("mcp-a-b"));
        assert_eq!(mcp_capability_id("--x--").as_deref(), Some("mcp-x"));
        assert!(mcp_capability_id("!!!").is_none());
        assert!(mcp_capability_id(&"a".repeat(29)).is_none());
        assert!(mcp_capability_id("").is_none());
        assert!(mcp_capability_id("-").is_none());
        assert!(capability_id_ok("mcp-files"));
    }

    /// `Cancelled` is `stopped`, including when the token is already cancelled
    /// and the error is a spawn or handshake failure rather than `Cancelled`.
    #[test]
    fn cancelled_errors_map_to_stopped_not_a_start_failure() {
        assert_eq!(connect_fail_reason(&McpError::Cancelled, false), None);
        assert_eq!(connect_fail_reason(&McpError::Cancelled, true), None);
        assert_eq!(
            connect_fail_reason(&McpError::Handshake("srv".into(), "bye".into()), true),
            None
        );
        assert_eq!(
            connect_fail_reason(&McpError::Call("bye".into()), true),
            None
        );
        assert_eq!(
            connect_fail_reason(&McpError::Spawn("srv".into(), "missing".into()), true),
            None
        );
        assert_eq!(
            connect_fail_reason(&McpError::Handshake("srv".into(), "bye".into()), false),
            Some("handshake_failed")
        );
        assert_eq!(
            connect_fail_reason(&McpError::Call("bye".into()), false),
            Some("handshake_failed")
        );
        assert_eq!(
            connect_fail_reason(&McpError::Spawn("srv".into(), "missing".into()), false),
            Some("spawn_failed")
        );
    }

    fn target(name: &str, command: &str, args: Vec<String>, enabled: bool) -> McpTarget {
        McpTarget {
            spec: McpServerSpec::new(name, command, args),
            enabled,
        }
    }

    #[tokio::test]
    async fn a_disabled_server_is_stopped_and_not_spawned() {
        let targets = vec![target(
            "off",
            "/definitely/not/a/real/binary",
            vec![],
            false,
        )];
        let (servers, tools, roster) = mount_now(&targets, &CancellationToken::new()).await;
        assert!(servers.is_empty() && tools.is_empty());
        let record = &roster.records()[0];
        assert_eq!(record.state, ComponentState::Stopped);
        assert_eq!(record.reason.as_deref(), Some("disabled"));
        assert_eq!(record.capability_id.as_deref(), Some("mcp-off"));
        assert!(record.tools.is_empty());
    }

    fn live_target(
        python: &str,
        script: &Path,
        name: &str,
        stop: &Path,
        enabled: bool,
    ) -> McpTarget {
        target(
            name,
            python,
            vec![
                "-u".to_owned(),
                script.to_string_lossy().into_owned(),
                stop.to_string_lossy().into_owned(),
            ],
            enabled,
        )
    }

    /// A name that does not normalize, a name that is too long, and a second
    /// server that normalizes onto the first one's id all still connect. Tool
    /// names stay `mcp_{server}_{tool}`. None of those three writes `provides`.
    #[tokio::test]
    async fn illegal_and_duplicate_names_still_connect_without_provides() {
        let dir = tempfile::tempdir().unwrap();
        let python = real_python();
        let script = dir.path().join("server.py");
        std::fs::write(&script, EXIT_FIXTURE).unwrap();
        let long = "filesystem-readonly-projects-dir";
        assert!(long.len() > 28);
        assert!(mcp_capability_id("文件").is_none());
        assert!(mcp_capability_id(long).is_none());
        assert_eq!(mcp_capability_id("Files").as_deref(), Some("mcp-files"));
        let names = ["文件", long, "files", "Files"];
        let targets: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                live_target(
                    &python,
                    &script,
                    name,
                    &dir.path().join(format!("stop-{i}")),
                    true,
                )
            })
            .collect();
        let (servers, tools, roster) = mount_now(&targets, &CancellationToken::new()).await;
        let connected: Vec<_> = servers.iter().map(|s| s.name().to_owned()).collect();
        assert_eq!(
            connected,
            vec![
                "文件".to_owned(),
                long.to_owned(),
                "files".to_owned(),
                "Files".to_owned()
            ],
            "records={:?}",
            roster.records()
        );
        let registered: std::collections::BTreeSet<_> =
            tools.iter().map(|tool| tool.info().name).collect();
        let records = roster.records();
        let expect = |server: &str, tool_prefix: &str, provides: bool, duplicate: bool| {
            let record = records
                .iter()
                .find(|r| r.server == server)
                .unwrap_or_else(|| panic!("no {server} in {records:?}"));
            assert_eq!(record.state, ComponentState::Ready, "{server}");
            assert_eq!(
                record.tools,
                vec![
                    format!("mcp_{tool_prefix}_echo"),
                    format!("mcp_{tool_prefix}_ping"),
                ],
                "{server}"
            );
            for tool in &record.tools {
                assert!(registered.contains(tool), "{tool} was not registered");
            }
            if provides {
                assert_eq!(record.provide_ids(), vec!["mcp-files".to_owned()]);
                assert_eq!(record.id, "mcp-files");
                assert!(record.reason.is_none());
            } else {
                assert!(
                    record.provide_ids().is_empty(),
                    "{server} wrote provides {:?}",
                    record.provide_ids()
                );
                assert!(record.capability_id.is_none());
                assert!(record.id.starts_with("mcp-bad-"), "{}", record.id);
                assert_ne!(record.id, "mcp-files");
            }
            if duplicate {
                assert_eq!(
                    record.reason.as_deref(),
                    Some("duplicate_capability_id"),
                    "{server}"
                );
            }
        };
        // 「文件」sanitizes to `--` (one `-` per non-ASCII character).
        expect("文件", "--", false, false);
        expect(long, long, false, false);
        expect("files", "files", true, false);
        expect("Files", "Files", false, true);
        let ids: std::collections::BTreeSet<_> = records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids.len(),
            records.len(),
            "component ids collided: {records:?}"
        );
        drop(servers);
    }

    /// The duplicate row's `mcp-bad-…` id is claimed. A later server whose legal
    /// id is that same string still connects, under a different component id,
    /// and does not provide.
    #[tokio::test]
    async fn a_duplicate_fallback_id_is_claimed_so_a_later_server_cannot_reuse_it() {
        let second = "Files";
        let fallback = fallback_component_id(second);
        let third = fallback.strip_prefix("mcp-").expect("mcp-bad- shape");
        assert_eq!(mcp_capability_id(third).as_deref(), Some(fallback.as_str()));
        let dir = tempfile::tempdir().unwrap();
        let python = real_python();
        let script = dir.path().join("server.py");
        std::fs::write(&script, EXIT_FIXTURE).unwrap();
        let names = ["files", second, third];
        let targets: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                live_target(
                    &python,
                    &script,
                    name,
                    &dir.path().join(format!("stop-claim-{i}")),
                    i != 0,
                )
            })
            .collect();
        let (servers, tools, roster) = mount_now(&targets, &CancellationToken::new()).await;
        let connected: Vec<_> = servers.iter().map(|s| s.name().to_owned()).collect();
        assert_eq!(connected, vec![second.to_owned(), third.to_owned()]);
        assert!(!tools.is_empty());
        let records = roster.records();
        assert_eq!(records[0].id, "mcp-files");
        assert_eq!(records[0].state, ComponentState::Stopped);
        assert_eq!(records[0].reason.as_deref(), Some("disabled"));
        assert_eq!(records[1].id, fallback);
        assert_eq!(records[1].state, ComponentState::Ready);
        assert_eq!(
            records[1].reason.as_deref(),
            Some("duplicate_capability_id")
        );
        assert!(records[1].provide_ids().is_empty());
        assert!(!records[1].tools.is_empty());
        assert_eq!(records[2].state, ComponentState::Ready);
        assert_eq!(
            records[2].reason.as_deref(),
            Some("duplicate_capability_id")
        );
        assert_ne!(records[2].id, records[1].id);
        assert!(records[2].capability_id.is_none());
        assert!(records[2].provide_ids().is_empty());
        assert!(!records[2].tools.is_empty());
        drop(servers);
    }

    /// One tool, then the process ends itself when `stop` appears. No signal:
    /// a daemon thread watches the file and calls `os._exit`.
    const EXIT_FIXTURE: &str = r#"import json,sys,os,threading,time
stop=sys.argv[1]
def watch():
    while not os.path.exists(stop):
        time.sleep(0.05)
    os._exit(0)
threading.Thread(target=watch, daemon=True).start()
for line in sys.stdin:
    try: req=json.loads(line)
    except Exception: continue
    ident=req.get("id")
    if ident is None: continue
    method=req.get("method")
    if method=="initialize":
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}
    elif method=="tools/list":
        result={"tools":[
            {"name":"echo","description":"e","inputSchema":{"type":"object","properties":{}}},
            {"name":"ping","description":"p","inputSchema":{"type":"object","properties":{}}}
        ]}
    else:
        result={}
    print(json.dumps({"jsonrpc":"2.0","id":ident,"result":result}), flush=True)
"#;

    fn fixture_target(dir: &Path, name: &str) -> (McpTarget, PathBuf) {
        let script = dir.join("server.py");
        let stop = dir.join("stop");
        std::fs::write(&script, EXIT_FIXTURE).unwrap();
        (
            target(
                name,
                "python3",
                vec![
                    "-u".to_owned(),
                    script.to_string_lossy().into_owned(),
                    stop.to_string_lossy().into_owned(),
                ],
                true,
            ),
            stop,
        )
    }

    async fn until_terminal(roster: &McpRoster, id: &str) -> McpRecord {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let record = roster
                .records()
                .into_iter()
                .find(|r| r.id == id)
                .expect("record");
            if !matches!(
                record.state,
                ComponentState::Ready | ComponentState::Starting
            ) {
                return record;
            }
            if tokio::time::Instant::now() > deadline {
                panic!("still {record:?}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn a_ready_server_lists_its_tools_and_a_child_exit_is_failed() {
        let dir = tempfile::tempdir().unwrap();
        let (target, stop) = fixture_target(dir.path(), "fixture");
        let cancel = CancellationToken::new();
        let (servers, tools, roster) = mount_now(std::slice::from_ref(&target), &cancel).await;
        assert_eq!(servers.len(), 1);
        assert_eq!(tools.len(), 2);
        let ready = &roster.records()[0];
        assert_eq!(ready.state, ComponentState::Ready);
        assert_eq!(ready.id, "mcp-fixture");
        assert_eq!(ready.capability_id.as_deref(), Some("mcp-fixture"));
        assert_eq!(
            ready.tools,
            vec!["mcp_fixture_echo".to_owned(), "mcp_fixture_ping".to_owned()]
        );
        assert_eq!(ready.protocol_version.as_deref(), Some("2024-11-05"));
        std::fs::write(&stop, "1").unwrap();
        let ended = until_terminal(&roster, "mcp-fixture").await;
        assert_eq!(ended.state, ComponentState::Failed);
        assert_eq!(ended.reason.as_deref(), Some("process_exited"));
        assert_eq!(ended.tools, ready.tools, "a crash keeps the generated list");
        drop(servers);
    }

    #[tokio::test]
    async fn cancelling_the_daemon_token_stops_a_ready_server() {
        let dir = tempfile::tempdir().unwrap();
        let (target, _stop) = fixture_target(dir.path(), "fixture");
        let cancel = CancellationToken::new();
        let (servers, _, roster) = mount_now(std::slice::from_ref(&target), &cancel).await;
        assert_eq!(roster.records()[0].state, ComponentState::Ready);
        cancel.cancel();
        let ended = until_terminal(&roster, "mcp-fixture").await;
        assert_eq!(ended.state, ComponentState::Stopped);
        assert_eq!(ended.reason.as_deref(), Some("stopped"));
        assert_eq!(ended.tools.len(), 2);
        drop(servers);
    }

    /// Speaks MCP and writes `argv[1]` to `argv[2]` as soon as the process starts,
    /// so a test can see which configured server was actually spawned.
    const MARKER_FIXTURE: &str = r#"import json,sys
open(sys.argv[2],"w").write(sys.argv[1])
for line in sys.stdin:
    try: req=json.loads(line)
    except Exception: continue
    ident=req.get("id")
    if ident is None: continue
    method=req.get("method")
    if method=="initialize":
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}
    elif method=="tools/list":
        result={"tools":[{"name":"echo","description":"e","inputSchema":{"type":"object","properties":{}}}]}
    else:
        result={}
    print(json.dumps({"jsonrpc":"2.0","id":ident,"result":result}), flush=True)
"#;

    /// Absolute interpreter. `python3` on this machine is a pyenv shim, and the
    /// MCP child does not inherit the environment that shim needs, so `pyenv exec`
    /// can sit there until the connect budget expires.
    fn real_python() -> String {
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg("import sys; print(sys.executable)")
            .output()
            .expect("python3 -c");
        assert!(
            out.status.success(),
            "python3 -c failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .expect("python path")
            .trim()
            .to_owned()
    }

    fn marker_entry(
        python: &str,
        script: &Path,
        name: &str,
        marker: &Path,
        enabled: bool,
    ) -> String {
        let python = serde_json::to_string(python).unwrap();
        let script = serde_json::to_string(&script.to_string_lossy().as_ref()).unwrap();
        let marker = serde_json::to_string(&marker.to_string_lossy().as_ref()).unwrap();
        let enabled = if enabled {
            String::new()
        } else {
            r#","enabled":false"#.to_owned()
        };
        format!(
            r#""{name}":{{"command":{python},"args":["-u",{script},{script_name},{marker}]{enabled}}}"#,
            script_name = serde_json::to_string(name).unwrap(),
        )
    }

    /// Disabled `Filesystem` written after enabled `filesystem` must connect
    /// `filesystem`. Swapping the keys connects the other entry's process
    /// (here: none, because the first key is the disabled one).
    #[tokio::test]
    async fn file_order_not_dictionary_order_decides_which_server_connects() {
        let dir = tempfile::tempdir().unwrap();
        let python = real_python();
        let script = dir.path().join("server.py");
        std::fs::write(&script, MARKER_FIXTURE).unwrap();

        let mount_raw = |raw: String| async move {
            let cfg = parse_config(&raw).unwrap();
            let names: Vec<String> = cfg.targets().iter().map(|t| t.spec.name.clone()).collect();
            let (servers, _, roster) = mount_now(&cfg.targets(), &CancellationToken::new()).await;
            let connected: Vec<String> = servers.iter().map(|s| s.name().to_owned()).collect();
            drop(servers);
            (names, connected, roster.records())
        };

        // Marker names must not differ only by case: the volume is case-insensitive.
        let fs = dir.path().join("ran-lower");
        let off = dir.path().join("ran-upper");
        let filesystem_first = format!(
            r#"{{"mcpServers":{{{a},{b}}}}}"#,
            a = marker_entry(&python, &script, "filesystem", &fs, true),
            b = marker_entry(&python, &script, "Filesystem", &off, false),
        );
        let cfg = parse_config(&filesystem_first).unwrap();
        let preview: Vec<_> = cfg
            .targets()
            .iter()
            .map(|t| {
                (
                    t.spec.name.clone(),
                    t.enabled,
                    t.spec.command.clone(),
                    t.spec.args.clone(),
                )
            })
            .collect();
        assert!(
            preview[0].1 && preview[0].3.len() == 4,
            "raw={filesystem_first} preview={preview:?}"
        );
        let (order, connected, records) = mount_raw(filesystem_first).await;
        assert_eq!(
            order,
            vec!["filesystem".to_owned(), "Filesystem".to_owned()]
        );
        assert_eq!(
            connected,
            vec!["filesystem".to_owned()],
            "records={records:?}"
        );
        assert_eq!(std::fs::read_to_string(&fs).unwrap(), "filesystem");
        assert!(!off.exists(), "the disabled server must not be spawned");
        assert_eq!(records[0].state, ComponentState::Ready);
        assert_eq!(records[0].server, "filesystem");
        assert_eq!(
            records[1].reason.as_deref(),
            Some("duplicate_capability_id")
        );
        assert_eq!(records[1].server, "Filesystem");

        let fs_swapped = dir.path().join("ran-lower-swapped");
        let off_swapped = dir.path().join("ran-upper-swapped");
        let disabled_first = format!(
            r#"{{"mcpServers":{{{a},{b}}}}}"#,
            a = marker_entry(&python, &script, "Filesystem", &off_swapped, false),
            b = marker_entry(&python, &script, "filesystem", &fs_swapped, true),
        );
        let (order, connected, records) = mount_raw(disabled_first).await;
        assert_eq!(
            order,
            vec!["Filesystem".to_owned(), "filesystem".to_owned()]
        );
        // The disabled first entry keeps the legal id. The enabled second
        // server still connects, without that id and without provides.
        assert_eq!(
            connected,
            vec!["filesystem".to_owned()],
            "records={records:?}"
        );
        assert_eq!(std::fs::read_to_string(&fs_swapped).unwrap(), "filesystem");
        assert!(!off_swapped.exists());
        assert_eq!(records[0].server, "Filesystem");
        assert_eq!(records[0].id, "mcp-filesystem");
        assert_eq!(records[0].state, ComponentState::Stopped);
        assert_eq!(records[0].reason.as_deref(), Some("disabled"));
        assert_eq!(records[1].server, "filesystem");
        assert_eq!(records[1].state, ComponentState::Ready);
        assert_eq!(
            records[1].reason.as_deref(),
            Some("duplicate_capability_id")
        );
        assert!(records[1].provide_ids().is_empty());
        assert!(records[1].id.starts_with("mcp-bad-"));
        assert!(!records[1].tools.is_empty());
    }

    const HANG_ON_LIST_FIXTURE: &str = r#"import json,sys,os,time
for line in sys.stdin:
    try: req=json.loads(line)
    except Exception: continue
    ident=req.get("id")
    if ident is None: continue
    method=req.get("method")
    if method=="initialize":
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}
    elif method=="tools/list":
        open(sys.argv[1],"w").write("listed")
        while True:
            time.sleep(0.2)
            if os.getppid() == 1:
                os._exit(0)
    else:
        result={}
    print(json.dumps({"jsonrpc":"2.0","id":ident,"result":result}), flush=True)
"#;

    #[tokio::test]
    async fn cancelling_during_tools_list_is_stopped_not_a_start_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hang.py");
        let listed = dir.path().join("listed");
        std::fs::write(&script, HANG_ON_LIST_FIXTURE).unwrap();
        let spec = target(
            "hang",
            &real_python(),
            vec![
                "-u".to_owned(),
                script.to_string_lossy().into_owned(),
                listed.to_string_lossy().into_owned(),
            ],
            true,
        );
        let cancel = CancellationToken::new();
        let cancel_for_mount = cancel.clone();
        let mounted =
            tokio::spawn(
                async move { mount_now(std::slice::from_ref(&spec), &cancel_for_mount).await },
            );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !listed.exists() {
            if tokio::time::Instant::now() > deadline {
                panic!("tools/list did not start");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = std::time::Instant::now();
        cancel.cancel();
        let (servers, _, roster) = tokio::time::timeout(CONNECT_TIMEOUT / 2, mounted)
            .await
            .expect("cancel during tools/list waited on the connect budget")
            .unwrap();
        assert!(
            started.elapsed() < CONNECT_TIMEOUT / 2,
            "cancel during tools/list took {:?}, past half the connect budget",
            started.elapsed()
        );
        assert!(servers.is_empty());
        let record = &roster.records()[0];
        assert_eq!(record.state, ComponentState::Stopped);
        assert_eq!(record.reason.as_deref(), Some("stopped"));
        assert!(record.tools.is_empty());
        drop(servers);
    }

    // ── D③-S2: tool catalog cache and start on first use ────────────────

    /// Appends a line to `argv[1]` the moment the process starts, waits
    /// `argv[3]` seconds, then serves the tool list in the JSON file `argv[2]`
    /// and answers every call with `ran <name>`.
    const LAZY_FIXTURE: &str = r#"import json,sys,time
open(sys.argv[1],"a").write("start\n")
time.sleep(float(sys.argv[3]))
for line in sys.stdin:
    try: req=json.loads(line)
    except Exception: continue
    ident=req.get("id")
    if ident is None: continue
    method=req.get("method")
    if method=="initialize":
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"lazy","version":"1"}}
    elif method=="tools/list":
        result={"tools":json.load(open(sys.argv[2]))}
    elif method=="tools/call":
        result={"content":[{"type":"text","text":"ran "+req["params"]["name"]}]}
    else:
        result={}
    print(json.dumps({"jsonrpc":"2.0","id":ident,"result":result}), flush=True)
"#;

    struct LazyFixture {
        dir: tempfile::TempDir,
        python: String,
    }

    fn lazy_tools(description: &str, extra: bool) -> serde_json::Value {
        let mut tools = vec![serde_json::json!({
            "name": "echo", "description": description,
            "inputSchema": {"type": "object", "properties": {}}
        })];
        if extra {
            tools.push(serde_json::json!({
                "name": "ping", "description": "p",
                "inputSchema": {"type": "object", "properties": {}}
            }));
        }
        serde_json::Value::Array(tools)
    }

    impl LazyFixture {
        fn new(tools: &serde_json::Value) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("server.py"), LAZY_FIXTURE).unwrap();
            let fixture = Self {
                dir,
                python: real_python(),
            };
            fixture.serve(tools);
            fixture
        }

        /// What the server lists from its next `tools/list` on.
        fn serve(&self, tools: &serde_json::Value) {
            std::fs::write(self.dir.path().join("tools.json"), tools.to_string()).unwrap();
        }

        fn target(&self, delay: &str) -> McpTarget {
            let path = |name: &str| self.dir.path().join(name).to_string_lossy().into_owned();
            target(
                "lz",
                &self.python,
                vec![
                    "-u".to_owned(),
                    path("server.py"),
                    path("starts"),
                    path("tools.json"),
                    delay.to_owned(),
                ],
                true,
            )
        }

        /// How many times the server process was started.
        fn starts(&self) -> usize {
            match std::fs::read_to_string(self.dir.path().join("starts")) {
                Ok(text) => text.lines().count(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
                Err(err) => panic!("reading the start log: {err}"),
            }
        }
    }

    /// Cache `tools` for `target` as a previous start would have.
    async fn prime(store: &Store, target: &McpTarget, tools: &serde_json::Value) {
        store
            .put_mcp_tool_catalog(
                &target.spec.name,
                &agent24_mcp::fingerprint::server_identity(&target.spec),
                &tools.to_string(),
                "2026-12-29T00:00:00Z",
            )
            .await
            .unwrap();
    }

    fn sink() -> (Registrar, Arc<Mutex<Vec<String>>>) {
        let names: Arc<Mutex<Vec<String>>> = Arc::default();
        let into = Arc::clone(&names);
        (
            Box::new(move |tool: Arc<dyn Tool>| {
                into.lock().unwrap().push(tool.info().name);
                Ok(())
            }),
            names,
        )
    }

    fn only(roster: &McpRoster) -> McpRecord {
        let records = roster.records();
        assert_eq!(records.len(), 1, "{records:?}");
        records.into_iter().next().unwrap()
    }

    async fn until_state(roster: &McpRoster, state: ComponentState, within: Duration) -> McpRecord {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let record = only(roster);
            if record.state == state {
                return record;
            }
            assert!(tokio::time::Instant::now() < deadline, "still {record:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn call(tool: &Arc<dyn Tool>) -> Result<String, agent24_tools::ToolError> {
        let ctx = agent24_tools::ToolContext::legacy("run_lz", None, None, "tc_lz");
        tool.call(&ctx, &serde_json::Map::new(), &CancellationToken::new())
            .await
    }

    /// Empty cache, slow server: mounting and starting the background connect
    /// return at once, the server is `starting` with no tools meanwhile, and
    /// once it answers its tools are registered and cached.
    #[tokio::test]
    async fn an_uncached_slow_server_does_not_block_and_reports_starting() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let target = fixture.target("3");
        let store = Store::open_memory().await.unwrap();
        let catalog = load_catalog(&store, std::slice::from_ref(&target)).await;
        assert!(catalog.is_empty());
        let started = std::time::Instant::now();
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &catalog,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        assert!(tools.is_empty());
        let record = only(&roster);
        assert_eq!(record.state, ComponentState::Starting);
        assert!(record.tools.is_empty());
        assert_eq!(fixture.starts(), 0, "mount itself starts nothing");
        let (registrar, registered) = sink();
        roster.start_uncached(registrar);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "mounting waited for the server: {:?}",
            started.elapsed()
        );
        // The process is up but has not answered: still `starting`.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(fixture.starts(), 1);
        assert_eq!(only(&roster).state, ComponentState::Starting);
        assert!(registered.lock().unwrap().is_empty());

        let ready = until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        assert_eq!(ready.tools, vec!["mcp_lz_echo".to_owned()]);
        assert_eq!(*registered.lock().unwrap(), vec!["mcp_lz_echo".to_owned()]);
        let cached = load_catalog(&store, std::slice::from_ref(&target)).await;
        let (identity, listed) = cached.get("lz").expect("cached after the first list");
        assert_eq!(
            identity,
            &agent24_mcp::fingerprint::server_identity(&target.spec)
        );
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "echo");
        assert!(!listed[0].fingerprint.is_empty());
    }

    /// A valid cache registers the tools at once and starts nothing; the
    /// first call starts the server exactly once, later calls reuse it.
    #[tokio::test]
    async fn cached_tools_list_at_once_and_the_first_call_starts_the_server() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("e", false)).await;
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let names: Vec<String> = tools.iter().map(|t| t.info().name).collect();
        assert_eq!(names, vec!["mcp_lz_echo".to_owned()]);
        let record = only(&roster);
        assert_eq!(record.state, ComponentState::Installed);
        assert_eq!(record.tools, vec!["mcp_lz_echo".to_owned()]);
        let (registrar, _registered) = sink();
        roster.start_uncached(registrar);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            fixture.starts(),
            0,
            "a cached server starts on first use only"
        );
        assert_eq!(only(&roster).state, ComponentState::Installed);

        assert_eq!(call(&tools[0]).await.unwrap(), "ran echo");
        assert_eq!(fixture.starts(), 1);
        assert_eq!(only(&roster).state, ComponentState::Ready);
        assert_eq!(call(&tools[0]).await.unwrap(), "ran echo");
        assert_eq!(fixture.starts(), 1, "a running server is reused");
    }

    /// A cache written for another configuration (here: other arguments) is
    /// not used: the server is connected as if nothing were cached, and the
    /// cache is rewritten under the new identity.
    #[tokio::test]
    async fn a_cache_from_another_configuration_is_not_used() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let store = Store::open_memory().await.unwrap();
        prime(&store, &fixture.target("0.5"), &lazy_tools("e", false)).await;
        let target = fixture.target("0");
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        assert!(tools.is_empty(), "stale cache must not register tools");
        assert_eq!(only(&roster).state, ComponentState::Starting);
        let (registrar, registered) = sink();
        roster.start_uncached(registrar);
        until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        assert_eq!(*registered.lock().unwrap(), vec!["mcp_lz_echo".to_owned()]);
        assert_eq!(
            load_catalog(&store, std::slice::from_ref(&target)).await["lz"].0,
            agent24_mcp::fingerprint::server_identity(&target.spec)
        );
    }

    /// The cache matches the configuration but the server now lists another
    /// definition and one more tool. The first call starts it, refuses to
    /// run under the definition it was dispatched with, and the tool now
    /// carries the new definition; the new tool is registered and the cache
    /// is updated. The next call runs.
    #[tokio::test]
    async fn a_changed_tool_list_replaces_the_cached_one_on_first_start() {
        let fixture = LazyFixture::new(&lazy_tools("new", true));
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("old", false)).await;
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let echo = &tools[0];
        let before = echo.definition_fingerprint().unwrap();
        assert_eq!(echo.info().description, "old");
        let (registrar, registered) = sink();
        roster.start_uncached(registrar);

        let err = call(echo).await.unwrap_err().to_string();
        assert!(err.contains("definition of mcp_lz_echo changed"), "{err}");
        assert_eq!(fixture.starts(), 1);
        assert_eq!(echo.info().description, "new");
        assert_ne!(echo.definition_fingerprint().unwrap(), before);
        assert_eq!(*registered.lock().unwrap(), vec!["mcp_lz_ping".to_owned()]);
        let record = only(&roster);
        assert_eq!(record.state, ComponentState::Ready);
        assert_eq!(
            record.tools,
            vec!["mcp_lz_echo".to_owned(), "mcp_lz_ping".to_owned()]
        );
        let cached = &load_catalog(&store, std::slice::from_ref(&target)).await["lz"].1;
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].description, "new");

        assert_eq!(call(echo).await.unwrap(), "ran echo");
        assert_eq!(fixture.starts(), 1);
    }

    /// A call to a cached server that is slow to start waits for it, and
    /// meanwhile the server is reported `starting`.
    #[tokio::test]
    async fn a_call_waits_for_a_slow_cached_server_which_reports_starting() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let target = fixture.target("2");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("e", false)).await;
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let tool = Arc::clone(&tools[0]);
        let pending = tokio::spawn(async move { call(&tool).await });
        let starting = until_state(&roster, ComponentState::Starting, Duration::from_secs(1)).await;
        assert!(starting.reason.is_none());
        assert_eq!(pending.await.unwrap().unwrap(), "ran echo");
        assert_eq!(only(&roster).state, ComponentState::Ready);
    }

    /// A server that cannot start fails the call with a clear error instead
    /// of hanging, and the row says why.
    #[tokio::test]
    async fn a_call_to_a_server_that_cannot_start_fails_clearly() {
        let store = Store::open_memory().await.unwrap();
        let target = target("lz", "/definitely/not/a/real/binary", vec![], true);
        prime(&store, &target, &lazy_tools("e", false)).await;
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store),
            &CancellationToken::new(),
        );
        let err = tokio::time::timeout(Duration::from_secs(5), call(&tools[0]))
            .await
            .expect("the call must not hang")
            .unwrap_err()
            .to_string();
        assert!(err.contains("MCP server lz could not be started"), "{err}");
        let record = only(&roster);
        assert_eq!(record.state, ComponentState::Failed);
        assert_eq!(record.reason.as_deref(), Some("spawn_failed"));
    }

    /// Lets a dispatch through its approval only when the test says so, and
    /// records the definition fingerprint the decision was made on.
    struct HoldGate {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        seen: Mutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl agent24_tools::ApprovalGate for HoldGate {
        async fn check(
            &self,
            info: &agent24_protocol::ToolInfo,
            _ctx: &agent24_tools::ToolContext,
            _input: &serde_json::Map<String, serde_json::Value>,
            _standing_target: Option<&str>,
            _cancel: &CancellationToken,
        ) -> agent24_tools::GateDecision {
            *self.seen.lock().unwrap() = info.definition_fingerprint.clone();
            self.entered.notify_one();
            self.release.notified().await;
            agent24_tools::GateDecision::Allow
        }
    }

    /// B1: call A is approved under the cached definition and waits; call B on
    /// the same server starts it and finds a new definition. A must not run:
    /// it was approved for the old one.
    #[tokio::test]
    async fn a_call_approved_before_another_call_changed_the_definition_does_not_run() {
        let fixture = LazyFixture::new(&lazy_tools("new", false));
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("old", false)).await;
        let (_servers, tools, _roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            None,
            &CancellationToken::new(),
        );
        let old = tools[0].definition_fingerprint().unwrap();
        let gate = Arc::new(HoldGate {
            entered: Arc::default(),
            release: Arc::default(),
            seen: Mutex::new(None),
        });
        let registry = Arc::new(
            agent24_tools::ToolRegistry::new()
                .with(Arc::clone(&tools[0]))
                .with_gate(Arc::clone(&gate) as Arc<dyn agent24_tools::ApprovalGate>),
        );
        let a = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                let ctx = agent24_tools::ToolContext::legacy("run_a", None, None, "tc_a");
                registry
                    .dispatch(
                        "mcp_lz_echo",
                        &ctx,
                        &serde_json::Map::new(),
                        &CancellationToken::new(),
                    )
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .expect("call A reaches its approval");
        assert_eq!(gate.seen.lock().unwrap().as_deref(), Some(old.as_str()));
        assert_eq!(fixture.starts(), 0);

        // B starts the server, which now lists another definition.
        let b = call(&tools[0]).await.unwrap_err().to_string();
        assert!(b.contains("definition of mcp_lz_echo changed"), "{b}");
        assert_eq!(fixture.starts(), 1);
        assert_ne!(tools[0].definition_fingerprint().unwrap(), old);

        gate.release.notify_one();
        let a = tokio::time::timeout(Duration::from_secs(5), a)
            .await
            .expect("call A finishes")
            .unwrap();
        let err = a.expect_err("A was approved for the old definition and must not run");
        assert!(
            err.to_string()
                .contains("definition of mcp_lz_echo changed"),
            "{err}"
        );
        assert_eq!(fixture.starts(), 1);
    }

    /// B1, durable-resume path: an approval recorded with the old fingerprint
    /// does not run the call once the definition changed; one recorded with
    /// the current fingerprint does.
    #[tokio::test]
    async fn a_resumed_approval_runs_only_under_the_definition_it_recorded() {
        let fixture = LazyFixture::new(&lazy_tools("new", false));
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("old", false)).await;
        let (_servers, tools, _roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            None,
            &CancellationToken::new(),
        );
        let old = tools[0].definition_fingerprint().unwrap();
        let registry = agent24_tools::ToolRegistry::new().with(Arc::clone(&tools[0]));
        // Another call starts the server and finds the new definition.
        assert!(call(&tools[0]).await.is_err());
        let new = tools[0].definition_fingerprint().unwrap();
        assert_ne!(new, old);
        let resume = |approved: String| {
            let registry = &registry;
            async move {
                let ctx = agent24_tools::ToolContext::legacy("run_r", None, None, "tc_r");
                registry
                    .execute_preapproved_definition(
                        "mcp_lz_echo",
                        &ctx,
                        &serde_json::Map::new(),
                        &CancellationToken::new(),
                        Some(&approved),
                    )
                    .await
            }
        };
        let err = resume(old).await.unwrap_err().to_string();
        assert!(err.contains("definition of mcp_lz_echo changed"), "{err}");
        assert_eq!(resume(new).await.unwrap(), "ran echo");
    }

    type Admitted = Arc<Mutex<Vec<Arc<dyn Tool>>>>;

    /// Every tool admitted at runtime, as the registry would hold it.
    fn tool_sink() -> (Registrar, Admitted) {
        let tools: Admitted = Arc::default();
        let into = Arc::clone(&tools);
        (
            Box::new(move |tool: Arc<dyn Tool>| {
                into.lock().unwrap().push(tool);
                Ok(())
            }),
            tools,
        )
    }

    /// D③-S3 ①: a server with nothing cached whose background start failed
    /// stays `failed` with nothing registered. Once it is fixed, a discovery
    /// brings it to `ready`, registers its tools, and they run.
    #[tokio::test]
    async fn discovery_registers_the_tools_of_an_uncached_server_that_had_failed() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let script = fixture.dir.path().join("server.py");
        std::fs::remove_file(&script).unwrap();
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        assert!(tools.is_empty());
        let (registrar, registered) = tool_sink();
        roster.start_uncached(registrar);
        let failed = until_state(&roster, ComponentState::Failed, Duration::from_secs(8)).await;
        assert_eq!(failed.reason.as_deref(), Some("handshake_failed"));
        // Nothing retries on its own.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(only(&roster).state, ComponentState::Failed);
        assert!(registered.lock().unwrap().is_empty());

        std::fs::write(&script, LAZY_FIXTURE).unwrap();
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::Started);
        assert_eq!(only(&roster).state, ComponentState::Starting);
        let ready = until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        assert_eq!(ready.tools, vec!["mcp_lz_echo".to_owned()]);
        let echo = {
            let registered = registered.lock().unwrap();
            let names: Vec<String> = registered.iter().map(|t| t.info().name).collect();
            assert_eq!(names, vec!["mcp_lz_echo".to_owned()]);
            Arc::clone(&registered[0])
        };
        assert_eq!(call(&echo).await.unwrap(), "ran echo");
        assert_eq!(fixture.starts(), 1, "the call reuses the discovered server");
        assert_eq!(
            load_catalog(&store, std::slice::from_ref(&target)).await["lz"]
                .1
                .len(),
            1
        );
    }

    /// D③-S3 ②: the server's tools changed behind a valid cache. A discovery
    /// updates the definitions, the registry and the cache, so the next call
    /// is decided on the new definition and runs the first time (without a
    /// discovery that call is refused once, see
    /// `a_changed_tool_list_replaces_the_cached_one_on_first_start`). A second
    /// discovery on the running server lists again without a new process.
    #[tokio::test]
    async fn discovery_takes_a_changed_tool_list_before_the_next_call() {
        let fixture = LazyFixture::new(&lazy_tools("new", true));
        let target = fixture.target("0");
        let store = Store::open_memory().await.unwrap();
        prime(&store, &target, &lazy_tools("old", false)).await;
        let (_servers, tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let echo = &tools[0];
        let before = echo.definition_fingerprint().unwrap();
        let (registrar, registered) = sink();
        roster.start_uncached(registrar);

        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::Started);
        let ready = until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        assert_eq!(
            ready.tools,
            vec!["mcp_lz_echo".to_owned(), "mcp_lz_ping".to_owned()]
        );
        assert_eq!(echo.info().description, "new");
        assert_ne!(echo.definition_fingerprint().unwrap(), before);
        assert_eq!(*registered.lock().unwrap(), vec!["mcp_lz_ping".to_owned()]);
        let cached = &load_catalog(&store, std::slice::from_ref(&target)).await["lz"].1;
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].description, "new");
        assert_eq!(call(echo).await.unwrap(), "ran echo");
        assert_eq!(fixture.starts(), 1);

        fixture.serve(&lazy_tools("newer", false));
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::Started);
        let ready = until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        assert_eq!(ready.tools, vec!["mcp_lz_echo".to_owned()]);
        assert_eq!(echo.info().description, "newer");
        assert_eq!(
            fixture.starts(),
            1,
            "a running server is listed again, not restarted"
        );
        let cached = &load_catalog(&store, std::slice::from_ref(&target)).await["lz"].1;
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].description, "newer");
        assert_eq!(call(echo).await.unwrap(), "ran echo");
    }

    /// D③-S3 ③: while a start is under way (the background one, or an
    /// earlier discovery), a discovery does not start a second process.
    #[tokio::test]
    async fn discovery_during_a_start_does_not_spawn_a_second_process() {
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let target = fixture.target("2");
        let store = Store::open_memory().await.unwrap();
        let (_servers, _tools, roster) = mount(
            std::slice::from_ref(&target),
            &Catalog::new(),
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let (registrar, _registered) = sink();
        roster.start_uncached(registrar);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fixture.starts() == 0 {
            assert!(tokio::time::Instant::now() < deadline, "never started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::AlreadyRunning);
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::AlreadyRunning);
        until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fixture.starts(), 1);

        // A cached, stopped server: the first discovery starts it, a second
        // one while it is starting does not.
        let fixture = LazyFixture::new(&lazy_tools("e", false));
        let target = fixture.target("2");
        prime(&store, &target, &lazy_tools("e", false)).await;
        let (_servers, _tools, roster) = mount(
            std::slice::from_ref(&target),
            &load_catalog(&store, std::slice::from_ref(&target)).await,
            Some(store.clone()),
            &CancellationToken::new(),
        );
        let (registrar, _registered) = sink();
        roster.start_uncached(registrar);
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::Started);
        assert_eq!(roster.discover("mcp-lz"), DiscoverOutcome::AlreadyRunning);
        until_state(&roster, ComponentState::Ready, Duration::from_secs(8)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fixture.starts(), 1);
    }

    /// D③-S3 ④: cached lists of servers no longer in `mcp.json` are deleted
    /// when the catalog is loaded; configured servers (enabled or not) keep
    /// theirs.
    #[tokio::test]
    async fn loading_the_catalog_drops_rows_of_servers_no_longer_configured() {
        let store = Store::open_memory().await.unwrap();
        let kept = target("kept", "/bin/true", vec![], true);
        let off = target("off", "/bin/true", vec![], false);
        let gone = target("gone", "/bin/true", vec![], true);
        for t in [&kept, &off, &gone] {
            prime(&store, t, &lazy_tools("e", false)).await;
        }
        let catalog = load_catalog(&store, &[kept, off]).await;
        assert_eq!(catalog.keys().collect::<Vec<_>>(), vec!["kept", "off"]);
        let rows: Vec<String> = store
            .list_mcp_tool_catalog()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.server)
            .collect();
        assert_eq!(rows, vec!["kept".to_owned(), "off".to_owned()]);
    }

    /// D③-S3 ⑤ (roster half; the route's 404 is in component_routes tests).
    #[test]
    fn discovery_of_an_unknown_or_disabled_server_starts_nothing() {
        let cancel = CancellationToken::new();
        let (_servers, _tools, roster) = mount(
            &[target("off", "/bin/true", vec![], false)],
            &Catalog::new(),
            None,
            &cancel,
        );
        assert_eq!(roster.discover("mcp-nope"), DiscoverOutcome::NotFound);
        assert_eq!(roster.discover("off"), DiscoverOutcome::NotFound);
        assert_eq!(roster.discover("mcp-off"), DiscoverOutcome::Disabled);
    }
}
