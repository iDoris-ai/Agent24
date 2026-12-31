//! Module identity directory (COMPONENT-SPEC-v1 甲.4).
//!
//! The one source of trusted module ids. Three kinds of record:
//!
//! - a **reserved identity** ([`Reserved`]) comes from data compiled into the
//!   kernel and says which id is expected, from which origin, owning which
//!   capability ids. It exists whether or not the module is installed;
//! - a **verified instance** ([`Claim`]) is a registration whose origin and
//!   capabilities agree with the directory; it claims its id;
//! - a **conflicting instance** is refused with a [`Conflict`] and leaves no
//!   record.
//!
//! Nothing here names a module. Every id comes from the sources handed to
//! [`IdentityDirectory::from_sources`].

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde::Deserialize;

/// Capability ids with this prefix are generated for MCP servers; no module may declare one.
pub const MCP_CAPABILITY_PREFIX: &str = "mcp-";

/// Where an instance comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A domain package on disk, in the directory `dir_name`.
    Package { dir_name: String },
    /// A resident service installed from an embedded lock.
    Resident,
    /// An attached module, registered with the manifest of this digest.
    Attach { manifest_digest: String },
    /// A remote module.
    Remote,
    /// A component whose state the desktop reports.
    DesktopReported,
    /// A responsibility of the kernel itself.
    Kernel,
}

/// [`Origin`] without its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    Package,
    Resident,
    Attach,
    Remote,
    DesktopReported,
    Kernel,
}

impl Origin {
    pub fn kind(&self) -> OriginKind {
        match self {
            Self::Package { .. } => OriginKind::Package,
            Self::Resident => OriginKind::Resident,
            Self::Attach { .. } => OriginKind::Attach,
            Self::Remote => OriginKind::Remote,
            Self::DesktopReported => OriginKind::DesktopReported,
            Self::Kernel => OriginKind::Kernel,
        }
    }

    /// Whether `other` is the same source as this one. Two packages are the same
    /// source when they sit in the same directory. An attached module that
    /// re-registers with a new manifest is still the same source.
    pub fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Package { dir_name: a }, Self::Package { dir_name: b }) => a == b,
            _ => self.kind() == other.kind(),
        }
    }
}

/// A reserved identity: the id a trusted source expects, where its instance must
/// come from, and the capability ids it may own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reserved {
    pub id: String,
    pub origin: Origin,
    pub provides: Vec<String>,
    /// Which compiled-in source declared it, for logs and panics.
    pub source: String,
}

/// One `locks/expected/*` file: a module that has no lock or manifest yet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    id: String,
    origin: OriginKind,
    #[serde(default)]
    provides: Vec<String>,
    /// Free text for people. Not read.
    #[serde(default)]
    #[allow(dead_code)]
    note: Option<String>,
}

impl Reserved {
    /// Parse one `locks/expected/*` file. A package is expected in the directory
    /// named after its id. An attached module is expected without a digest: the
    /// handshake's `manifest_digest` stands in for a lock (甲.1), so the reserved
    /// identity fixes only the id, the attach origin and the capability ids it
    /// may own. Only an attached registration can then claim that id.
    pub fn from_expected_json(json: &str, source: &str) -> Result<Self, String> {
        let expected: Expected =
            serde_json::from_str(json).map_err(|err| format!("{source}: {err}"))?;
        let origin = match expected.origin {
            OriginKind::Package => Origin::Package {
                dir_name: expected.id.clone(),
            },
            OriginKind::Resident => Origin::Resident,
            OriginKind::Remote => Origin::Remote,
            OriginKind::DesktopReported => Origin::DesktopReported,
            OriginKind::Kernel => Origin::Kernel,
            OriginKind::Attach => Origin::Attach {
                manifest_digest: String::new(),
            },
        };
        Ok(Self {
            id: expected.id,
            origin,
            provides: expected.provides,
            source: source.to_owned(),
        })
    }
}

/// A verified instance holding its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub id: String,
    pub origin: Origin,
    pub provides: Vec<String>,
}

