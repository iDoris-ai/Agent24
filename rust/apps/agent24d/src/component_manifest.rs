//! D9 snapshots for domain OS modules (ADR-038 C7).
//!
//! A package's manifest is the expectation. `requires.kernel` is the manifest's
//! `kernel_capabilities` (what the module asks the kernel for, not what it
//! provides). `provides` is the manifest's capability list, which may be empty
//! when the package has not declared any.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use agent24_components::ComponentLock;
use agent24_domain::DomainOsManifest;
use serde::Deserialize;

/// ADR-038 D9 capability id: `[a-z0-9][a-z0-9-]{1,31}`.
pub(crate) fn capability_id_ok(id: &str) -> bool {
    (2..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && id
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// One capability declared by a compiled-in manifest.
struct BuiltinCapability {
    id: String,
    provider: String,
    /// `provides[].name.zh` when the lock has it. Hyphae's lock has ids only.
    name_zh: Option<String>,
}

/// Provider named by the compiled-in manifests for `id`.
pub(crate) fn registered_provider_name(id: &str) -> Option<&'static str> {
    builtin_capabilities()
        .iter()
        .find(|row| row.id == id)
        .map(|row| row.provider.as_str())
}

/// Chinese name from the compiled-in manifest, when that manifest has one.
pub(crate) fn capability_name_zh(id: &str) -> Option<&'static str> {
    builtin_capabilities()
        .iter()
        .find(|row| row.id == id)
        .and_then(|row| row.name_zh.as_deref())
}

fn builtin_capabilities() -> &'static [BuiltinCapability] {
    static TABLE: OnceLock<Vec<BuiltinCapability>> = OnceLock::new();
    TABLE.get_or_init(load_builtin_capabilities).as_slice()
}

/// Built once from the manifests compiled into this binary. Not a handwritten id list.
fn load_builtin_capabilities() -> Vec<BuiltinCapability> {
    let mut rows = Vec::new();
    rows.extend(rows_from_lock(
        include_str!("../../../crates/agent24-idoris/idoris.lock.json"),
        "idoris.lock.json",
    ));
    rows.extend(rows_from_lock(
        include_str!("../../../crates/agent24-comm/hyphae.lock.json"),
        "hyphae.lock.json",
    ));
    rows.extend(rows_from_catalog(include_str!(
        "../../agent24-documents/component.json"
    )));
    let mut seen = BTreeSet::new();
    for row in &rows {
        if !seen.insert(row.id.clone()) {
            panic!(
                "compiled-in manifests declare capability id {} twice",
                row.id
            );
        }
    }
    if rows.is_empty() {
        panic!("compiled-in manifests declare no capabilities");
    }
    rows
}

fn rows_from_lock(json: &str, which: &'static str) -> Vec<BuiltinCapability> {
    let lock = ComponentLock::parse(json)
        .unwrap_or_else(|err| panic!("compiled-in {which} is not a component lock: {err}"));
    let provider = lock.id;
    lock.provides
        .into_iter()
        .map(|provide| BuiltinCapability {
            id: provide.id,
            provider: provider.clone(),
            name_zh: provide.name.map(|name| name.zh),
        })
        .collect()
}

fn rows_from_catalog(json: &str) -> Vec<BuiltinCapability> {
    let catalog: CompiledCatalog = serde_json::from_str(json)
        .unwrap_or_else(|err| panic!("compiled-in component.json is not a catalog: {err}"));
    let provider = catalog.id;
    catalog
        .provides
        .into_iter()
        .map(|provide| BuiltinCapability {
            id: provide.id,
            provider: provider.clone(),
            name_zh: provide.name.map(|name| name.zh),
        })
        .collect()
}

/// `component.json` is not a schema-2 lock. Only the fields this table needs.
#[derive(Deserialize)]
struct CompiledCatalog {
    id: String,
    provides: Vec<CompiledProvide>,
}

#[derive(Deserialize)]
struct CompiledProvide {
    id: String,
    #[serde(default)]
    name: Option<CompiledName>,
}

#[derive(Deserialize)]
struct CompiledName {
    zh: String,
}

/// Whether module `owner` may not declare capability `id` in its `domain-os.yml`.
/// Reserved: `mcp-*` (generated for MCP servers), a builtin component id, and a
/// capability id whose compiled-in manifest names another provider.
pub(crate) fn capability_id_reserved(owner: &str, id: &str) -> bool {
    // The Documents package comes from the desktop bundle and may be another
    // build than this daemon, so it is held to the compiled-in D9 catalog.
    if owner == "documents" {
        return !crate::component_routes::documents_provide_ids().contains(&id.to_owned());
    }
    if id.starts_with("mcp-") {
        return true;
    }
    if let Some(provider) = registered_provider_name(id) {
        return provider != owner;
    }
    crate::component_routes::BUILTIN_COMPONENT_IDS.contains(&id) && id != owner
}

