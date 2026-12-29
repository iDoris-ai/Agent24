//! D③-S2: an MCP server that is started on first use.
//!
//! The daemon registers a server's tools from the last `tools/list` it saw
//! (the catalog the daemon keeps), and the server's process is started only
//! when one of those tools is first called. A server with nothing cached is
//! connected in the background so its tools can be listed and cached. In
//! both cases the kernel never waits for an MCP process to become ready.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use agent24_tools::Tool;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{McpError, McpServer, McpServerSpec, McpTool, fingerprint};

/// One tool as its server listed it, in the shape the daemon caches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListedTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    /// [`fingerprint::tool_fingerprint`] when it was listed. Kept for the
    /// record; the definition in force is always recomputed from the fields
    /// above and the server's current configuration.
    #[serde(default)]
    pub fingerprint: String,
}

/// What a registered tool currently is.
#[derive(Debug, Clone)]
pub(crate) struct ToolDef {
    pub description: String,
    pub parameters: Value,
    pub fingerprint: String,
    /// Input field this tool aims at, when the user declared one (H4) and
    /// the tool's schema has it and does not declare it a non-string.
    pub target_arg: Option<String>,
}

/// Why starting a server failed.
#[derive(Debug, thiserror::Error)]
pub enum ConnectFailure {
    /// The daemon is shutting down.
    #[error("cancelled")]
    Cancelled,
    #[error("it did not answer within {0:?}")]
    Timeout(Duration),
    #[error("{0}")]
    Error(McpError),
}

/// Told about each start of one server. The daemon uses it to keep the
/// component status, the catalog and the tool registry in step.
#[async_trait]
pub trait ConnectObserver: Send + Sync {
    /// A start began.
    fn starting(&self);
    /// The server answered `tools/list`. `added` holds tools for the names
    /// that had no definition before this list. `new_process` is false when
    /// [`LazyServer::discover`] listed again on a server already running.
    async fn connected(
        &self,
        server: &Arc<McpServer>,
        listed: &[ListedTool],
        added: Vec<Arc<dyn Tool>>,
        new_process: bool,
    );
    /// The start failed or was cancelled.
    fn failed(&self, failure: &ConnectFailure);
}

/// A configured MCP server whose process may or may not be running.
pub struct LazyServer {
    spec: McpServerSpec,
    identity: String,
    /// A child of the daemon's token: shutdown stops the server.
    cancel: CancellationToken,
    connect_timeout: Duration,
    /// Callers that find the server down queue on this lock, so one start
    /// serves all of them. Held for the whole of a start or a discovery.
    live: Arc<tokio::sync::Mutex<Option<Arc<McpServer>>>>,
    defs: RwLock<BTreeMap<String, ToolDef>>,
    observer: OnceLock<Arc<dyn ConnectObserver>>,
}

