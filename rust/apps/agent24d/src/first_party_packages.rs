//! First-party package list compiled into the kernel (P1-1).
//!
//! The list is data (`locks/first-party-packages.json`). This module parses
//! it and looks a package up by name. It does not decide consent or grants.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde::Deserialize;

const FIRST_PARTY_PACKAGES_JSON: &str = include_str!("../../../../locks/first-party-packages.json");

/// One row of the compiled-in first-party list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FirstPartyPackage {
    pub name: String,
    /// Every manifest digest this package ships with (one per build whose
    /// manifest bytes differ, such as the two macOS architectures).
    #[allow(dead_code, reason = "P1-2 compares the digest; P1-1 only stores it")]
    pub manifest_digests: Vec<String>,
    #[allow(
        dead_code,
        reason = "P1-2 compares the signing id; P1-1 only stores it"
    )]
    pub signing_identifier: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FirstPartyListError {
    #[error("first-party package list is not JSON: {0}")]
    Json(String),
    #[error("first-party package list repeats name {0}")]
    DuplicateName(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: String,
    manifest_digests: Vec<String>,
    signing_identifier: String,
}

/// Parse a first-party list. A repeated `name` is an error.
///
/// # Errors
/// The text is not the list's JSON shape, or two rows share a name.
pub(crate) fn parse_first_party_packages(
    json: &str,
) -> Result<Vec<FirstPartyPackage>, FirstPartyListError> {
    let raw: Vec<RawPackage> =
        serde_json::from_str(json).map_err(|err| FirstPartyListError::Json(err.to_string()))?;
    let mut seen = BTreeSet::new();
    let mut packages = Vec::with_capacity(raw.len());
    for row in raw {
        if !seen.insert(row.name.clone()) {
            return Err(FirstPartyListError::DuplicateName(row.name));
        }
        packages.push(FirstPartyPackage {
            name: row.name,
            manifest_digests: row.manifest_digests,
            signing_identifier: row.signing_identifier,
        });
    }
    Ok(packages)
}

/// The list compiled into this binary.
#[allow(
    dead_code,
    reason = "P1-2 reads the compiled-in list; P1-1 only makes it available"
)]
pub(crate) fn first_party_packages() -> &'static [FirstPartyPackage] {
    static TABLE: OnceLock<Vec<FirstPartyPackage>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            parse_first_party_packages(FIRST_PARTY_PACKAGES_JSON).unwrap_or_else(|err| {
                panic!("compiled-in first-party package list: {err}");
            })
        })
        .as_slice()
}

/// The compiled-in row for `name`, if the list has one.
#[allow(
    dead_code,
    reason = "P1-2 looks packages up by name; P1-1 only provides the lookup"
)]
pub(crate) fn first_party_package(name: &str) -> Option<&'static FirstPartyPackage> {
    first_party_packages().iter().find(|row| row.name == name)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn compiled_list_parses_and_contains_both_bundled_names() {
        let list = parse_first_party_packages(FIRST_PARTY_PACKAGES_JSON).unwrap();
        assert_eq!(list.len(), 2);
        let documents = first_party_package("documents").unwrap();
        let sin90 = first_party_package("sin90").unwrap();
        assert_eq!(documents.name, "documents");
        assert_eq!(documents.signing_identifier, "agent24-documents");
        assert_eq!(sin90.name, "sin90");
        assert_eq!(sin90.signing_identifier, "sin90");

        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agent24-documents/domain-os.yml");
        let bytes = std::fs::read(&manifest).unwrap();
        let digest = agent24_os_proto::manifest::manifest_digest(&bytes);
        assert_eq!(documents.manifest_digests, std::slice::from_ref(&digest));
        assert_eq!(sin90.manifest_digests.len(), 2);

        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/desktop/scripts/manifest-digest.sh");
        let output = std::process::Command::new("bash")
            .arg(script)
            .arg(manifest)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "manifest-digest.sh failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), digest);
    }

    #[test]
    fn duplicate_name_is_an_error() {
        let json = r#"
        [
          {"name":"sample","manifest_digests":["sha256:aa"],"signing_identifier":"id-a"},
          {"name":"sample","manifest_digests":["sha256:bb"],"signing_identifier":"id-b"}
        ]
        "#;
        let err = parse_first_party_packages(json).unwrap_err();
        assert_eq!(err, FirstPartyListError::DuplicateName("sample".to_owned()));
    }
}
