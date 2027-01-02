use tokio_util::sync::CancellationToken;

/// Append packages found on disk to a build-time catalogue.
///
/// Everything the caller passes in is a build-time entry. Everything this adds
/// was found on disk AFTER the binary was built, which is the only shape that can
/// demonstrate "installing a third-party domain OS needs no kernel change" — a
/// mock appended to the `vec!` in `serve` would prove nothing, because reaching
/// that `vec!` means editing and rebuilding the daemon.
///
/// A discovered package is NOT constructed here, and cannot be: an out-of-process
/// module has no Rust type. It becomes a [`crate::domain::Build::Package`], which
/// the mounter starts under a supervisor — only if it is admissible and enabled —
/// and which appears in `agent24 os list` either way.
///
/// **Order is load-bearing.** Discovered entries go AFTER the built-in ones, and
/// `mount_all` claims names first-come-first-served, so a disk package cannot
/// shadow a compiled-in module by taking its name. The second claimant gets an
/// explicit refusal rather than silently winning.
/// A panicked scan is not an empty catalogue. An empty catalogue means no
/// packages were installed; a join failure means startup did not learn that.
pub(super) fn catalogue_from_join<T>(
    joined: Result<T, tokio::task::JoinError>,
) -> Result<T, std::io::Error> {
    joined.map_err(|err| {
        tracing::error!("discovering domain OS packages failed: {err}");
        std::io::Error::other(format!("discovering domain OS packages failed: {err}"))
    })
}

/// Register package tools unless shutdown has already cancelled the token.
/// A package the scan accepted is not published after that.
pub(crate) fn register_discovered_module_tools(
    catalogue: &[crate::domain::Installed],
    cancel: &CancellationToken,
    module_registry: &mut agent24_domain::tool::ModuleToolRegistry,
    module_operations: &mut std::collections::HashSet<(String, String)>,
) {
    if cancel.is_cancelled() {
        tracing::info!("not registering domain OS tools: shutdown already cancelled");
        return;
    }
    for entry in catalogue {
        if let crate::domain::Build::Package(package) = &entry.build {
            if let Err(error) =
                module_registry.register_module(entry.name.as_str(), package.manifest.tools())
            {
                tracing::warn!(module = entry.name, %error, "module tools were refused");
                continue;
            }
            module_operations.extend(
                package
                    .manifest
                    .tools()
                    .iter()
                    .map(|tool| (entry.name.clone(), tool.operation().to_owned())),
            );
        }
    }
}

/// Drop tools filled before the publish point if the token has since fired.
pub(crate) fn module_tools_if_live(
    cancel: &CancellationToken,
    registry: agent24_domain::tool::ModuleToolRegistry,
    operations: std::collections::HashSet<(String, String)>,
) -> (
    agent24_domain::tool::ModuleToolRegistry,
    std::collections::HashSet<(String, String)>,
) {
    if cancel.is_cancelled() {
        tracing::info!("not publishing domain OS tools: shutdown already cancelled");
        (
            agent24_domain::tool::ModuleToolRegistry::new(),
            std::collections::HashSet::new(),
        )
    } else {
        (registry, operations)
    }
}

/// Team of the package executable on macOS. `None` elsewhere, or when the
/// team cannot be read. A relative spawn path only; anything else is unread.
pub(super) fn signing_team_of(
    policy: &agent24_os_packages::signature::Policy,
    manifest: &agent24_domain::DomainOsManifest,
    dir: &std::path::Path,
) -> Option<String> {
    if std::env::consts::OS != "macos" {
        return None;
    }
    let command = manifest.spawn()?.command.as_str();
    if command.is_empty() || command.starts_with('/') || command.split('/').any(|part| part == "..")
    {
        return None;
    }
    agent24_components::sign::SignatureVerifier::team_id(
        policy.verifier.as_ref(),
        &dir.join(command),
    )
    .ok()
}

