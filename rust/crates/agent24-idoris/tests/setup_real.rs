#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#![allow(clippy::unwrap_used)]

use agent24_idoris::{
    IdorisLock,
    download::{DownloadOptions, download_locked_asset},
    install::{Codesign, InstallOptions, install_locked_asset},
    setup::{Role, SetupBudget, run_setup_managed},
};
use tokio_util::sync::CancellationToken;

/// Run manually with A24_IL05_MODEL_ID and A24_IL05_CORE_RESERVED_BYTES set.
/// No oMLX credential is read: the managed engine's key belongs to iDoris.
#[tokio::test]
#[ignore = "requires the signed pinned release, an installed oMLX, and explicit model/core selection"]
async fn real_managed_setup_with_local_omlx() {
    let model = std::env::var("A24_IL05_MODEL_ID").unwrap();
    let core = std::env::var("A24_IL05_CORE_RESERVED_BYTES")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let report = agent24_hw::HardwareReport::from_env(&agent24_hw::SystemProbe::new());
    let budget = SetupBudget::from_report(Some(&report), Some(core)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    // The installer only works inside a components/<id> tree.
    let root = dir.path().join("components/idoris");
    let cancel = CancellationToken::new();
    let lock = IdorisLock::embedded();
    let archive = download_locked_asset(
        lock,
        "aarch64-apple-darwin",
        &root.join("cache"),
        &DownloadOptions::default(),
        &cancel,
    )
    .await
    .unwrap();
    let installed = install_locked_asset(
        lock,
        "aarch64-apple-darwin",
        &archive,
        &InstallOptions::new(
            root.join("install"),
            env!("CARGO_BIN_EXE_idoris-install-child"),
        ),
        Codesign,
        &cancel,
    )
    .await
    .unwrap();
    let result = run_setup_managed(
        &installed,
        &root.join("instances/smoke"),
        &[(Role::Daily, model.clone())],
        Some(budget),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(result.bindings.get(&Role::Daily), Some(&model));
    assert!(result.components_dir.join("omlx.yaml").is_file());
    assert!(result.components_dir.join("subscription.yaml").is_file());
    eprintln!(
        "PASS real managed setup: validated generation, daily binding, budget={} bytes",
        budget.bytes()
    );
}
