//! WS event hub — GET /api/v1/events (SPEC-002 §3).
//!
//! Broadcast bus carries `(ts, EventBody)`; each connection keeps its own
//! monotonic `seq` and wraps the envelope at send time. Browser-Origin
//! upgrades are rejected pre-upgrade (403). The shared middleware checks the
//! bearer before this handler. Capability mode checks that same
//! `events.read` / global-resource decision again for the life of the socket:
//! revoke, expiry, generation, and (on a short interval) bound-process death
//! stop delivery and close the socket. The legacy shared token has no revoke
//! or expiry record, so those sockets stay up.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent24_protocol::state_file::AuthMode;
use agent24_protocol::{Event, EventBody};
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use tokio::sync::broadcast;

use crate::capabilities::{CapabilityStore, CapabilityToken, CapabilityWatch};
use crate::server::AppState;

/// How often an open capability subscription pays for bound-process liveness.
/// Revoke, expiry, and a missing row are checked on every event without this
/// scan. Idle sockets use the same interval so a dead peer is dropped without
/// waiting for the next broadcast.
const PROCESS_LIVENESS_INTERVAL: Duration = Duration::from_secs(2);

/// A client that never drains its receive buffer must not pin this task
/// forever — bound each send and disconnect on expiry (same treatment as the
/// provider-side request timeouts in B3).
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Outbound bus capacity — sized generously (codex-rs practice) so a briefly
/// slow client survives a turn's burst; laggards get RecvError::Lagged and are
/// disconnected to reconcile via REST (v1 has no replay).
const BUS_CAPACITY: usize = 4096;

/// Run IDs from one enrolled MCP or ACP bridge, shared across renewals.
#[derive(Clone, Default)]
pub(crate) struct BridgeRuns(Arc<Mutex<HashSet<String>>>);

impl BridgeRuns {
    pub(crate) fn same_bridge(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn insert(&self, id: &str) {
        if let Ok(mut runs) = self.0.lock() {
            runs.insert(id.to_owned());
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.0.lock().is_ok_and(|runs| runs.contains(id))
    }

    pub(crate) fn ids(&self) -> HashSet<String> {
        self.0.lock().map(|runs| runs.clone()).unwrap_or_default()
    }

    fn permits(&self, body: &EventBody) -> bool {
        // Only relay_run's inputs. Never infer ownership from a session or module payload.
        let id = match body {
            EventBody::ToolStarted(p) => &p.run_id,
            EventBody::ModelDelta(p) => &p.run_id,
            EventBody::RunCompleted(p) => &p.run_id,
            EventBody::RunFailed(p) => &p.run_id,
            EventBody::RunCancelled(p) => &p.run_id,
            _ => return false,
        };
        self.contains(id)
    }
}

#[derive(Clone)]
pub struct EventsHub {
    tx: broadcast::Sender<(String, EventBody)>,
}

impl Default for EventsHub {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(BUS_CAPACITY);
        Self { tx }
    }
}

impl agent24_agent::EventSink for EventsHub {
    fn emit(&self, body: EventBody) {
        self.broadcast(body);
    }
}

impl EventsHub {
    /// Broadcast an event to all connected clients (no-op with none connected).
    pub fn broadcast(&self, body: EventBody) {
        let ts = agent24_core::util::now_iso8601();
        let _ = self.tx.send((ts, body));
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<(String, EventBody)> {
        self.tx.subscribe()
    }
}

impl agent24_attach::agentear_timings::AgentEarEventBus for EventsHub {
    fn subscribe(&self) -> broadcast::Receiver<(String, EventBody)> {
        EventsHub::subscribe(self)
    }
}

fn pre_upgrade_receiver(hub: &EventsHub) -> broadcast::Receiver<(String, EventBody)> {
    hub.subscribe()
}

pub async fn ws_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    // Presence check (not truthiness): reject any browser-originated upgrade,
    // including `Origin: null` (SPEC-002 §4)
    if headers.get("origin").is_some() {
        return crate::server::error_response(
            StatusCode::FORBIDDEN,
            "unauthorized",
            "Browser-originated WebSocket upgrades are not allowed",
        );
    }
    let gate = match held_auth(&state, &headers) {
        Ok(gate) => gate,
        Err(err) => return held_auth_response(err),
    };
    // Subscribe before returning the upgrade response. A client can finish the
    // WebSocket handshake before `on_upgrade` begins polling its callback; if
    // the receiver were created inside `client_loop`, a run started immediately
    // after that handshake could broadcast its first (or terminal) event into
    // the gap and the connection would never be able to recover it.
    let rx = pre_upgrade_receiver(&state.events);
    upgrade.on_upgrade(move |socket| client_loop(socket, rx, gate))
}

/// Credential the socket may keep delivering for. The capability arm holds the
/// bearer secret only in memory, inside [`CapabilityToken`]'s zeroizing bytes.
/// It is not logged and not written to the store (the store keeps the digest).
enum HeldAuth {
    /// Legacy shared secret. Middleware already compared it. There is no
    /// capability row to expire, revoke, or bind to a process.
    Legacy,
    Capability {
        store: CapabilityStore,
        token: CapabilityToken,
        watch: CapabilityWatch,
        bridge_runs: Option<BridgeRuns>,
        last_process_scan: tokio::time::Instant,
    },
}

impl HeldAuth {
    fn open(
        store: CapabilityStore,
        token: CapabilityToken,
    ) -> Result<Self, crate::capabilities::CapabilityError> {
        let bridge_runs =
            store.events_subscription_open(&token, crate::capabilities::unix_now(), true, None)?;
        let watch = store.watch();
        Ok(Self::Capability {
            store,
            token,
            watch,
            bridge_runs,
            last_process_scan: tokio::time::Instant::now(),
        })
    }

