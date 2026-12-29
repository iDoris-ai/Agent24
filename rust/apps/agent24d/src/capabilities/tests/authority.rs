use super::super::*;
use super::{host, scoped};

#[test]
fn host_has_full_authority() {
    let store = CapabilityStore::new("daemon-1");
    let minted = host(&store);
    assert!(
        store
            .validate(
                minted.token(),
                Operation::ApprovalDecision,
                &Resource::global(),
                101
            )
            .is_ok()
    );
}

#[test]
fn scoped_operations_and_default_deny() {
    let store = CapabilityStore::new("daemon-1");
    let scoped = scoped(&store);
    let resource = Resource::session("ws-a", "att-a", "principal-a", "sess-a");
    assert!(
        store
            .validate(scoped.token(), Operation::RunRead, &resource, 101)
            .is_ok()
    );
    assert_eq!(
        store.validate_action(scoped.token(), "approval.decision", &resource, 101),
        Err(CapabilityError::OperationDenied)
    );
}

#[test]
fn models_are_global_but_runs_require_principal_scope() {
    let store = CapabilityStore::new("daemon-1");
    let scoped = scoped(&store);
    assert!(
        store
            .validate(
                scoped.token(),
                Operation::ModelsRead,
                &Resource::global(),
                101
            )
            .is_ok()
    );
    assert_eq!(
        store.validate(scoped.token(), Operation::RunRead, &Resource::global(), 101),
        Err(CapabilityError::ResourceDenied)
    );
}

#[test]
fn workspace_and_principal_are_exactly_scoped() {
    let store = CapabilityStore::new("daemon-1");
    let scoped = scoped(&store);
    assert_eq!(
        store.validate(
            scoped.token(),
            Operation::RunRead,
            &Resource::session("ws-b", "att-a", "principal-a", "sess-a"),
            101,
        ),
        Err(CapabilityError::ResourceDenied)
    );
    assert_eq!(
        store.validate(
            scoped.token(),
            Operation::RunRead,
            &Resource::session("ws-a", "att-a", "principal-b", "sess-a"),
            101,
        ),
        Err(CapabilityError::ResourceDenied)
    );
}
