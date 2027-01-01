//! Capability-mode install of a bundled package while this daemon holds the store.
//!
//! The desktop seals the app, checks each program, generates integrity, and
//! renames that tree into `<data dir>/bundled-install-staging/<name>`. This
//! route takes no path and no command. The name must be a first-party package
//! present in the installer resource directory. Verification of the slot, the signature, and
//! `manifest.name` finishes before any consent row changes. An already
//! installed package is left in place. Tool grants and the kernel consent for
//! this one module are then revoked on the open store, and the same
//! `install_with_policy` writes the package. Offline `agent24 os install` is
//! unchanged.

use std::path::{Path, PathBuf};

use agent24_os_packages::signature::Policy;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::server::{AppState, error_response};

/// Fixed directory under the user's data directory. Not chosen by the request.
pub const STAGING_DIR: &str = "bundled-install-staging";

/// `POST /api/v1/os/{name}/bundled-install`. ModuleAdmin, Elevated.
/// ProductHost calls it directly. A service shell must elevate; the summary
/// is only the allowlisted name. Body is empty or `{}`.
pub async fn bundled_install(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Response {
    if !state.late_board.is_bundled(&name) || name.contains('/') || name.contains("..") {
        return error_response(StatusCode::NOT_FOUND, "not_found", "No v1 route");
    }
    if state.auth_mode != agent24_protocol::state_file::AuthMode::Capabilities {
        return error_response(
            StatusCode::FORBIDDEN,
            "capabilities_required",
            "Online bundled installation requires capabilities mode",
        );
    }
    if !body_is_empty(&body) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "unexpected_body",
            "bundled install takes an empty body",
        );
    }
    let Some(data_dir) = agent24_protocol::state_file::state_dir() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "data_dir_unavailable",
            "the data directory could not be resolved",
        );
    };
    match install_allowlisted(&state, &data_dir, &name).await {
        Reply::Installed(installed) => {
            // File installation has committed. Use the same named authority to activate it.
            // A failed activation stays `installed`: the bytes are in place, so a
            // retry adopts again and does not revoke consent a second time.
            let response =
                crate::late_adopt::adopt(State(state), AxumPath(installed.clone()), Bytes::new())
                    .await;
            if !response.status().is_success() {
                tracing::warn!(module = installed, status = %response.status(), "installed package could not be activated");
            }
            installed_response(&installed, response).await
        }
        Reply::AlreadyInstalled => error_response(
            StatusCode::CONFLICT,
            "already_installed",
            "that package is already installed",
        ),
        Reply::Rejected(message) => {
            error_response(StatusCode::BAD_REQUEST, "source_rejected", &message)
        }
        Reply::ConsentFailed => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "consent_revocation_failed",
            "could not revoke this module's grants",
        ),
        Reply::InstallFailed(message) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "install_failed",
            &message,
        ),
        Reply::Unavailable => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "install_unavailable",
            "could not finish the bundled install",
        ),
    }
}

/// `activation` is `live`, `none` (disabled), `startup` (already mounted),
/// or `retryable` when the package is on disk and activation did not finish.
async fn installed_response(name: &str, response: Response) -> Response {
    let adopt_status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (
        StatusCode::OK,
        axum::Json(json!({
            "status": "installed",
            "name": name,
            "activation": installed_activation(adopt_status, &body),
        })),
    )
        .into_response()
}

fn installed_activation(status: StatusCode, body: &Value) -> &'static str {
    if !status.is_success() {
        return "retryable";
    }
    match body.get("activation").and_then(Value::as_str) {
        Some("none") => "none",
        Some("startup") => "startup",
        Some("live") => "live",
        _ => "retryable",
    }
}

enum Reply {
    Installed(String),
    AlreadyInstalled,
    Rejected(String),
    ConsentFailed,
    InstallFailed(String),
    Unavailable,
}

