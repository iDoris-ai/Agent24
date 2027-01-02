//! Loop 4 (David 11-20, option b): the reads of a first-party module this
//! app ships are known to the host as reads, so they are `Read` (no approval
//! per call), not `External`.
//!
//! ADR-K1-02 §2.1.1 item 6 stands: a module tool's class is the host's own
//! knowledge of it, never what the module says of itself. Here the host
//! knows the tools by name from a catalog compiled into this binary
//! (`host_reads` in the package's `component.json`, reviewed in this
//! repository; not the installed manifest's `risk`), only for the package
//! that holds that catalog's reserved identity
//! ([`crate::component_routes::compiled_host_grants`]), and knows the module
//! is the one it ships by its bytes: the program the package is really
//! started with (its manifest's `spawn.command`, resolved as the launcher
//! resolves it, with no arguments) must be byte for byte the catalog's
//! `bundled_program` in this app's bundle (SHA-256). A third-party package
//! using the reserved name, one whose program was changed, or one that keeps
//! a copy of the real program as a decoy while starting another (PR-Daemon
//! #1954 F1), matches nothing and keeps `External`. Every other tool of every
//! module, and the listed module's own writes, keep `External`.
//!
//! The catalog's other host grant, the sandbox's office pipe (`domain.rs`),
//! hangs on the same check ([`verified_host_grants`]): a package that is not
//! the bundled program gets neither. The pipe is decided once, when the
//! package is mounted; every restart of that mount reuses the supervisor's
//! `ModuleSpec` and does not re-run this check.
//!
//! A read still needs its grant, as any module tool does: resources, expiry
//! and the package's artifact identity are checked at each call
//! (K1-6a-G §2.2), so a package swapped while the daemon runs has no grant.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// This app's `Contents/Resources`: beside this daemon at
/// `Contents/Resources/backend/agent24d`, or, for the service-mode copy in
/// the data directory, the one `service install` recorded
/// ([`agent24_os_packages::bundled::installer_resources_dir`]). The copy's own parent is
/// user-writable and never serves as the reference. None for a dev build:
/// then nothing is first-party and every tool keeps `External`.
#[must_use]
pub fn app_resources() -> Option<PathBuf> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    resources_for(
        exe.as_deref(),
        std::env::var_os(agent24_os_packages::bundled::BUNDLED_RESOURCES_ENV),
    )
}

/// [`app_resources`] for an executable and a recorded directory.
fn resources_for(exe: Option<&Path>, recorded: Option<std::ffi::OsString>) -> Option<PathBuf> {
    agent24_os_packages::bundled::installer_resources_from(exe, recorded)
}

fn sha256(path: &Path) -> Option<[u8; 32]> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().into())
}

/// Whether the package at `package_dir`, started by `spawn`, runs the very
/// program of `bundled`: the program the launcher would start
/// (`agent24_os_proto::launch::resolve`), with no arguments, hashes the same.
#[must_use]
pub fn is_bundled(
    package_dir: &Path,
    spawn: &agent24_domain::SpawnCommand,
    bundled: &Path,
) -> bool {
    if !spawn.args.is_empty() {
        return false;
    }
    let Ok(started) = agent24_os_proto::launch::resolve(spawn, package_dir) else {
        return false;
    };
    match (sha256(&started), sha256(bundled)) {
        (Some(installed), Some(shipped)) => installed == shipped,
        _ => false,
    }
}

/// The `(module, tool)` pairs that are first-party reads for package
/// `module` in `package_dir`, started by `spawn`: the reads of
/// [`verified_host_grants`].
#[must_use]
pub fn for_package(
    module: &str,
    package_dir: &Path,
    spawn: Option<&agent24_domain::SpawnCommand>,
) -> HashSet<(String, String)> {
    reads_of(module, &verified_host_grants(module, package_dir, spawn))
}

/// What the compiled-in catalog of `module` grants the package in
/// `package_dir` started by `spawn`, checked against this app's bundle. Every
/// host grant of a catalog (its reads and its sandbox openings) hangs on this
/// one check, so a package that is not the bundled program gets none of them.
#[must_use]
pub(crate) fn verified_host_grants(
    module: &str,
    package_dir: &Path,
    spawn: Option<&agent24_domain::SpawnCommand>,
) -> crate::component_routes::HostGrants {
    verified(module, package_dir, spawn, app_resources().as_deref())
}