pub(super) fn os_signature_policy() -> agent24_os_packages::signature::Policy {
    #[cfg(test)]
    {
        agent24_os_packages::test_support::signature_policy()
    }
    #[cfg(not(test))]
    {
        with_dev_installs(
            agent24_os_packages::signature::Policy::default(),
            agent24_os_packages::dev_installs::default_path(),
            agent24_os_packages::bundled::installer_package_names(),
        )
    }
}

/// The daemon honours `agent24 os install --dev` records, except for a name
/// that is first-party: reserved in the identity directory (compiled-in
/// catalog, lock, kernel id) or shipped in the app's resources directory
/// (`bundled`, from [`agent24_os_packages::bundled::installer_package_names`],
/// the directory the bundled catalog reads).
pub(crate) fn with_dev_installs(
    mut policy: agent24_os_packages::signature::Policy,
    record: Option<std::path::PathBuf>,
    bundled: std::collections::BTreeSet<String>,
) -> agent24_os_packages::signature::Policy {
    policy.market.record = record
        .as_ref()
        .and_then(|path| path.parent())
        .map(|dir| dir.join(agent24_os_packages::market::FILE_NAME));
    policy.dev_record = record;
    policy.dev_name_allowed = std::sync::Arc::new(move |name| {
        !crate::component_manifest::embedded_identity().is_reserved(name) && !bundled.contains(name)
    });
    policy
}

pub(super) struct DiscoveryPass {
    pub(super) catalogue: Vec<crate::domain::Installed>,
    /// Integrity refusals whose directory is a package, not the packages root.
    /// The root's own unreadability stays a log line: it is not a component.
    pub(super) integrity_refusals: Vec<agent24_os_packages::discovery::Refused>,
}

/// Catalogue directories plus the directory of each integrity refusal, under
/// the component name [`crate::domain::integrity_refusal_reports`] assigned.
/// Enable rescans that directory. A mounted name keeps the catalogue path.
pub(super) fn package_dirs_for_startup(
    catalogue: &[crate::domain::Installed],
    integrity_refusals: &[agent24_os_packages::discovery::Refused],
    mounted: &[crate::domain::MountReport],
) -> (
    Vec<crate::domain::MountReport>,
    std::collections::HashMap<String, std::path::PathBuf>,
) {
    let rows = crate::domain::integrity_refusal_reports(integrity_refusals, mounted);
    let mut dirs = std::collections::HashMap::new();
    for entry in catalogue {
        if let crate::domain::Build::Package(package) = &entry.build {
            dirs.insert(entry.name.clone(), package.dir.clone());
        }
    }
    for (row, refused) in rows
        .iter()
        .zip(integrity_refusals.iter().filter(|r| r.integrity.is_some()))
    {
        dirs.entry(row.name.clone())
            .or_insert_with(|| refused.dir.clone());
    }
    (rows, dirs)
}