    /// `force_process_scan` is the idle / interval path. A `false` call still
    /// refuses revoked, expired or wrong-operation rows. An existing ACP
    /// stream follows its own run set across same-connection renewals.
    fn permit(&mut self, force_process_scan: bool) -> bool {
        let Self::Capability {
            store,
            token,
            bridge_runs,
            last_process_scan,
            ..
        } = self
        else {
            return true;
        };
        let scan = force_process_scan || last_process_scan.elapsed() >= PROCESS_LIVENESS_INTERVAL;
        let open = store
            .events_subscription_open(
                token,
                crate::capabilities::unix_now(),
                scan,
                bridge_runs.as_ref(),
            )
            .is_ok();
        if scan {
            *last_process_scan = tokio::time::Instant::now();
        }
        open
    }

    fn recheck_delay(&self) -> Option<Duration> {
        match self {
            Self::Legacy => None,
            Self::Capability {
                last_process_scan, ..
            } => Some(PROCESS_LIVENESS_INTERVAL.saturating_sub(last_process_scan.elapsed())),
        }
    }

    async fn changed(&mut self) {
        match self {
            Self::Legacy => std::future::pending::<()>().await,
            Self::Capability { watch, .. } => {
                let _ = watch.changed().await;
            }
        }
    }
}

enum HeldAuthError {
    Unavailable,
    Unauthorized,
}

fn held_auth(state: &AppState, headers: &HeaderMap) -> Result<HeldAuth, HeldAuthError> {
    match state.auth_mode {
        AuthMode::LegacySingleToken => Ok(HeldAuth::Legacy),
        AuthMode::Capabilities => {
            let Some(store) = state.capabilities.clone() else {
                return Err(HeldAuthError::Unavailable);
            };
            let Some(token) = bearer_capability(headers) else {
                return Err(HeldAuthError::Unauthorized);
            };
            HeldAuth::open(store, token).map_err(|_| HeldAuthError::Unauthorized)
        }
    }
}

fn held_auth_response(err: HeldAuthError) -> Response {
    match err {
        HeldAuthError::Unavailable => crate::server::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "host_authority_unavailable",
            "Capability authority unavailable",
        ),
        HeldAuthError::Unauthorized => crate::server::error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing or invalid bearer token",
        ),
    }
}

/// Parse the bearer into a zeroizing token. The header text is dropped here.
fn bearer_capability(headers: &HeaderMap) -> Option<CapabilityToken> {
    let value = headers.get(header::AUTHORIZATION)?;
    let text = value.to_str().ok()?;
    let bearer = text.strip_prefix("Bearer ")?;
    CapabilityToken::parse_bearer(bearer).ok()
}

async fn idle_after(delay: Option<Duration>) {
    match delay {
        Some(delay) => tokio::time::sleep(delay).await,
        None => std::future::pending::<()>().await,
    }
}

