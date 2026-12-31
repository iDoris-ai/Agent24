#![allow(clippy::unwrap_used, clippy::expect_used)]

include!("package_and_serve.rs");
include!("openapi_gate.rs");
include!("shutdown_and_routes.rs");
include!("module_consent.rs");
include!("host_guard.rs");
include!("registration_gate.rs");
include!("guardian_triggers.rs");
mod embeddings;
mod schedule_sessions;
include!("fallback_dir.rs");
include!("default_model.rs");

pub(crate) fn enable_test_host(state: &mut AppState) -> String {
    let store = crate::capabilities::CapabilityStore::new("daemon-test");
    let host = store
        .mint_product_host(
            "host-test",
            Duration::from_secs(3_600),
            crate::capabilities::unix_now(),
        )
        .unwrap();
    state.enable_capability_auth(store);
    host.into_bearer_parts().0
}