#[cfg(test)]
pub(super) fn with_discovered(
    catalogue: Vec<crate::domain::Installed>,
    packages_root: &std::path::Path,
    cancel: &CancellationToken,
) -> DiscoveryPass {
    with_discovered_policy(catalogue, packages_root, cancel, &os_signature_policy())
}
pub(super) fn with_discovered_policy(
    mut catalogue: Vec<crate::domain::Installed>,
    packages_root: &std::path::Path,
    cancel: &CancellationToken,
    signature: &agent24_os_packages::signature::Policy,
) -> DiscoveryPass {
    // FU-41. Checked HERE, at the one place packages are read, rather than at
    // startup: a check somewhere else can be true when it runs and false when
    // the directory is used, and this is the moment of use.
    //
    // A refusal SKIPS discovery entirely and keeps the compiled-in catalogue.
    // That is the safe direction — a daemon with only its built-in modules still
    // works — and it is loud, because from ME-3b-3 a package in a directory
    // somebody else can write decides what this process executes.
    if let Err(e) = agent24_os_packages::ensure_packages_root(packages_root) {
        tracing::error!("{e}; no disk packages will be loaded this run");
        return DiscoveryPass {
            catalogue,
            integrity_refusals: Vec::new(),
        };
    }
    let scan = agent24_os_packages::discovery::scan_with_policy(packages_root, cancel, signature);
    let mut integrity_refusals = Vec::new();
    for dir in &scan.cancelled {
        tracing::info!(
            "domain OS package at {} was not loaded: verification cancelled",
            dir.display()
        );
    }
    for r in &scan.refused {
        tracing::warn!(
            "domain OS package at {} was not loaded: {}",
            r.dir.display(),
            r.why
        );
        if r.integrity.is_some() && r.dir.as_path() != packages_root {
            integrity_refusals.push(r.clone());
        }
    }
    for d in scan.found {
        let name = d.manifest.name().to_owned();
        let version = d.manifest.version().to_owned();
        tracing::info!(
            "discovered domain OS {name:?} v{version} at {}",
            d.dir.display()
        );
        // A development install's signer was never checked: it carries no team.
        let signing_team = if d.dev {
            None
        } else {
            signing_team_of(signature, &d.manifest, &d.dir)
        };
        catalogue.push(crate::domain::Installed {
            name,
            version,
            build: crate::domain::Build::Package(Box::new(crate::domain::Package {
                market: d.market,
                manifest: d.manifest,
                dir: d.dir,
                digest: d.digest,
                signing_team,
                first_party: Default::default(),
                dev: d.dev,
            })),
        });
    }
    DiscoveryPass {
        catalogue,
        integrity_refusals,
    }
}