/// Why an instance is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    /// The id is not reserved and this origin cannot introduce new ids.
    UnknownOrigin,
    /// The id is reserved for an instance from another origin.
    OriginMismatch,
    /// The capability id belongs to another module, or is another module's id,
    /// or is outside what the reserved identity may own.
    CapabilityNotOwned { capability: String },
    /// Another instance already holds this id.
    AlreadyClaimed,
    /// The capability id uses the prefix generated for MCP servers.
    McpPrefix { capability: String },
}

/// See the module documentation.
#[derive(Debug)]
pub struct IdentityDirectory {
    reserved: BTreeMap<String, Reserved>,
    /// Capability id to the reserved id that owns it.
    owners: BTreeMap<String, String>,
    claims: Mutex<BTreeMap<String, Claim>>,
}

impl IdentityDirectory {
    /// Build the directory from compiled-in sources.
    ///
    /// # Panics
    /// When two sources declare the same id or the same capability id. The
    /// sources are compiled in, so this is a build mistake, not a runtime input.
    pub fn from_sources(sources: impl IntoIterator<Item = Reserved>) -> Self {
        let mut reserved = BTreeMap::new();
        let mut owners: BTreeMap<String, String> = BTreeMap::new();
        for entry in sources {
            for capability in &entry.provides {
                if let Some(other) = owners.insert(capability.clone(), entry.id.clone()) {
                    panic!(
                        "identity sources declare capability id {capability} twice ({other} and {}, {})",
                        entry.id, entry.source
                    );
                }
            }
            let id = entry.id.clone();
            if let Some(other) = reserved.insert(id.clone(), entry) {
                panic!(
                    "identity sources declare module id {id} twice ({})",
                    other.source
                );
            }
        }
        Self {
            reserved,
            owners,
            claims: Mutex::default(),
        }
    }

    /// The reserved identity for `id`.
    pub fn reserved(&self, id: &str) -> Option<&Reserved> {
        self.reserved.get(id)
    }

    /// Every reserved identity, by id.
    pub fn all_reserved(&self) -> impl Iterator<Item = &Reserved> {
        self.reserved.values()
    }

    pub fn is_reserved(&self, id: &str) -> bool {
        self.reserved.contains_key(id)
    }

    /// The reserved id that owns capability `capability`.
    pub fn capability_owner(&self, capability: &str) -> Option<&str> {
        self.owners.get(capability).map(String::as_str)
    }

    /// Reserved ids whose instance must come from an origin of `kind`.
    pub fn ids_with_origin(&self, kind: OriginKind) -> Vec<&str> {
        self.reserved
            .values()
            .filter(|entry| entry.origin.kind() == kind)
            .map(|entry| entry.id.as_str())
            .collect()
    }

    /// Whether an instance of `id` may come from `origin`.
    pub fn origin_conflict(&self, id: &str, origin: &Origin) -> Option<Conflict> {
        match self.reserved.get(id) {
            Some(entry) if entry.origin.same_source(origin) => None,
            Some(_) => Some(Conflict::OriginMismatch),
            None => match origin.kind() {
                OriginKind::Package | OriginKind::Attach => None,
                _ => Some(Conflict::UnknownOrigin),
            },
        }
    }

    /// Whether module `owner` may not declare capability `capability`.
    ///
    /// A reserved owner is held to the capabilities its reserved identity lists.
    /// Any other owner may not use the MCP prefix, a capability a reserved
    /// identity owns, or a reserved module id.
    pub fn capability_conflict(&self, owner: &str, capability: &str) -> Option<Conflict> {
        let not_owned = || Conflict::CapabilityNotOwned {
            capability: capability.to_owned(),
        };
        if let Some(entry) = self.reserved.get(owner) {
            return (!entry.provides.iter().any(|id| id == capability)).then(not_owned);
        }
        if capability.starts_with(MCP_CAPABILITY_PREFIX) {
            return Some(Conflict::McpPrefix {
                capability: capability.to_owned(),
            });
        }
        (self.owners.contains_key(capability) || self.reserved.contains_key(capability))
            .then(not_owned)
    }

    /// The instance holding `id`, if any.
    pub fn claimed(&self, id: &str) -> Option<Claim> {
        self.lock().get(id).cloned()
    }

