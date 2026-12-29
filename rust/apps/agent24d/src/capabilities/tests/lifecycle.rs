use super::super::*;
use super::{host, scoped};
use std::time::Duration;

#[test]
fn host_generation_revoke_covers_children() {
    let store = CapabilityStore::new("daemon-1");
    let _host = host(&store);
    let child = scoped(&store);
    assert_eq!(store.revoke_by_host_generation("host-1"), 2);
    assert_eq!(
        store.validate(
            child.token(),
            Operation::RunRead,
            &Resource::principal("ws-a", "att-a", "principal-a"),
            101,
        ),
        Err(CapabilityError::Revoked)
    );
}

#[test]
fn expiry_is_enforced() {
    let store = CapabilityStore::new("daemon-1");
    let minted = store
        .mint_product_host("host-1", Duration::from_secs(5), 100)
        .unwrap();
    assert!(
        store
            .validate(minted.token(), Operation::RunRead, &Resource::global(), 104)
            .is_ok()
    );
    assert_eq!(
        store.validate(minted.token(), Operation::RunRead, &Resource::global(), 105),
        Err(CapabilityError::Expired)
    );
}

#[test]
fn revoke_changes_epoch_and_stream_revalidation_fails() {
    let store = CapabilityStore::new("daemon-1");
    let minted = host(&store);
    let before = store.epoch();
    assert!(
        store
            .validate(minted.token(), Operation::RunRead, &Resource::global(), 101)
            .is_ok()
    );
    assert!(store.revoke(minted.token()));
    assert!(store.epoch() > before);
    assert_eq!(
        store.revalidate(minted.token(), Operation::RunRead, &Resource::global(), 101),
        Err(CapabilityError::Revoked)
    );
}

#[test]
fn generation_revoke_covers_sidecars() {
    let store = CapabilityStore::new("daemon-1");
    let scoped = scoped(&store);
    assert_eq!(store.revoke_by_sidecar_generation("sidecar-1"), 1);
    assert_eq!(
        store.validate(
            scoped.token(),
            Operation::RunRead,
            &Resource::principal("ws-a", "att-a", "principal-a"),
            101,
        ),
        Err(CapabilityError::Revoked)
    );
}

#[test]
fn token_rotation_preserves_durable_principal_but_changes_token() {
    let store = CapabilityStore::new("daemon-1");
    let first = scoped(&store);
    let second = scoped(&store);
    assert!(first.token() != second.token());
    assert_eq!(first.claims().principal_id, second.claims().principal_id);
    assert!(
        store
            .validate(
                second.token(),
                Operation::SessionRead,
                &Resource::session("ws-a", "att-a", "principal-a", "new-sess"),
                101,
            )
            .is_ok()
    );
}