/// Verify, then revoke this module only, then `install_with_policy`.
async fn install_allowlisted(state: &AppState, data_dir: &Path, name: &str) -> Reply {
    if !state.late_board.is_bundled(name) {
        return Reply::Rejected("package name is not allowed".to_owned());
    }
    let name = name.to_owned();
    let _control = state.os_control.clone().lock_owned().await;
    let data_dir = data_dir.to_path_buf();
    let packages_root = (*state.packages_root).clone();
    let policy = state.os_signature.without_dev();
    let slot_name = name.clone();
    let verified =
        tokio::task::spawn_blocking(move || prepare(&data_dir, &slot_name, &policy)).await;
    let source = match verified {
        Ok(Ok(source)) => source,
        Ok(Err(message)) => return Reply::Rejected(message),
        Err(_) => return Reply::Unavailable,
    };
    match agent24_os_packages::install::package_is_installed(&name, &packages_root) {
        Ok(true) => return Reply::AlreadyInstalled,
        Ok(false) => {}
        Err(error) => return Reply::Rejected(error.to_string()),
    }
    if state.store.invalidate_module_consents(&name).await.is_err() {
        return Reply::ConsentFailed;
    }
    if state.store.delete_kernel_consent(&name).await.is_err() {
        return Reply::ConsentFailed;
    }
    let policy = state.os_signature.without_dev();
    let installed = tokio::task::spawn_blocking(move || {
        agent24_os_packages::install::install_with_policy(&source, &packages_root, &policy)
    })
    .await;
    match installed {
        Ok(Ok(_)) => Reply::Installed(name),
        Ok(Err(agent24_os_packages::install::InstallError::AlreadyInstalled(_))) => {
            Reply::AlreadyInstalled
        }
        Ok(Err(error)) => Reply::InstallFailed(error.to_string()),
        Err(_) => Reply::Unavailable,
    }
}

/// Presence text for a service-mode shell. The name is a bundled path
/// segment. Any other body has no summary, so elevation is refused.
pub(crate) fn elevation_summary(
    name: &str,
    catalog: &crate::late_adopt::BundledCatalog,
) -> Option<String> {
    if !catalog.contains(name) {
        return None;
    }
    Some(format!(
        "install and activate the bundled {name} package from the app staging slot"
    ))
}

pub(crate) fn name_from_install_path<'a>(
    path: &'a str,
    catalog: &crate::late_adopt::BundledCatalog,
) -> Option<&'a str> {
    let name = path
        .strip_prefix("/api/v1/os/")?
        .strip_suffix("/bundled-install")?;
    catalog.contains(name).then_some(name)
}

fn body_is_empty(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed == "{}"
}

/// Read-only. Nothing is revoked and nothing is written under the packages root.
fn prepare(data_dir: &Path, name: &str, policy: &Policy) -> Result<PathBuf, String> {
    let source = checked_slot(data_dir, name)?;
    let manifest = agent24_os_packages::install::source_module_name(&source)
        .map_err(|error| error.to_string())?;
    if manifest != name {
        return Err("manifest name does not match the package".to_owned());
    }
    let yaml =
        std::fs::read_to_string(source.join("domain-os.yml")).map_err(|error| error.to_string())?;
    let parsed =
        agent24_domain::DomainOsManifest::from_yaml(&yaml).map_err(|error| error.to_string())?;
    agent24_os_packages::package_integrity::verify_with_policy(
        &source,
        &parsed,
        &CancellationToken::new(),
        policy,
        agent24_components::sign::VerifyMode::AtRest,
    )
    .map_err(|error| error.to_string())?;
    Ok(source)
}

fn checked_slot(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !real_directory(data_dir) {
        return Err("data directory is not a real directory".to_owned());
    }
    let slot = data_dir.join(STAGING_DIR).join(name);
    match std::fs::symlink_metadata(&slot) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("staged package is not the fixed slot".to_owned())
        }
        Ok(meta) if meta.is_dir() => {
            let root = std::fs::canonicalize(data_dir).map_err(|error| error.to_string())?;
            let canon = std::fs::canonicalize(&slot).map_err(|error| error.to_string())?;
            let expected = root.join(STAGING_DIR).join(name);
            if canon != expected {
                return Err("staged package is not the fixed slot".to_owned());
            }
            Ok(canon)
        }
        _ => Err("staged package is missing".to_owned()),
    }
}

