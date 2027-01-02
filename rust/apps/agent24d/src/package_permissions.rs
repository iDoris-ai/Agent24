//! Resolve the package's effective operations and host grants together at mount.
use std::collections::BTreeMap;

use agent24_domain::DomainOsManifest;
use agent24_domain::operation::OperationAccess;

use crate::component_routes::{HostGrants, compiled_host_grants};
use crate::domain::Package;

use agent24_protocol::PackageSource as Source;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PermissionTable {
    pub(crate) source: Option<Source>,
    access: BTreeMap<String, OperationAccess>,
    pub(crate) host: HostGrants,
}

impl PermissionTable {
    pub(crate) fn for_package(package: &Package) -> Result<Self, String> {
        let source = if package.market.is_some() {
            Source::Market
        } else if package.first_party_identity().is_some() {
            Source::FirstParty
        } else if package.dev {
            Source::Development
        } else {
            // Discovery has already admitted this package under the team policy.
            Source::TrustedTeam
        };
        let mut table = Self::for_source(source, package)?;
        table.source = Some(source);
        Ok(table)
    }

    fn for_source(source: Source, package: &Package) -> Result<Self, String> {
        let manifest = &package.manifest;
        match source {
            Source::FirstParty => {
                let name = manifest.name();
                let mut host = compiled_host_grants(name, &package.dir)?;
                if let Some(row) = crate::first_party_packages::first_party_package(name) {
                    host.sandbox.union_with(&row.sandbox);
                }
                Ok(Self {
                    host,
                    ..Self::declared(manifest)
                })
            }
            Source::Market => {
                let entry = package
                    .market
                    .as_ref()
                    .ok_or("missing verified market entry")?;
                Ok(Self {
                    source: Some(Source::Market),
                    access: entry.permissions(),
                    host: HostGrants {
                        sandbox: entry.sandbox().clone(),
                        ..HostGrants::default()
                    },
                })
            }
            Source::Development => Ok(Self::declared(manifest)),
            Source::TrustedTeam => {
                let mut table = Self::declared(manifest);
                for access in table.access.values_mut() {
                    if *access == OperationAccess::Read {
                        *access = OperationAccess::Write;
                    }
                }
                Ok(table)
            }
        }
    }

    /// Compiled-in modules also retain their declared operation levels.
    pub(crate) fn declared(manifest: &DomainOsManifest) -> Self {
        Self {
            source: None,
            access: manifest
                .operations()
                .unwrap_or_default()
                .iter()
                .map(|op| (op.name().to_owned(), op.access()))
                .collect(),
            host: HostGrants::default(),
        }
    }

    pub(crate) fn access(&self, name: &str) -> OperationAccess {
        self.access
            .get(name)
            .copied()
            .unwrap_or(OperationAccess::Write)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn trusted_team_gets_only_default_sandbox_and_missing_permissions_fail_closed() {
        let manifest =
            DomainOsManifest::from_yaml(include_str!("../../agent24-documents/domain-os.yml"))
                .unwrap();
        let package = Package {
            dir: manifest.name().into(),
            manifest,
            digest: String::new(),
            market: None,
            first_party: std::sync::OnceLock::from(None),
            signing_team: Some("TEAM123456".into()),
            dev: false,
        };
        let table = PermissionTable::for_package(&package).unwrap();
        assert_eq!(table.host.sandbox, Default::default());
        assert_eq!(table.access("missing"), OperationAccess::Write);
        assert!(PermissionTable::for_source(Source::Market, &package).is_err());
    }
}
