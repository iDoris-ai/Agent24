#![allow(clippy::unwrap_used)]

use super::*;
use crate::capabilities::first_party::test_peer;
use crate::enroll_api::{BridgeRole, EnrollAuthority, EnrolledPeer, IssuedToken};
use agent24_models::router::{ModelRouter, Tier};
use agent24_models::{CompletionRequest, CompletionResponse, ModelError, ModelProvider, Msg};
use agent24_protocol::Model as ModelInfo;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{Message as Frame, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Default)]
struct Model {
    entered: Notify,
    resume: Notify,
}

#[async_trait::async_trait]
impl ModelProvider for Model {
    fn name(&self) -> &str {
        "acp-test"
    }

    async fn complete(
        &self,
        request: &CompletionRequest,
        _: &CancellationToken,
    ) -> Result<CompletionResponse, ModelError> {
        if request.messages.last().and_then(|m| m.content.as_deref()) == Some("wait") {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        Ok(CompletionResponse {
            message: Msg::assistant(Some("pong".into()), vec![]),
            usage: Default::default(),
            model_id: None,
        })
    }

    async fn models(&self, _: &CancellationToken) -> Result<Vec<ModelInfo>, ModelError> {
        Ok(vec![])
    }
}

struct Fixture {
    state: AppState,
    addr: std::net::SocketAddr,
    peer: EnrolledPeer,
    bridge: IssuedToken,
    shell: IssuedToken,
    model: Arc<Model>,
}

impl Fixture {
    async fn new() -> Self {
        let model = Arc::new(Model::default());
        let router = ModelRouter::with_defaults(vec![(model.clone(), Tier::Local)]);
        let mut state = crate::server::tests::state_with_router(Arc::new(router)).await;
        state.enable_capability_auth(CapabilityStore::new("g"));
        let authority = state.first_party.as_ref().unwrap();
        let mut peer = test_peer("g");
        let shell = authority.issue(&peer).unwrap();
        peer.bridge = Some(BridgeRole::Acp);
        peer.conn_id = "bridge".into();
        let bridge = authority.issue(&peer).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::server::build_router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            addr,
            peer,
            bridge,
            shell,
            model,
        }
    }

    async fn subscribe(&self, token: &IssuedToken, query: &str) -> Socket {
        let mut req = format!("ws://{}/api/v1/events{query}", self.addr)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", token.secret.as_str()).parse().unwrap(),
        );
        connect_async(req).await.unwrap().0
    }

    async fn post(&self, token: &IssuedToken, path: &str, body: Value) -> String {
        let response = reqwest::Client::new()
            .post(format!("http://{}/api/v1/{path}", self.addr))
            .bearer_auth(token.secret.as_str())
            .json(&body)
            .send()
            .await
            .unwrap();
        let reply: Value = response.error_for_status().unwrap().json().await.unwrap();
        reply["id"].as_str().unwrap().to_owned()
    }

    async fn run(&self, token: &IssuedToken, prompt: &str) -> String {
        let id = self
            .post(token, "sessions", json!({"channel":"creative"}))
            .await;
        let body = json!({"session_id":id, "prompt":prompt});
        self.post(token, "runs", body).await
    }

    async fn peer_runs(&self, token: &IssuedToken, suffix: &str, status: StatusCode) -> Value {
        let response = reqwest::Client::new()
            .get(format!("http://{}/api/v1/peer/runs{suffix}", self.addr))
            .bearer_auth(token.secret.as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        response.json().await.unwrap()
    }

    async fn held_run(&self) -> String {
        let id = self.run(&self.bridge, "wait").await;
        tokio::time::timeout(Duration::from_secs(5), self.model.entered.notified())
            .await
            .unwrap();
        id
    }

    async fn observe_run(&self, token: &IssuedToken) {
        let mut ws = self.subscribe(&self.shell, "").await;
        let id = self.run(token, "ping").await;
        assert!(matches!(next(&mut ws).await.body, EventBody::RunStarted(d) if d.run_id == id));
        assert!(matches!(next(&mut ws).await.body, EventBody::ModelDelta(d) if d.run_id == id));
        assert!(matches!(next(&mut ws).await.body, EventBody::RunCompleted(d) if d.run_id == id));
    }

    fn global(&self, id: &str) {
        self.state
            .events
            .broadcast(EventBody::Module(agent24_protocol::ModuleEventPayload {
                module: "test".into(),
                kind: "test.update".into(),
                payload: json!({"run_id":id}).as_object().unwrap().clone(),
            }));
    }

    async fn finish(&self, ws: &mut Socket, id: &str) {
        self.model.resume.notify_one();
        Self::expect_output(ws, id).await;
    }

    async fn expect_output(ws: &mut Socket, id: &str) {
        let delta = next(ws).await;
        assert_eq!(delta.seq, 0);
        assert!(
            matches!(&delta.body, EventBody::ModelDelta(d) if d.run_id == id && d.text == "pong"),
            "{delta:?}"
        );
        let done = next(ws).await;
        assert_eq!(done.seq, 1);
        assert!(
            matches!(&done.body, EventBody::RunCompleted(d) if d.run_id == id && d.output.text == "pong"),
            "{done:?}"
        );
    }
}