/// Development installs through the daemon's discovery pass, with a verifier
/// that sees every executable as ad-hoc signed (no Team ID).
#[cfg(test)]
mod dev_install_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use agent24_components::{
        identity::OriginKind,
        install::InstallError,
        sign::{SignatureVerifier, SigningRequirement},
    };
    use agent24_os_packages::{dev_installs, signature::Policy};

    #[cfg(target_os = "macos")]
    #[test]
    fn market_entry_required_at_startup_after_record_removal() {
        use agent24_os_packages::{install, market, test_support};
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("domain-os.yml"), "name: marketprobe\nversion: '1.0.0'\nroute_namespace: /api/v1/marketprobe\nevent_module: marketprobe\ndata_dir: ~/.agent24/os/marketprobe/\nimpl_kind: out_of_process_provider\nspawn:\n  command: bin/run\n").unwrap();
        test_support::seal_exit_stub(&src, "bin/run").unwrap();
        let signer = test_support::MarketSigner::generate().unwrap();
        let mut policy = test_support::signature_policy_with_identity(
            agent24_os_proc::DEVELOPER_ID_TEAM_ID,
            "market.marketprobe",
        );
        let record = root.path().join(market::FILE_NAME);
        policy.market = policy.market.with_test_keys(vec![signer.public_key()]);
        policy.market.record = Some(record.clone());
        let raw = signer.sign(signer.entry(&src, 1).unwrap()).unwrap();
        let packages = root.path().join("packages");
        install::install_with_entry(&src, &packages, &policy, &raw).unwrap();
        let discover =
            || with_discovered_policy(Vec::new(), &packages, &CancellationToken::new(), &policy);
        let accepted = discover();
        assert!(accepted.integrity_refusals.is_empty());
        assert_eq!(accepted.catalogue.len(), 1);
        let crate::domain::Build::Package(package) = &accepted.catalogue[0].build else {
            panic!("expected package")
        };
        assert_eq!(
            crate::package_permissions::PermissionTable::for_package(package)
                .unwrap()
                .source,
            Some(agent24_protocol::PackageSource::Market)
        );
        std::fs::remove_file(record).unwrap();
        let restarted = discover();
        assert!(
            restarted.catalogue.is_empty(),
            "missing entry must never reach mount_all"
        );
        assert_eq!(restarted.integrity_refusals.len(), 1);
        assert_eq!(restarted.integrity_refusals[0].why, "market_entry_required");
    }

    struct AdHoc;
    impl SignatureVerifier for AdHoc {
        fn verify_any_signature(&self, _: &std::path::Path) -> Result<(), InstallError> {
            Ok(())
        }
        fn verify(&self, _: &std::path::Path, _: &SigningRequirement) -> Result<(), InstallError> {
            Err(InstallError::SignatureMismatch)
        }
    }

    fn dev_package(root: &std::path::Path, name: &str, record: &std::path::Path) {
        let src = root.join(format!("src-{name}"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/{name}\n"
            ),
        )
        .unwrap();
        agent24_os_packages::test_support::seal_exit_stub(&src, &format!("bin/{name}")).unwrap();
        let dest = agent24_os_packages::install::install_with_policy(
            &src,
            &root.join("packages"),
            &Policy::new(std::sync::Arc::new(AdHoc), None).dev_install(),
        )
        .unwrap();
        let digest = agent24_os_packages::discovery::manifest_digest(
            &std::fs::read(dest.join("domain-os.yml")).unwrap(),
        );
        dev_installs::set(record, name, Some(&digest)).unwrap();
    }

    /// A development install never takes a first-party name: neither one
    /// reserved in the identity directory (which alone does not stop it: a
    /// package reservation matches any package directory of that name) nor
    /// one shipped in the app's resources directory. The same package under
    /// an unclaimed name stays a development install.
    #[test]
    fn a_dev_install_is_never_honoured_under_a_first_party_name() {
        let reserved = crate::component_manifest::embedded_identity()
            .ids_with_origin(OriginKind::Package)
            .into_iter()
            .next()
            .expect("at least one reserved package identity")
            .to_owned();
        let t = tempfile::tempdir().unwrap();
        let resources = t.path().join("Resources");
        let shipped = resources.join("sin90-module");
        std::fs::create_dir_all(&shipped).unwrap();
        std::fs::write(
            shipped.join("domain-os.yml"),
            "name: sin90\nversion: \"1.0.0\"\nroute_namespace: /api/v1/sin90\n\
             event_module: sin90\ndata_dir: ~/.agent24/os/sin90/\n\
             kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
             spawn:\n  command: bin/sin90\n",
        )
        .unwrap();
        let record = t.path().join(dev_installs::FILE_NAME);
        for name in ["mynotes", "sin90", reserved.as_str()] {
            dev_package(t.path(), name, &record);
        }
        let policy = with_dev_installs(
            Policy::new(std::sync::Arc::new(AdHoc), None),
            Some(record.clone()),
            agent24_os_packages::bundled::package_names(&resources),
        );
        let pass = with_discovered_policy(
            Vec::new(),
            &t.path().join("packages"),
            &CancellationToken::new(),
            &policy,
        );
        let mounted: Vec<_> = pass
            .catalogue
            .iter()
            .map(|entry| match &entry.build {
                crate::domain::Build::Package(p) => (entry.name.clone(), p.dev),
                crate::domain::Build::InProcess(_) => unreachable!(),
            })
            .collect();
        assert!(
            mounted.contains(&("mynotes".to_owned(), true)),
            "{mounted:?}"
        );
        for (name, dev) in &mounted {
            assert_eq!(
                *dev,
                name == "mynotes",
                "{name} must not be a development install"
            );
        }
        // On macOS the two first-party names fall back to the Developer ID
        // check, which an ad-hoc package fails; elsewhere there is no
        // signature check, so they mount but never as development installs.
        if cfg!(target_os = "macos") {
            assert_eq!(mounted.len(), 1, "{mounted:?}");
            assert_eq!(pass.integrity_refusals.len(), 2);
        }
    }
}
