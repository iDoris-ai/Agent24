//! CORE-2 AgentEar slice — the seam between the enrolment socket (S1,
//! `enroll_endpoint.rs`) and the first-party token authority (S2,
//! `capabilities/first_party.rs`). See `docs/agent/CORE-2-AGENTEAR-SLICE.md` §3.
//!
//! Frozen interface: S1 and S2 add this file byte-for-byte identical. Change
//! it only in a PR that updates both sides.

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

/// Process start time as the kernel reports it; `(pid, start)` names one
/// process for its whole life, but does not distinguish exec. The identity's
/// audit token binds the executable instance (design D5, §10 R6).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcStart {
    pub sec: u64,
    pub usec: u64,
}

/// How the peer's identity was established (design D5 step 3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityKind {
    MacosSecCode,
}

/// Identity verified by the daemon itself, never taken from the peer's frames.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedIdentity {
    pub kind: IdentityKind,
    /// Code-signing identifier, e.g. `agent24`.
    pub identifier: String,
    pub team_id: String,
    pub executable: std::path::PathBuf,
    /// Captured by the daemon at accept; never supplied on the wire.
    /// None is unsupported and cannot establish a production identity.
    pub audit_token: Option<agent24_os_proc::AuditToken>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeRole {
    Acp,
    Mcp,
}

/// A peer that passed the handshake on one enrolment connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnrolledPeer {
    pub bridge: Option<BridgeRole>,
    pub conn_id: String,
    pub uid: u32,
    pub pid: i32,
    pub start: ProcStart,
    pub identity: VerifiedIdentity,
    pub generation: String,
}

/// A freshly minted first-party token. `secret` leaves the daemon exactly
/// once, in the `enrolled` frame; the authority keeps only its digest.
pub struct IssuedToken {
    pub token_id: String,
    pub secret: zeroize::Zeroizing<String>,
    pub expires_in: u64,
}

impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken")
            .field("token_id", &self.token_id)
            .field("secret", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// The `elevate` frame after framing checks (slice §3.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElevateRequest {
    pub method: String,
    pub path: String,
    /// Lower-case hex SHA-256 of the exact request body (empty body included).
    pub body_sha256: String,
    /// Client-supplied text; logged only, never shown as the summary (D4.1).
    pub client_summary: String,
}

pub struct ElevationGrant {
    pub challenge_id: String,
    pub secret: zeroize::Zeroizing<String>,
    pub expires_in: u64,
}

impl std::fmt::Debug for ElevationGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevationGrant")
            .field("challenge_id", &self.challenge_id)
            .field("secret", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// Wire error codes of slice §3.1; `as_code` is the exact string sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnrollErrorCode {
    IdentityRejected,
    GenerationMismatch,
    UnsupportedVersion,
    BadFrame,
    BridgePoolFull,
    Timeout,
    NotEnrolled,
    PresenceDenied,
    PresenceUnavailable,
    PresenceTimeout,
    NotElevatedOperation,
    UnknownRoute,
    /// K-B3 #1715: a live presence connection is already attached.
    PresenceConflict,
    /// K-B3 #1715: an op of the other role (token ops on the presence
    /// connection, presence ops on a token connection, or `role:"presence"`
    /// outside service mode).
    WrongRole,
    Internal,
}

impl EnrollErrorCode {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::IdentityRejected => "identity_rejected",
            Self::GenerationMismatch => "generation_mismatch",
            Self::UnsupportedVersion => "unsupported_version",
            Self::BadFrame => "bad_frame",
            Self::BridgePoolFull => "bridge_pool_full",
            Self::Timeout => "timeout",
            Self::NotEnrolled => "not_enrolled",
            Self::PresenceDenied => "presence_denied",
            Self::PresenceUnavailable => "presence_unavailable",
            Self::PresenceTimeout => "presence_timeout",
            Self::NotElevatedOperation => "not_elevated_operation",
            Self::UnknownRoute => "unknown_route",
            Self::PresenceConflict => "presence_conflict",
            Self::WrongRole => "wrong_role",
            Self::Internal => "internal",
        }
    }
}

/// Implemented by S2. S1 calls it only after the identity check and the
/// second `(pid, start)` read and original audit token recheck all passed.
/// What `elevation_pending` tells the requester: the challenge it waits on
/// and where the confirmation is shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingElevation {
    pub challenge_id: String,
    pub channel: crate::capabilities::presence::PresenceChannel,
}

impl From<&str> for PendingElevation {
    fn from(challenge_id: &str) -> Self {
        Self {
            challenge_id: challenge_id.to_owned(),
            channel: crate::capabilities::presence::PresenceChannel::Desktop,
        }
    }
}

#[async_trait]
pub trait EnrollAuthority: Send + Sync {
    fn issue(&self, peer: &EnrolledPeer) -> Result<IssuedToken, EnrollErrorCode>;
    /// Remove this connection's token after a failed identity recheck.
    fn revoke(&self, peer: &EnrolledPeer, token_id: &str);
    /// Renew on the original connection only (design §10 R4): the old token
    /// is revoked atomically with the new mint.
    fn renew(&self, peer: &EnrolledPeer, token_id: &str) -> Result<IssuedToken, EnrollErrorCode>;
    /// Runs the D4 challenge and waits for the presence provider. S1 sends
    /// `elevation_pending` through `pending` before the wait begins.
    async fn elevate(
        &self,
        peer: &EnrolledPeer,
        token_id: &str,
        request: ElevateRequest,
        pending: tokio::sync::oneshot::Sender<PendingElevation>,
        cancel: CancellationToken,
    ) -> Result<ElevationGrant, EnrollErrorCode>;
    /// Service mode only: where a `hello{role:"presence"}` connection
    /// attaches (K-B3 #1715). `None` refuses that role with `wrong_role`.
    fn presence_connection(
        &self,
    ) -> Option<std::sync::Arc<crate::presence_service::ServicePresence>> {
        None
    }
}
