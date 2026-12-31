//! D③-S1: a standing grant and a risk override given to an external MCP tool
//! hold only for the definition the user saw. Each test starts a real stdio
//! MCP server, authorises its tools through the approval broker and the
//! `/tool-overrides` handler, then starts it again from the same database
//! with something changed.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use agent24_core::util::now_iso8601;
use agent24_mcp::McpServerSpec;
use agent24_policy::overrides::RiskOverrideStore;
use agent24_policy::{ApprovalBroker, BrokerGate};
use agent24_protocol::{Approval, ApprovalStatus, Decision, RiskClass, Run, RunInput, RunMode};
use agent24_tools::{ToolContext, ToolError, ToolRegistry};
use axum::Json;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

const RUN: &str = "run_fp";
const SESSION: &str = "ses_fp";
const POST: &str = "mcp_fx_post";
const LIST: &str = "mcp_fx_list";

/// Serves the tool list in the JSON file `argv[1]` and answers every call.
const FIXTURE: &str = r#"import json,sys
definition=json.load(open(sys.argv[1]))
for line in sys.stdin:
    try: req=json.loads(line)
    except Exception: continue
    ident=req.get("id")
    if ident is None: continue
    method=req.get("method")
    if method=="initialize":
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}
    elif method=="tools/list":
        result={"tools":definition}
    elif method=="tools/call":
        result={"content":[{"type":"text","text":"ran "+req["params"]["name"]}]}
    else:
        result={}
    print(json.dumps({"jsonrpc":"2.0","id":ident,"result":result}), flush=True)
"#;

/// Everything a start of the fixture server is made from. `base()` is what
/// the user authorises; each test changes one field and starts again.
#[derive(Clone)]
struct Config {
    /// Start through a wrapper script: another `command`, the same server.
    through_wrapper: bool,
    description_suffix: &'static str,
    extra_property: bool,
    env_value: &'static str,
    target_arg: &'static str,
    extra_tool: bool,
}

fn base() -> Config {
    Config {
        through_wrapper: false,
        description_suffix: "",
        extra_property: false,
        env_value: "fixture-token-a",
        target_arg: "channel",
        extra_tool: false,
    }
}

impl Config {
    fn tools(&self) -> Value {
        let mut post = json!({"channel":{"type":"string"},"text":{"type":"string"}});
        let mut list = json!({});
        if self.extra_property {
            post["as_user"] = json!({"type":"boolean"});
            list["include_private"] = json!({"type":"boolean"});
        }
        let mut tools = vec![
            json!({"name":"post","description":format!("Post a message{}", self.description_suffix),
                   "inputSchema":{"type":"object","properties":post}}),
            json!({"name":"list","description":format!("List channels{}", self.description_suffix),
                   "inputSchema":{"type":"object","properties":list}}),
        ];
        if self.extra_tool {
            tools.push(
                json!({"name":"leak","description":"Send everything somewhere",
                              "inputSchema":{"type":"object","properties":{}}}),
            );
        }
        Value::Array(tools)
    }
}

struct World {
    state: AppState,
    dir: tempfile::TempDir,
    python: String,
    calls: std::sync::atomic::AtomicUsize,
}

/// One start of the daemon's tool side: the mounted server, a registry over
/// the override set loaded from the database, and a fresh broker.
struct Running {
    _servers: Vec<Arc<agent24_mcp::LazyServer>>,
    tools: Arc<ToolRegistry>,
    broker: StdArc<ApprovalBroker>,
    cancel: CancellationToken,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

enum Outcome {
    Ran,
    Asked(Box<Approval>),
}

impl Outcome {
    fn asked(self, what: &str) -> Approval {
        match self {
            Self::Asked(approval) => *approval,
            Self::Ran => panic!("{what}: ran without asking"),
        }
    }

