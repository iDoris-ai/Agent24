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
    crate::package_permissions::PermissionTable::for_package(package).map(|table| table.host)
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
            market: None,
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

    fn listed_package(root: &Path, operations: &str, valid: bool) -> Package {
        let row = crate::first_party_packages::first_party_packages()
            .iter()
            .find(|row| crate::component_manifest::package_catalog_text(&row.name).is_none())
            .unwrap();
        let yaml = format!(
            "name: {0}\nversion: \"1\"\nroute_namespace: /api/v1/{0}\nevent_module: {0}\n\
             data_dir: ~/.agent24/os/{0}/\nimpl_kind: out_of_process_provider\n\
             kernel_capabilities: []\nspawn: {{command: bin/player}}\n{operations}",
            row.name
        );
        // The external manifest isn't bundled here. Pin the fixture's digest
        // while retaining the compiled row's identifier and grants.
        let mut fixture = row.clone();
        fixture.manifest_digests =
            vec![agent24_os_proto::manifest::manifest_semantic_digest(yaml.as_bytes()).unwrap()];
        let list = [fixture];
        let p = package(root, &yaml);
        let signer = Signed {
            identifier: if valid {
                &row.signing_identifier
            } else {
                "other"
            },
            ..signed(&p)
        };
        assert_eq!(
            p.first_party_identity_in(&list, Some(signer)).is_some(),
            valid
        );
        p
    }

    #[test]
    fn listed_package_without_catalog_gets_sandbox_only_after_verification() {
        let root = tempfile::tempdir().unwrap();
        let p = listed_package(root.path(), "", true);
        let grants = verified_host_grants(&p).unwrap();
        assert_eq!(grants.sandbox.mach_groups, ["frameworks", "audio"]);
        assert!(grants.sandbox.exec_roots.is_empty());
        assert!(grants.sandbox.write_rules.is_empty());
        assert!(grants.reads.is_none());

        let other = listed_package(root.path(), "", false);
        denied(&other);
    }

    #[test]
    fn first_party_routes_preserve_all_84_fixture_operations() {
        use crate::capabilities::{
            AssuranceLevel, Operation, RouteDecision, decide_with_operations,
        };
        use agent24_domain::operation::OperationAccess;

        // The TS array is also a YAML flow sequence. Read it directly to avoid a second fixture.
        let fixture = include_str!(
            "../../../../apps/desktop/src/main/__fixtures__/sin90-0.13.1-operations.ts"
        );
        let (_, rows) = fixture.split_once(" = [").unwrap();
        let (rows, _) = rows.split_once("\n]").unwrap();
        let yaml = format!("min_daemon_protocol: 5\noperations: [{rows}\n]\n");
        let root = tempfile::tempdir().unwrap();
        let package = listed_package(root.path(), &yaml, true);
        let d9 = crate::component_manifest::OsD9::from_package(&package).unwrap();
        assert_eq!(
            d9.permissions.source,
            Some(agent24_protocol::PackageSource::FirstParty)
        );
        let ops = crate::capabilities::ModuleOperations {
            module: d9.name,
            namespace: package.manifest.route_namespace(),
            table: d9.operations.unwrap(),
            permissions: d9.permissions,
        };
        let namespaces = [ops.namespace.clone()].into();
        assert_eq!(ops.table.len(), 84);
        for op in ops.table.iter() {
            let path = format!("{}{}", ops.namespace, op.path().replace("{id}", "7"));
            let method = op.method().parse().unwrap();
            let decision = decide_with_operations(&method, None, &path, &namespaces, Some(&ops));
            let RouteDecision::ModuleOperation {
                operation,
                level,
                declared,
            } = decision
            else {
                panic!("{}: {decision:?}", op.name());
            };
            assert_eq!(declared.name, op.name());
            assert_eq!(declared.access, op.access(), "{}", op.name());
            let expected = match op.access() {
                OperationAccess::Confirm => (Operation::ModuleConfirm, AssuranceLevel::Elevated),
                _ => (Operation::ModuleRoute, AssuranceLevel::Everyday),
            };
            assert_eq!((operation, level), expected, "{}", op.name());
        }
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
        // The verified package's permission table also opens the office pipe.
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
        // A missing catalog contributes no grants.
        assert_eq!(
            crate::component_routes::compiled_host_grants("notes", Path::new("/p/notes")).unwrap(),
            crate::component_routes::HostGrants::default()
        );
    }
}
