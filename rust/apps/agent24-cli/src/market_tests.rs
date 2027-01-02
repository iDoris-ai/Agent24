#![allow(clippy::unwrap_used)]
use super::*;
use agent24_os_packages::{
    discovery, install, market,
    test_support::{self, MarketSigner},
};

struct Fixture {
    root: tempfile::TempDir,
    src: PathBuf,
    signer: MarketSigner,
    policy: agent24_os_packages::signature::Policy,
    entry: serde_json::Value,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("domain-os.yml"), "name: notes\nversion: '1.0.0'\nroute_namespace: /api/v1/notes\nevent_module: notes\ndata_dir: ~/.agent24/os/notes/\nimpl_kind: out_of_process_provider\nmin_daemon_protocol: 5\nspawn:\n  command: bin/run\noperations:\n  - {name: purge, method: DELETE, path: \"/items/{id}\", access: read}\n").unwrap();
        test_support::seal_exit_stub(&src, "bin/run").unwrap();
        let signer = MarketSigner::generate().unwrap();
        let mut policy = test_support::signature_policy_with_identity(
            agent24_os_proc::DEVELOPER_ID_TEAM_ID,
            "market.notes",
        );
        policy.market = policy.market.with_test_keys(vec![signer.public_key()]);
        policy.market.record = Some(root.path().join("state").join(market::FILE_NAME));
        let mut entry = signer.entry(&src, 2).unwrap();
        entry["permissions"] = serde_json::json!({"purge": "write"});
        entry["sandbox"] = serde_json::json!(["mach:audio"]);
        Self {
            root,
            src,
            signer,
            policy,
            entry,
        }
    }

    fn packages(&self) -> PathBuf {
        self.root.path().join("packages")
    }
    fn signed(&self) -> String {
        self.signer.sign(self.entry.clone()).unwrap()
    }

    fn reject(&self, raw: &str, expected: &str) {
        let error = install::install_with_entry(&self.src, &self.packages(), &self.policy, raw)
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!self.packages().join("notes").exists());
        assert!(!self.policy.market.record.as_ref().unwrap().exists());
    }
}

#[test]
fn cli_accepts_entry_and_refuses_development_combination() {
    assert!(
        Cli::try_parse_from(["agent24", "os", "install", "--entry", "entry.json", "pkg"]).is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "agent24",
            "os",
            "install",
            "--entry",
            "entry.json",
            "--dev",
            "--yes",
            "pkg"
        ])
        .is_err()
    );
}