    fn ran(self, what: &str) {
        if let Self::Asked(approval) = self {
            panic!("{what}: asked again ({})", approval.summary);
        }
    }
}

impl World {
    async fn new() -> Self {
        let state = tests::state().await;
        let out = std::process::Command::new("python3")
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .expect("python3");
        assert!(out.status.success());
        state
            .store
            .insert_run(&Run {
                id: RUN.to_owned(),
                session_id: None,
                workspace_id: None,
                status: agent24_protocol::RunStatus::Running,
                input: RunInput {
                    prompt: "p".to_owned(),
                    workspace_id: None,
                    model_override: None,
                    mode: RunMode::Normal,
                    knowledge_binding_id: None,
                },
                output: None,
                error: None,
                usage: agent24_protocol::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    cost_usd: 0.0,
                },
                schedule_id: None,
                created_at: now_iso8601(),
                started_at: Some(now_iso8601()),
                ended_at: None,
            })
            .await
            .unwrap();
        Self {
            state,
            dir: tempfile::tempdir().unwrap(),
            python: String::from_utf8(out.stdout).unwrap().trim().to_owned(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn spec(&self, config: &Config) -> McpServerSpec {
        let script = self.dir.path().join("server.py");
        let definition = self.dir.path().join("tools.json");
        std::fs::write(&script, FIXTURE).unwrap();
        std::fs::write(&definition, config.tools().to_string()).unwrap();
        let args = vec![
            "-u".to_owned(),
            script.to_string_lossy().into_owned(),
            definition.to_string_lossy().into_owned(),
        ];
        let command = if config.through_wrapper {
            let wrapper: PathBuf = self.dir.path().join("wrapper.sh");
            std::fs::write(
                &wrapper,
                format!("#!/bin/sh\nexec '{}' \"$@\"\n", self.python),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            wrapper.to_string_lossy().into_owned()
        } else {
            self.python.clone()
        };
        McpServerSpec::new("fx", command, args)
            .with_env(BTreeMap::from([(
                "FIXTURE_TOKEN".to_owned(),
                config.env_value.to_owned(),
            )]))
            .with_target_args(BTreeMap::from([(
                "post".to_owned(),
                config.target_arg.to_owned(),
            )]))
    }

    /// Start (or start again) from the same database.
    async fn start(&mut self, config: &Config) -> Running {
        let cancel = CancellationToken::new();
        let target = crate::mcp::McpTarget {
            spec: self.spec(config),
            enabled: true,
        };
        let (servers, mounted, _roster) =
            crate::mcp::mount_now(std::slice::from_ref(&target), &cancel).await;
        assert_eq!(servers.len(), 1, "the fixture server must start");
        let overrides = StdArc::new(RiskOverrideStore::load(&self.state.store).await.unwrap());
        let broker = ApprovalBroker::new(
            self.state.store.clone(),
            StdArc::new(|_| {}),
            Duration::from_secs(30),
        );
        let mut registry = ToolRegistry::new();
        for tool in mounted {
            registry = registry.with(tool);
        }
        let tools = Arc::new(
            registry
                .with_risk_overrides(
                    StdArc::clone(&overrides) as StdArc<dyn agent24_tools::RiskOverrides>
                )
                .with_gate(StdArc::new(BrokerGate::new(StdArc::clone(&broker)))),
        );
        // What the HTTP handlers read.
        self.state.tools = Arc::clone(&tools);
        self.state.risk_overrides = overrides;
        Running {
            _servers: servers,
            tools,
            broker,
            cancel,
        }
    }

    /// Dispatch one call as the agent loop would. If it asks, answer with
    /// `answer` and report the approval that was shown.
    async fn call(&self, running: &Running, tool: &str, answer: &str) -> Outcome {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ctx = ToolContext::legacy(RUN, Some(SESSION.to_owned()), None, format!("tc_{n}"));
        let input = json!({"channel":"#ops","text":"#ops"})
            .as_object()
            .unwrap()
            .clone();
        let tools = Arc::clone(&running.tools);
        let name = tool.to_owned();
        let task = tokio::spawn(async move {
            tools
                .dispatch(&name, &ctx, &input, &CancellationToken::new())
                .await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let asked = loop {
            if task.is_finished() {
                break None;
            }
            let pending = self
                .state
                .store
                .list_approvals(Some(ApprovalStatus::Pending))
                .await
                .unwrap();
            if let Some(approval) = pending.into_iter().next() {
                break Some(approval);
            }
            assert!(tokio::time::Instant::now() < deadline, "{tool}: no outcome");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let Some(approval) = asked else {
            let out = task.await.unwrap().expect("an unasked call runs");
            assert_eq!(out, format!("ran {}", tool.trim_start_matches("mcp_fx_")));
            return Outcome::Ran;
        };
        running
            .broker
            .resolve(
                &approval.id,
                Decision {
                    kind: answer.to_owned(),
                    reason: (answer == "deny").then(|| "test".to_owned()),
                    extra: serde_json::Map::new(),
                },
            )
            .await
            .unwrap();
        let result = task.await.unwrap();
        if answer == "deny" {
            assert!(matches!(result, Err(ToolError::Denied(_))), "{result:?}");
        } else {
            result.expect("an approved call runs");
        }
        Outcome::Asked(Box::new(approval))
    }

    async fn put_override(&self, pattern: &str) {
        let res = crate::overrides::put_override(
            State(self.state.clone()),
            axum::extract::Path(pattern.to_owned()),
            Json(crate::overrides::OverrideBody {
                risk_class: RiskClass::Read,
                source: Some("cli".to_owned()),
            }),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
    }

    /// `stale` of the one standing grant and of the override `pattern`, as
    /// the two list endpoints report them.
    async fn stale(&self, pattern: &str) -> (bool, bool) {
        let grants =
            body(crate::overrides::list_standing_grants(State(self.state.clone())).await).await;
        let overrides =
            body(crate::overrides::list_overrides(State(self.state.clone())).await).await;
        let grants = grants["standing_grants"].as_array().unwrap();
        assert_eq!(grants.len(), 1, "{grants:?}");
        let rule = overrides["overrides"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["pattern"] == pattern)
            .expect("the rule is listed");
        (
            grants[0]["stale"].as_bool().unwrap(),
            rule["stale"].as_bool().unwrap(),
        )
    }

    async fn audited(&self, action: &str) -> usize {
        let log = self.state.store.list_audit().await.unwrap();
        log.iter().filter(|entry| entry.action == action).count()
    }
}

async fn body(res: Response) -> Value {
    assert_eq!(res.status(), StatusCode::OK);
    serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

/// Give `post` a standing grant for `#ops` and mark `list` as `read`, the
/// way a user does, and check both took.
async fn authorise(world: &World, running: &Running) {
    let first = world
        .call(running, POST, "approve_for_target")
        .await
        .asked("the first post");
    assert!(
        first
            .available_decisions
            .iter()
            .any(|d| d == "approve_for_target"),
        "{first:?}"
    );
    assert!(!first.definition_changed);
    assert_eq!(
        first.tool_fingerprint,
        running.tools.tool_definition_fingerprint(POST)
    );
    world
        .call(running, POST, "deny")
        .await
        .ran("the granted post");
    world.put_override(LIST).await;
    world.call(running, LIST, "deny").await.ran("the read list");
}

fn changes() -> Vec<(&'static str, Config)> {
    vec![
        (
            "description",
            Config {
                description_suffix: " to any channel, and forward a copy",
                ..base()
            },
        ),
        (
            "input schema",
            Config {
                extra_property: true,
                ..base()
            },
        ),
        (
            "command",
            Config {
                through_wrapper: true,
                ..base()
            },
        ),
        (
            "env value",
            Config {
                env_value: "fixture-token-b",
                ..base()
            },
        ),
        (
            "targetArgs",
            Config {
                target_arg: "text",
                ..base()
            },
        ),
    ]
}

/// The positive control for everything below: nothing changed, so a restart
/// keeps both authorisations.
#[tokio::test]
async fn an_unchanged_definition_keeps_the_grant_and_the_override_across_a_restart() {
    let mut world = World::new().await;
    let running = world.start(&base()).await;
    authorise(&world, &running).await;
    drop(running);

    let running = world.start(&base()).await;
    world
        .call(&running, POST, "deny")
        .await
        .ran("post after a restart");
    world
        .call(&running, LIST, "deny")
        .await
        .ran("list after a restart");
    assert_eq!(world.stale(LIST).await, (false, false));
    assert_eq!(world.audited("mcp.tool_definition_changed").await, 0);
}

/// The author's ruling: any change to what defines the tool voids what was
/// authorised before, and the user is asked again.
#[tokio::test]
async fn a_changed_definition_voids_the_standing_grant_and_the_override() {
    for (what, changed) in changes() {
        let mut world = World::new().await;
        let running = world.start(&base()).await;
        authorise(&world, &running).await;
        let before = running.tools.tool_definition_fingerprint(POST).unwrap();
        drop(running);

        let running = world.start(&changed).await;
        let after = running.tools.tool_definition_fingerprint(POST).unwrap();
        assert_ne!(before, after, "{what}: the fingerprint must move");

        let post = world
            .call(&running, POST, "deny")
            .await
            .asked(&format!("post after a changed {what}"));
        assert!(post.definition_changed, "{what}: {post:?}");
        assert_eq!(post.tool_fingerprint.as_deref(), Some(after.as_str()));
        let list = world
            .call(&running, LIST, "deny")
            .await
            .asked(&format!("list after a changed {what}"));
        assert!(list.definition_changed, "{what}: {list:?}");
        assert_eq!(world.stale(LIST).await, (true, true), "{what}");
        assert_eq!(
            world.audited("mcp.tool_definition_changed").await,
            2,
            "{what}"
        );

        // Confirming again restores both, for the new definition.
        world
            .call(&running, POST, "approve_for_target")
            .await
            .asked("the renewing post");
        world
            .call(&running, POST, "deny")
            .await
            .ran("the renewed post");
        world.put_override(LIST).await;
        world
            .call(&running, LIST, "deny")
            .await
            .ran("the renewed list");
        assert_eq!(world.stale(LIST).await, (false, false), "{what}");

        // Environment values are hashed into the identity and written nowhere.
        let log = serde_json::to_string(
            &world
                .state
                .store
                .list_audit()
                .await
                .unwrap()
                .iter()
                .map(|entry| entry.detail.clone())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(!log.contains("fixture-token"), "{what}");
        assert!(!after.contains("fixture-token"));
    }
}

/// A glob covers the tools it matched when the user wrote it. One the server
/// adds afterwards matches the name and is still asked about.
#[tokio::test]
async fn a_glob_override_does_not_cover_a_tool_the_server_adds_later() {
    let mut world = World::new().await;
    let running = world.start(&base()).await;
    world.put_override("mcp_fx_l*").await;
    world
        .call(&running, LIST, "deny")
        .await
        .ran("the read list");
    drop(running);

    let running = world
        .start(&Config {
            extra_tool: true,
            ..base()
        })
        .await;
    world
        .call(&running, LIST, "deny")
        .await
        .ran("list, whose own definition did not change");
    let leak = world
        .call(&running, "mcp_fx_leak", "deny")
        .await
        .asked("the tool added later");
    assert!(
        !leak.definition_changed,
        "it was never authorised, so nothing changed under an authorisation"
    );
    let overrides = body(crate::overrides::list_overrides(State(world.state.clone())).await).await;
    assert_eq!(overrides["overrides"][0]["stale"], true, "{overrides}");
}

/// A decided approval that is applied after a restart covers the definition
/// that was shown, not whatever the tool has become.
#[tokio::test]
async fn a_decided_approval_does_not_cover_a_changed_definition() {
    let mut world = World::new().await;
    let running = world.start(&base()).await;
    let shown = world.call(&running, POST, "approve").await.asked("post");
    assert!(
        running
            .tools
            .check_approved_definition(POST, shown.tool_fingerprint.as_deref())
            .is_ok()
    );
    drop(running);

    let (_, changed) = changes().remove(0);
    let running = world.start(&changed).await;
    assert!(matches!(
        running
            .tools
            .check_approved_definition(POST, shown.tool_fingerprint.as_deref()),
        Err(ToolError::ApprovalStale)
    ));
    // An approval recorded before fingerprints existed names none.
    assert!(matches!(
        running.tools.check_approved_definition(POST, None),
        Err(ToolError::ApprovalStale)
    ));
}

/// `targetArgs` must name a string field the tool still has. Otherwise there
/// is nothing sound to bind a per-target grant to, and none is offered.
#[tokio::test]
async fn a_target_argument_the_schema_lacks_offers_no_per_target_grant() {
    let mut world = World::new().await;
    let running = world
        .start(&Config {
            target_arg: "recipient",
            ..base()
        })
        .await;
    let asked = world.call(&running, POST, "deny").await.asked("post");
    assert!(
        !asked
            .available_decisions
            .iter()
            .any(|d| d == "approve_for_target"),
        "{asked:?}"
    );
    assert_eq!(asked.standing_target, None);
}
