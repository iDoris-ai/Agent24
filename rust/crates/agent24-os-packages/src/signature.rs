//! Signature policy supplied by the host, independent of package metadata.
use agent24_components::{
    integrity::IntegrityError,
    sign::{Codesign, SignatureVerifier, SigningRequirement, VerifyMode},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Policy {
    pub market: crate::market::Policy,
    pub verifier: Arc<dyn SignatureVerifier + Send + Sync>,
    pub trust_file: Option<PathBuf>,
    /// Development-install record ([`crate::dev_installs`]) that discovery
    /// consults per package. `None` (the default): no package is ever
    /// accepted as a development install. Only the daemon sets it.
    pub dev_record: Option<PathBuf>,
    /// Names a development install may never take (reserved identities).
    /// Default refuses every name, so setting `dev_record` alone grants nothing.
    pub dev_name_allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Resolved for one package: skip the Developer ID check. Private so only
    /// [`Policy::for_package`] (record match) and [`Policy::dev_install`]
    /// (the local CLI's explicit `--dev`) can set it.
    dev: bool,
    /// Set only by install/discovery after verifying the entry against this package.
    market_verified: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            market: crate::market::Policy::default(),
            verifier: Arc::new(Codesign),
            trust_file: crate::trusted_teams::default_path(),
            dev_record: None,
            dev_name_allowed: Arc::new(|_| false),
            dev: false,
            market_verified: false,
        }
    }
}
impl Policy {
    pub(crate) fn with_market_entry(&self, entry: Option<&crate::market::VerifiedEntry>) -> Self {
        Self {
            market_verified: entry.is_some(),
            ..self.clone()
        }
    }

    /// A policy built from explicit parts; development mode off.
    pub fn new(
        verifier: Arc<dyn SignatureVerifier + Send + Sync>,
        trust_file: Option<PathBuf>,
    ) -> Self {
        Self {
            verifier,
            trust_file,
            ..Self::default()
        }
    }
    /// `agent24 os install --dev`: this one install skips the Developer ID
    /// check. Every other check (manifest, files.json, native format) stays.
    #[must_use]
    pub fn dev_install(&self) -> Self {
        Self {
            dev: true,
            ..self.clone()
        }
    }
    /// The same policy with development installs never honoured, for paths
    /// that must not accept them (bundled install and adoption).
    #[must_use]
    pub fn without_dev(&self) -> Self {
        Self {
            dev_record: None,
            dev: false,
            ..self.clone()
        }
    }
    /// The policy for one installed package: development mode applies only
    /// when the host record names exactly this name and manifest digest and
    /// the name is not reserved.
    #[must_use]
    pub fn for_package(&self, name: &str, digest: &str) -> Self {
        let dev = self.dev
            || self.dev_record.as_deref().is_some_and(|record| {
                if !crate::dev_installs::contains(record, name, digest) {
                    return false;
                }
                let allowed = (self.dev_name_allowed)(name);
                if !allowed {
                    tracing::warn!(
                        module = name,
                        "development install ignored: the name is reserved; it is checked as a signed package"
                    );
                }
                allowed
            });
        Self {
            dev,
            ..self.clone()
        }
    }
    #[must_use]
    pub fn is_dev(&self) -> bool {
        self.dev
    }
    pub fn verify(
        &self,
        root: &Path,
        executable: &str,
        mode: VerifyMode,
        cancel: &CancellationToken,
    ) -> Result<(), IntegrityError> {
        self.verify_platform(root, executable, mode, cancel, std::env::consts::OS)
    }
    fn verify_platform(
        &self,
        root: &Path,
        executable: &str,
        mode: VerifyMode,
        cancel: &CancellationToken,
        platform: &str,
    ) -> Result<(), IntegrityError> {
        self.verify_platform_with_adhoc(
            root,
            executable,
            mode,
            cancel,
            platform,
            accept_adhoc_signatures(),
        )
    }
    fn verify_platform_with_adhoc(
        &self,
        root: &Path,
        executable: &str,
        mode: VerifyMode,
        cancel: &CancellationToken,
        platform: &str,
        _accept_adhoc: bool,
    ) -> Result<(), IntegrityError> {
        if cancel.is_cancelled() {
            return Err(IntegrityError::Cancelled);
        }
        if platform != "macos" {
            return Ok(());
        }
        let checked = (|| {
            let path = root.join(executable);
            let invalid = || IntegrityError::SignatureInvalid {
                path: executable.to_owned(),
            };
            let identity = self.verifier.signing_identity(&path);
            if let Ok((team, identifier)) = &identity
                && team == agent24_os_proc::DEVELOPER_ID_TEAM_ID
                && identifier.starts_with("market.")
                && !self.market_verified
            {
                return Err(IntegrityError::MarketEntryRequired);
            }
            // Development installs accept ad-hoc signatures, but cannot turn a
            // market-signed program into a package with self-declared permissions.
            if self.dev {
                return self
                    .verifier
                    .verify_any_signature(&path)
                    .map_err(|_| invalid());
            }
            let team = match identity {
                Ok((team, _)) => team,
                #[cfg(debug_assertions)]
                Err(_) if _accept_adhoc => {
                    return self.verifier.verify_adhoc(&path).map_err(|_| invalid());
                }
                Err(_) => return Err(invalid()),
            };
            if !agent24_os_proc::valid_team_id(&team) {
                return Err(invalid());
            }
            let teams = self
                .trust_file
                .as_deref()
                .map(crate::trusted_teams::load)
                .unwrap_or_else(crate::trusted_teams::builtin);
            if !teams.contains(&team) {
                return Err(IntegrityError::UntrustedTeam {
                    path: executable.to_owned(),
                    team,
                });
            }
            if cancel.is_cancelled() {
                return Err(IntegrityError::Cancelled);
            }
            self.verifier
                .verify(
                    &path,
                    &SigningRequirement {
                        team_id: &team,
                        notarized: mode == VerifyMode::Install,
                    },
                )
                .map_err(|error| match error {
                    agent24_components::install::InstallError::NotNotarized
                    | agent24_components::install::InstallError::NotarizationCheckFailed(_) => {
                        IntegrityError::NotarizationFailed {
                            path: executable.to_owned(),
                        }
                    }
                    _ => invalid(),
                })
        })();
        if cancel.is_cancelled() {
            Err(IntegrityError::Cancelled)
        } else {
            checked
        }
    }
}