impl LazyServer {
    pub fn new(
        spec: McpServerSpec,
        cancel: CancellationToken,
        connect_timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            identity: fingerprint::server_identity(&spec),
            spec,
            cancel,
            connect_timeout,
            live: Arc::new(tokio::sync::Mutex::new(None)),
            defs: RwLock::new(BTreeMap::new()),
            observer: OnceLock::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// See [`fingerprint::server_identity`].
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Install the observer. Only the first call has an effect.
    pub fn set_observer(&self, observer: Arc<dyn ConnectObserver>) {
        let _ = self.observer.set(observer);
    }

    /// Take `listed` (from the catalog) as the current definitions and return
    /// one tool per entry, ready to register.
    pub fn seed(self: &Arc<Self>, listed: &[ListedTool]) -> Vec<Arc<dyn Tool>> {
        let defs: BTreeMap<String, ToolDef> = listed
            .iter()
            .map(|t| (t.name.clone(), self.def_for(t)))
            .collect();
        *self.defs.write().unwrap_or_else(PoisonError::into_inner) = defs;
        self.tools()
    }

    /// One tool per current definition.
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        self.defs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(name, def)| {
                Arc::new(McpTool::new(Arc::clone(self), name, def.clone())) as Arc<dyn Tool>
            })
            .collect()
    }

    pub(crate) fn def(&self, remote_name: &str) -> Option<ToolDef> {
        self.defs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(remote_name)
            .cloned()
    }

    /// The running server, starting it first if it is not running. Waits at
    /// most the connect timeout for a start this call makes.
    pub async fn ensure_connected(self: &Arc<Self>) -> Result<Arc<McpServer>, ConnectFailure> {
        let mut live = self.live.lock().await;
        if let Some(server) = live.as_ref()
            && !server.transport_closed()
        {
            return Ok(Arc::clone(server));
        }
        self.start_locked(&mut live).await
    }

    /// D③-S3: list this server's tools again, in the background. A server
    /// that is not running is started (as a first call would start it); one
    /// that is running is asked for `tools/list` again, without a new
    /// process. Definitions, the observer (status, catalog, registry) follow.
    ///
    /// Returns false, and does nothing, when a start or a discovery of this
    /// server is already under way: that one is not doubled.
    pub fn discover(self: &Arc<Self>) -> bool {
        let Ok(mut live) = Arc::clone(&self.live).try_lock_owned() else {
            return false;
        };
        if self.cancel.is_cancelled() {
            return false;
        }
        // Before returning, so a status read right after sees `starting`.
        if let Some(observer) = self.observer.get() {
            observer.starting();
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let running = live
                .as_ref()
                .filter(|server| !server.transport_closed())
                .cloned();
            let result = match running {
                Some(server) => this.relist(&server).await.map(|()| server),
                None => this.start_locked(&mut live).await,
            };
            if let Err(failure) = result {
                tracing::warn!("MCP server {} discovery failed: {failure}", this.name());
            }
        });
        true
    }

    /// Start the server under the held lock, replacing whatever it held.
    async fn start_locked(
        self: &Arc<Self>,
        live: &mut Option<Arc<McpServer>>,
    ) -> Result<Arc<McpServer>, ConnectFailure> {
        *live = None;
        if self.cancel.is_cancelled() {
            return Err(ConnectFailure::Cancelled);
        }
        if let Some(observer) = self.observer.get() {
            observer.starting();
        }
        let started = tokio::time::timeout(self.connect_timeout, self.connect()).await;
        let (server, listed) = match self.settle(started) {
            Ok(pair) => pair,
            Err(failure) => {
                if let Some(observer) = self.observer.get() {
                    observer.failed(&failure);
                }
                return Err(failure);
            }
        };
        let added = self.replace_defs(&listed);
        if let Some(observer) = self.observer.get() {
            observer.connected(&server, &listed, added, true).await;
        }
        *live = Some(Arc::clone(&server));
        Ok(server)
    }

    /// `tools/list` again on a running server.
    async fn relist(self: &Arc<Self>, server: &Arc<McpServer>) -> Result<(), ConnectFailure> {
        let listed = tokio::time::timeout(self.connect_timeout, async {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => Err(McpError::Cancelled),
                listed = server.list_tools() => listed.map(|tools| self.listed_from(&tools)),
            }
        })
        .await;
        let listed = match self.settle(listed) {
            Ok(listed) => listed,
            Err(failure) => {
                if let Some(observer) = self.observer.get() {
                    observer.failed(&failure);
                }
                return Err(failure);
            }
        };
        let added = self.replace_defs(&listed);
        if let Some(observer) = self.observer.get() {
            observer.connected(server, &listed, added, false).await;
        }
        Ok(())
    }

    fn settle<T>(
        &self,
        outcome: Result<Result<T, McpError>, tokio::time::error::Elapsed>,
    ) -> Result<T, ConnectFailure> {
        match outcome {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) | Err(_) if self.cancel.is_cancelled() => Err(ConnectFailure::Cancelled),
            Ok(Err(McpError::Cancelled)) => Err(ConnectFailure::Cancelled),
            Ok(Err(err)) => Err(ConnectFailure::Error(err)),
            Err(_) => Err(ConnectFailure::Timeout(self.connect_timeout)),
        }
    }

    async fn connect(&self) -> Result<(Arc<McpServer>, Vec<ListedTool>), McpError> {
        let server = Arc::new(McpServer::connect(&self.spec, self.cancel.clone()).await?);
        // `list_all_tools` does not watch the token.
        let listed = tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(McpError::Cancelled),
            listed = server.list_tools() => listed,
        }?;
        let listed = self.listed_from(&listed);
        Ok((server, listed))
    }

    fn listed_from(&self, tools: &[rmcp::model::Tool]) -> Vec<ListedTool> {
        tools
            .iter()
            .map(|tool| {
                let name = tool.name.to_string();
                let description = tool
                    .description
                    .as_ref()
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                let input_schema = Value::Object((*tool.input_schema).clone());
                let fingerprint = fingerprint::tool_fingerprint(
                    &self.identity,
                    &name,
                    &description,
                    &input_schema,
                    self.spec.target_args.get(&name).map(String::as_str),
                );
                ListedTool {
                    name,
                    description,
                    input_schema,
                    fingerprint,
                }
            })
            .collect()
    }

    /// Replace every definition with `listed`; return tools for new names.
    fn replace_defs(self: &Arc<Self>, listed: &[ListedTool]) -> Vec<Arc<dyn Tool>> {
        let mut defs = self.defs.write().unwrap_or_else(PoisonError::into_inner);
        let fresh: BTreeMap<String, ToolDef> = listed
            .iter()
            .map(|t| (t.name.clone(), self.def_for(t)))
            .collect();
        let added = fresh
            .iter()
            .filter(|(name, _)| !defs.contains_key(*name))
            .map(|(name, def)| {
                Arc::new(McpTool::new(Arc::clone(self), name, def.clone())) as Arc<dyn Tool>
            })
            .collect();
        *defs = fresh;
        added
    }

    fn def_for(&self, tool: &ListedTool) -> ToolDef {
        let declared_target = self.spec.target_args.get(&tool.name).map(String::as_str);
        let fingerprint = fingerprint::tool_fingerprint(
            &self.identity,
            &tool.name,
            &tool.description,
            &tool.input_schema,
            declared_target,
        );
        // A target-scoped grant binds to the value of one input field. If the
        // server no longer has that field, or declares it something other
        // than a string, there is nothing sound to bind to, so no such grant
        // is offered.
        let target_arg = declared_target
            .filter(|arg| {
                let usable = fingerprint::schema_has_string_property(&tool.input_schema, arg);
                if !usable {
                    tracing::warn!(
                        "MCP tool {} of {}: targetArgs names {arg:?}, which its input schema \
                         lacks or declares a non-string; no per-target grant is offered",
                        tool.name,
                        self.spec.name
                    );
                }
                usable
            })
            .map(str::to_owned);
        ToolDef {
            description: tool.description.clone(),
            parameters: tool.input_schema.clone(),
            fingerprint,
            target_arg,
        }
    }
}