    /// Whether an instance from a source other than `origin` holds `id`.
    pub fn claimed_by_other(&self, id: &str, origin: &Origin) -> bool {
        self.lock()
            .get(id)
            .is_some_and(|claim| !claim.origin.same_source(origin))
    }

    /// Judge an instance without recording anything: origin, then capabilities,
    /// then whether another instance holds the id.
    pub fn admit(&self, id: &str, origin: &Origin, provides: &[String]) -> Result<(), Conflict> {
        self.admit_in(&self.lock(), id, origin, provides)
    }

    /// [`Self::admit`], and on success the instance holds `id`. The same source
    /// claiming again replaces its own record.
    pub fn claim(&self, id: &str, origin: Origin, provides: &[String]) -> Result<(), Conflict> {
        let mut claims = self.lock();
        self.admit_in(&claims, id, &origin, provides)?;
        claims.insert(
            id.to_owned(),
            Claim {
                id: id.to_owned(),
                origin,
                provides: provides.to_vec(),
            },
        );
        Ok(())
    }

    /// Give `id` up. Only the source that holds it can; returns whether it did.
    pub fn release(&self, id: &str, origin: &Origin) -> bool {
        let mut claims = self.lock();
        if claims
            .get(id)
            .is_some_and(|claim| claim.origin.same_source(origin))
        {
            claims.remove(id);
            return true;
        }
        false
    }

