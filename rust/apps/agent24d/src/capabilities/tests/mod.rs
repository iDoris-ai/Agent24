#![allow(
    clippy::unwrap_used,
    reason = "fixed capability test fixtures intentionally panic on impossible setup failures"
)]

use super::*;
use std::time::Duration;

pub(super) fn host(store: &CapabilityStore) -> MintedCapability {
    store
        .mint_product_host("host-1", Duration::from_secs(300), 100)
        .unwrap()
}

/// A principal-scoped, non-host token under `host-1` / `sidecar-1`, for
/// the store's generic scope and revocation checks.
pub(super) fn scoped(store: &CapabilityStore) -> MintedCapability {
    store
        .insert(CapabilityClaims {
            first_party: None,
            capability_id: super::token::random_capability_id(),
            audience: Audience::ComponentRuntime,
            component_id: None,
            workspace_id: Some("ws-a".to_owned()),
            attachment_id: Some("att-a".to_owned()),
            principal_id: Some("principal-a".to_owned()),
            daemon_generation: store.daemon_generation().to_owned(),
            host_generation: Some("host-1".to_owned()),
            sidecar_generation: Some("sidecar-1".to_owned()),
            created_at: 100,
            expires_at: 200,
            deadline: None,
            allowed_operations: [
                Operation::ModelsRead,
                Operation::SessionRead,
                Operation::RunRead,
            ]
            .into_iter()
            .collect(),
        })
        .unwrap()
}

mod authority;
mod lifecycle;
mod route_policy;
mod token;