impl OsD9 {
    /// The first declared capability id this module may not declare.
    pub(crate) fn reserved_capability(&self) -> Option<&str> {
        self.provides
            .iter()
            .map(|p| p.id.as_str())
            .find(|id| capability_id_reserved(&self.name, id))
    }

    /// The same record with no capabilities, for a refused module: it provides nothing.
    pub(crate) fn without_provides(mut self) -> Self {
        self.provides.clear();
        self
    }
}

/// One declared capability, carried onto `/components`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapProvide {
    pub id: String,
    pub tools: Vec<String>,
}

/// The part of a domain-OS manifest `/components` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OsD9 {
    pub name: String,
    pub in_process: bool,
    pub provides: Vec<CapProvide>,
    pub requires_kernel: Vec<String>,
}

impl OsD9 {
    pub(crate) fn from_manifest(manifest: &DomainOsManifest) -> Self {
        Self {
            name: manifest.name().to_owned(),
            in_process: manifest.is_mountable_in_process(),
            provides: manifest
                .provides()
                .iter()
                .map(|p| CapProvide {
                    id: p.id().to_owned(),
                    tools: p.tools().to_vec(),
                })
                .collect(),
            requires_kernel: manifest
                .kernel_capabilities()
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn reserved_ids_follow_the_registry_provider_the_builtins_and_mcp() {
        // registry id, other provider / own provider
        assert!(capability_id_reserved("sin90", "model-gateway"));
        assert!(capability_id_reserved("sin90", "nostr-relay"));
        assert!(capability_id_reserved("sin90", "documents"));
        assert!(!capability_id_reserved("documents", "documents"));
        // generated MCP ids and builtin component ids
        assert!(capability_id_reserved("sin90", "mcp-files"));
        assert!(capability_id_reserved("documents", "mcp-files"));
        for id in crate::component_routes::BUILTIN_COMPONENT_IDS {
            assert!(capability_id_reserved("sin90", id), "{id}");
        }
        // ordinary
        assert!(!capability_id_reserved("sin90", "sin90-tasks"));
        assert!(!capability_id_reserved("sin90", "mcpfiles"));
    }

    /// The generated provider table matches REGISTRY.md's 提供方 column.
    /// Names come from the manifests: a lock without `name.zh` contributes none.
    #[test]
    fn registered_providers_match_registry_md() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/capabilities/REGISTRY.md");
        let markdown = std::fs::read_to_string(&path).unwrap();
        let mut seen = Vec::new();
        for line in markdown
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('|'))
        {
            let cells: Vec<_> = line.split('|').map(str::trim).collect();
            let Some(id) = cells.get(1).map(|c| c.trim_matches('`')) else {
                continue;
            };
            if !capability_id_ok(id) || id == "id" {
                continue;
            }
            assert!(
                cells.len() > 5,
                "REGISTRY.md row has too few columns for the 提供方 column (index 5): {line}"
            );
            seen.push((id.to_owned(), cells[5].to_owned()));
        }
        let mut table: Vec<_> = builtin_capabilities()
            .iter()
            .map(|row| (row.id.clone(), row.provider.clone()))
            .collect();
        table.sort();
        seen.sort();
        assert_eq!(table, seen);
        let by_id = |id: &str| {
            builtin_capabilities()
                .iter()
                .find(|row| row.id == id)
                .unwrap()
        };
        assert_eq!(
            by_id("model-gateway").name_zh.as_deref(),
            Some("本地模型网关")
        );
        assert_eq!(by_id("documents").name_zh.as_deref(), Some("本地文档"));
        assert!(by_id("nostr-dm").name_zh.is_none());
    }

    /// A user package may not declare an id a compiled-in manifest already named.
    /// The manifest's own provider may.
    #[test]
    fn a_user_package_cannot_claim_a_builtin_capability_id() {
        let rows = builtin_capabilities();
        assert!(!rows.is_empty());
        for row in rows {
            assert!(
                capability_id_reserved("sin90", &row.id),
                "user package claimed {}",
                row.id
            );
            assert!(
                !capability_id_reserved(&row.provider, &row.id),
                "{} may declare {}",
                row.provider,
                row.id
            );
        }
    }
}