// macOS CI cannot Developer-ID-sign its test stubs. Real-binary black-box
// tests explicitly opt into verified ad-hoc signatures. This switch and its
// environment-variable name must not exist in release binaries.
fn accept_adhoc_signatures() -> bool {
    #[cfg(debug_assertions)]
    {
        match std::env::var_os("A24_TEST_ACCEPT_ADHOC_SIGNATURES") {
            Some(value) => value == "1",
            // Crate tests sign fixtures ad-hoc. A debug daemon that links this
            // library is not `cfg(test)`, so it still refuses them unless the
            // child process sets the variable. The name stays in this cfg.
            None => cfg!(test),
        }
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use agent24_components::install::InstallError;
    struct Fake {
        team: Option<&'static str>,
        valid: bool,
    }
    impl SignatureVerifier for Fake {
        fn signing_identity(&self, path: &Path) -> Result<(String, String), InstallError> {
            self.team_id(path).map(|team| (team, "test.stub".into()))
        }
        fn team_id(&self, _: &Path) -> Result<String, InstallError> {
            self.team
                .map(str::to_owned)
                .ok_or(InstallError::SignatureMismatch)
        }
        fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
            if self.valid {
                Ok(())
            } else {
                Err(InstallError::SignatureMismatch)
            }
        }
    }
    fn check(policy: &Policy) -> Result<(), IntegrityError> {
        policy.verify_platform(
            Path::new("/package"),
            "bin/run",
            VerifyMode::AtRest,
            &CancellationToken::new(),
            "macos",
        )
    }
    #[test]
    fn adhoc_opt_in_does_not_trust_foreign_unsigned_or_damaged_code() {
        struct Fixture {
            team: Option<&'static str>,
            adhoc: bool,
            valid: bool,
        }
        impl SignatureVerifier for Fixture {
            fn signing_identity(&self, path: &Path) -> Result<(String, String), InstallError> {
                self.team_id(path).map(|team| (team, "test.stub".into()))
            }
            fn team_id(&self, _: &Path) -> Result<String, InstallError> {
                self.team
                    .map(str::to_owned)
                    .ok_or(InstallError::SignatureMismatch)
            }
            #[cfg(debug_assertions)]
            fn verify_adhoc(&self, _: &Path) -> Result<(), InstallError> {
                if self.adhoc && self.valid {
                    Ok(())
                } else {
                    Err(InstallError::SignatureMismatch)
                }
            }
            fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
                if self.valid {
                    Ok(())
                } else {
                    Err(InstallError::SignatureMismatch)
                }
            }
        }
        for enabled in [false, true] {
            for (team, adhoc, valid, trusted) in [
                (None, true, true, false),
                (None, false, true, false),
                (None, true, false, false),
                (Some("ABCDE12345"), false, true, false),
                (Some("HYAP444FN9"), false, true, true),
                (Some("HYAP444FN9"), false, false, false),
            ] {
                let policy = Policy {
                    verifier: Arc::new(Fixture { team, adhoc, valid }),
                    trust_file: None,
                    ..Policy::default()
                };
                let result = policy.verify_platform_with_adhoc(
                    Path::new("/package"),
                    "run",
                    VerifyMode::AtRest,
                    &CancellationToken::new(),
                    "macos",
                    enabled,
                );
                assert_eq!(
                    result.is_ok(),
                    trusted || (cfg!(debug_assertions) && enabled && adhoc && valid),
                    "enabled={enabled}, team={team:?}, adhoc={adhoc}, valid={valid}"
                );
            }
        }
    }
    #[cfg(not(debug_assertions))]
    #[test]
    fn release_never_reads_adhoc_environment() {
        assert!(!accept_adhoc_signatures());
    }
    #[test]
    fn untrusted_team_is_refused_then_trust_and_untrust_take_effect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::trusted_teams::FILE_NAME);
        let policy = Policy {
            verifier: Arc::new(Fake {
                team: Some("ABCDE12345"),
                valid: true,
            }),
            trust_file: Some(path.clone()),
            ..Policy::default()
        };
        assert!(
            check(&policy)
                .unwrap_err()
                .to_string()
                .contains("ABCDE12345")
        );
        crate::trusted_teams::update(&path, "ABCDE12345", true).unwrap();
        check(&policy).unwrap();
        crate::trusted_teams::update(&path, "ABCDE12345", false).unwrap();
        assert!(check(&policy).is_err());
        std::fs::write(&path, b"broken").unwrap();
        assert!(check(&policy).is_err());
    }
    #[test]
    fn adhoc_unsigned_and_invalid_signature_are_refused() {
        for (team, valid) in [(None, true), (Some("HYAP444FN9"), false)] {
            let policy = Policy {
                verifier: Arc::new(Fake { team, valid }),
                trust_file: None,
                ..Policy::default()
            };
            assert!(check(&policy).is_err());
        }
    }
    #[test]
    fn builtin_passes_and_other_platforms_do_not_call_verifier() {
        let policy = Policy {
            verifier: Arc::new(Fake {
                team: Some("HYAP444FN9"),
                valid: true,
            }),
            trust_file: None,
            ..Policy::default()
        };
        check(&policy).unwrap();
        struct Panic;
        impl SignatureVerifier for Panic {
            fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
                panic!("must not verify")
            }
            fn team_id(&self, _: &Path) -> Result<String, InstallError> {
                panic!("must not read team")
            }
        }
        let policy = Policy {
            verifier: Arc::new(Panic),
            trust_file: None,
            ..Policy::default()
        };
        for platform in ["linux", "windows"] {
            policy
                .verify_platform(
                    Path::new("/"),
                    "run",
                    VerifyMode::Install,
                    &CancellationToken::new(),
                    platform,
                )
                .unwrap();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use agent24_components::install::InstallError;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    struct Recorder {
        calls: Mutex<Vec<bool>>,
        reject: AtomicBool,
    }
    impl SignatureVerifier for Recorder {
        fn signing_identity(&self, path: &Path) -> Result<(String, String), InstallError> {
            self.team_id(path).map(|team| (team, "test.stub".into()))
        }
        fn team_id(&self, _: &Path) -> Result<String, InstallError> {
            Ok("HYAP444FN9".into())
        }
        fn verify(&self, _: &Path, required: &SigningRequirement) -> Result<(), InstallError> {
            self.calls.lock().unwrap().push(required.notarized);
            if self.reject.load(Ordering::SeqCst) {
                Err(InstallError::NotNotarized)
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn legacy_manifest_cannot_skip_host_signature_policy() {
        let root = tempfile::tempdir().unwrap();
        let manifest = agent24_domain::DomainOsManifest::from_yaml("name: probe\nversion: '1.0.0'\nroute_namespace: /api/v1/probe\nevent_module: probe\ndata_dir: ~/.agent24/os/probe/\nimpl_kind: out_of_process_provider\nspawn:\n  command: bin/run\n").unwrap();
        let recorder = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
            reject: AtomicBool::new(true),
        });
        let policy = Policy {
            verifier: recorder.clone(),
            trust_file: None,
            ..Policy::default()
        };
        let err = crate::package_integrity::verify_with_policy(
            root.path(),
            &manifest,
            &CancellationToken::new(),
            &policy,
            VerifyMode::AtRest,
        )
        .unwrap_err();
        assert!(
            matches!(err, IntegrityError::Missing),
            "a missing integrity manifest must not reach the signature policy: {err}"
        );
        assert!(
            recorder.calls.lock().unwrap().is_empty(),
            "signature policy is not a substitute for the required manifest"
        );
    }
    #[cfg(debug_assertions)]
    #[test]
    fn real_codesign_accepts_only_valid_adhoc_with_opt_in() {
        let root = tempfile::tempdir().unwrap();
        crate::test_support::native_exit(root.path(), "run").unwrap();
        let policy = Policy {
            verifier: Arc::new(Codesign),
            trust_file: None,
            ..Policy::default()
        };
        let check = |enabled| {
            policy.verify_platform_with_adhoc(
                root.path(),
                "run",
                VerifyMode::AtRest,
                &CancellationToken::new(),
                "macos",
                enabled,
            )
        };
        assert!(check(false).is_err());
        check(true).unwrap();
        let mut bytes = std::fs::read(root.path().join("run")).unwrap();
        // Alter a byte in the signed Mach-O header without destroying its format.
        bytes[24] ^= 1;
        std::fs::write(root.path().join("run"), bytes).unwrap();
        assert!(check(true).is_err());
    }
    #[test]
    fn scan_recheck_install_modes_and_failed_install_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source");
        let package = root.join("probe");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("domain-os.yml"), "name: probe\nversion: '1.0.0'\nroute_namespace: /api/v1/probe\nevent_module: probe\ndata_dir: ~/.agent24/os/probe/\nimpl_kind: out_of_process_provider\nspawn:\n  command: bin/run\n").unwrap();
        crate::test_support::seal_exit_stub(&package, "bin/run").unwrap();
        let recorder = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
            reject: AtomicBool::new(false),
        });
        let policy = Policy {
            verifier: recorder.clone(),
            trust_file: None,
            ..Policy::default()
        };
        let cancel = CancellationToken::new();
        let scan = crate::discovery::scan_with_policy(&root, &cancel, &policy);
        assert_eq!(scan.found.len(), 1, "{:?}", scan.refused);
        crate::discovery::recheck_with_policy(&package, &scan.found[0].digest, &cancel, &policy)
            .unwrap();
        let one = crate::discovery::scan_one_with_policy(&package, &cancel, &policy);
        assert_eq!(one.found.len(), 1, "{:?}", one.refused);
        let installed = temp.path().join("installed");
        crate::install::install_with_policy(&package, &installed, &policy).unwrap();
        // Install is offline too (jason 11-10): no Gatekeeper notarization query.
        assert_eq!(
            *recorder.calls.lock().unwrap(),
            [false, false, false, false]
        );
        recorder.reject.store(true, Ordering::SeqCst);
        let refused = temp.path().join("refused");
        crate::install::install_with_policy(&package, &refused, &policy).unwrap_err();
        assert!(
            !refused.exists(),
            "failed install must clean staging and created root"
        );
        // Release scripts retain hash/native-only verification even when signature verification fails.
        crate::package_integrity::verify(&package).unwrap();
    }
    #[test]
    fn cancellation_during_team_read_beats_signature_failure() {
        struct Cancel(CancellationToken);
        impl SignatureVerifier for Cancel {
            fn signing_identity(&self, path: &Path) -> Result<(String, String), InstallError> {
                self.team_id(path).map(|team| (team, "test.stub".into()))
            }
            fn team_id(&self, _: &Path) -> Result<String, InstallError> {
                self.0.cancel();
                Err(InstallError::SignatureMismatch)
            }
            fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
                panic!("cancelled")
            }
        }
        let cancel = CancellationToken::new();
        let policy = Policy {
            verifier: Arc::new(Cancel(cancel.clone())),
            trust_file: None,
            ..Policy::default()
        };
        assert!(matches!(
            policy.verify(Path::new("/"), "run", VerifyMode::AtRest, &cancel),
            Err(IntegrityError::Cancelled)
        ));
    }
    #[test]
    fn apple_platform_binary_is_not_implicitly_trusted() {
        let policy = Policy {
            verifier: Arc::new(Codesign),
            trust_file: None,
            ..Policy::default()
        };
        assert!(
            policy
                .verify(
                    Path::new("/usr/bin"),
                    "true",
                    VerifyMode::AtRest,
                    &CancellationToken::new()
                )
                .is_err()
        );
    }
}
