//! Host-owned record of packages installed with `agent24 os install --dev`.
//!
//! Development mode skips only the Developer ID / Hardened Runtime / trusted
//! team check. The record lives in the state directory, next to the trusted
//! teams file, never inside a package: a package must not be able to declare
//! itself a development install. Each entry binds a module name to the exact
//! manifest digest the user accepted, so a package whose contents change, or a
//! later normal install under the same name, no longer matches.
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const FILE_NAME: &str = "os-dev-packages.json";

pub fn default_path() -> Option<PathBuf> {
    agent24_protocol::state_file::state_dir().map(|dir| dir.join(FILE_NAME))
}

/// Missing or unsafe record (same ownership and mode rules as the trusted
/// teams file) means no development installs: verification fails closed.
pub fn load(path: &Path) -> BTreeMap<String, String> {
    match read(path) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "cannot read OS development installs; treating none as development installs");
            BTreeMap::new()
        }
    }
}

/// Whether `name` is recorded as a development install of exactly `digest`.
pub fn contains(path: &Path, name: &str, digest: &str) -> bool {
    load(path)
        .get(name)
        .is_some_and(|recorded| recorded == digest)
}

fn read(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let bytes = match crate::trusted_teams::read_trust_file(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err),
    };
    Ok(serde_json::from_slice(&bytes)?)
}

/// Record (`Some(digest)`) or forget (`None`) one development install.
pub fn set(path: &Path, name: &str, digest: Option<&str>) -> Result<(), String> {
    write_update(path, name, digest).map_err(|err| err.to_string())
}