fn real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::Arc;

    use agent24_store::{ConsentSource, HostRiskLevel, KernelConsentRow, ToolPermissionSummary};

    use crate::late_adopt::BundledCatalog;

    fn manifest(name: &str) -> String {
        format!(
            "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
             spawn:\n  command: bin/mod\n"
        )
    }

    fn seal(dir: &std::path::Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("domain-os.yml"), manifest(name)).unwrap();
        agent24_os_packages::test_support::seal_exit_stub(dir, "bin/mod").unwrap();
    }

    fn catalog_of(names: &[&str]) -> (tempfile::TempDir, Arc<BundledCatalog>) {
        let root = tempfile::tempdir().unwrap();
        for name in names {
            seal(&root.path().join(name), name);
        }
        let catalog = Arc::new(BundledCatalog::scan(
            root.path(),
            &agent24_os_packages::test_support::signature_policy(),
        ));
        (root, catalog)
    }

    fn with_bundle(state: &mut AppState, names: &[&str]) -> tempfile::TempDir {
        let (root, catalog) = catalog_of(names);
        state.late_board = Arc::new(crate::late_adopt::LateBoard::new(catalog));
        root
    }

    async fn seeded(state: &AppState, module: &str) {
        state
            .store
            .upsert_kernel_consent(&KernelConsentRow {
                module: module.to_owned(),
                fingerprint: "k=events;o=".into(),
                capabilities: vec!["events".into()],
                team_id: None,
                version: "0.1.0".into(),
                decided_at: "2026-11-18T00:00:00Z".into(),
                expires_at: "2026-12-18T00:00:00Z".into(),
            })
            .await
            .unwrap();
        let summary = ToolPermissionSummary::new(
            module,
            "read_doc",
            "0.1.0",
            ConsentSource::FirstParty,
            Some("docs".into()),
            None,
            None,
            HostRiskLevel::Low,
        );
        state
            .store
            .grant_module_consent(&summary, "2026-11-18T00:00:00Z", "2026-12-18T00:00:00Z")
            .await
            .unwrap();
    }

    async fn tool_still_granted(state: &AppState, module: &str) -> bool {
        let summary = ToolPermissionSummary::new(
            module,
            "read_doc",
            "0.1.0",
            ConsentSource::FirstParty,
            Some("docs".into()),
            None,
            None,
            HostRiskLevel::Low,
        );
        state
            .store
            .lookup_module_consent(
                module,
                "read_doc",
                "0.1.0",
                &summary.scope_fingerprint(),
                "2026-11-18T00:00:00Z",
            )
            .await
            .unwrap()
            .is_authorized()
    }

    #[test]
    fn summary_names_only_packages_in_the_bundle() {
        let (_root, catalog) = catalog_of(&["sin90", "documents"]);
        for name in ["sin90", "documents"] {
            let text = elevation_summary(name, &catalog).unwrap();
            assert!(text.contains(name), "{text}");
            assert_eq!(
                name_from_install_path(&format!("/api/v1/os/{name}/bundled-install"), &catalog),
                Some(name)
            );
        }
        assert!(elevation_summary("other", &catalog).is_none());
        assert!(elevation_summary("sin90/../../tmp", &catalog).is_none());
        assert!(name_from_install_path("/api/v1/os/other/bundled-install", &catalog).is_none());
        assert!(name_from_install_path("/api/v1/os/sin90/adopt", &catalog).is_none());
    }

    #[test]
    fn install_success_keeps_a_disabled_module_disabled_and_a_failed_activation_retryable() {
        let live = json!({"status": "registered", "activation": "live"});
        assert_eq!(installed_activation(StatusCode::OK, &live), "live");
        let disabled = json!({"status": "disabled", "activation": "none"});
        assert_eq!(installed_activation(StatusCode::OK, &disabled), "none");
        let startup = json!({"status": "already_mounted", "activation": "startup"});
        assert_eq!(installed_activation(StatusCode::OK, &startup), "startup");
        let failed = json!({"error": {"code": "activation_failed"}});
        assert_eq!(
            installed_activation(StatusCode::SERVICE_UNAVAILABLE, &failed),
            "retryable"
        );
        assert_eq!(
            installed_activation(StatusCode::CONFLICT, &json!({})),
            "retryable"
        );
    }

    #[tokio::test]
    async fn a_bad_source_does_not_revoke_or_write() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        let packages = tmp.path().join("packages");
        std::fs::create_dir_all(&packages).unwrap();
        state.packages_root = std::sync::Arc::new(packages);
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "sin90").await;
        let slot = tmp.path().join(STAGING_DIR).join("sin90");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("domain-os.yml"), manifest("sin90")).unwrap();
        let reply = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(
            matches!(reply, Reply::Rejected(_)),
            "unsigned source must be refused"
        );
        assert!(
            state
                .store
                .get_kernel_consent("sin90")
                .await
                .unwrap()
                .is_some()
        );
        assert!(tool_still_granted(&state, "sin90").await);
        assert!(!tmp.path().join("packages").join("sin90").exists());
    }

    #[tokio::test]
    async fn a_manifest_for_another_package_does_not_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        state.packages_root = std::sync::Arc::new(tmp.path().join("packages"));
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "sin90").await;
        seal(&tmp.path().join(STAGING_DIR).join("sin90"), "documents");
        let reply = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(matches!(reply, Reply::Rejected(message) if message.contains("manifest name")));
        assert!(
            state
                .store
                .get_kernel_consent("sin90")
                .await
                .unwrap()
                .is_some()
        );
        assert!(tool_still_granted(&state, "sin90").await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_slot_is_refused_before_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        state.packages_root = std::sync::Arc::new(tmp.path().join("packages"));
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "sin90").await;
        let elsewhere = tmp.path().join("elsewhere");
        seal(&elsewhere, "sin90");
        let parent = tmp.path().join(STAGING_DIR);
        std::fs::create_dir_all(&parent).unwrap();
        std::os::unix::fs::symlink(&elsewhere, parent.join("sin90")).unwrap();
        let reply = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(matches!(reply, Reply::Rejected(_)));
        assert!(
            state
                .store
                .get_kernel_consent("sin90")
                .await
                .unwrap()
                .is_some()
        );
        assert!(tool_still_granted(&state, "sin90").await);
        assert!(!tmp.path().join("packages").join("sin90").exists());
    }

    #[tokio::test]
    async fn an_installed_package_is_not_replaced_or_revoked() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        let packages = tmp.path().join("packages");
        std::fs::create_dir_all(packages.join("sin90")).unwrap();
        std::fs::write(packages.join("sin90").join("keep"), "stay").unwrap();
        state.packages_root = std::sync::Arc::new(packages.clone());
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "sin90").await;
        seal(&tmp.path().join(STAGING_DIR).join("sin90"), "sin90");
        let reply = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(matches!(reply, Reply::AlreadyInstalled));
        assert_eq!(
            std::fs::read_to_string(packages.join("sin90").join("keep")).unwrap(),
            "stay"
        );
        assert!(
            state
                .store
                .get_kernel_consent("sin90")
                .await
                .unwrap()
                .is_some()
        );
        assert!(tool_still_granted(&state, "sin90").await);
    }

    #[tokio::test]
    async fn a_verified_slot_revokes_only_that_module_then_installs() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        let packages = tmp.path().join("packages");
        std::fs::create_dir_all(&packages).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&packages, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        state.packages_root = std::sync::Arc::new(packages.clone());
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90", "documents"]);
        seeded(&state, "sin90").await;
        seeded(&state, "documents").await;
        seal(&tmp.path().join(STAGING_DIR).join("sin90"), "sin90");
        let reply = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(matches!(reply, Reply::Installed(name) if name == "sin90"));
        assert!(packages.join("sin90").join("domain-os.yml").is_file());
        assert!(
            state
                .store
                .get_kernel_consent("sin90")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!tool_still_granted(&state, "sin90").await);
        assert!(
            state
                .store
                .get_kernel_consent("documents")
                .await
                .unwrap()
                .is_some()
        );
        assert!(tool_still_granted(&state, "documents").await);
        let again = install_allowlisted(&state, tmp.path(), "sin90").await;
        assert!(matches!(again, Reply::AlreadyInstalled));
        assert!(packages.join("sin90").join("domain-os.yml").is_file());
    }

    #[tokio::test]
    async fn a_name_outside_the_bundle_does_not_touch_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "widget").await;
        let reply = install_allowlisted(&state, tmp.path(), "widget").await;
        assert!(matches!(reply, Reply::Rejected(_)));
        assert!(
            state
                .store
                .get_kernel_consent("widget")
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_package_outside_the_bundle_cannot_be_bundled_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::server::tests::state().await;
        state.packages_root = std::sync::Arc::new(tmp.path().join("packages"));
        state.os_signature = agent24_os_packages::test_support::signature_policy();
        let _bundle = with_bundle(&mut state, &["sin90"]);
        seeded(&state, "widget").await;
        seal(&tmp.path().join(STAGING_DIR).join("widget"), "widget");
        let reply = install_allowlisted(&state, tmp.path(), "widget").await;
        assert!(matches!(reply, Reply::Rejected(_)));
        assert!(
            state
                .store
                .get_kernel_consent("widget")
                .await
                .unwrap()
                .is_some()
        );
        assert!(!tmp.path().join("packages").join("widget").exists());
    }

    #[test]
    fn the_body_accepts_only_empty_or_an_empty_object() {
        assert!(body_is_empty(b""));
        assert!(body_is_empty(b"{}"));
        assert!(body_is_empty(b" \n{} \n"));
        assert!(!body_is_empty(br#"{"path":"/tmp/x"}"#));
        assert!(!body_is_empty(br#"{"command":"os install"}"#));
        assert!(!body_is_empty(b"[]"));
    }
}
