//! Which channel ids are inbound sources (COMPONENT-SPEC-v1 甲.2).
//!
//! The list is data, not code: the built-in channels that are not modules,
//! plus every compiled-in module whose lock or manifest declares the
//! [`INBOUND_CAPABILITY`] capability. The ids themselves are the wire values
//! already stored in `inbound_events.source`, `inbound_allowlist.source`,
//! the watermark table and session channels.

use std::sync::OnceLock;

use agent24_components::identity::IdentityDirectory;

/// Capability a module declares in its `provides` to be an inbound source.
pub(crate) const INBOUND_CAPABILITY: &str = "message-in";

/// Inbound channels that are part of the kernel, not modules.
const BUILTIN_CHANNELS: &[&str] = &["wechat", "remote"];

/// Every inbound source id: declaring modules (by id) first, then the
/// built-in channels.
pub(crate) fn inbound_source_ids() -> &'static [String] {
    static IDS: OnceLock<Vec<String>> = OnceLock::new();
    IDS.get_or_init(|| from_identity(crate::component_manifest::embedded_identity()))
}

pub(crate) fn is_inbound_source(id: &str) -> bool {
    inbound_source_ids().iter().any(|known| known == id)
}

/// `source must be a, b, or c`, built from [`inbound_source_ids`].
pub(crate) fn source_error() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        let ids = inbound_source_ids();
        let list = match ids {
            [] => String::new(),
            [one] => one.clone(),
            [head @ .., last] => format!("{}, or {last}", head.join(", ")),
        };
        format!("source must be {list}")
    })
}

fn from_identity(directory: &IdentityDirectory) -> Vec<String> {
    let mut ids: Vec<String> = directory
        .all_reserved()
        .filter(|entry| entry.provides.iter().any(|cap| cap == INBOUND_CAPABILITY))
        .map(|entry| entry.id.clone())
        .collect();
    ids.sort_unstable();
    ids.extend(BUILTIN_CHANNELS.iter().map(|id| (*id).to_owned()));
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent24_components::identity::{Origin, Reserved};

    fn module(id: &str, provides: &[&str]) -> Reserved {
        Reserved {
            id: id.to_owned(),
            origin: Origin::Resident,
            provides: provides.iter().map(|p| (*p).to_owned()).collect(),
            source: "test".to_owned(),
        }
    }

    #[test]
    fn a_module_declaring_the_capability_is_a_source_and_others_are_not() {
        // Mutation: drop the `provides` filter and `quiet` becomes a source.
        let directory = IdentityDirectory::from_sources([
            module("pigeon", &[INBOUND_CAPABILITY, "pigeon-send"]),
            module("quiet", &["quiet-tool"]),
        ]);
        let ids = from_identity(&directory);
        assert_eq!(ids, ["pigeon", "wechat", "remote"]);
        assert!(!ids.iter().any(|id| id == "quiet"));
    }

    #[test]
    fn the_compiled_in_set_keeps_the_stored_wire_values() {
        // Existing rows say `hyphae`, `wechat`, `remote`. Mutation: drop
        // `message-in` from locks/hyphae.lock.json and `hyphae` falls out.
        assert_eq!(inbound_source_ids(), ["hyphae", "wechat", "remote"]);
        assert!(is_inbound_source("hyphae"));
        assert!(!is_inbound_source("desktop"));
        assert!(!is_inbound_source("scheduler"));
        assert!(!is_inbound_source("self"));
        assert!(!is_inbound_source("idoris"));
    }

    #[test]
    fn the_source_error_text_is_unchanged() {
        assert_eq!(source_error(), "source must be hyphae, wechat, or remote");
    }
}
