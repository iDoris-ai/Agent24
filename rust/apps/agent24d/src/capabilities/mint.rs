use std::collections::BTreeSet;
use std::time::Duration;

use super::MintedCapability;
use super::store::CapabilityStore;
use super::token::random_capability_id;
use super::types::{Audience, CapabilityClaims, CapabilityError, UnixSeconds};

impl CapabilityStore {
    pub fn mint_product_host(
        &self,
        host_generation: impl Into<String>,
        ttl: Duration,
        created_at: UnixSeconds,
    ) -> Result<MintedCapability, CapabilityError> {
        self.insert(CapabilityClaims {
            first_party: None,
            capability_id: random_capability_id(),
            audience: Audience::ProductHost,
            component_id: None,
            workspace_id: None,
            attachment_id: None,
            principal_id: None,
            daemon_generation: self.daemon_generation().to_owned(),
            host_generation: Some(host_generation.into()),
            sidecar_generation: None,
            created_at,
            expires_at: created_at.saturating_add(ttl.as_secs()),
            deadline: None,
            allowed_operations: BTreeSet::new(),
        })
    }
}
