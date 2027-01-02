//! The same first-party identity that exempts kernel consent gates both
//! catalogued reads and sandbox openings. A read still needs a live tool grant.

use std::collections::HashSet;

use crate::domain::Package;

pub(crate) fn for_package(package: &Package) -> HashSet<(String, String)> {
    // Invalid catalogs grant no reads. Mount reports the validation error.
    verified_host_grants(package)
        .map(|grants| reads_of(package.manifest.name(), &grants))
        .unwrap_or_default()
}

pub(crate) fn verified_host_grants(
    package: &Package,
) -> Result<crate::component_routes::HostGrants, String> {
    if package.first_party_identity().is_none() {
        return Ok(crate::component_routes::HostGrants::default());
    }
    crate::component_routes::compiled_host_grants(package.manifest.name(), &package.dir)
}

fn reads_of(
    module: &str,
    grants: &crate::component_routes::HostGrants,
) -> HashSet<(String, String)> {
    grants
        .reads
        .iter()
        .flat_map(|(_, tools)| tools.iter())
        .map(|tool| (module.to_owned(), tool.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::kernel_consent::{KernelConsentClass, classify};
    use agent24_components::sign::{CommandOutput, CommandRunner, team_requirement};
    use agent24_os_proc::DEVELOPER_ID_TEAM_ID;
    use std::path::{Path, PathBuf};

    const MANIFEST: &str = include_str!("../../agent24-documents/domain-os.yml");

    struct Signed {
        program: PathBuf,
        team: &'static str,
        identifier: &'static str,
    }

    impl CommandRunner for Signed {
        fn run(&self, program: &str, args: &[&str]) -> std::io::Result<CommandOutput> {
            assert_eq!(program, "/usr/bin/codesign");
            assert_eq!(&args[..3], &["--verify", "--strict", "-R"]);
            assert_eq!(Path::new(args[4]), self.program);
            let team = team_requirement(self.team).unwrap();
            Ok(CommandOutput {
                success: args[3] == format!("{team} and identifier \"{}\"", self.identifier),
                stderr: String::new(),
            })
        }
    }

    fn package(root: &Path, yaml: &str) -> Package {
        let manifest = agent24_domain::DomainOsManifest::from_yaml(yaml).unwrap();
        let dir = root.join(manifest.name());
        let program = dir.join(&manifest.spawn().unwrap().command);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        if !program.exists() {
            std::fs::write(program, b"program").unwrap();
        }
        std::fs::write(dir.join("domain-os.yml"), yaml).unwrap();
        Package {
            dir,
            manifest,
            digest: agent24_os_proto::manifest::manifest_digest(yaml.as_bytes()),
            signing_team: Some(DEVELOPER_ID_TEAM_ID.into()),
            first_party: Default::default(),
            dev: false,
        }
    }

    fn signed(package: &Package) -> Signed {
        Signed {
            program: package
                .dir
                .join(&package.manifest.spawn().unwrap().command)
                .canonicalize()
                .unwrap(),
            team: DEVELOPER_ID_TEAM_ID,
            identifier: "agent24-documents",
        }
    }

    fn denied(package: &Package) {
        assert_eq!(classify(package), KernelConsentClass::Missing);
        assert_eq!(
            verified_host_grants(package).unwrap(),
            crate::component_routes::HostGrants::default()
        );
        assert!(for_package(package).is_empty());
    }

    #[test]
    fn matching_identity_grants_consent_reads_and_pipe_without_resources() {
        let root = tempfile::tempdir().unwrap();
        let installed = format!(
            "{MANIFEST}\nintegrity: {{manifest: files.json, sha256: digest, files: [], executables: []}}\n"
        );
        let p = package(root.path(), &installed);
        let signer = signed(&p);
        let command = p.first_party_identity_with(Some(signer)).unwrap();
        assert_eq!(
            agent24_os_proto::launch::resolve(command, &p.dir).unwrap(),
            signed(&p).program
        );
        assert_eq!(classify(&p), KernelConsentClass::Exempt);
        let sandbox = verified_host_grants(&p).unwrap().sandbox;
        assert_eq!(sandbox.exec_roots.len(), 4);
        assert!(!sandbox.write_rules.is_empty());
        let reads = for_package(&p);
        assert_eq!(reads.len(), 6);
        assert!(reads.contains(&("documents".into(), "list".into())));
        assert!(!reads.contains(&("documents".into(), "convert".into())));
    }

    #[tokio::test]
    async fn changed_manifest_denies_both_host_grants() {
        let state = crate::server::tests::state().await;
        let root = tempfile::tempdir().unwrap();
        let original = package(root.path(), MANIFEST);
        let signer = signed(&original);
        let name = original.manifest.name();
        assert!(
            original
                .first_party_identity_with(Some(signed(&original)))
                .is_some()
        );
        state.record_package_identity(&original);
        assert!(
            crate::component_routes::os_kernel_declaration(&state, name)
                .unwrap()
                .exempt
        );
        let changed = package(
            root.path(),
            &MANIFEST.replacen("timeout_ms: 30000", "timeout_ms: 31000", 1),
        );
        assert!(changed.first_party_identity_with(Some(signer)).is_none());
        denied(&changed);
        state.record_package_identity(&changed);
        assert!(
            !crate::component_routes::os_kernel_declaration(&state, name)
                .unwrap()
                .exempt
        );
    }

    #[test]
    fn wrong_identifier_or_team_denies_all_three_privileges() {
        let root = tempfile::tempdir().unwrap();
        for (team, id) in [
            (DEVELOPER_ID_TEAM_ID, "other"),
            ("OTHERTEAM1", "agent24-documents"),
        ] {
            let p = package(root.path(), MANIFEST);
            let signer = Signed {
                team,
                identifier: id,
                ..signed(&p)
            };
            assert!(p.first_party_identity_with(Some(signer)).is_none());
            denied(&p);
        }
    }

    #[test]
    fn unlisted_name_denies_all_three_privileges() {
        let root = tempfile::tempdir().unwrap();
        let p = package(root.path(), &MANIFEST.replace("documents", "widget"));
        assert!(p.first_party_identity_with(Some(signed(&p))).is_none());
        denied(&p);
    }

    #[test]
    fn without_system_signatures_name_and_digest_are_still_required() {
        let root = tempfile::tempdir().unwrap();
        let p = package(root.path(), MANIFEST);
        assert!(p.first_party_identity_with(None::<Signed>).is_some());
        assert_eq!(classify(&p), KernelConsentClass::Exempt);
        for yaml in [
            MANIFEST.replace("warmup_priority: 1", "warmup_priority: 2"),
            MANIFEST.replace("documents", "widget"),
        ] {
            let p = package(root.path(), &yaml);
            assert!(p.first_party_identity_with(None::<Signed>).is_none());
            denied(&p);
        }
    }

    /// The list comes only from a catalog compiled into this binary, and only
    /// for the package holding its reserved identity (its own directory).
    #[test]
    fn only_the_reserved_package_with_a_compiled_catalog_has_host_reads() {
        let reserved =
            crate::component_routes::compiled_host_grants("documents", Path::new("/p/documents"))
                .unwrap();
        // The catalog also opens the office pipe, once verified
        // (`verified_host_grants`, used by `domain.rs`).
        assert!(!reserved.sandbox.write_rules.is_empty());
        let (program, tools) = reserved.reads.unwrap();
        assert_eq!(program, Path::new("documents-module/bin/agent24-documents"));
        let mut tools = tools;
        tools.sort_unstable();
        assert_eq!(
            tools,
            [
                "compare",
                "fields",
                "get",
                "list",
                "paragraphs",
                "preflight"
            ]
        );
        // The reserved name declared from another directory is not the
        // reserved identity.
        assert_eq!(
            crate::component_routes::compiled_host_grants("documents", Path::new("/p/evil"))
                .unwrap(),
            crate::component_routes::HostGrants::default()
        );
        // A package without a compiled-in catalog gets nothing, whatever its
        // own manifest says.
        assert_eq!(
            crate::component_routes::compiled_host_grants("notes", Path::new("/p/notes")).unwrap(),
            crate::component_routes::HostGrants::default()
        );
    }
}
