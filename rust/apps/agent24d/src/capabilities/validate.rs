use super::operations::{Operation, ResourceScope};
use super::store::{CapabilityStore, Record};
use super::token::{CapabilityToken, digest};
use super::types::{Authorization, CapabilityError, Resource, UnixSeconds};

impl CapabilityStore {
    pub fn validate(
        &self,
        token: &CapabilityToken,
        operation: Operation,
        resource: &Resource,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        self.with_live_record(token, true, None, |record, epoch| {
            self.validate_record(record, operation, resource, now, epoch)?;
            Ok(Authorization {
                claims: record.claims.clone(),
                epoch,
            })
        })
    }

    /// Same decision as [`Self::validate`] for `GET /api/v1/events`.
    /// `scan_process` pays for bound-process liveness. Callers that already
    /// scanned this token recently pass `false` so a hot event does not
    /// repeat that scan; revocation, expiry, generation, operation, and
    /// resource are still checked.
    pub(crate) fn events_subscription_open(
        &self,
        token: &CapabilityToken,
        now: UnixSeconds,
        scan_process: bool,
        held_runs: Option<&crate::events::BridgeRuns>,
    ) -> Result<Option<crate::events::BridgeRuns>, CapabilityError> {
        self.with_live_record(token, scan_process, held_runs, |record, epoch| {
            self.validate_record(
                record,
                Operation::EventsRead,
                &Resource::global(),
                now,
                epoch,
            )?;
            Ok(record.bridge_runs.clone())
        })
    }

    fn with_live_record<T>(
        &self,
        token: &CapabilityToken,
        scan_process: bool,
        held_runs: Option<&crate::events::BridgeRuns>,
        body: impl FnOnce(&Record, u64) -> Result<T, CapabilityError>,
    ) -> Result<T, CapabilityError> {
        let digest = digest(token);
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| CapabilityError::Unauthorized)?;
        // Only a previously authenticated ACP socket holds this exact set.
        // Renewal moves it to the new row. New requests must still present
        // the current bearer, and all checks below apply to the live row.
        let (digest, record) = state
            .records
            .get_key_value(&digest)
            .or_else(|| {
                let held = held_runs?;
                state.records.iter().find(|(_, row)| {
                    row.bridge_runs
                        .as_ref()
                        .is_some_and(|runs| runs.same_bridge(held))
                })
            })
            .ok_or(CapabilityError::Unauthorized)?;
        let digest = *digest;
        if scan_process && !process_live(record) {
            let id = record.claims.capability_id.clone();
            state.records.remove(&digest);
            state.ids.remove(&id);
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.shared.changed.send(state.epoch);
            return Err(CapabilityError::Unauthorized);
        }
        let record = state
            .records
            .get(&digest)
            .ok_or(CapabilityError::Unauthorized)?;
        let epoch = state.epoch;
        body(record, epoch)
    }

    pub fn validate_bearer(
        &self,
        bearer: &str,
        operation: Operation,
        resource: &Resource,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        let token = CapabilityToken::parse_bearer(bearer)?;
        self.validate(&token, operation, resource, now)
    }

    /// Bearer is known, unrevoked, unexpired, and for this daemon.
    /// Operation and resource are not checked.
    pub fn authenticate_bearer(
        &self,
        bearer: &str,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        let token = CapabilityToken::parse_bearer(bearer)?;
        let digest = digest(&token);
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| CapabilityError::Unauthorized)?;
        let record = state
            .records
            .get(&digest)
            .ok_or(CapabilityError::Unauthorized)?;
        if !process_live(record) {
            let id = record.claims.capability_id.clone();
            state.records.remove(&digest);
            state.ids.remove(&id);
            state.epoch = state.epoch.wrapping_add(1);
            let _ = self.shared.changed.send(state.epoch);
            return Err(CapabilityError::Unauthorized);
        }
        let record = state
            .records
            .get(&digest)
            .ok_or(CapabilityError::Unauthorized)?;
        if record.revoked {
            return Err(CapabilityError::Revoked);
        }
        if record.claims.daemon_generation != *self.daemon_generation {
            return Err(CapabilityError::StaleGeneration);
        }
        if record.expired(now) {
            return Err(CapabilityError::Expired);
        }
        Ok(Authorization {
            claims: record.claims.clone(),
            epoch: state.epoch,
        })
    }

    /// Claims when this bearer is a `ComponentRuntime` row already in the store.
    /// Revoked, expired, and stale rows are included. An unknown bearer is
    /// `None`, so a rejection audit cannot be filled by guessing tokens.
    pub(crate) fn known_component_bearer(&self, bearer: &str) -> Option<Authorization> {
        let token = CapabilityToken::parse_bearer(bearer).ok()?;
        let digest = digest(&token);
        let state = self.shared.state.lock().ok()?;
        let record = state.records.get(&digest)?;
        if record.claims.audience != super::Audience::ComponentRuntime {
            return None;
        }
        Some(Authorization {
            claims: record.claims.clone(),
            epoch: state.epoch,
        })
    }

    /// 404 and 405 must not reveal the route table to a missing, unknown, or
    /// revoked token. This is [`Self::authenticate_bearer`] without the claims.
    pub fn require_live_bearer(
        &self,
        bearer: &str,
        now: UnixSeconds,
    ) -> Result<(), CapabilityError> {
        self.authenticate_bearer(bearer, now).map(|_| ())
    }

    pub fn validate_action(
        &self,
        token: &CapabilityToken,
        action: &str,
        resource: &Resource,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        let operation = Operation::from_action(action).ok_or(CapabilityError::OperationDenied)?;
        self.validate(token, operation, resource, now)
    }

    pub fn revalidate(
        &self,
        token: &CapabilityToken,
        operation: Operation,
        resource: &Resource,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        self.validate(token, operation, resource, now)
    }

    pub fn revalidate_bearer(
        &self,
        bearer: &str,
        operation: Operation,
        resource: &Resource,
        now: UnixSeconds,
    ) -> Result<Authorization, CapabilityError> {
        self.validate_bearer(bearer, operation, resource, now)
    }

    pub(crate) fn validate_record(
        &self,
        record: &Record,
        operation: Operation,
        resource: &Resource,
        now: UnixSeconds,
        _epoch: u64,
    ) -> Result<(), CapabilityError> {
        if record.revoked {
            return Err(CapabilityError::Revoked);
        }
        if record.claims.daemon_generation != *self.daemon_generation {
            return Err(CapabilityError::StaleGeneration);
        }
        if record.expired(now) {
            return Err(CapabilityError::Expired);
        }
        if record.claims.audience != super::Audience::ProductHost
            && !record.claims.allowed_operations.contains(&operation)
        {
            return Err(CapabilityError::OperationDenied);
        }
        if record.claims.audience != super::Audience::ProductHost {
            let exact = match operation.scope() {
                ResourceScope::Global => resource == &Resource::global(),
                ResourceScope::Principal => {
                    resource.workspace_id.as_deref() == record.claims.workspace_id.as_deref()
                        && resource.attachment_id.as_deref()
                            == record.claims.attachment_id.as_deref()
                        && resource.principal_id.as_deref() == record.claims.principal_id.as_deref()
                }
            };
            if !exact {
                return Err(CapabilityError::ResourceDenied);
            }
        }
        Ok(())
    }
}

pub(crate) fn process_live(record: &Record) -> bool {
    record
        .claims
        .first_party
        .as_ref()
        .is_none_or(|claims| super::first_party::peer_live(&claims.peer))
}