fn write_update(path: &Path, name: &str, digest: Option<&str>) -> io::Result<()> {
    use fs2::FileExt;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing state directory"))?;
    fs::create_dir_all(dir)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let lock = options.open(dir.join("os-dev-packages.lock"))?;
    lock.lock_exclusive()?;
    // An unreadable record is refused rather than rewritten from empty, so a
    // damaged file is never silently replaced.
    let mut entries = read(path)?;
    match digest {
        Some(digest) => {
            entries.insert(name.to_owned(), digest.to_owned());
        }
        None => {
            if entries.remove(name).is_none() {
                return Ok(());
            }
        }
    }
    let bytes = serde_json::to_vec_pretty(&entries)?;
    let tmp = dir.join(format!(".os-dev-packages.{}.tmp", std::process::id()));
    if fs::symlink_metadata(&tmp).is_ok() {
        fs::remove_file(&tmp)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn record_is_bound_to_name_and_digest_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(!contains(&path, "notes", "sha256:aa"));
        set(&path, "notes", Some("sha256:aa")).unwrap();
        assert!(contains(&path, "notes", "sha256:aa"));
        assert!(!contains(&path, "notes", "sha256:bb"), "other contents");
        assert!(!contains(&path, "other", "sha256:aa"), "other name");
        set(&path, "notes", None).unwrap();
        assert!(!contains(&path, "notes", "sha256:aa"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            set(&path, "notes", Some("sha256:aa")).unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
            assert!(
                !contains(&path, "notes", "sha256:aa"),
                "a record others can write is ignored"
            );
        }
    }
}

/// End-to-end through install and discovery with a verifier that sees every
/// executable as ad-hoc signed (no Team ID), as a developer without a
/// Developer ID produces. macOS only: elsewhere no signature is checked.
#[cfg(all(test, target_os = "macos"))]
mod flow_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::signature::Policy;
    use agent24_components::{
        install::InstallError,
        sign::{SignatureVerifier, SigningRequirement},
    };
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    struct AdHoc;
    impl SignatureVerifier for AdHoc {
        fn verify_any_signature(&self, _: &std::path::Path) -> Result<(), InstallError> {
            Ok(())
        }
        fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
            Err(InstallError::SignatureMismatch)
        }
    }

    fn src_pkg(root: &Path, name: &str) -> PathBuf {
        let d = root.join(format!("src-{name}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join(crate::discovery::MANIFEST_FILE),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/{name}\n"
            ),
        )
        .unwrap();
        crate::test_support::seal_exit_stub(&d, &format!("bin/{name}")).unwrap();
        d
    }

    fn daemon_policy(record: &Path) -> Policy {
        let mut policy = Policy::new(Arc::new(AdHoc), None);
        policy.dev_record = Some(record.to_owned());
        policy.dev_name_allowed = Arc::new(|name| name != "reserved1");
        policy
    }

    fn digest_of(dir: &Path) -> String {
        crate::discovery::manifest_digest(&fs::read(dir.join("domain-os.yml")).unwrap())
    }

    #[test]
    fn adhoc_package_needs_dev_to_install_and_the_error_text_is_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let pkgs = t.path().join("packages");
        let src = src_pkg(t.path(), "notes");
        let policy = Policy::new(Arc::new(AdHoc), None);
        let err = crate::install::install_with_policy(&src, &pkgs, &policy).unwrap_err();
        assert_eq!(
            err.to_string(),
            "source package rejected: signature_invalid: bin/notes (requires Developer ID and Hardened Runtime)"
        );
        assert!(!pkgs.join("notes").exists());
        let dest = crate::install::install_with_policy(&src, &pkgs, &policy.dev_install()).unwrap();
        assert_eq!(dest, pkgs.join("notes"));
    }

    /// Development mode still needs an intact (at least ad-hoc) signature.
    #[test]
    fn dev_install_refuses_an_unsigned_executable() {
        struct Unsigned;
        impl SignatureVerifier for Unsigned {
            fn verify(&self, _: &Path, _: &SigningRequirement) -> Result<(), InstallError> {
                Err(InstallError::SignatureMismatch)
            }
        }
        let t = tempfile::tempdir().unwrap();
        let pkgs = t.path().join("packages");
        let policy = Policy::new(Arc::new(Unsigned), None).dev_install();
        let err = crate::install::install_with_policy(&src_pkg(t.path(), "notes"), &pkgs, &policy)
            .unwrap_err();
        assert!(
            err.to_string().contains("signature_invalid: bin/notes"),
            "{err}"
        );
        assert!(!pkgs.join("notes").exists());
    }

    #[test]
    fn discovery_honours_only_a_matching_record_for_an_unreserved_name() {
        let t = tempfile::tempdir().unwrap();
        let pkgs = t.path().join("packages");
        let record = t.path().join(FILE_NAME);
        let dev = Policy::new(Arc::new(AdHoc), None).dev_install();
        for name in ["notes", "plain", "reserved1"] {
            crate::install::install_with_policy(&src_pkg(t.path(), name), &pkgs, &dev).unwrap();
        }
        set(&record, "notes", Some(&digest_of(&pkgs.join("notes")))).unwrap();
        set(
            &record,
            "reserved1",
            Some(&digest_of(&pkgs.join("reserved1"))),
        )
        .unwrap();
        let policy = daemon_policy(&record);
        let cancel = CancellationToken::new();

        let scan = crate::discovery::scan_with_policy(&pkgs, &cancel, &policy);
        let found: Vec<_> = scan
            .found
            .iter()
            .map(|d| (d.manifest.name().to_owned(), d.dev))
            .collect();
        assert_eq!(found, vec![("notes".to_owned(), true)]);
        let refused: Vec<_> = scan.refused.iter().map(|r| r.integrity).collect();
        assert_eq!(
            refused,
            vec![Some(agent24_components::integrity::IntegrityReason::SignatureRejected); 2]
        );

        // Restart recheck: the development package passes, a non-development
        // ad-hoc package does not, and the same record is ignored by a path
        // that must not honour it.
        let digest = digest_of(&pkgs.join("notes"));
        crate::discovery::recheck_with_policy(&pkgs.join("notes"), &digest, &cancel, &policy)
            .unwrap();
        let plain = digest_of(&pkgs.join("plain"));
        assert!(
            crate::discovery::recheck_with_policy(&pkgs.join("plain"), &plain, &cancel, &policy)
                .is_err()
        );
        assert!(
            crate::discovery::recheck_with_policy(
                &pkgs.join("notes"),
                &digest,
                &cancel,
                &policy.without_dev()
            )
            .is_err()
        );
    }

    #[test]
    fn a_changed_development_package_is_refused_by_integrity() {
        let t = tempfile::tempdir().unwrap();
        let pkgs = t.path().join("packages");
        let record = t.path().join(FILE_NAME);
        let dev = Policy::new(Arc::new(AdHoc), None).dev_install();
        let dest =
            crate::install::install_with_policy(&src_pkg(t.path(), "notes"), &pkgs, &dev).unwrap();
        let digest = digest_of(&dest);
        set(&record, "notes", Some(&digest)).unwrap();
        let exe = dest.join("bin/notes");
        crate::test_support::make_writable(&exe).unwrap();
        let mut bytes = fs::read(&exe).unwrap();
        bytes.push(0);
        fs::write(&exe, bytes).unwrap();
        let err = crate::discovery::recheck_with_policy(
            &dest,
            &digest,
            &CancellationToken::new(),
            &daemon_policy(&record),
        )
        .unwrap_err();
        assert_eq!(
            err.integrity(),
            Some(agent24_components::integrity::IntegrityReason::HashMismatch),
            "{err}"
        );
    }
}