    fn admit_in(
        &self,
        claims: &BTreeMap<String, Claim>,
        id: &str,
        origin: &Origin,
        provides: &[String],
    ) -> Result<(), Conflict> {
        if let Some(conflict) = self.origin_conflict(id, origin) {
            return Err(conflict);
        }
        if let Some(conflict) = provides
            .iter()
            .find_map(|capability| self.capability_conflict(id, capability))
        {
            return Err(conflict);
        }
        match claims.get(id) {
            Some(claim) if !claim.origin.same_source(origin) => Err(Conflict::AlreadyClaimed),
            _ => Ok(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Claim>> {
        self.claims.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn package(dir: &str) -> Origin {
        Origin::Package {
            dir_name: dir.to_owned(),
        }
    }

    fn attach(digest: &str) -> Origin {
        Origin::Attach {
            manifest_digest: digest.to_owned(),
        }
    }

    fn reserved(id: &str, origin: Origin, provides: &[&str]) -> Reserved {
        Reserved {
            id: id.to_owned(),
            origin,
            provides: provides.iter().map(|s| (*s).to_owned()).collect(),
            source: format!("{id}.fixture"),
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn directory() -> IdentityDirectory {
        IdentityDirectory::from_sources([
            reserved("foo", Origin::Resident, &["foo-talk"]),
            reserved("bar", package("bar"), &["bar", "bar-read"]),
            reserved("baz", Origin::DesktopReported, &[]),
        ])
    }

    #[test]
    fn reserved_lookups_come_from_the_sources() {
        let dir = directory();
        assert!(dir.is_reserved("foo"));
        assert!(!dir.is_reserved("qux"));
        assert_eq!(dir.reserved("bar").unwrap().origin, package("bar"));
        assert_eq!(dir.capability_owner("foo-talk"), Some("foo"));
        assert_eq!(dir.capability_owner("qux-talk"), None);
        assert_eq!(dir.ids_with_origin(OriginKind::DesktopReported), ["baz"]);
        assert_eq!(dir.ids_with_origin(OriginKind::Remote), [""; 0]);
        assert_eq!(dir.all_reserved().count(), 3);
    }

    #[test]
    #[should_panic(expected = "module id foo twice")]
    fn a_duplicate_id_panics() {
        IdentityDirectory::from_sources([
            reserved("foo", Origin::Resident, &[]),
            reserved("foo", Origin::Kernel, &[]),
        ]);
    }

    #[test]
    #[should_panic(expected = "capability id same twice")]
    fn a_duplicate_capability_id_panics() {
        IdentityDirectory::from_sources([
            reserved("foo", Origin::Resident, &["same"]),
            reserved("bar", Origin::Resident, &["same"]),
        ]);
    }

    #[test]
    fn every_reserved_id_refuses_an_attached_instance() {
        let dir = directory();
        for entry in dir.all_reserved() {
            assert_eq!(
                dir.admit(&entry.id, &attach("sha256:1"), &[]),
                Err(Conflict::OriginMismatch),
                "{}",
                entry.id
            );
            assert!(dir.claimed(&entry.id).is_none());
        }
        // Control: an id nobody reserved may be attached.
        assert_eq!(dir.admit("qux", &attach("sha256:1"), &[]), Ok(()));
    }

    #[test]
    fn the_expected_origin_claims_its_reserved_identity() {
        let dir = directory();
        assert_eq!(dir.claim("bar", package("bar"), &ids(&["bar"])), Ok(()));
        assert_eq!(dir.claimed("bar").unwrap().origin, package("bar"));
        // The module itself registering again is not a conflict.
        assert_eq!(
            dir.claim("bar", package("bar"), &ids(&["bar", "bar-read"])),
            Ok(())
        );
        assert_eq!(dir.claimed("bar").unwrap().provides.len(), 2);
        // Same shape, wrong directory or wrong shape: refused.
        assert_eq!(
            dir.admit("bar", &package("other"), &[]),
            Err(Conflict::OriginMismatch)
        );
        assert_eq!(
            dir.admit("bar", &Origin::Resident, &[]),
            Err(Conflict::OriginMismatch)
        );
        // A capability outside its reserved list: refused, even an ordinary one.
        assert_eq!(
            dir.admit("bar", &package("bar"), &ids(&["bar-write"])),
            Err(Conflict::CapabilityNotOwned {
                capability: "bar-write".to_owned()
            })
        );
    }

    #[test]
    fn an_origin_that_cannot_introduce_ids_is_unknown() {
        let dir = directory();
        for origin in [
            Origin::Resident,
            Origin::Remote,
            Origin::DesktopReported,
            Origin::Kernel,
        ] {
            assert_eq!(
                dir.admit("qux", &origin, &[]),
                Err(Conflict::UnknownOrigin),
                "{origin:?}"
            );
        }
        assert_eq!(dir.admit("qux", &package("qux"), &[]), Ok(()));
    }

    #[test]
    fn an_ordinary_module_cannot_take_owned_capabilities() {
        let dir = directory();
        let refused = |capability: &str| dir.admit("qux", &package("qux"), &ids(&[capability]));
        assert_eq!(
            refused("foo-talk"),
            Err(Conflict::CapabilityNotOwned {
                capability: "foo-talk".to_owned()
            })
        );
        // A reserved module id used as a capability id.
        assert_eq!(
            refused("baz"),
            Err(Conflict::CapabilityNotOwned {
                capability: "baz".to_owned()
            })
        );
        assert_eq!(
            refused("mcp-files"),
            Err(Conflict::McpPrefix {
                capability: "mcp-files".to_owned()
            })
        );
        // Controls: an unowned id, and the prefix without its dash.
        assert_eq!(refused("qux-talk"), Ok(()));
        assert_eq!(refused("mcpfiles"), Ok(()));
    }

    #[test]
    fn a_second_instance_of_an_id_is_refused_until_the_first_releases() {
        let dir = directory();
        assert_eq!(dir.claim("qux", attach("sha256:1"), &[]), Ok(()));
        assert_eq!(
            dir.claim("qux", package("qux"), &[]),
            Err(Conflict::AlreadyClaimed)
        );
        assert!(dir.claimed_by_other("qux", &package("qux")));
        assert!(!dir.claimed_by_other("qux", &attach("sha256:2")));
        // A new manifest from the same attached module is the same instance.
        assert_eq!(dir.claim("qux", attach("sha256:2"), &[]), Ok(()));
        assert_eq!(dir.claimed("qux").unwrap().origin, attach("sha256:2"));
        // Only the holder can release.
        assert!(!dir.release("qux", &package("qux")));
        assert!(dir.release("qux", &attach("sha256:9")));
        assert_eq!(dir.claim("qux", package("qux"), &[]), Ok(()));
        // And the other way round.
        assert_eq!(
            dir.claim("qux", attach("sha256:1"), &[]),
            Err(Conflict::AlreadyClaimed)
        );
        assert_eq!(
            dir.claim("qux", package("elsewhere"), &[]),
            Err(Conflict::AlreadyClaimed)
        );
    }

    #[test]
    fn an_expected_file_is_one_reserved_identity() {
        let entry = Reserved::from_expected_json(
            r#"{"id":"foo","origin":"desktop_reported","provides":[],"note":"x"}"#,
            "foo.json",
        )
        .unwrap();
        assert_eq!(entry, reserved_from("foo", Origin::DesktopReported));
        let entry =
            Reserved::from_expected_json(r#"{"id":"foo","origin":"package"}"#, "foo.json").unwrap();
        assert_eq!(entry.origin, package("foo"));
        // An attached module is expected without a digest.
        let entry = Reserved::from_expected_json(
            r#"{"id":"foo","origin":"attach","provides":["foo-talk"]}"#,
            "foo.json",
        )
        .unwrap();
        assert_eq!(entry.origin.kind(), OriginKind::Attach);
        assert_eq!(entry.provides, ["foo-talk"]);
        for bad in [
            r#"{"id":"foo","origin":"somewhere"}"#,
            r#"{"id":"foo","origin":"kernel","extra":1}"#,
            r#"[{"id":"foo","origin":"kernel"}]"#,
        ] {
            assert!(
                Reserved::from_expected_json(bad, "foo.json").is_err(),
                "{bad}"
            );
        }
    }

    /// An id reserved for an attached module (parsed the way `locks/expected/*`
    /// is): only an attached registration claims it, its reserved capability
    /// list is an upper bound and not a requirement, and nobody else may declare
    /// a capability on that list.
    #[test]
    fn an_id_reserved_for_attach_is_claimed_only_by_an_attached_module() {
        let expected = Reserved::from_expected_json(
            r#"{"id":"ear","origin":"attach","provides":["ear-talk"]}"#,
            "ear.json",
        )
        .unwrap();
        let dir = IdentityDirectory::from_sources([
            expected,
            reserved("foo", Origin::Resident, &["foo-talk"]),
        ]);
        assert_eq!(dir.ids_with_origin(OriginKind::Attach), ["ear"]);
        // Declaring nothing, or exactly the reserved list: claims.
        assert_eq!(dir.claim("ear", attach("sha256:1"), &[]), Ok(()));
        assert_eq!(
            dir.claim("ear", attach("sha256:2"), &ids(&["ear-talk"])),
            Ok(())
        );
        assert_eq!(dir.claimed("ear").unwrap().origin, attach("sha256:2"));
        // Any other form under that id: refused.
        for origin in [
            package("ear"),
            Origin::Resident,
            Origin::Remote,
            Origin::DesktopReported,
            Origin::Kernel,
        ] {
            assert_eq!(
                dir.admit("ear", &origin, &[]),
                Err(Conflict::OriginMismatch),
                "{origin:?}"
            );
        }
        // A capability outside the reserved list: refused.
        assert_eq!(
            dir.admit(
                "ear",
                &attach("sha256:3"),
                &ids(&["ear-talk", "ear-listen"])
            ),
            Err(Conflict::CapabilityNotOwned {
                capability: "ear-listen".to_owned()
            })
        );
        // Another attached module declaring the reserved capability: refused.
        assert_eq!(
            dir.admit("qux", &attach("sha256:4"), &ids(&["ear-talk"])),
            Err(Conflict::CapabilityNotOwned {
                capability: "ear-talk".to_owned()
            })
        );
        // Controls: that module with a capability of its own is admitted, and an
        // id reserved for another origin still refuses an attached instance.
        assert_eq!(
            dir.admit("qux", &attach("sha256:4"), &ids(&["qux-talk"])),
            Ok(())
        );
        assert_eq!(
            dir.admit("foo", &attach("sha256:5"), &[]),
            Err(Conflict::OriginMismatch)
        );
    }

    fn reserved_from(id: &str, origin: Origin) -> Reserved {
        Reserved {
            id: id.to_owned(),
            origin,
            provides: Vec::new(),
            source: format!("{id}.json"),
        }
    }
}