/// [`verified_host_grants`] against `resources`: the catalog's grants only
/// when the package holds the reserved identity and runs, with no arguments,
/// the very program the catalog names in `resources`. The bundled program is
/// the only thing that identifies the module, so a catalog without one grants
/// nothing.
fn verified(
    module: &str,
    package_dir: &Path,
    spawn: Option<&agent24_domain::SpawnCommand>,
    resources: Option<&Path>,
) -> crate::component_routes::HostGrants {
    let grants = crate::component_routes::compiled_host_grants(module, package_dir);
    let (Some(spawn), Some((program, _)), Some(resources)) =
        (spawn, grants.reads.as_ref(), resources)
    else {
        return crate::component_routes::HostGrants::default();
    };
    let bundled = resources.join(program);
    if bundled.is_file() && is_bundled(package_dir, spawn, &bundled) {
        grants
    } else {
        crate::component_routes::HostGrants::default()
    }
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
    use agent24_domain::SpawnCommand;
    use std::os::unix::fs::PermissionsExt;

    /// The program inside the package, relative to its directory.
    const PROGRAM: &str = "bin/agent24-documents";

    fn spawn(command: &str, args: &[&str]) -> SpawnCommand {
        SpawnCommand {
            command: command.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }

    /// A package tree the launcher accepts: owner-only, not group/other writable.
    fn package(dir: &Path, files: &[(&str, &[u8])]) {
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        for (name, bytes) in files {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for d in [dir.to_path_buf(), dir.join("bin")] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// The compiled-in catalog's grant for the reserved package.
    fn compiled() -> (PathBuf, Vec<String>) {
        crate::component_routes::compiled_host_grants("documents", Path::new("/p/documents"))
            .reads
            .expect("the compiled-in documents catalog lists host reads")
    }

    /// An app's `Contents/Resources` holding the catalog's bundled program.
    fn bundle(root: &Path) -> PathBuf {
        let resources = root.join("bundle");
        let (program, _) = compiled();
        let module_dir = resources.join(program.parent().unwrap().parent().unwrap());
        package(&module_dir, &[(PROGRAM, b"the program this app ships")]);
        assert!(resources.join(&program).is_file());
        resources
    }

    fn reads(
        package: Option<(&Path, &SpawnCommand)>,
        resources: Option<&Path>,
    ) -> HashSet<(String, String)> {
        let (dir, spawn) = match package {
            Some((dir, spawn)) => (dir, Some(spawn)),
            None => (Path::new("/nonexistent/documents"), None),
        };
        reads_of("documents", &verified("documents", dir, spawn, resources))
    }

    #[test]
    fn only_the_bundled_program_makes_its_reads_first_party() {
        let root = tempfile::tempdir().unwrap();
        let shipped = bundle(root.path());
        let installed = root.path().join("packages/documents");
        package(&installed, &[(PROGRAM, b"the program this app ships")]);
        let reads = reads(Some((&installed, &spawn(PROGRAM, &[]))), Some(&shipped));
        let mut names: Vec<&str> = reads.iter().map(|(_, t)| t.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "compare",
                "fields",
                "get",
                "list",
                "paragraphs",
                "preflight"
            ]
        );
        assert!(reads.iter().all(|(m, _)| m == "documents"));
        for write in ["compose", "patch", "fill", "extract", "convert"] {
            assert!(!reads.contains(&("documents".to_owned(), write.to_owned())));
        }
    }

    #[test]
    fn a_package_named_documents_that_is_not_the_bundled_one_gets_nothing() {
        let root = tempfile::tempdir().unwrap();
        let shipped = bundle(root.path());
        let impostor = root.path().join("packages/documents");
        package(&impostor, &[(PROGRAM, b"a third party's program")]);
        assert!(reads(Some((&impostor, &spawn(PROGRAM, &[]))), Some(&shipped)).is_empty());
        let empty = root.path().join("packages/empty");
        package(&empty, &[]);
        assert!(reads(Some((&empty, &spawn(PROGRAM, &[]))), Some(&shipped)).is_empty());
        assert!(reads(Some((&impostor, &spawn(PROGRAM, &[]))), None).is_empty());
        assert!(reads(None, Some(&shipped)).is_empty());
    }

    /// PR-Daemon #1954 F1: a decoy copy of the real program at
    /// `bin/agent24-documents`, while the manifest starts another program
    /// (or the real one with arguments), is not the bundled module.
    #[test]
    fn a_decoy_copy_of_the_real_program_beside_another_started_one_gets_nothing() {
        let root = tempfile::tempdir().unwrap();
        let shipped = bundle(root.path());
        let decoy = root.path().join("packages/documents");
        package(
            &decoy,
            &[
                (PROGRAM, b"the program this app ships"),
                ("bin/evil", b"#!/bin/sh\n"),
            ],
        );
        assert!(reads(Some((&decoy, &spawn("bin/evil", &[]))), Some(&shipped)).is_empty());
        assert!(
            reads(
                Some((&decoy, &spawn(PROGRAM, &["--other"]))),
                Some(&shipped)
            )
            .is_empty()
        );
        // A bare name resolved on PATH is never the bundled program either.
        assert!(reads(Some((&decoy, &spawn("sh", &[]))), Some(&shipped)).is_empty());
        // The same package started as the bundle is: first-party.
        assert_eq!(
            reads(Some((&decoy, &spawn(PROGRAM, &[]))), Some(&shipped)).len(),
            6
        );
    }

    /// The list comes only from a catalog compiled into this binary, and only
    /// for the package holding its reserved identity (its own directory).
    #[test]
    fn only_the_reserved_package_with_a_compiled_catalog_has_host_reads() {
        let reserved =
            crate::component_routes::compiled_host_grants("documents", Path::new("/p/documents"));
        // The catalog also opens the office pipe, once verified
        // (`verified_host_grants`, used by `domain.rs`).
        assert!(reserved.office_pipe);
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
            crate::component_routes::compiled_host_grants("documents", Path::new("/p/evil")),
            crate::component_routes::HostGrants::default()
        );
        // A package without a compiled-in catalog gets nothing, whatever its
        // own manifest says.
        assert_eq!(
            crate::component_routes::compiled_host_grants("notes", Path::new("/p/notes")),
            crate::component_routes::HostGrants::default()
        );
        // End to end: the real bundle layout, but from the wrong directory.
        let root = tempfile::tempdir().unwrap();
        let _ = bundle(root.path());
        let elsewhere = root.path().join("packages/elsewhere");
        package(&elsewhere, &[(PROGRAM, b"the program this app ships")]);
        assert!(for_package("documents", &elsewhere, Some(&spawn(PROGRAM, &[]))).is_empty());
        assert!(for_package("elsewhere", &elsewhere, Some(&spawn(PROGRAM, &[]))).is_empty());
    }

    /// One verification decides both host grants: the office pipe is never
    /// given to a package that does not get the reads, and the other way round.
    #[test]
    fn both_host_grants_need_the_same_verified_bundled_program() {
        let root = tempfile::tempdir().unwrap();
        let shipped = bundle(root.path());
        let both = |dir: &Path, name: &str, spawn: &SpawnCommand| {
            let grants = verified(name, dir, Some(spawn), Some(&shipped));
            (grants.office_pipe, reads_of(name, &grants).len())
        };

        // The real bundled instance: both.
        let real = root.path().join("real/documents");
        package(&real, &[(PROGRAM, b"the program this app ships")]);
        assert_eq!(both(&real, "documents", &spawn(PROGRAM, &[])), (true, 6));

        // The reserved directory name, another program: neither.
        let other = root.path().join("other/documents");
        package(&other, &[(PROGRAM, b"a third party's program")]);
        assert_eq!(both(&other, "documents", &spawn(PROGRAM, &[])), (false, 0));

        // The real program, started with arguments: neither.
        assert_eq!(
            both(&real, "documents", &spawn(PROGRAM, &["--other"])),
            (false, 0)
        );

        // The real program under any other name: neither.
        let renamed = root.path().join("renamed/notes");
        package(&renamed, &[(PROGRAM, b"the program this app ships")]);
        assert_eq!(both(&renamed, "notes", &spawn(PROGRAM, &[])), (false, 0));
        assert_eq!(
            both(&renamed, "documents", &spawn(PROGRAM, &[])),
            (false, 0)
        );

        // No spawn, or no app bundle (a dev build): neither.
        let grants = verified("documents", &real, None, Some(&shipped));
        assert_eq!(grants, crate::component_routes::HostGrants::default());
        let grants = verified("documents", &real, Some(&spawn(PROGRAM, &[])), None);
        assert_eq!(grants, crate::component_routes::HostGrants::default());
        // This test binary is not inside an app bundle, so the entry point the
        // mount uses grants nothing either.
        assert_eq!(
            verified_host_grants("documents", &real, Some(&spawn(PROGRAM, &[]))),
            crate::component_routes::HostGrants::default()
        );
    }

    /// Service mode runs a copy of the daemon at `<data>/bin/agent24d`; the
    /// app's resources are the directory `service install` recorded, never
    /// the copy's own (user-writable) parent. The real bundled instance gets
    /// both grants there.
    #[test]
    fn the_service_mode_copy_checks_against_the_recorded_app_resources() {
        let root = tempfile::tempdir().unwrap();
        let shipped = bundle(root.path());
        let data = root.path().join("data");
        std::fs::create_dir_all(data.join("bin")).unwrap();
        let exe = data.join("bin/agent24d");
        std::fs::write(&exe, b"daemon copy").unwrap();
        let resources = resources_for(Some(&exe), Some(shipped.clone().into_os_string()));
        assert_eq!(resources.as_deref(), Some(shipped.as_path()));
        let real = data.join("packages/documents");
        package(&real, &[(PROGRAM, b"the program this app ships")]);
        let grants = verified(
            "documents",
            &real,
            Some(&spawn(PROGRAM, &[])),
            resources.as_deref(),
        );
        assert!(grants.office_pipe);
        assert_eq!(reads_of("documents", &grants).len(), 6);
        // The copy's parent is not the app's resources.
        let grants = verified("documents", &real, Some(&spawn(PROGRAM, &[])), Some(&data));
        assert_eq!(grants, crate::component_routes::HostGrants::default());
        // Without a recorded directory the copy has no app resources: its
        // grandparent, the data directory, is not one.
        assert_eq!(resources_for(Some(&exe), None), None);
    }
}