#[cfg(target_os = "macos")]
async fn assert_market_entry_required(dev: bool) {
    let mut f = Fixture::new();
    f.policy.verifier = test_support::signature_policy_with_identity(
        agent24_os_proc::DEVELOPER_ID_TEAM_ID,
        "market.other-name",
    )
    .verifier;
    let error = install_package_with_policy(
        &f.src,
        &f.packages(),
        Some(&f.root.path().join("state")),
        None,
        dev,
        None,
        f.policy.clone(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("market_entry_required"), "{error}");
    assert!(!f.packages().exists());
    assert!(!f.policy.market.record.as_ref().unwrap().exists());
    assert!(
        !f.root
            .path()
            .join("state")
            .join(agent24_os_packages::dev_installs::FILE_NAME)
            .exists()
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn market_entry_required_for_plain_install() {
    assert_market_entry_required(false).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn market_entry_required_for_dev_install() {
    assert_market_entry_required(true).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn market_prefix_from_another_trusted_team_does_not_require_entry() {
    let mut f = Fixture::new();
    f.policy = test_support::signature_policy_with_identity("ABCDE12345", "market.notes");
    let trust = f.root.path().join("trusted-teams.json");
    agent24_os_packages::trusted_teams::update(&trust, "ABCDE12345", true).unwrap();
    f.policy.trust_file = Some(trust);
    install_package_with_policy(
        &f.src,
        &f.packages(),
        Some(&f.root.path().join("state")),
        None,
        false,
        None,
        f.policy.clone(),
    )
    .await
    .unwrap();
    let scan = discovery::scan_with_policy(&f.packages(), &Default::default(), &f.policy);
    assert!(scan.refused.is_empty(), "{:?}", scan.refused);
    assert_eq!(scan.found.len(), 1);
    assert!(scan.found[0].market.is_none());
    assert!(!scan.found[0].dev);
}

#[tokio::test]
async fn market_install_pins_exact_entry_and_rechecks_at_mount() {
    let f = Fixture::new();
    let raw = f.signed();
    let path = f.root.path().join("entry.json");
    std::fs::write(&path, &raw).unwrap();
    install_package_with_policy(
        &f.src,
        &f.packages(),
        Some(&f.root.path().join("state")),
        None,
        false,
        Some(&path),
        f.policy.clone(),
    )
    .await
    .unwrap();
    let records: serde_json::Value =
        serde_json::from_slice(&std::fs::read(f.policy.market.record.as_ref().unwrap()).unwrap())
            .unwrap();
    assert_eq!(records["notes"], raw);
    let scan = discovery::scan_with_policy(&f.packages(), &Default::default(), &f.policy);
    assert!(scan.refused.is_empty(), "{:?}", scan.refused);
    let entry = scan.found[0].market.as_ref().unwrap();
    assert_eq!(
        entry.permissions()["purge"],
        agent24_domain::operation::OperationAccess::Write
    );
    assert_eq!(entry.sandbox().mach_groups, ["audio"]);
    // A changed entry is refused again, even when package integrity is unchanged.
    let mut records = records;
    records["notes"] = raw.replace("\"write\"", "\"read\"").into();
    std::fs::write(
        f.policy.market.record.as_ref().unwrap(),
        serde_json::to_vec(&records).unwrap(),
    )
    .unwrap();
    assert!(
        discovery::recheck_with_policy(
            &f.packages().join("notes"),
            &scan.found[0].digest,
            &Default::default(),
            &f.policy
        )
        .is_err()
    );
}

#[test]
fn market_rejects_changed_entry_unknown_signer_and_empty_production_keys() {
    let f = Fixture::new();
    f.reject(&f.signed().replace("1.0.0", "1.0.1"), "signature rejected");
    f.reject(
        &f.signed().replace("\"write\"", "\"read\""),
        "signature rejected",
    );
    let stranger = MarketSigner::generate().unwrap();
    f.reject(
        &stranger.sign(f.entry.clone()).unwrap(),
        "signature rejected",
    );
    assert!(
        market::Policy::default()
            .verify(&f.signed())
            .unwrap_err()
            .contains("signature rejected")
    );
}

#[test]
fn market_rechecks_program_digest_before_starting_an_installed_package() {
    let f = Fixture::new();
    let installed =
        install::install_with_entry(&f.src, &f.packages(), &f.policy, &f.signed()).unwrap();
    let digest =
        discovery::manifest_digest(&std::fs::read(installed.join("domain-os.yml")).unwrap());
    test_support::make_writable(&installed.join("bin/run")).unwrap();
    std::fs::write(installed.join("bin/run"), b"changed program").unwrap();
    let error = discovery::recheck_with_policy(&installed, &digest, &Default::default(), &f.policy)
        .unwrap_err();
    assert_eq!(error.message(), "integrity_check_failed");
    assert!(
        f.policy
            .market
            .pinned("notes", &installed, &f.policy)
            .unwrap_err()
            .contains("market entry artifact mismatch")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn market_checks_the_programs_actual_signing_identity() {
    // The native test program is ad-hoc signed; a valid market entry alone cannot admit it.
    let mut f = Fixture::new();
    f.policy.verifier = agent24_os_packages::signature::Policy::default().verifier;
    f.reject(&f.signed(), "signing identity mismatch");
}

#[test]
fn market_rejects_reserved_identifiers_and_invalid_permissions_or_sandbox() {
    let mut f = Fixture::new();
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../../locks/first-party-packages.json")).unwrap();
    for row in rows {
        f.entry["signing_identifier"] = row["signing_identifier"].clone();
        f.reject(&f.signed(), "identifier");
    }
    f.entry["signing_identifier"] = "market.notes".into();
    f.entry["permissions"]["purge"] = "unknown".into();
    f.reject(&f.signed(), "unknown variant");
    f.entry["permissions"]["purge"] = "write".into();
    f.entry["sandbox"] = serde_json::json!(["mach:unknown"]);
    f.reject(&f.signed(), "unknown sandbox");
}

#[test]
fn market_rejects_replaced_program_or_changed_manifest() {
    let f = Fixture::new();
    let raw = f.signed();
    let program = f.src.join("bin/run");
    test_support::make_writable(&program).unwrap();
    std::fs::write(&program, b"different program").unwrap();
    f.reject(&raw, "artifact mismatch");
    let f = Fixture::new();
    let raw = f.signed();
    let manifest = f.src.join("domain-os.yml");
    test_support::make_writable(&manifest).unwrap();
    let changed = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("1.0.0", "1.0.1");
    std::fs::write(&manifest, changed).unwrap();
    f.reject(&raw, "manifest mismatch");
}

#[test]
fn market_sequence_survives_uninstall_and_same_sequence_cannot_change_contents() {
    let mut f = Fixture::new();
    install::install_with_entry(&f.src, &f.packages(), &f.policy, &f.signed()).unwrap();
    install::uninstall("notes", &f.packages()).unwrap();
    f.entry["sequence"] = 1.into();
    let error =
        install::install_with_entry(&f.src, &f.packages(), &f.policy, &f.signed()).unwrap_err();
    assert!(error.to_string().contains("sequence rollback"), "{error}");
    f.entry["sequence"] = 2.into();
    f.entry["permissions"]["purge"] = "confirm".into();
    assert!(
        install::install_with_entry(&f.src, &f.packages(), &f.policy, &f.signed())
            .unwrap_err()
            .to_string()
            .contains("different contents")
    );
    f.entry["sequence"] = 3.into();
    install::install_with_entry(&f.src, &f.packages(), &f.policy, &f.signed()).unwrap();
}

#[test]
fn market_signature_covers_all_fields_and_canonicalizes_nested_keys() {
    let f = Fixture::new();
    let signed = f.signed();
    let value: serde_json::Value = serde_json::from_str(&signed).unwrap();
    let reversed = value
        .as_object()
        .unwrap()
        .iter()
        .rev()
        .map(|(key, value)| format!("{}:{value}", serde_json::to_string(key).unwrap()))
        .collect::<Vec<_>>()
        .join(",");
    assert!(f.policy.market.verify(&format!("{{{reversed}}}")).is_ok());
    assert!(
        f.policy
            .market
            .verify(&serde_json::to_string(&value).unwrap())
            .is_ok()
    );
    for (field, replacement) in [
        ("name", serde_json::json!("other")),
        ("version", serde_json::json!("2.0.0")),
        ("sequence", serde_json::json!(3)),
        ("commit", serde_json::json!("changed")),
        (
            "provenance_digest",
            serde_json::json!(discovery::manifest_digest(b"changed")),
        ),
        ("permissions", serde_json::json!({"purge": "read"})),
        ("sandbox", serde_json::json!([])),
    ] {
        let mut changed = value.clone();
        changed[field] = replacement;
        assert!(
            f.policy.market.verify(&changed.to_string()).is_err(),
            "{field}"
        );
    }
}