async fn close_unauthorized(socket: &mut WebSocket) {
    tracing::info!("events subscription authorization ended; closing");
    let frame = CloseFrame {
        code: close_code::NORMAL,
        reason: "authorization ended".into(),
    };
    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Close(Some(frame)))).await;
}

async fn client_loop(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<(String, EventBody)>,
    mut gate: HeldAuth,
) {
    let mut seq: u64 = 0;
    loop {
        let delay = gate.recheck_delay();
        tokio::select! {
            biased;
            _ = gate.changed() => {
                if !gate.permit(false) {
                    close_unauthorized(&mut socket).await;
                    break;
                }
            }
            _ = idle_after(delay) => {
                if !gate.permit(true) {
                    close_unauthorized(&mut socket).await;
                    break;
                }
            }
            received = rx.recv() => {
                match received {
                    Ok((ts, body)) => {
                        if !gate.permit(false) {
                            close_unauthorized(&mut socket).await;
                            break;
                        }
                        if let HeldAuth::Capability { bridge_runs: Some(runs), .. } = &gate
                            && !runs.permits(&body)
                        {
                            continue;
                        }
                        let event = Event { v: 1, seq, ts, body };
                        let Ok(text) = serde_json::to_string(&event) else { continue };
                        match tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into())))
                            .await
                        {
                            Ok(Ok(())) => {
                                seq += 1; // only after a successful send — no seq holes
                            }
                            Ok(Err(_)) => break, // client gone
                            Err(_) => {
                                tracing::warn!("events client stalled >{SEND_TIMEOUT:?}, disconnecting");
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("events client lagged by {n}, disconnecting");
                        break; // client must reconcile via REST
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            // Drain client frames so pings/closes are processed
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    Some(Ok(_)) => {} // ignore client payloads (server→client protocol)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[tokio::test]
    async fn broadcast_reaches_subscriber_with_ts() {
        let hub = EventsHub::default();
        let mut rx = hub.subscribe();
        hub.broadcast(EventBody::RunCancelled(
            agent24_protocol::RunCancelledPayload {
                run_id: "run_x".to_owned(),
            },
        ));
        let (ts, body) = rx.recv().await.unwrap();
        assert!(ts.ends_with('Z'));
        assert_eq!(body.wire_type(), "run.cancelled");
    }

    #[tokio::test]
    async fn pre_upgrade_callback_subscription_keeps_event_until_client_loop_receives() {
        let hub = EventsHub::default();
        // Exercise the exact production seam used by `ws_events` before
        // `on_upgrade` is returned.
        let mut rx = pre_upgrade_receiver(&hub);

        // A very fast run may finish after the client handshake but before the
        // upgrade callback is polled. The receiver must already own this event.
        hub.broadcast(EventBody::RunCancelled(
            agent24_protocol::RunCancelledPayload {
                run_id: "run_before_client_loop".to_owned(),
            },
        ));

        let (_ts, body) = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("pre-client-loop event should remain queued")
            .expect("events hub should remain open");
        assert_eq!(
            body,
            EventBody::RunCancelled(agent24_protocol::RunCancelledPayload {
                run_id: "run_before_client_loop".to_owned(),
            })
        );
    }

    /// S2-4b moved the AgentEar timing bridge into `agent24-attach`, whose own
    /// test uses a stand-in bus. This one keeps the daemon's real wiring under
    /// test: `EventsHub`'s `AgentEarEventBus` impl and the shared sink.
    #[tokio::test]
    async fn the_agentear_timing_bridge_records_from_the_real_hub() {
        use crate::timing_recorder::{MemoryTimingSink, TimingSink};
        use agent24_attach::agentear_timings::{AGENTEAR_MODULE, spawn_agentear_timing_bridge};
        use std::sync::Arc;

        let sink = Arc::new(MemoryTimingSink::default());
        let hub = EventsHub::default();
        let _handle = spawn_agentear_timing_bridge(&hub, sink.clone() as Arc<dyn TimingSink>);

        let payload = serde_json::json!({
            "schema": "agentear.event/1",
            "event_id": "evt_1",
            "session_id": "ses_1",
            "seq": 7,
            "type": "turn",
            "payload": {
                "phase": "idle",
                "model": "m",
                "tier": "local",
                "timings": { "record_ms": 300, "total_ms": 3500 }
            }
        });
        hub.broadcast(EventBody::Module(agent24_protocol::ModuleEventPayload {
            module: AGENTEAR_MODULE.to_owned(),
            kind: "agentear.event".to_owned(),
            payload: payload.as_object().unwrap().clone(),
        }));

        let mut recorded = Vec::new();
        for _ in 0..50 {
            recorded = sink.take();
            if recorded.len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(recorded.len(), 2, "one row per *_ms field");
        assert!(recorded.iter().all(|o| o.source == "module:agentear"));
    }

    use crate::capabilities::first_party::{FirstPartyAuthority, TOKEN_TTL, test_peer};
    use crate::capabilities::{Audience, CreativeMintRequest, Operation, Resource, unix_now};
    use crate::enroll_api::EnrollAuthority;
    use axum::http::Method;

    fn host_token(store: &CapabilityStore) -> crate::capabilities::MintedCapability {
        store
            .mint_product_host("host-1", Duration::from_secs(3_600), unix_now())
            .expect("product host")
    }

    fn open_host(store: &CapabilityStore) -> (HeldAuth, crate::capabilities::MintedCapability) {
        let minted = host_token(store);
        let gate =
            HeldAuth::open(store.clone(), minted.token().clone()).expect("host may subscribe");
        (gate, minted)
    }

    fn shell(store: &CapabilityStore, docked: bool) -> crate::enroll_api::IssuedToken {
        let authority = if docked {
            FirstPartyAuthority::new_docked(store.clone())
        } else {
            FirstPartyAuthority::new(store.clone())
        };
        authority
            .issue(&test_peer(store.daemon_generation()))
            .expect("shell")
    }

    fn parse_issued(issued: &crate::enroll_api::IssuedToken) -> CapabilityToken {
        CapabilityToken::parse_bearer(&issued.secret).expect("issued secret is a bearer")
    }

    #[test]
    fn events_route_admits_host_and_full_shell_only() {
        assert_eq!(
            crate::capabilities::required_operation(&Method::GET, "/api/v1/events"),
            Some(Operation::EventsRead)
        );
        assert!(!crate::capabilities::creative_route_permitted(
            &Method::GET,
            "/api/v1/events"
        ));
        assert!(!crate::capabilities::component_route_permitted(
            &Method::GET,
            "/api/v1/events"
        ));

        let store = CapabilityStore::new("daemon-1");
        let host = host_token(&store);
        assert!(
            store
                .validate(
                    host.token(),
                    Operation::EventsRead,
                    &Resource::global(),
                    unix_now()
                )
                .is_ok()
        );

        let issued = shell(&store, false);
        let token = parse_issued(&issued);
        let shell_auth = store
            .validate(
                &token,
                Operation::EventsRead,
                &Resource::global(),
                unix_now(),
            )
            .expect("full shell");
        assert_eq!(shell_auth.claims.audience, Audience::FirstPartyShell);

        let docked = parse_issued(&shell(&store, true));
        assert!(
            store
                .events_subscription_open(&docked, unix_now(), true, None)
                .is_err(),
            "docked shell has no events.read"
        );

        let creative = store
            .mint_creative(
                host.token(),
                CreativeMintRequest::new(
                    "ws-a",
                    "att-a",
                    "principal-a",
                    "sidecar-1",
                    Duration::from_secs(100),
                    unix_now(),
                ),
            )
            .expect("creative");
        assert!(
            store
                .events_subscription_open(creative.token(), unix_now(), false, None)
                .is_err(),
            "creative resource is not the events global resource"
        );
        assert!(HeldAuth::open(store.clone(), creative.token().clone()).is_err());
        assert!(HeldAuth::open(store, docked).is_err());
    }

    #[test]
    fn legacy_subscription_stays_open_without_a_capability_recheck() {
        let mut gate = HeldAuth::Legacy;
        assert!(gate.permit(true));
        assert!(gate.recheck_delay().is_none());
    }

    #[test]
    fn revoke_stops_delivery_without_waiting_for_a_process_scan() {
        let store = CapabilityStore::new("daemon-1");
        let (mut gate, minted) = open_host(&store);
        assert!(store.revoke(minted.token()));
        assert!(!gate.permit(false));
    }

    #[test]
    fn host_expiry_stops_delivery_and_a_live_host_keeps_it() {
        let store = CapabilityStore::new("daemon-1");
        let (mut live, _) = open_host(&store);
        assert!(live.permit(false));

        let (mut gate, minted) = open_host(&store);
        {
            let mut state = store.shared.state.lock().expect("lock");
            let digest = state.ids[minted.id()];
            state
                .records
                .get_mut(&digest)
                .expect("row")
                .claims
                .expires_at = unix_now();
        }
        assert!(!gate.permit(false));
        assert!(live.permit(false));
    }

    #[test]
    fn another_tokens_revoke_does_not_drop_a_live_subscription() {
        let store = CapabilityStore::new("daemon-1");
        let (mut gate, _) = open_host(&store);
        let other = host_token(&store);
        assert!(store.revoke(other.token()));
        assert!(store.epoch() > 0);
        assert!(gate.permit(false));
    }

    #[test]
    fn renewal_keeps_the_new_shell_and_stops_the_retired_one() {
        let store = CapabilityStore::new("daemon-1");
        let authority = FirstPartyAuthority::new(store.clone());
        let peer = test_peer(store.daemon_generation());
        let first = authority.issue(&peer).expect("issue");
        let mut retired = HeldAuth::open(store.clone(), parse_issued(&first)).expect("open");
        let renewed = authority.renew(&peer, &first.token_id).expect("renew");
        assert_ne!(first.token_id, renewed.token_id);
        assert!(!retired.permit(false));
        let mut current = HeldAuth::open(store, parse_issued(&renewed)).expect("renewed open");
        assert!(current.permit(false));
        assert!(current.recheck_delay().is_some());
    }

    #[test]
    fn shell_wall_clock_does_not_expire_but_its_deadline_does() {
        let store = CapabilityStore::new("daemon-1");
        let issued = shell(&store, false);
        let mut gate = HeldAuth::open(store.clone(), parse_issued(&issued)).expect("open");
        {
            let mut state = store.shared.state.lock().expect("lock");
            let digest = state.ids[&issued.token_id];
            let claims = &mut state.records.get_mut(&digest).expect("row").claims;
            claims.expires_at = 0;
        }
        assert!(
            gate.permit(false),
            "shell expiry follows the monotonic deadline"
        );
        {
            let mut state = store.shared.state.lock().expect("lock");
            let digest = state.ids[&issued.token_id];
            let party = state
                .records
                .get_mut(&digest)
                .expect("row")
                .claims
                .first_party
                .as_mut()
                .expect("shell");
            party.deadline = tokio::time::Instant::now() - Duration::from_secs(1);
        }
        assert!(!gate.permit(false));
        assert_eq!(TOKEN_TTL, 3_600);
    }

    #[test]
    fn dead_bound_process_stops_on_the_scan_and_not_on_every_event() {
        let store = CapabilityStore::new("daemon-1");
        let issued = shell(&store, false);
        let mut gate = HeldAuth::open(store.clone(), parse_issued(&issued)).expect("open");
        {
            let mut state = store.shared.state.lock().expect("lock");
            let digest = state.ids[&issued.token_id];
            state
                .records
                .get_mut(&digest)
                .expect("row")
                .claims
                .first_party
                .as_mut()
                .expect("shell")
                .peer
                .pid = i32::MAX;
        }
        assert!(
            gate.permit(false),
            "a fresh scan is not repeated on the next event"
        );
        assert!(!gate.permit(true), "idle recheck sees the dead peer");
    }

    #[test]
    fn stale_generation_stops_delivery() {
        let store = CapabilityStore::new("daemon-1");
        let (mut gate, minted) = open_host(&store);
        {
            let mut state = store.shared.state.lock().expect("lock");
            let digest = state.ids[minted.id()];
            state
                .records
                .get_mut(&digest)
                .expect("row")
                .claims
                .daemon_generation = "other-daemon".into();
        }
        assert!(!gate.permit(false));
    }

    #[tokio::test]
    async fn revoke_wakes_an_idle_subscription() {
        let store = CapabilityStore::new("daemon-1");
        let (mut gate, minted) = open_host(&store);
        tokio::select! {
            biased;
            _ = tokio::time::timeout(Duration::from_millis(200), gate.changed()) => {
                panic!("idle subscription woke before revoke");
            }
            _ = tokio::task::yield_now() => {}
        }
        assert!(store.revoke(minted.token()));
        tokio::time::timeout(Duration::from_secs(1), gate.changed())
            .await
            .expect("revoke wakes the idle subscription");
        assert!(!gate.permit(false));
    }
}

#[cfg(test)]
mod acp;
