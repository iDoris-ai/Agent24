//! First-party package list compiled into the kernel (P1-1).
//!
//! The list is data (`locks/first-party-packages.json`). This module parses
//! it and verifies the installed manifest and launch program.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use agent24_components::sign::{CodesignWith, CommandRunner, SystemRunner, team_requirement};
use agent24_os_proto::manifest::{
    manifest_digest, manifest_semantic_digest, read_published_manifest,
};
use agent24_os_proto::sandbox::SandboxGrants;
use serde::Deserialize;

const FIRST_PARTY_PACKAGES_JSON: &str = include_str!("../../../../locks/first-party-packages.json");

/// One row of the compiled-in first-party list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FirstPartyPackage {
    pub name: String,
    /// Distinct semantic digests from `package-integrity manifest-digest`.
    /// YAML layout and top-level `integrity` may change during installation.
    pub manifest_digests: Vec<String>,
    pub signing_identifier: String,
    pub sandbox: SandboxGrants,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FirstPartyListError {
    #[error("first-party package list is not JSON: {0}")]
    Json(String),
    #[error("first-party package list repeats name {0}")]
    DuplicateName(String),
    #[error("missing or invalid first-party manifest digests for {0}")]
    InvalidDigests(String),
    #[error("empty first-party signing identifier for {0}")]
    EmptyIdentifier(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: String,
    manifest_digests: Vec<String>,
    signing_identifier: String,
    #[serde(default)]
    sandbox: SandboxGrants,
}

/// Parse a first-party list. A repeated `name` is an error.
///
/// # Errors
/// Invalid JSON, duplicate names, invalid digests, blank signing identifiers or invalid sandbox grants.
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
        if row.manifest_digests.is_empty()
            || !row.manifest_digests.iter().all(|digest| {
                digest
                    .strip_prefix("sha256:")
                    .is_some_and(agent24_components::integrity::is_sha256_hex)
            })
        {
            return Err(FirstPartyListError::InvalidDigests(row.name));
        }
        if row.signing_identifier.trim().is_empty() {
            return Err(FirstPartyListError::EmptyIdentifier(row.name));
        }
        packages.push(FirstPartyPackage {
            name: row.name,
            manifest_digests: row.manifest_digests,
            signing_identifier: row.signing_identifier,
            sandbox: row.sandbox,
        });
    }
    Ok(packages)
}

/// The list compiled into this binary.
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
pub(crate) fn first_party_package(name: &str) -> Option<&'static FirstPartyPackage> {
    first_party_packages().iter().find(|row| row.name == name)
}

impl crate::domain::Package {
    /// One snapshot per discovered package, shared by consent, host grants and launch.
    pub(crate) fn first_party_identity(&self) -> Option<&agent24_domain::SpawnCommand> {
        self.first_party_identity_with(cfg!(target_os = "macos").then_some(SystemRunner))
    }

    pub(crate) fn first_party_identity_with(
        &self,
        codesign: Option<impl CommandRunner>,
    ) -> Option<&agent24_domain::SpawnCommand> {
        self.first_party_identity_in(first_party_packages(), codesign)
    }

    pub(crate) fn first_party_identity_in(
        &self,
        packages: &[FirstPartyPackage],
        codesign: Option<impl CommandRunner>,
    ) -> Option<&agent24_domain::SpawnCommand> {
        if self.market.is_some() {
            return None;
        }
        self.first_party
            .get_or_init(|| {
                let row = packages
                    .iter()
                    .find(|row| row.name == self.manifest.name())?;
                // Bind this read to discovery's exact handshake bytes before
                // comparing the semantic digest with the compiled list.
                let bytes = read_published_manifest(&self.dir.join("domain-os.yml")).ok()??;
                if manifest_digest(&bytes) != self.digest
                    || !row
                        .manifest_digests
                        .contains(&manifest_semantic_digest(&bytes).ok()?)
                {
                    return None;
                }
                let spawn = self.manifest.spawn()?;
                let program = agent24_os_proto::launch::resolve(spawn, &self.dir).ok()?;
                let root = self.dir.canonicalize().ok()?;
                let relative = program.strip_prefix(root).ok()?.to_str()?;
                if let Some(runner) = codesign {
                    // A file has no audit token. Apply the enrolment Developer ID
                    // requirement and the pinned identifier together in one check.
                    let team = team_requirement(agent24_os_proc::DEVELOPER_ID_TEAM_ID).ok()?;
                    let requirement = format!("{team} and identifier {:?}", row.signing_identifier);
                    CodesignWith(runner)
                        .check_requirement(&program, &requirement, false)
                        .ok()?;
                }
                Some(agent24_domain::SpawnCommand {
                    command: format!("./{relative}"),
                    args: spawn.args.clone(),
                })
            })
            .as_ref()
    }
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

        let bytes = include_bytes!("../../agent24-documents/domain-os.yml");
        let digest = manifest_semantic_digest(bytes).unwrap();
        assert_eq!(documents.manifest_digests, std::slice::from_ref(&digest));
        assert_eq!(sin90.manifest_digests.len(), 1);
    }

    fn row() -> serde_json::Value {
        serde_json::json!({
            "name": "sample",
            "manifest_digests": [manifest_semantic_digest(b"name: sample").unwrap()],
            "signing_identifier": "sample.id",
        })
    }

    #[test]
    fn compiled_sandbox_declarations_are_valid() {
        let rows: Vec<serde_json::Value> = serde_json::from_str(FIRST_PARTY_PACKAGES_JSON).unwrap();
        for row in rows {
            if let Some(entries) = row.get("sandbox") {
                serde_json::from_value::<SandboxGrants>(entries.clone())
                    .unwrap_or_else(|err| panic!("invalid sandbox for {}: {err}", row["name"]));
            }
        }
    }

    #[test]
    fn rejects_invalid_sandbox_declarations() {
        for entries in [
            serde_json::json!(["mach:unknown"]),
            serde_json::json!(["mach:audio", "mach:audio"]),
            serde_json::json!(["exec:data/../tool"]),
        ] {
            let mut sample = row();
            sample["sandbox"] = entries;
            assert!(parse_first_party_packages(&serde_json::json!([sample]).to_string()).is_err());
        }
    }

    #[test]
    fn duplicate_name_is_an_error() {
        let json = serde_json::json!([row(), row()]);
        let err = parse_first_party_packages(&json.to_string()).unwrap_err();
        assert_eq!(err, FirstPartyListError::DuplicateName("sample".to_owned()));
    }

    #[test]
    fn rejects_empty_digest_list() {
        let mut sample = row();
        sample["manifest_digests"] = serde_json::json!([]);
        assert!(parse_first_party_packages(&serde_json::json!([sample]).to_string()).is_err());
    }

    #[test]
    fn rejects_any_malformed_digest() {
        for bad in [
            "sha256:aa".to_owned(),
            "a".repeat(64),
            format!("sha256:{}", "A".repeat(64)),
            format!("sha256:{}", "g".repeat(64)),
        ] {
            let mut sample = row();
            sample["manifest_digests"]
                .as_array_mut()
                .unwrap()
                .push(bad.into());
            assert!(parse_first_party_packages(&serde_json::json!([sample]).to_string()).is_err());
        }
    }

    #[test]
    fn rejects_empty_signing_identifier() {
        let mut sample = row();
        sample["signing_identifier"] = "".into();
        assert!(parse_first_party_packages(&serde_json::json!([sample]).to_string()).is_err());
    }
}