async fn next(ws: &mut Socket) -> Event {
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

#[tokio::test]
async fn peer_runs_are_private_to_each_bridge_across_renewals() {
    let f = Fixture::new().await;
    let authority = f.state.first_party.as_ref().unwrap();
    let mut peer = f.peer.clone();
    peer.bridge = Some(BridgeRole::Mcp);
    peer.conn_id = "mcp-a".into();
    let a = authority.issue(&peer).unwrap();
    let mut other = peer.clone();
    other.conn_id = "mcp-b".into();
    let b = authority.issue(&other).unwrap();
    let host = f.run(&f.shell, "host").await;
    let acp = f.run(&f.bridge, "acp").await;
    let first = f.post(&a, "runs", json!({"prompt":"first"})).await;
    let second = f.post(&b, "runs", json!({"prompt":"second"})).await;
    let all = f.peer_runs(&f.shell, "", StatusCode::OK).await;
    assert_eq!(all["runs"].as_array().unwrap().len(), 4);

    for (token, own, hidden) in [
        (&a, &first, [&second, &acp, &host]),
        (&b, &second, [&first, &acp, &host]),
        (&f.bridge, &acp, [&first, &second, &host]),
    ] {
        let detail = f.peer_runs(token, &format!("/{own}"), StatusCode::OK).await;
        assert_eq!(detail["id"], *own);
        for id in hidden {
            f.peer_runs(token, &format!("/{id}"), StatusCode::NOT_FOUND)
                .await;
        }
        if own != &acp {
            let list = f.peer_runs(token, "", StatusCode::OK).await;
            assert_eq!(list["runs"].as_array().unwrap().len(), 1);
            assert_eq!(list["runs"][0]["id"], *own);
        }
    }
    let renewed = authority.renew(&peer, &a.token_id).unwrap();
    let list = f.peer_runs(&renewed, "", StatusCode::OK).await;
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    assert_eq!(list["runs"][0]["id"], first);
    f.peer_runs(&renewed, &format!("/{first}"), StatusCode::OK)
        .await;
    f.peer_runs(&renewed, &format!("/{second}"), StatusCode::NOT_FOUND)
        .await;
}

#[tokio::test]
async fn an_acp_bridge_receives_events_only_for_runs_it_created() {
    let f = Fixture::new().await;
    let mut ws = f.subscribe(&f.bridge, "").await;
    let own = f.held_run().await;
    f.observe_run(&f.shell).await;
    f.finish(&mut ws, &own).await;
}

#[tokio::test]
async fn an_acp_bridge_does_not_receive_global_events() {
    let f = Fixture::new().await;
    let own = f.held_run().await;
    let mut ws = f.subscribe(&f.bridge, "").await;
    f.global(&own);
    f.finish(&mut ws, &own).await;
}

#[tokio::test]
async fn a_bridge_cannot_widen_its_event_filter() {
    let f = Fixture::new().await;
    let mut other = f.peer.clone();
    other.conn_id = "other".into();
    let other = f.state.first_party.as_ref().unwrap().issue(&other).unwrap();
    let mut ws = f.subscribe(&f.bridge, "?run_id=*&all=true").await;
    ws.send(Frame::Text(json!({"all":true}).to_string()))
        .await
        .unwrap();
    f.observe_run(&other).await;
    let own = f.held_run().await;
    f.finish(&mut ws, &own).await;
}

#[tokio::test]
async fn a_shell_still_receives_all_events() {
    let f = Fixture::new().await;
    let mut ws = f.subscribe(&f.shell, "").await;
    f.global("none");
    assert!(matches!(next(&mut ws).await.body, EventBody::Module(_)));
    f.observe_run(&f.bridge).await;
}

#[tokio::test]
async fn a_bridge_keeps_only_its_runs_after_renewal() {
    let f = Fixture::new().await;
    let mut existing = f.subscribe(&f.bridge, "").await;
    let own = f.held_run().await;
    let authority = f.state.first_party.as_ref().unwrap();
    let mut other_peer = f.peer.clone();
    other_peer.conn_id = "other".into();
    let other = authority.issue(&other_peer).unwrap();
    let renewed = authority.renew(&f.peer, &f.bridge.token_id).unwrap();
    let mut ws = f.subscribe(&renewed, "").await;
    f.observe_run(&other).await;
    f.finish(&mut ws, &own).await;
    Fixture::expect_output(&mut existing, &own).await;
    authority.revoke(&f.peer, &renewed.token_id);
    let closed = tokio::time::timeout(Duration::from_secs(5), existing.next())
        .await
        .unwrap();
    assert!(matches!(closed, Some(Ok(Frame::Close(_)))));
}

/// `POST /runs/{id}/cancel` as `token`, returning the HTTP status.
async fn cancel(f: &Fixture, token: &IssuedToken, id: &str) -> StatusCode {
    reqwest::Client::new()
        .post(format!("http://{}/api/v1/runs/{id}/cancel", f.addr))
        .bearer_auth(token.secret.as_str())
        .send()
        .await
        .unwrap()
        .status()
}

/// The run's status as the host shell reads it.
async fn status(f: &Fixture, id: &str) -> String {
    let run: Value = reqwest::Client::new()
        .get(format!("http://{}/api/v1/runs/{id}", f.addr))
        .bearer_auth(f.shell.secret.as_str())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    run["status"].as_str().unwrap().to_owned()
}

async fn held(f: &Fixture, token: &IssuedToken) -> String {
    let id = f.post(token, "runs", json!({"prompt":"wait"})).await;
    tokio::time::timeout(Duration::from_secs(5), f.model.entered.notified())
        .await
        .unwrap();
    id
}

async fn ends_cancelled(f: &Fixture, id: &str) {
    for _ in 0..250 {
        if status(f, id).await == "cancelled" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run {id} is {}, not cancelled", status(f, id).await);
}

/// The body of a cancel answer.
async fn cancel_body(f: &Fixture, token: &IssuedToken, id: &str) -> Value {
    reqwest::Client::new()
        .post(format!("http://{}/api/v1/runs/{id}/cancel", f.addr))
        .bearer_auth(token.secret.as_str())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// A bridge reads runs only through the peer view, which withholds content.
/// Its cancel answer carries the id and status and nothing else, also when the
/// run had already ended; the host shell still gets the whole run.
#[tokio::test]
async fn a_bridge_cancel_answer_carries_no_run_content() {
    let f = Fixture::new().await;
    let own = f.held_run().await;

    let first = cancel_body(&f, &f.bridge, &own).await;
    ends_cancelled(&f, &own).await;
    let again = cancel_body(&f, &f.bridge, &own).await; // already ended
    for body in [&first, &again] {
        let mut keys: Vec<_> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["id", "status"], "{body}");
        assert_eq!(body["id"], own.as_str());
    }
    assert_eq!(again["status"], "cancelled");

    let host = cancel_body(&f, &f.shell, &own).await;
    assert!(
        host.get("input").is_some(),
        "the host shell reads the whole run: {host}"
    );
}

/// A bridge may cancel a run it started and nothing else: another bridge's
/// run, the host's run and an unknown id all answer 404 and stay untouched.
#[tokio::test]
async fn a_bridge_cancels_only_the_runs_it_started() {
    let f = Fixture::new().await;
    let mut peer = f.peer.clone();
    peer.bridge = Some(BridgeRole::Mcp);
    peer.conn_id = "mcp-a".into();
    let a = f.state.first_party.as_ref().unwrap().issue(&peer).unwrap();
    let own = held(&f, &a).await;
    let theirs = f.held_run().await; // the ACP bridge's
    let hosts = held(&f, &f.shell).await;

    for id in [theirs.as_str(), hosts.as_str(), "run_missing"] {
        assert_eq!(cancel(&f, &a, id).await, StatusCode::NOT_FOUND, "{id}");
    }
    assert_eq!(status(&f, &theirs).await, "running");
    assert_eq!(status(&f, &hosts).await, "running");
    assert_eq!(status(&f, &own).await, "running");

    assert_eq!(cancel(&f, &a, &own).await, StatusCode::ACCEPTED);
    ends_cancelled(&f, &own).await;
    assert_eq!(status(&f, &theirs).await, "running");
    assert_eq!(status(&f, &hosts).await, "running");

    // The ACP role has the same right over its own run, and the host shell
    // still cancels any run.
    assert_eq!(cancel(&f, &f.bridge, &own).await, StatusCode::NOT_FOUND);
    assert_eq!(cancel(&f, &f.bridge, &theirs).await, StatusCode::ACCEPTED);
    ends_cancelled(&f, &theirs).await;
    assert_eq!(cancel(&f, &f.shell, &hosts).await, StatusCode::ACCEPTED);
    ends_cancelled(&f, &hosts).await;
}
